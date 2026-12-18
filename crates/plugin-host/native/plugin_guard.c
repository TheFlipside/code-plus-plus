/*
 * Calls into a plugin, with a structured exception handler around each.
 *
 * Notepad++ catches a plugin that crashes in one of its entry points, a
 * menu command, `beNotified` or `messageProc`, reports it and goes on
 * running, and so does Code++ (DESIGN.md §7.4). Rust cannot catch a
 * hardware exception, so the call itself is made from C, inside
 * `__try`, one function per signature so that no frame of Code++'s own
 * stands between the guard and the plugin.
 *
 * An exception is handled only when every frame it would unwind belongs
 * to a module other than the one this file is linked into: the plugin,
 * and the system DLLs it may have called through. A frame of Code++'s
 * own on that path, such as a window procedure the plugin reached with
 * `SendMessage`, or Scintilla, would be unwound without running its
 * cleanup, leaving the host's state half changed; such an exception is
 * left to whatever comes next, which ends the process as it did before.
 * Only an error is handled: an exception of error severity, as an
 * access violation, a division by zero or a C++ exception is, and not a
 * breakpoint, a guard page, or the informational exceptions a debugger
 * reads, which their own handlers are for. A stack overflow is never
 * handled either, as Notepad++ does not handle one.
 *
 * x64 only: the walk below uses the x64 unwind data.
 */

#include <windows.h>

/* The image this code is linked into: codepp.exe, or a test program. */
extern IMAGE_DOS_HEADER __ImageBase;

/* What a caught exception was. `code` is 0 when the call returned. */
typedef struct CodeppPluginFault {
    DWORD code;
    DWORD parameter_count;
    ULONG_PTR address;
    ULONG_PTR parameters[2];
    /* `std::exception::what()` of a C++ exception that is one, else empty. */
    char what[256];
    /* The path of the module `address` lies in, and its base; empty and
     * 0 when it lies in none. */
    WCHAR module[MAX_PATH];
    ULONG_PTR module_base;
} CodeppPluginFault;

/* The most frames walked between the fault and the guard. */
#define MAX_FRAMES 512

/* Microsoft C++ exceptions: the code and the magic numbers of a throw. */
#define CPP_EXCEPTION_CODE 0xE06D7363u
#define CPP_MAGIC_1 0x19930520u
#define CPP_MAGIC_2 0x19930521u
#define CPP_MAGIC_3 0x19930522u

/* The x64 layout of a C++ throw's type information, as the MSVC runtime
 * publishes it in ehdata.h: every pointer is an offset from the image
 * base the exception record carries. */
typedef struct {
    unsigned attributes;
    int unwind;
    int forward_compat;
    int catchable_types;
} ThrowInfo64;
typedef struct {
    int count;
    int types[1];
} CatchableTypeArray64;
typedef struct {
    unsigned properties;
    int type;
    int mdisp;
    int pdisp;
    int vdisp;
    int size_or_offset;
    int copy_function;
} CatchableType64;
typedef struct {
    const void *vftable;
    void *spare;
    char name[1];
} TypeDescriptor64;

/* Plain loops: lstrcmpA compares by locale, and these read memory a
 * plugin owns, inside copy_what's __try. */
static int same_name(const char *a, const char *b)
{
    while (*a != '\0' && *a == *b) {
        a++;
        b++;
    }
    return *a == *b;
}

static void copy_text(char *dst, size_t cap, const char *src)
{
    size_t i = 0;
    while (i + 1 < cap && src[i] != '\0') {
        dst[i] = src[i];
        i++;
    }
    dst[i] = '\0';
}

/* Whether an exception is one a guard handles: an error, and not a
 * stack overflow. */
static int caught_code(DWORD code)
{
    return (code >> 30) == 3 && code != EXCEPTION_STACK_OVERFLOW;
}

static int in_image(DWORD64 address)
{
    const BYTE *base = (const BYTE *)&__ImageBase;
    const IMAGE_NT_HEADERS *nt = (const IMAGE_NT_HEADERS *)(base + __ImageBase.e_lfanew);
    return address >= (DWORD64)base && address < (DWORD64)base + nt->OptionalHeader.SizeOfImage;
}

/* Whether every frame from the fault up to the guard lies outside this
 * image. The first frame of the guard's function the walk meets is the
 * guard whose filter is running: filters run from the innermost frame
 * out, and an inner guard with only foreign frames below it would have
 * taken the exception itself. */
static int only_foreign_frames(const CONTEXT *fault, PRUNTIME_FUNCTION guard_entry)
{
    CONTEXT ctx = *fault;
    ULONG_PTR low = 0, high = 0;
    int frame;

    GetCurrentThreadStackLimits(&low, &high);
    for (frame = 0; frame < MAX_FRAMES; frame++) {
        DWORD64 image_base = 0;
        PVOID handler_data = NULL;
        DWORD64 establisher = 0;
        DWORD64 previous_sp = ctx.Rsp;
        PRUNTIME_FUNCTION entry;

        if (ctx.Rsp < low || ctx.Rsp + sizeof(DWORD64) > high)
            return 0;
        entry = RtlLookupFunctionEntry(ctx.Rip, &image_base, NULL);
        if (entry == guard_entry && in_image(ctx.Rip))
            return 1;
        if (in_image(ctx.Rip))
            return 0;
        if (entry == NULL) {
            /* A leaf, or a call through a bad pointer: the return
             * address is on top of the stack. Only the frame that
             * faulted can be one: a frame that called on has unwind
             * data, and a guess past the first could skip a frame of
             * Code++'s own. */
            if (frame != 0)
                return 0;
            ctx.Rip = *(const DWORD64 *)(ULONG_PTR)ctx.Rsp;
            ctx.Rsp += sizeof(DWORD64);
        } else {
            RtlVirtualUnwind(UNW_FLAG_NHANDLER, image_base, ctx.Rip, entry, &ctx, &handler_data,
                             &establisher, NULL);
        }
        if (ctx.Rsp <= previous_sp)
            return 0;
    }
    return 0;
}

typedef const char *(*WhatFn)(const void *);

/* Set by call_what's filter when it declines an exception, so that
 * copy_what's own handler leaves it alone too. */
typedef struct {
    int declined;
} WhatCall;

static int what_filter(const EXCEPTION_POINTERS *pointers, void *guard, WhatCall *call)
{
    DWORD64 guard_base = 0;
    PRUNTIME_FUNCTION guard_entry;

    if (caught_code(pointers->ExceptionRecord->ExceptionCode)) {
        guard_entry = RtlLookupFunctionEntry((DWORD64)(ULONG_PTR)guard, &guard_base, NULL);
        if (guard_entry != NULL && only_foreign_frames(pointers->ContextRecord, guard_entry))
            return EXCEPTION_EXECUTE_HANDLER;
    }
    call->declined = 1;
    return EXCEPTION_CONTINUE_SEARCH;
}

/* Call the plugin's `what()`, under the guards' own rule: a crash in it
 * is handled only while every frame it would unwind is foreign. */
__declspec(noinline) static const char *call_what(WhatFn what, const void *object, WhatCall *call)
{
    __try {
        return what(object);
    } __except (what_filter(GetExceptionInformation(), (void *)call_what, call)) {
        return NULL;
    }
}

/* `what()` of a C++ exception derived from std::exception, copied into
 * `out`. Plugin code runs here, as `e.what()` does in Notepad++. A fault
 * reading the exception's type information or the text, which only this
 * function's own code reads, leaves the text empty; one in `what()`
 * itself is call_what's to decide. */
static void copy_what(const EXCEPTION_RECORD *record, CodeppPluginFault *out)
{
    WhatCall call = {0};

    __try {
        const BYTE *base;
        const ThrowInfo64 *info;
        const CatchableTypeArray64 *types;
        int i;

        if (record->NumberParameters < 4)
            return;
        if (record->ExceptionInformation[0] != CPP_MAGIC_1
            && record->ExceptionInformation[0] != CPP_MAGIC_2
            && record->ExceptionInformation[0] != CPP_MAGIC_3)
            return;
        base = (const BYTE *)record->ExceptionInformation[3];
        info = (const ThrowInfo64 *)record->ExceptionInformation[2];
        if (base == NULL || info == NULL || record->ExceptionInformation[1] == 0)
            return;
        types = (const CatchableTypeArray64 *)(base + info->catchable_types);
        for (i = 0; i < types->count && i < 64; i++) {
            const CatchableType64 *type = (const CatchableType64 *)(base + types->types[i]);
            const TypeDescriptor64 *descriptor = (const TypeDescriptor64 *)(base + type->type);
            if (same_name(descriptor->name, ".?AVexception@std@@") && type->pdisp == -1) {
                const BYTE *object = (const BYTE *)record->ExceptionInformation[1] + type->mdisp;
                WhatFn what = (*(WhatFn const *const *)object)[1];
                const char *text = call_what(what, object, &call);
                if (text != NULL)
                    copy_text(out->what, sizeof out->what, text);
                return;
            }
        }
    } __except (!call.declined && caught_code(GetExceptionCode()) ? EXCEPTION_EXECUTE_HANDLER
                                                                   : EXCEPTION_CONTINUE_SEARCH) {
        out->what[0] = '\0';
    }
}

static int filter(const EXCEPTION_POINTERS *pointers, CodeppPluginFault *out, void *guard)
{
    const EXCEPTION_RECORD *record = pointers->ExceptionRecord;
    DWORD64 guard_base = 0;
    PRUNTIME_FUNCTION guard_entry;
    DWORD i;

    if (!caught_code(record->ExceptionCode))
        return EXCEPTION_CONTINUE_SEARCH;
    guard_entry = RtlLookupFunctionEntry((DWORD64)(ULONG_PTR)guard, &guard_base, NULL);
    if (guard_entry == NULL || !only_foreign_frames(pointers->ContextRecord, guard_entry))
        return EXCEPTION_CONTINUE_SEARCH;

    out->code = record->ExceptionCode;
    out->address = (ULONG_PTR)record->ExceptionAddress;
    out->parameter_count = record->NumberParameters < 2 ? record->NumberParameters : 2;
    for (i = 0; i < out->parameter_count; i++)
        out->parameters[i] = record->ExceptionInformation[i];
    out->what[0] = '\0';
    out->module[0] = L'\0';
    out->module_base = 0;
    {
        HMODULE module = NULL;
        if (GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                                   | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                               (LPCWSTR)record->ExceptionAddress, &module)
            && GetModuleFileNameW(module, out->module, MAX_PATH) != 0)
            out->module_base = (ULONG_PTR)module;
        else
            out->module[0] = L'\0';
    }
    if (record->ExceptionCode == CPP_EXCEPTION_CODE)
        copy_what(record, out);
    return EXCEPTION_EXECUTE_HANDLER;
}

/* Each guard returns 0 when the call returned and 1 when it crashed,
 * with `out` saying how. */

__declspec(noinline) int codepp_guard_void(void (*f)(void), CodeppPluginFault *out)
{
    out->code = 0;
    __try {
        f();
        return 0;
    } __except (filter(GetExceptionInformation(), out, (void *)codepp_guard_void)) {
        return 1;
    }
}

__declspec(noinline) int codepp_guard_notify(void (*f)(void *), void *notification,
                                             CodeppPluginFault *out)
{
    out->code = 0;
    __try {
        f(notification);
        return 0;
    } __except (filter(GetExceptionInformation(), out, (void *)codepp_guard_notify)) {
        return 1;
    }
}

__declspec(noinline) int codepp_guard_message(LRESULT (*f)(UINT, WPARAM, LPARAM), UINT msg,
                                              WPARAM wparam, LPARAM lparam, LRESULT *result,
                                              CodeppPluginFault *out)
{
    out->code = 0;
    __try {
        *result = f(msg, wparam, lparam);
        return 0;
    } __except (filter(GetExceptionInformation(), out, (void *)codepp_guard_message)) {
        return 1;
    }
}

__declspec(noinline) int codepp_guard_int(BOOL (*f)(void), BOOL *result, CodeppPluginFault *out)
{
    out->code = 0;
    __try {
        *result = f();
        return 0;
    } __except (filter(GetExceptionInformation(), out, (void *)codepp_guard_int)) {
        return 1;
    }
}

__declspec(noinline) int codepp_guard_ptr(const void *(*f)(void), const void **result,
                                          CodeppPluginFault *out)
{
    out->code = 0;
    __try {
        *result = f();
        return 0;
    } __except (filter(GetExceptionInformation(), out, (void *)codepp_guard_ptr)) {
        return 1;
    }
}

/* Lexilla's three entry points, `__stdcall` as Lexilla declares them
 * (on x64 the same as the C convention). */

__declspec(noinline) int codepp_guard_lexer_count(int(__stdcall *f)(void), int *result,
                                                  CodeppPluginFault *out)
{
    out->code = 0;
    __try {
        *result = f();
        return 0;
    } __except (filter(GetExceptionInformation(), out, (void *)codepp_guard_lexer_count)) {
        return 1;
    }
}

__declspec(noinline) int codepp_guard_lexer_name(void(__stdcall *f)(unsigned int, char *, int),
                                                 unsigned int index, char *name, int len,
                                                 CodeppPluginFault *out)
{
    out->code = 0;
    __try {
        f(index, name, len);
        return 0;
    } __except (filter(GetExceptionInformation(), out, (void *)codepp_guard_lexer_name)) {
        return 1;
    }
}

__declspec(noinline) int codepp_guard_create_lexer(void *(__stdcall *f)(const char *),
                                                   const char *name, void **result,
                                                   CodeppPluginFault *out)
{
    out->code = 0;
    __try {
        *result = f(name);
        return 0;
    } __except (filter(GetExceptionInformation(), out, (void *)codepp_guard_create_lexer)) {
        return 1;
    }
}

/* setInfo takes NppData, three window handles, by value. */
typedef struct {
    HWND npp;
    HWND main;
    HWND second;
} GuardNppData;

__declspec(noinline) int codepp_guard_set_info(void (*f)(GuardNppData), const GuardNppData *data,
                                               CodeppPluginFault *out)
{
    out->code = 0;
    __try {
        f(*data);
        return 0;
    } __except (filter(GetExceptionInformation(), out, (void *)codepp_guard_set_info)) {
        return 1;
    }
}

__declspec(noinline) int codepp_guard_funcs(void *(*f)(int *), int *count, void **result,
                                            CodeppPluginFault *out)
{
    out->code = 0;
    __try {
        *result = f(count);
        return 0;
    } __except (filter(GetExceptionInformation(), out, (void *)codepp_guard_funcs)) {
        return 1;
    }
}

/* Copy a plugin's NUL-terminated wide string, at most `cap` units, into
 * `dst`; the number of units copied, or -1 when it cannot be read. Only
 * this function's own reads run in the __try, so handling a fault in
 * them unwinds nothing but this frame. */
__declspec(noinline) int codepp_read_wide(const WCHAR *src, WCHAR *dst, int cap)
{
    int i = 0;
    __try {
        while (i < cap && src[i] != L'\0') {
            dst[i] = src[i];
            i++;
        }
        return i;
    } __except (GetExceptionCode() == EXCEPTION_ACCESS_VIOLATION
                        || GetExceptionCode() == EXCEPTION_IN_PAGE_ERROR
                    ? EXCEPTION_EXECUTE_HANDLER
                    : EXCEPTION_CONTINUE_SEARCH) {
        return -1;
    }
}
