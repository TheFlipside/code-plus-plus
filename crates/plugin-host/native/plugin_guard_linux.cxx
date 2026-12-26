/*
 * The Linux half of the plugin crash guard (`plugin_guard.c` is the
 * Windows one): calls into a plugin that a crash in it does not end.
 *
 * A crash is a signal here. The handler, on a stack of its own, walks
 * from the frame that crashed to the guard and jumps back into the guard
 * only when every frame it would skip is the plugin's own library's. The
 * crash may also be in libc's string and memory functions, `strlen`
 * given a bad pointer say. The rest of libc can hold a lock, its
 * allocator's above all. A frame of Code++'s, of GTK's or of any other
 * library is never skipped: they run in this process and would be left
 * half way through their work, so such a crash ends the process as it did
 * before. A stack overflow deeper than MAX_FRAMES ends it too.
 *
 * An uncaught C++ exception goes by the same rule, which `catch (...)`
 * could not keep: once it runs, the frames are gone. The guard is called
 * through a frame with no unwind information, where the search for a
 * handler ends, so the runtime calls std::terminate with the stack as it
 * was at the throw, and the terminate handler does the walk.
 *
 * abort() is never caught: it is how a Rust panic ends and how glibc
 * reports a corrupted heap.
 *
 * A crash that does end the process first writes the folder name of the
 * plugin it came from to a marker file, for the next start to ask about.
 * That covers what no guard is around, a plugin's own GTK handlers.
 *
 * x86-64 with glibc only: the handler reads and mends the registers.
 */

#include <atomic>
#include <cerrno>
#include <csetjmp>
#include <csignal>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <cwchar>
#include <exception>

#include <cxxabi.h>
#include <dlfcn.h>
#include <fcntl.h>
#include <gnu/libc-version.h>
#include <sys/mman.h>
#include <ucontext.h>
#include <unistd.h>
#include <unwind.h>

/* As `native::Fault` in guard.rs. `code` is the Windows exception code
 * of the same crash, so that both platforms are described by one table. */
struct Fault {
    uint32_t code;
    uint32_t parameter_count;
    uintptr_t address;
    uintptr_t parameters[2];
    char what[256];
    char module[256];
    uintptr_t module_base;
};

namespace {

constexpr uint32_t ACCESS_VIOLATION = 0xC0000005u;
constexpr uint32_t IN_PAGE_ERROR = 0xC0000006u;
constexpr uint32_t ILLEGAL_INSTRUCTION = 0xC000001Du;
constexpr uint32_t FLOAT_EXCEPTION = 0xC0000090u;
constexpr uint32_t INTEGER_DIVIDE = 0xC0000094u;
constexpr uint32_t CPP_EXCEPTION = 0xE06D7363u;

/* The most frames walked. */
constexpr int MAX_FRAMES = 512;
/* The handler's own stack: the unwinder and dladdr need more than the
 * 8 KiB Rust's runtime gives a thread. */
constexpr size_t HANDLER_STACK = size_t{64} * 1024;

/* One guarded call on this thread's stack. */
struct Active {
    sigjmp_buf jump;
    Active *previous;
    const void *guard;    /* the function whose frame the walk must reach */
    const void *function; /* the plugin's function */
    Fault *fault;         /* null while the host reads a plugin's string */
};

thread_local Active *t_active = nullptr;
/* True in the signal handler, with the guard whose crash it looks into,
 * if any: a plugin can have destroyed the stack, and walking it then
 * crashes too. */
thread_local bool t_in_handler = false;
thread_local const Active *t_walking = nullptr;
thread_local bool t_ready = false;

constexpr int SIGNALS[] = {SIGSEGV, SIGBUS, SIGFPE, SIGILL, SIGABRT};
constexpr size_t SIGNAL_COUNT = sizeof SIGNALS / sizeof *SIGNALS;
struct sigaction g_previous[SIGNAL_COUNT];
std::terminate_handler g_previous_terminate = nullptr;
/* A child a plugin forks inherits all of this, and must not come back
 * from a crash as a second Code++, nor blame anyone for it. */
pid_t g_pid = 0;

/* Set once at startup; empty while nothing is to be written. */
char g_marker[4096];
char g_plugins_dir[4096]; /* with its trailing slash */

const void *module_of(const void *address, Dl_info *info)
{
    return dladdr(address, info) != 0 ? info->dli_fbase : nullptr;
}

const void *module_of(const void *address)
{
    Dl_info info;
    return module_of(address, &info);
}

/* What `strcpy` and its like are in a library built with
 * _FORTIFY_SOURCE, which most are. */
extern "C" char *__strcpy_chk(char *, const char *, size_t);
extern "C" char *__strcat_chk(char *, const char *, size_t);
extern "C" char *__strncat_chk(char *, const char *, size_t, size_t);

/* Whether libc's `function` holds nothing when it crashes. These hold no
 * lock, allocate nothing and call nothing that does; after a crash in any other the next
 * allocation or print could wait for good. A variant of one that is not
 * recognized only ends the process. */
bool holds_nothing(uintptr_t function)
{
    static const uintptr_t FUNCTIONS[] = {
        reinterpret_cast<uintptr_t>(__strcat_chk),
        reinterpret_cast<uintptr_t>(__strcpy_chk),
        reinterpret_cast<uintptr_t>(__strncat_chk),
        reinterpret_cast<uintptr_t>(memcmp),
        reinterpret_cast<uintptr_t>(memcpy),
        reinterpret_cast<uintptr_t>(memmove),
        reinterpret_cast<uintptr_t>(memset),
        reinterpret_cast<uintptr_t>(strcasecmp),
        reinterpret_cast<uintptr_t>(strcasecmp_l),
        reinterpret_cast<uintptr_t>(strcat),
        reinterpret_cast<uintptr_t>(static_cast<char *(*)(char *, int)>(strchr)),
        reinterpret_cast<uintptr_t>(strcmp),
        reinterpret_cast<uintptr_t>(strcpy),
        reinterpret_cast<uintptr_t>(strlen),
        reinterpret_cast<uintptr_t>(strncasecmp),
        reinterpret_cast<uintptr_t>(strncasecmp_l),
        reinterpret_cast<uintptr_t>(strncat),
        reinterpret_cast<uintptr_t>(strncmp),
        reinterpret_cast<uintptr_t>(strncpy),
        reinterpret_cast<uintptr_t>(strnlen),
        reinterpret_cast<uintptr_t>(static_cast<char *(*)(char *, int)>(strrchr)),
        reinterpret_cast<uintptr_t>(static_cast<char *(*)(char *, const char *)>(strstr)),
        reinterpret_cast<uintptr_t>(wcslen),
    };
    for (uintptr_t known : FUNCTIONS) {
        if (known == function)
            return true;
    }
    return false;
}

/* The walk from a crash to the guard. */
struct Walk {
    const Active *active;
    const void *host;
    const void *plugin;
    const void *libc;
    const void *runtime;  /* libstdc++, for an exception; else null */
    enum { Handler, Thrower, Plugin } at;
    int frames;
    bool reached;
};

_Unwind_Reason_Code walk_frame(_Unwind_Context *context, void *data)
{
    Walk *walk = static_cast<Walk *>(data);
    int before = 0;
    uintptr_t ip = _Unwind_GetIPInfo(context, &before);
    /* A return address can be the first byte of the next function. */
    const void *pc = reinterpret_cast<const void *>(before != 0 ? ip : ip - 1);
    const void *module = module_of(pc);

    if (walk->at == Walk::Handler) {
        /* The handler's own frames, up to what they interrupted: marked
         * by the unwinder for a signal, the runtime's for a throw. */
        if (walk->runtime == nullptr ? before == 0 : module != walk->runtime)
            return _URC_NO_REASON;
        walk->at = walk->runtime == nullptr ? Walk::Plugin : Walk::Thrower;
    }
    if (walk->at == Walk::Thrower) {
        if (module == walk->runtime)
            return _URC_NO_REASON;
        walk->at = Walk::Plugin;
    }
    if (module == nullptr || ++walk->frames > MAX_FRAMES)
        return _URC_END_OF_STACK;
    if (module == walk->host) {
        walk->reached = _Unwind_FindEnclosingFunction(const_cast<void *>(pc)) == walk->active->guard;
        return _URC_END_OF_STACK;
    }
    if (module == walk->plugin)
        return _URC_NO_REASON;
    if (module == walk->libc && holds_nothing(_Unwind_GetRegionStart(context)))
        return _URC_NO_REASON;
    return _URC_END_OF_STACK;
}

/* Whether everything between here and the guard is the plugin's. */
bool only_plugin_frames(const Active *active, bool thrown)
{
    Walk walk = {};
    walk.active = active;
    walk.host = module_of(active->guard);
    walk.plugin = module_of(active->function);
    walk.libc = module_of(reinterpret_cast<void *>(gnu_get_libc_version));
    walk.runtime = thrown ? module_of(reinterpret_cast<void *>(std::set_terminate)) : nullptr;
    walk.at = Walk::Handler;
    if (walk.host == nullptr || walk.plugin == nullptr || walk.plugin == walk.host)
        return false;
    _Unwind_Backtrace(walk_frame, &walk);
    return walk.reached;
}

void copy_text(char *out, size_t cap, const char *text)
{
    size_t i = 0;
    for (; i + 1 < cap && text[i] != '\0'; i++)
        out[i] = text[i];
    out[i] = '\0';
}

/* The folder of a plugin's own a library was loaded from, the name
 * after the plugins folder in its path; empty for any other library. */
bool plugin_folder(const void *address, char *out, size_t cap)
{
    Dl_info info;
    size_t dir = strlen(g_plugins_dir);
    if (dir == 0 || module_of(address, &info) == nullptr || info.dli_fname == nullptr
        || strncmp(info.dli_fname, g_plugins_dir, dir) != 0)
        return false;
    const char *name = info.dli_fname + dir;
    const char *end = strchr(name, '/');
    if (end == nullptr || end == name || static_cast<size_t>(end - name) >= cap)
        return false;
    copy_text(out, static_cast<size_t>(end - name) + 1, name);
    return true;
}

struct Blame {
    int frames;
    char folder[256];
};

_Unwind_Reason_Code blame_frame(_Unwind_Context *context, void *data)
{
    Blame *blame = static_cast<Blame *>(data);
    int before = 0;
    uintptr_t ip = _Unwind_GetIPInfo(context, &before);
    const void *pc = reinterpret_cast<const void *>(before != 0 ? ip : ip - 1);
    if (plugin_folder(pc, blame->folder, sizeof blame->folder) || ++blame->frames > MAX_FRAMES)
        return _URC_END_OF_STACK;
    return _URC_NO_REASON;
}

/* Name the plugin a fatal crash came from in the marker file: the
 * nearest one on the stack, if that can be walked, or else the one being
 * called. */
void write_marker(const Active *active, bool walk)
{
    Blame blame = {};
    if (g_marker[0] == '\0')
        return;
    if (walk)
        _Unwind_Backtrace(blame_frame, &blame);
    if (blame.folder[0] == '\0'
        && (active == nullptr
            || !plugin_folder(active->function, blame.folder, sizeof blame.folder)))
        return;
    int file = open(g_marker, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK, 0600);
    if (file < 0)
        return;
    ssize_t written = write(file, blame.folder, strlen(blame.folder));
    static_cast<void>(written); /* a marker cut short names no plugin */
    close(file);
}

void describe_place(Fault *fault, uintptr_t address)
{
    Dl_info info;
    fault->address = address;
    fault->module[0] = '\0';
    fault->module_base = 0;
    if (module_of(reinterpret_cast<const void *>(address), &info) == nullptr
        || info.dli_fname == nullptr)
        return;
    const char *slash = strrchr(info.dli_fname, '/');
    copy_text(fault->module, sizeof fault->module, slash != nullptr ? slash + 1 : info.dli_fname);
    fault->module_base = reinterpret_cast<uintptr_t>(info.dli_fbase);
}

void describe_signal(Fault *fault, int signal, const siginfo_t *info, const greg_t *registers)
{
    fault->parameter_count = 0;
    fault->what[0] = '\0';
    switch (signal) {
    case SIGSEGV:
        fault->code = ACCESS_VIOLATION;
        /* The kernel knows no address for one that is not canonical. */
        if (info->si_code != SI_KERNEL) {
            fault->parameter_count = 2;
            fault->parameters[0] = (registers[REG_ERR] & 2) != 0 ? 1 : 0;
            fault->parameters[1] = reinterpret_cast<uintptr_t>(info->si_addr);
        }
        break;
    case SIGBUS:
        fault->code = IN_PAGE_ERROR;
        break;
    case SIGFPE:
        fault->code = info->si_code == FPE_INTDIV ? INTEGER_DIVIDE : FLOAT_EXCEPTION;
        break;
    default:
        fault->code = ILLEGAL_INSTRUCTION;
        break;
    }
    describe_place(fault, static_cast<uintptr_t>(registers[REG_RIP]));
}

void on_signal(int signal, siginfo_t *info, void *context)
{
    const int saved_errno = errno;
    Active *active = t_active;
    /* A second crash, in here, finds no guard and ends the process. */
    t_active = nullptr;

    if (t_in_handler) {
        write_marker(t_walking, false);
    } else if (getpid() == g_pid) {
        t_in_handler = true;
        t_walking = active;
        greg_t *registers = static_cast<ucontext_t *>(context)->uc_mcontext.gregs;
        const greg_t rip = registers[REG_RIP];
        const greg_t rsp = registers[REG_RSP];
        const bool raised_here = info->si_code > 0;

        if (active != nullptr && active->fault == nullptr
            && (signal == SIGSEGV || signal == SIGBUS) && raised_here) {
            t_in_handler = false;
            siglongjmp(active->jump, 1);
        }

        /* A call through a bad pointer: there is no function to unwind
         * from, but the caller's return address is on top of the stack. */
        if (signal == SIGSEGV && raised_here && info->si_addr == reinterpret_cast<void *>(rip)) {
            registers[REG_RIP] = *reinterpret_cast<const greg_t *>(rsp);
            registers[REG_RSP] = rsp + static_cast<greg_t>(sizeof(greg_t));
        }
        if (active != nullptr && active->fault != nullptr && signal != SIGABRT && raised_here
            && only_plugin_frames(active, false)) {
            describe_signal(active->fault, signal, info, registers);
            t_in_handler = false;
            siglongjmp(active->jump, 1);
        }
        if (info->si_code != SI_USER)
            write_marker(active, true);
        /* As it was, for whoever handles it next and for a core dump. */
        registers[REG_RIP] = rip;
        registers[REG_RSP] = rsp;
        t_in_handler = false;
    }

    if (info->si_code <= 0) {
        /* Sent, by abort() or from outside: returning repeats nothing. */
        ::signal(signal, SIG_DFL);
        raise(signal);
        return;
    }
    /* Returning repeats the instruction that crashed, now for the handler
     * before this one. */
    for (size_t i = 0; i < SIGNAL_COUNT; i++) {
        if (SIGNALS[i] == signal)
            sigaction(signal, &g_previous[i], nullptr);
    }
    errno = saved_errno;
}

/* `what()` of the exception in flight. Runs the plugin's `what()`. */
__attribute__((noinline)) void copy_what(Fault *fault)
{
    fault->what[0] = '\0';
    std::exception_ptr thrown = std::current_exception();
    if (!thrown) {
        copy_text(fault->what, sizeof fault->what, "std::terminate was called");
        return;
    }
    try {
        std::rethrow_exception(thrown);
    } catch (const std::exception &e) {
        copy_text(fault->what, sizeof fault->what, e.what());
    } catch (...) {
        /* Thrown as something else, which has no text. */
        fault->what[0] = '\0';
    }
}

[[noreturn]] void on_terminate()
{
    Active *active = t_active;
    if (active != nullptr && active->fault != nullptr && getpid() == g_pid
        && only_plugin_frames(active, true)) {
        t_active = nullptr;
        Fault *fault = active->fault;
        fault->code = CPP_EXCEPTION;
        fault->parameter_count = 0;
        fault->address = 0;
        fault->module[0] = '\0';
        fault->module_base = 0;
        copy_what(fault);
        siglongjmp(active->jump, 1);
    }
    /* Ends in abort(), where the marker is written. */
    if (g_previous_terminate != nullptr)
        g_previous_terminate();
    abort();
}

bool install()
{
    g_pid = getpid();
    struct sigaction action = {};
    action.sa_sigaction = on_signal;
    sigemptyset(&action.sa_mask);
    /* SA_NODEFER: jumping out of the handler leaves no signal blocked. */
    action.sa_flags = SA_SIGINFO | SA_ONSTACK | SA_NODEFER;
    for (size_t i = 0; i < SIGNAL_COUNT; i++)
        sigaction(SIGNALS[i], &action, &g_previous[i]);
    g_previous_terminate = std::set_terminate(on_terminate);
    return true;
}

void ensure_ready()
{
    if (t_ready)
        return;
    t_ready = true;
    /* One for each thread that calls plugins, and kept: the UI thread. */
    const size_t page = static_cast<size_t>(sysconf(_SC_PAGESIZE));
    void *memory = mmap(nullptr, page + HANDLER_STACK, PROT_READ | PROT_WRITE,
                        MAP_PRIVATE | MAP_ANONYMOUS | MAP_STACK, -1, 0);
    /* Its lowest page stops an overflow. */
    if (memory != MAP_FAILED && mprotect(memory, page, PROT_NONE) == 0) {
        stack_t stack = {};
        stack.ss_sp = static_cast<char *>(memory) + page;
        stack.ss_size = HANDLER_STACK;
        sigaltstack(&stack, nullptr);
    }
    static const bool installed = install();
    static_cast<void>(installed);
}

} // namespace

/* `f(arg)`, from a frame with no unwind information: see the top. */
extern "C" int codepp_guard_barrier(int (*f)(void *), void *arg);
asm(".text\n"
    ".p2align 4\n"
    ".hidden codepp_guard_barrier\n"
    ".globl codepp_guard_barrier\n"
    ".type codepp_guard_barrier, @function\n"
    "codepp_guard_barrier:\n"
    "    endbr64\n"
    "    subq $8, %rsp\n"
    "    movq %rdi, %rax\n"
    "    movq %rsi, %rdi\n"
    "    call *%rax\n"
    "    addq $8, %rsp\n"
    "    ret\n"
    ".size codepp_guard_barrier, . - codepp_guard_barrier\n");

namespace {

/* The C++ runtime's state of this thread, by the Itanium C++ ABI. */
struct Exceptions {
    const void *caught; /* the innermost caught one */
    unsigned int uncaught;
};

Exceptions *exceptions()
{
    return reinterpret_cast<Exceptions *>(abi::__cxa_get_globals());
}

template <class Call> struct Guarded {
    Call *call;
    const void *function;
    Fault *fault;
};

/* The guard's own frame. `call` is inlined into it, so that the plugin's
 * function is called from this function and no other of Code++'s. */
template <class Call> __attribute__((noinline)) int run(void *data)
{
    Guarded<Call> *guarded = static_cast<Guarded<Call> *>(data);
    Active active;
    active.previous = t_active;
    active.guard = reinterpret_cast<const void *>(&run<Call>);
    active.function = guarded->function;
    active.fault = guarded->fault;
    const Exceptions before = *exceptions();
    if (sigsetjmp(active.jump, 0) != 0) {
        t_active = active.previous;
        /* What the plugin was handling, and what it threw. */
        while (exceptions()->caught != nullptr && exceptions()->caught != before.caught)
            abi::__cxa_end_catch();
        exceptions()->uncaught = before.uncaught;
        return 1;
    }
    t_active = &active;
    (*guarded->call)();
    t_active = active.previous;
    return 0;
}

/* Run `call`, which calls the plugin's `function` once: 0 when it
 * returned and 1 when it crashed, with `fault` saying how. */
template <class Call, class Function> int guard(Function function, Fault *fault, Call call)
{
    ensure_ready();
    fault->code = 0;
    Guarded<Call> guarded = {&call, reinterpret_cast<const void *>(function), fault};
    return codepp_guard_barrier(&run<Call>, &guarded);
}

} // namespace

#define CALL [&]() __attribute__((always_inline))

/* setInfo takes NppData, three handles, by value. */
struct GuardNppData {
    void *npp;
    void *main;
    void *second;
};

extern "C" {

int codepp_guard_void(void (*f)(), Fault *out)
{
    return guard(f, out, CALL { f(); });
}

int codepp_guard_notify(void (*f)(void *), void *notification, Fault *out)
{
    return guard(f, out, CALL { f(notification); });
}

int codepp_guard_message(intptr_t (*f)(uint32_t, uintptr_t, intptr_t), uint32_t msg,
                         uintptr_t wparam, intptr_t lparam, intptr_t *result, Fault *out)
{
    return guard(f, out, CALL { *result = f(msg, wparam, lparam); });
}

int codepp_guard_int(int (*f)(), int *result, Fault *out)
{
    return guard(f, out, CALL { *result = f(); });
}

int codepp_guard_ptr(const void *(*f)(), const void **result, Fault *out)
{
    return guard(f, out, CALL { *result = f(); });
}

int codepp_guard_lexer_count(int (*f)(), int *result, Fault *out)
{
    return guard(f, out, CALL { *result = f(); });
}

int codepp_guard_lexer_name(void (*f)(unsigned int, char *, int), unsigned int index, char *name,
                            int len, Fault *out)
{
    return guard(f, out, CALL { f(index, name, len); });
}

int codepp_guard_create_lexer(void *(*f)(const char *), const char *name, void **result,
                              Fault *out)
{
    return guard(f, out, CALL { *result = f(name); });
}

int codepp_guard_set_info(void (*f)(GuardNppData), const GuardNppData *data, Fault *out)
{
    return guard(f, out, CALL { f(*data); });
}

int codepp_guard_funcs(void *(*f)(int *), int *count, void **result, Fault *out)
{
    return guard(f, out, CALL { *result = f(count); });
}

/* Copy a plugin's NUL-terminated UTF-16 string, at most `cap` units, into
 * `dst`; the number of units copied, or -1 when it cannot be read. */
int codepp_read_wide(const uint16_t *src, uint16_t *dst, int cap)
{
    ensure_ready();
    Active active;
    active.previous = t_active;
    active.guard = nullptr;
    active.function = nullptr;
    active.fault = nullptr;
    if (sigsetjmp(active.jump, 0) != 0) {
        t_active = active.previous;
        return -1;
    }
    t_active = &active;
    /* The reads stay between the two writes of t_active. */
    std::atomic_signal_fence(std::memory_order_seq_cst);
    int i = 0;
    for (; i < cap && src[i] != 0; i++)
        dst[i] = src[i];
    std::atomic_signal_fence(std::memory_order_seq_cst);
    t_active = active.previous;
    return i;
}

/* Have fatal crashes name their plugin in the file at `marker`:
 * a plugin is a library under `plugins_dir`, which ends in a slash.
 * Paths too long to keep leave this off. On the UI thread, once. */
void codepp_guard_set_marker(const char *marker, const char *plugins_dir)
{
    if (strlen(marker) >= sizeof g_marker || strlen(plugins_dir) >= sizeof g_plugins_dir)
        return;
    copy_text(g_plugins_dir, sizeof g_plugins_dir, plugins_dir);
    copy_text(g_marker, sizeof g_marker, marker);
    ensure_ready();
}

} // extern "C"
