/*
 * Which plugin a crash that ends Code++ on macOS came from.
 *
 * Nothing is caught here, unlike in `plugin_guard_linux.cxx`: the crash
 * goes on to end the process, and to macOS' own report, as it would have.
 * Before that the handler writes the folder name of the plugin to a
 * marker file, for the next start to ask about. It is the nearest plugin
 * on the stack that crashed, so a crash in AppKit or Code++ that a plugin
 * caused, in a plugin's own view or on its own thread is named too.
 *
 * The stack is walked by its frame pointers, which Apple's ABI keeps on
 * arm64 and its compilers on x86-64. The unwinder does not do: on arm64
 * it leaves out the function that crashed.
 *
 * An uncaught exception is named in a release build only: where a panic
 * unwinds, Rust has unwound the plugin's frames before it aborts.
 *
 * A signal that was sent and is no crash is used up once, all but those
 * `repeats` names: macOS reports it as it reports a real one.
 *
 * shortcut: a plugin that overwrote its own stack frames is not named;
 * record the plugin being called, as Linux does, if that is ever seen.
 */

#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>
#include <string.h>
#include <sys/ucontext.h>
#include <unistd.h>

/* The most frames walked. */
#define MAX_FRAMES 512
/* An arm64 return address can carry a signature in its upper bits. */
#define ADDRESS_BITS 0x00007FFFFFFFFFFFull

/* SIGTRAP is `__builtin_trap` and a Swift runtime error on arm64. */
static const int SIGNALS[] = {SIGSEGV, SIGBUS, SIGFPE, SIGILL, SIGTRAP, SIGABRT};
#define SIGNAL_COUNT (sizeof SIGNALS / sizeof *SIGNALS)
static struct sigaction g_previous[SIGNAL_COUNT];

static char g_marker[4096];
static char g_plugins_dir[4096]; /* with its trailing slash */
/* A child a plugin forks inherits the handler, and blames nobody. */
static pid_t g_pid;
/* One crash is looked into, and not a second one in here. */
static atomic_flag g_handled = ATOMIC_FLAG_INIT;

struct Registers {
    uintptr_t pc;
    uintptr_t caller; /* the return address, if no frame holds it yet */
    uintptr_t sp;
    uintptr_t fp;
};

/* Whether `address` is in a library in a plugin's folder. If so, the
 * folder's name is written to the marker file. */
static bool blame(uintptr_t address)
{
    Dl_info info;
    size_t dir = strlen(g_plugins_dir);
    if (dladdr((const void *)(address & ADDRESS_BITS), &info) == 0 || info.dli_fname == NULL
        || strncmp(info.dli_fname, g_plugins_dir, dir) != 0)
        return false;
    const char *name = info.dli_fname + dir;
    const char *end = strchr(name, '/');
    if (end == NULL || end == name)
        return false;
    int file = open(g_marker, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK, 0600);
    if (file >= 0) {
        ssize_t written = write(file, name, (size_t)(end - name));
        (void)written; /* a marker cut short names no plugin */
        close(file);
    }
    return true;
}

static struct Registers registers_of(const ucontext_t *context, uintptr_t low, uintptr_t high)
{
    struct Registers r;
#if defined(__arm64__)
    (void)low;
    (void)high;
    r.pc = (uintptr_t)__darwin_arm_thread_state64_get_pc(context->uc_mcontext->__ss);
    r.caller = (uintptr_t)__darwin_arm_thread_state64_get_lr(context->uc_mcontext->__ss);
    r.sp = (uintptr_t)__darwin_arm_thread_state64_get_sp(context->uc_mcontext->__ss);
    r.fp = (uintptr_t)__darwin_arm_thread_state64_get_fp(context->uc_mcontext->__ss);
#else
    Dl_info info;
    r.pc = context->uc_mcontext->__ss.__rip;
    r.sp = context->uc_mcontext->__ss.__rsp;
    r.fp = context->uc_mcontext->__ss.__rbp;
    r.caller = 0;
    /* A call through a bad pointer: only the return address is there. */
    if (r.sp >= low && r.sp <= high - sizeof(uintptr_t) && r.sp % sizeof(uintptr_t) == 0
        && dladdr((const void *)r.pc, &info) == 0)
        r.caller = *(const uintptr_t *)r.sp;
#endif
    return r;
}

static void write_marker(const ucontext_t *context)
{
    /* Frames are read only between the stack pointer and the stack's
     * end, so that a damaged one cannot crash the handler. */
    const uintptr_t high = (uintptr_t)pthread_get_stackaddr_np(pthread_self());
    const uintptr_t low = high - pthread_get_stacksize_np(pthread_self());
    const struct Registers r = registers_of(context, low, high);

    /* A return address can be the first byte of the next function. */
    if (blame(r.pc) || blame(r.caller - 1) || r.sp >= high)
        return;
    uintptr_t fp = r.fp;
    /* A stack that overflowed has its pointer below its end. */
    uintptr_t floor = r.sp > low ? r.sp : low;
    for (int i = 0; i < MAX_FRAMES; i++) {
        if (fp < floor || fp > high - 2 * sizeof(uintptr_t) || fp % sizeof(uintptr_t) != 0)
            return;
        const uintptr_t *frame = (const uintptr_t *)fp;
        if (blame(frame[1] - 1))
            return;
        floor = fp + 1;
        fp = frame[0];
    }
}

/* Whether returning from the handler repeats the crash. abort() has no
 * instruction to repeat, an int3 is over when it is reported, and arm64
 * leaves the floating-point traps off, so a SIGFPE there was sent. */
static bool repeats(int signal)
{
#if defined(__arm64__)
    return signal != SIGABRT && signal != SIGFPE;
#else
    return signal != SIGABRT && signal != SIGTRAP;
#endif
}

static void on_signal(int number, siginfo_t *info, void *context)
{
    const int saved_errno = errno;
    (void)info;
    if (getpid() == g_pid && !atomic_flag_test_and_set(&g_handled)) {
        /* dladdr can wait for a lock of dyld's that the crash left held:
         * end then too, rather than hang. */
        signal(SIGALRM, SIG_DFL);
        alarm(2);
        write_marker(context);
        alarm(0);
    }
    for (size_t i = 0; i < SIGNAL_COUNT; i++) {
        if (SIGNALS[i] == number)
            sigaction(number, &g_previous[i], NULL);
    }
    errno = saved_errno;
    /* Returning repeats the instruction that crashed, now for the handler
     * before this one. */
    if (!repeats(number))
        raise(number);
}

/* Have fatal crashes name their plugin in the file at `marker`: a plugin
 * is a library under `plugins_dir`, which ends in a slash and has its
 * links resolved, as dyld's paths have. Paths too long to keep leave
 * this off. On the UI thread, once. */
void codepp_guard_set_marker(const char *marker, const char *plugins_dir)
{
    if (g_pid != 0 || strlen(marker) >= sizeof g_marker
        || strlen(plugins_dir) >= sizeof g_plugins_dir)
        return;
    strlcpy(g_marker, marker, sizeof g_marker);
    strlcpy(g_plugins_dir, plugins_dir, sizeof g_plugins_dir);
    g_pid = getpid();

    struct sigaction action = {0};
    action.sa_sigaction = on_signal;
    sigemptyset(&action.sa_mask);
    /* On the stack Rust's runtime gives a thread for this, so that a
     * stack overflow is named too. */
    action.sa_flags = SA_SIGINFO | SA_ONSTACK | SA_NODEFER;
    for (size_t i = 0; i < SIGNAL_COUNT; i++)
        sigaction(SIGNALS[i], &action, &g_previous[i]);
}
