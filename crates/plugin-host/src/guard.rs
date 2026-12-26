//! Calls into a plugin that survive a crash in it, as Notepad++'s do.
//!
//! Notepad++ catches an exception that escapes a plugin's entry point,
//! menu command, `beNotified` or `messageProc`, tells the user in a
//! message box, and goes on running and calling the plugin (measured
//! with a probe plugin in 8.9.9.1: an access violation, a division by
//! zero and a C++ exception, each in each of those places). A crash in a
//! window procedure of the plugin's own, a stack overflow and a fail-fast
//! still end it. Code++ catches the same, on 64-bit Windows, through the
//! C functions in `native/plugin_guard.c`, which Rust cannot do itself: a
//! hardware exception is no panic, and an exception that unwinds into a
//! Rust frame aborts the process. On x86-64 Linux with glibc the functions
//! of the same names in `native/plugin_guard_linux.cxx` do it for signals
//! and C++ exceptions, by a stricter rule, given there: GTK runs in this
//! process, so a crash that would skip a frame of GTK's, or of any library
//! but the plugin's own, ends the process too.
//!
//! One difference: an exception is caught only while every frame it
//! would unwind is outside Code++'s own image. A plugin that crashes
//! inside a call back into the host, a `SendMessage` to Scintilla with a
//! bad pointer say, still ends the process, where Notepad++ catches it:
//! unwinding Code++'s frames would skip their cleanup and leave its state
//! half changed.
//!
//! Only an error is caught: a breakpoint, a guard page or an exception a
//! debugger reads is left to whatever else handles it. Notepad++'s
//! `catch (...)` takes those too.
//!
//! Every call into a plugin goes through this module, which is what makes
//! the rule hold: [`crate::PluginCommand::run`],
//! [`crate::PluginMessageProc::send`], the notification deliveries and the
//! load steps. The name `getName` returns is read through it too, so a
//! pointer that cannot be read fails the load rather than the host. The
//! one call left out is the SDK's `codepp_plugin_set_dispatch`, which is
//! the SDK's own code and stores a pointer. On other targets, macOS among
//! them, the calls are made directly and nothing is caught.
//!
//! A crash is logged, then handed to the reporter a backend installed
//! ([`set_crash_reporter`]), which tells the user. On Linux and macOS a
//! crash that does end the process can leave the plugin's name for the
//! next start (`set_crash_marker`).

use std::cell::{Cell, RefCell};

use crate::ffi::{
    BeNotifiedFn, CreateLexerFn, FuncItem, GetFuncsArrayFn, GetLexerCountFn, GetLexerNameFn,
    GetNameFn, IsUnicodeFn, MessageProcFn, NppData, PluginCmd, SCNotification, SetInfoFn,
};

/// Which of a plugin's functions crashed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginEntry {
    /// `isUnicode`, while the plugin was loading.
    IsUnicode,
    /// `getName`, while the plugin was loading.
    GetName,
    /// `setInfo`, while the plugin was loading.
    SetInfo,
    /// `getFuncsArray`, while the plugin was loading.
    GetFuncsArray,
    /// Lexilla's `GetLexerCount`, while the plugin was loading.
    GetLexerCount,
    /// Lexilla's `GetLexerName`, while the plugin was loading.
    GetLexerName,
    /// Lexilla's `CreateLexer`, asked for a lexer for a buffer.
    CreateLexer,
    /// `beNotified`, told of the notification with this code.
    BeNotified {
        /// `nmhdr.code`.
        code: u32,
    },
    /// `messageProc`, sent this message.
    MessageProc {
        /// The message.
        msg: u32,
    },
    /// One of its menu commands.
    Command,
}

impl PluginEntry {
    /// Whether the crash happened while the plugin was loading, so that
    /// the plugin did not load.
    #[must_use]
    pub fn while_loading(self) -> bool {
        matches!(
            self,
            Self::IsUnicode
                | Self::GetName
                | Self::SetInfo
                | Self::GetFuncsArray
                | Self::GetLexerCount
                | Self::GetLexerName
        )
    }

    fn describe(self) -> String {
        match self {
            Self::IsUnicode => "isUnicode, while loading".to_string(),
            Self::GetName => "getName, while loading".to_string(),
            Self::SetInfo => "setInfo, while loading".to_string(),
            Self::GetFuncsArray => "getFuncsArray, while loading".to_string(),
            Self::GetLexerCount => "GetLexerCount, while loading".to_string(),
            Self::GetLexerName => "GetLexerName, while loading".to_string(),
            Self::CreateLexer => "CreateLexer, making a lexer for a buffer".to_string(),
            Self::BeNotified { code } => format!("beNotified, told of notification {code}"),
            Self::MessageProc { msg } => format!("messageProc, sent message {msg:#06x}"),
            Self::Command => "one of its menu commands".to_string(),
        }
    }
}

/// A crash in a plugin that was caught.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginCrash {
    /// The plugin's file name, `CrashProbe.dll` say.
    pub plugin: String,
    /// Where in the plugin.
    pub entry: PluginEntry,
    /// The exception's code: `0xC0000005` for an access violation. On
    /// Linux, the code Windows gives the same crash.
    pub code: u32,
    /// The address of the instruction that raised it.
    pub address: usize,
    /// The file name of the module that address lies in, with the offset
    /// into it, when it lies in one.
    pub location: Option<(String, usize)>,
    /// For an access violation: whether it wrote, and the address it
    /// touched.
    pub access: Option<(bool, usize)>,
    /// `what()` of a C++ exception derived from `std::exception`.
    pub what: Option<String>,
}

/// Microsoft C++ exceptions' code.
const CPP_EXCEPTION: u32 = 0xE06D_7363;
/// .NET exceptions' code, as one leaves a plugin written in a .NET
/// language.
const CLR_EXCEPTION: u32 = 0xE043_4352;

impl PluginCrash {
    /// What went wrong, in a few words: "access violation writing
    /// address 0x0", "C++ exception: …", with the `what()` text.
    #[must_use]
    pub fn reason(&self) -> String {
        let name = match self.code {
            0xC000_0005 => {
                return match self.access {
                    Some((true, at)) => format!("access violation writing address {at:#x}"),
                    Some((false, at)) => format!("access violation reading address {at:#x}"),
                    None => "access violation".to_string(),
                }
            }
            CPP_EXCEPTION => {
                return match &self.what {
                    Some(what) => format!("C++ exception: {what}"),
                    None => "C++ exception".to_string(),
                }
            }
            0xC000_0094 => "integer division by zero",
            0xC000_0095 => "integer overflow",
            0xC000_008C => "array bounds exceeded",
            0xC000_008D..=0xC000_0093 | 0xC000_02B4 | 0xC000_02B5 => "floating-point exception",
            0xC000_001D => "illegal instruction",
            0xC000_0096 => "privileged instruction",
            0xC000_0006 => "in-page error",
            0x8000_0002 => "datatype misalignment",
            0x8000_0003 => "breakpoint",
            CLR_EXCEPTION => ".NET exception",
            _ => "",
        };
        if name.is_empty() {
            format!("exception {:#010x}", self.code)
        } else {
            name.to_string()
        }
    }

    /// The crash in one line, for a load's failure: "crashed in setInfo,
    /// while loading: access violation writing address 0x0".
    #[must_use]
    pub fn summary(&self) -> String {
        format!("crashed in {}: {}", self.entry.describe(), self.reason())
    }

    /// Where it happened, as "module+offset": for a hardware exception
    /// only, since a C++ or .NET exception is raised inside Windows'
    /// `RaiseException`, which says nothing of the plugin.
    #[must_use]
    pub fn place(&self) -> Option<String> {
        if matches!(self.code, CPP_EXCEPTION | CLR_EXCEPTION) {
            return None;
        }
        Some(match &self.location {
            Some((module, offset)) => format!("{module}+{offset:#x}"),
            None => format!("{:#x}", self.address),
        })
    }

    /// The text a backend shows the user.
    #[must_use]
    pub fn message(&self) -> String {
        let place = self
            .place()
            .map(|place| format!(", at {}", sanitize(&place)))
            .unwrap_or_default();
        let after = if self.entry.while_loading() {
            "The plugin was not loaded."
        } else {
            "Code++ goes on running, and so does the plugin, but it may not work \
             correctly until Code++ is restarted."
        };
        format!(
            "The plugin {} crashed in {}: {}{place}.\n\n{after}",
            sanitize(&self.plugin),
            self.entry.describe(),
            sanitize(&self.reason()),
        )
    }
}

/// `text` with whatever could reorder or hide it on screen replaced.
fn sanitize(text: &str) -> String {
    text.chars()
        .map(|c| {
            if codepp_core::display::is_display_hostile(c) {
                '\u{FFFD}'
            } else {
                c
            }
        })
        .collect()
}

thread_local! {
    /// Each plugin's file name, by registry index, for the report.
    static NAMES: RefCell<Vec<Option<String>>> = const { RefCell::new(Vec::new()) };
    /// What tells the user of a crash ([`set_crash_reporter`]).
    static REPORTER: Cell<Option<fn(&PluginCrash)>> = const { Cell::new(None) };
}

/// Install what tells the user of a crash, on the UI thread. It is
/// called where the plugin was called, which can be inside a
/// notification of Scintilla's document or a dispatch that holds the
/// host's state, so it must not run a message loop there: the Win32
/// backend queues its box and shows it from the main window. A crash
/// while it runs is only logged.
pub fn set_crash_reporter(reporter: fn(&PluginCrash)) {
    REPORTER.with(|r| r.set(Some(reporter)));
}

/// Record the file name of the plugin at registry index `idx`, for its
/// crash reports.
pub(crate) fn name_plugin(idx: usize, name: String) {
    NAMES.with(|names| {
        let mut names = names.borrow_mut();
        if names.len() <= idx {
            names.resize(idx + 1, None);
        }
        names[idx] = Some(name);
    });
}

// Off the guard's targets nothing is reported, so nothing names a plugin.
#[cfg_attr(not(codepp_plugin_guard), allow(dead_code))]
fn plugin_name(idx: usize) -> String {
    NAMES
        .with(|names| names.borrow().get(idx).cloned().flatten())
        .unwrap_or_else(|| format!("#{idx}"))
}

/// Log a caught crash and tell the user.
#[cfg_attr(not(codepp_plugin_guard), allow(dead_code))]
fn report(crash: &PluginCrash) {
    thread_local! {
        /// True while the reporter runs, so that a crash during it is
        /// only logged.
        static REPORTING: Cell<bool> = const { Cell::new(false) };
    }
    tracing::warn!(
        plugin = ?crash.plugin,
        entry = ?crash.entry,
        code = format_args!("{:#010x}", crash.code),
        reason = ?crash.reason(),
        location = ?crash.location,
        "a plugin crashed; the call was stopped"
    );
    if REPORTING.with(Cell::get) {
        return;
    }
    if let Some(reporter) = REPORTER.with(Cell::get) {
        struct Reporting;
        impl Drop for Reporting {
            fn drop(&mut self) {
                REPORTING.with(|r| r.set(false));
            }
        }
        REPORTING.with(|r| r.set(true));
        let _reporting = Reporting;
        reporter(crash);
    }
}

/// Have a crash that ends the process write which plugin it came from
/// to `marker`: the name of the plugin's folder in `plugins_dir`, one
/// line, no newline. Covers a crash no guard is around, in a handler of
/// the plugin's own say, and `abort()`. Nothing is written while Code++
/// runs. Called once, on the UI thread, before a plugin loads.
///
/// On macOS, where no crash is caught, this is all there is
/// (`native/plugin_crash_macos.c`).
///
/// Does nothing where neither is built, or for a path that cannot be
/// kept (one holding a NUL, or of 4096 bytes and more).
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn set_crash_marker(marker: &std::path::Path, plugins_dir: &std::path::Path) {
    #[cfg(any(codepp_plugin_guard, target_os = "macos"))]
    {
        use std::os::unix::ffi::OsStrExt;
        unsafe extern "C" {
            fn codepp_guard_set_marker(
                marker: *const core::ffi::c_char,
                plugins_dir: *const core::ffi::c_char,
            );
        }
        // dyld names a library by its path with every link resolved.
        #[cfg(target_os = "macos")]
        let resolved = plugins_dir.canonicalize();
        #[cfg(target_os = "macos")]
        let plugins_dir = resolved.as_deref().unwrap_or(plugins_dir);
        let c_string = |bytes: &[u8]| std::ffi::CString::new(bytes).ok();
        let mut dir = plugins_dir.as_os_str().as_bytes().to_vec();
        if dir.last() != Some(&b'/') {
            dir.push(b'/');
        }
        let (Some(marker), Some(dir)) = (c_string(marker.as_os_str().as_bytes()), c_string(&dir))
        else {
            tracing::warn!("a path holds a NUL; fatal plugin crashes are not recorded");
            return;
        };
        // SAFETY: two NUL-terminated strings, copied by the call.
        unsafe { codepp_guard_set_marker(marker.as_ptr(), dir.as_ptr()) };
    }
    #[cfg(not(any(codepp_plugin_guard, target_os = "macos")))]
    let _ = (marker, plugins_dir);
}

#[cfg(codepp_plugin_guard)]
mod native {
    use super::{PluginCrash, PluginEntry};

    /// A unit of the module path the native side fills in, and how many.
    #[cfg(windows)]
    type PathUnit = u16;
    #[cfg(windows)]
    const PATH_UNITS: usize = 260;
    #[cfg(not(windows))]
    type PathUnit = u8;
    #[cfg(not(windows))]
    const PATH_UNITS: usize = 256;

    #[cfg(windows)]
    fn path_text(units: &[PathUnit]) -> String {
        String::from_utf16_lossy(units)
    }
    #[cfg(not(windows))]
    fn path_text(units: &[PathUnit]) -> String {
        String::from_utf8_lossy(units).into_owned()
    }

    /// `CodeppPluginFault` in `native/plugin_guard.c`, and `Fault` in
    /// `native/plugin_guard_linux.cxx`.
    #[repr(C)]
    pub(super) struct Fault {
        code: u32,
        parameter_count: u32,
        address: usize,
        parameters: [usize; 2],
        what: [u8; 256],
        module: [PathUnit; PATH_UNITS],
        module_base: usize,
    }

    impl Fault {
        pub(super) fn new() -> Self {
            Self {
                code: 0,
                parameter_count: 0,
                address: 0,
                parameters: [0; 2],
                what: [0; 256],
                module: [0; PATH_UNITS],
                module_base: 0,
            }
        }

        pub(super) fn crash(&self, plugin: String, entry: PluginEntry) -> PluginCrash {
            let what_len = self.what.iter().position(|&b| b == 0).unwrap_or(0);
            let what = (what_len > 0)
                .then(|| String::from_utf8_lossy(&self.what[..what_len]).into_owned());
            let module_len = self.module.iter().position(|&u| u == 0).unwrap_or(0);
            let location = (module_len > 0 && self.module_base != 0).then(|| {
                let path = path_text(&self.module[..module_len]);
                let name = path.rsplit(['\\', '/']).next().unwrap_or(&path).to_string();
                (name, self.address.wrapping_sub(self.module_base))
            });
            let access = (self.code == 0xC000_0005 && self.parameter_count >= 2)
                .then(|| (self.parameters[0] == 1, self.parameters[1]));
            PluginCrash {
                plugin,
                entry,
                code: self.code,
                address: self.address,
                location,
                access,
                what,
            }
        }
    }

    unsafe extern "C" {
        pub(super) fn codepp_guard_void(f: crate::ffi::PluginCmd, out: *mut Fault) -> i32;
        pub(super) fn codepp_guard_notify(
            f: crate::ffi::BeNotifiedFn,
            notification: *mut crate::ffi::SCNotification,
            out: *mut Fault,
        ) -> i32;
        pub(super) fn codepp_guard_message(
            f: crate::ffi::MessageProcFn,
            msg: u32,
            wparam: usize,
            lparam: isize,
            result: *mut isize,
            out: *mut Fault,
        ) -> i32;
        pub(super) fn codepp_guard_int(
            f: crate::ffi::IsUnicodeFn,
            result: *mut i32,
            out: *mut Fault,
        ) -> i32;
        pub(super) fn codepp_guard_ptr(
            f: crate::ffi::GetNameFn,
            result: *mut *const u16,
            out: *mut Fault,
        ) -> i32;
        pub(super) fn codepp_guard_set_info(
            f: crate::ffi::SetInfoFn,
            data: *const crate::ffi::NppData,
            out: *mut Fault,
        ) -> i32;
        pub(super) fn codepp_guard_funcs(
            f: crate::ffi::GetFuncsArrayFn,
            count: *mut i32,
            result: *mut *mut crate::ffi::FuncItem,
            out: *mut Fault,
        ) -> i32;
        pub(super) fn codepp_read_wide(src: *const u16, dst: *mut u16, cap: i32) -> i32;
        pub(super) fn codepp_guard_lexer_count(
            f: crate::ffi::GetLexerCountFn,
            result: *mut i32,
            out: *mut Fault,
        ) -> i32;
        pub(super) fn codepp_guard_lexer_name(
            f: crate::ffi::GetLexerNameFn,
            index: u32,
            name: *mut core::ffi::c_char,
            len: i32,
            out: *mut Fault,
        ) -> i32;
        pub(super) fn codepp_guard_create_lexer(
            f: crate::ffi::CreateLexerFn,
            name: *const core::ffi::c_char,
            result: *mut *mut core::ffi::c_void,
            out: *mut Fault,
        ) -> i32;
    }
}

/// Run a plugin's menu command, reporting a crash in it.
///
/// # Safety
///
/// `f` must be a plugin's `FuncItem` function whose library is mapped.
pub(crate) unsafe fn run_command(owner: usize, f: PluginCmd) {
    #[cfg(codepp_plugin_guard)]
    {
        let mut fault = native::Fault::new();
        // SAFETY: forwarded; `fault` outlives the call.
        if unsafe { native::codepp_guard_void(f, &raw mut fault) } != 0 {
            report(&fault.crash(plugin_name(owner), PluginEntry::Command));
        }
    }
    #[cfg(not(codepp_plugin_guard))]
    {
        let _ = owner;
        // SAFETY: forwarded.
        unsafe { f() };
    }
}

/// Tell a plugin of `notification`, reporting a crash in it.
///
/// # Safety
///
/// `f` must be a plugin's `beNotified` whose library is mapped, and
/// `notification` valid for the call; the plugin may write to it.
pub(crate) unsafe fn notify(owner: usize, f: BeNotifiedFn, notification: *mut SCNotification) {
    #[cfg(codepp_plugin_guard)]
    {
        // SAFETY: forwarded: `notification` is valid.
        let code = unsafe { (*notification).nmhdr.code };
        let mut fault = native::Fault::new();
        // SAFETY: forwarded; `fault` outlives the call.
        if unsafe { native::codepp_guard_notify(f, notification, &raw mut fault) } != 0 {
            report(&fault.crash(plugin_name(owner), PluginEntry::BeNotified { code }));
        }
    }
    #[cfg(not(codepp_plugin_guard))]
    {
        let _ = owner;
        // SAFETY: forwarded.
        unsafe { f(notification) };
    }
}

/// Send a plugin's `messageProc` a message, reporting a crash in it, and
/// answer what it answered: 0 when it crashed.
///
/// # Safety
///
/// `f` must be a plugin's `messageProc` whose library is mapped, and
/// `wparam` and `lparam` valid for whatever `msg` means to it.
pub(crate) unsafe fn message(
    owner: usize,
    f: MessageProcFn,
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    #[cfg(codepp_plugin_guard)]
    {
        let mut answer = 0;
        let mut fault = native::Fault::new();
        // SAFETY: forwarded; `answer` and `fault` outlive the call.
        let crashed = unsafe {
            native::codepp_guard_message(f, msg, wparam, lparam, &raw mut answer, &raw mut fault)
        };
        if crashed != 0 {
            report(&fault.crash(plugin_name(owner), PluginEntry::MessageProc { msg }));
            return 0;
        }
        answer
    }
    #[cfg(not(codepp_plugin_guard))]
    {
        let _ = owner;
        // SAFETY: forwarded.
        unsafe { f(msg, wparam, lparam) }
    }
}

/// Ask a plugin's `CreateLexer` for a lexer named `name`, reporting a
/// crash in it: null when it crashed or made none.
///
/// # Safety
///
/// `f` must be a plugin's `CreateLexer` whose library is mapped.
pub(crate) unsafe fn create_lexer(
    owner: usize,
    f: CreateLexerFn,
    name: &core::ffi::CStr,
) -> *mut core::ffi::c_void {
    #[cfg(codepp_plugin_guard)]
    {
        let mut lexer = std::ptr::null_mut();
        let mut fault = native::Fault::new();
        // SAFETY: forwarded; `name`, `lexer` and `fault` outlive the call.
        let crashed = unsafe {
            native::codepp_guard_create_lexer(f, name.as_ptr(), &raw mut lexer, &raw mut fault)
        };
        if crashed != 0 {
            report(&fault.crash(plugin_name(owner), PluginEntry::CreateLexer));
            return std::ptr::null_mut();
        }
        lexer
    }
    #[cfg(not(codepp_plugin_guard))]
    {
        let _ = owner;
        // SAFETY: forwarded.
        unsafe { f(name.as_ptr()) }
    }
}

/// The most units of `getName`'s answer read: a name is a menu label.
const MAX_NAME_UNITS: usize = 4096;

/// The four load steps, each reporting a crash in the plugin and
/// answering it as the load's failure, in a few words
/// ([`PluginCrash::summary`]). `name` is the plugin's file name: the
/// registry's own record of it is set only once the load is committed.
pub(crate) struct LoadSteps<'a> {
    // Off the guard's targets nothing is reported, so nothing reads it.
    #[cfg_attr(not(codepp_plugin_guard), allow(dead_code))]
    pub(crate) name: &'a str,
}

// Off the guard's targets the steps call the plugin directly and cannot
// fail, which clippy reads as a needless `self` and `Result`; the steps
// keep one signature on every target.
#[cfg_attr(
    not(codepp_plugin_guard),
    allow(clippy::unnecessary_wraps, clippy::unused_self)
)]
impl LoadSteps<'_> {
    #[cfg(codepp_plugin_guard)]
    fn failed(&self, fault: &native::Fault, entry: PluginEntry) -> String {
        let crash = fault.crash(self.name.to_string(), entry);
        report(&crash);
        crash.summary()
    }

    /// `isUnicode()`.
    ///
    /// # Safety
    ///
    /// `f` must be the plugin's `isUnicode`, its library mapped.
    pub(crate) unsafe fn is_unicode(&self, f: IsUnicodeFn) -> Result<i32, String> {
        #[cfg(codepp_plugin_guard)]
        {
            let (mut answer, mut fault) = (0, native::Fault::new());
            // SAFETY: forwarded; both outlive the call.
            if unsafe { native::codepp_guard_int(f, &raw mut answer, &raw mut fault) } != 0 {
                return Err(self.failed(&fault, PluginEntry::IsUnicode));
            }
            Ok(answer)
        }
        #[cfg(not(codepp_plugin_guard))]
        // SAFETY: forwarded.
        Ok(unsafe { f() })
    }

    /// `getName()`, and the name it points at, read at most
    /// [`MAX_NAME_UNITS`] long; `None` for a null pointer.
    ///
    /// # Safety
    ///
    /// `f` must be the plugin's `getName`, its library mapped. Off the
    /// guard's targets the pointer it returns must be readable.
    pub(crate) unsafe fn get_name(&self, f: GetNameFn) -> Result<Option<String>, String> {
        let mut units = vec![0u16; MAX_NAME_UNITS];
        #[cfg(codepp_plugin_guard)]
        let len = {
            let (mut answer, mut fault) = (std::ptr::null(), native::Fault::new());
            // SAFETY: forwarded; both outlive the call.
            if unsafe { native::codepp_guard_ptr(f, &raw mut answer, &raw mut fault) } != 0 {
                return Err(self.failed(&fault, PluginEntry::GetName));
            }
            if answer.is_null() {
                return Ok(None);
            }
            // SAFETY: `units` holds `MAX_NAME_UNITS`; the reader catches
            // a fault in its own reads of `answer`.
            let len = unsafe {
                native::codepp_read_wide(answer, units.as_mut_ptr(), MAX_NAME_UNITS as i32)
            };
            let Ok(len) = usize::try_from(len) else {
                return Err("getName returned a name that cannot be read".to_string());
            };
            len
        };
        #[cfg(not(codepp_plugin_guard))]
        let len = {
            // SAFETY: forwarded.
            let p = unsafe { f() };
            if p.is_null() {
                return Ok(None);
            }
            let mut len = 0;
            // SAFETY: the pointer is readable, per this function's
            // contract, up to its NUL or `MAX_NAME_UNITS`.
            while len < MAX_NAME_UNITS && unsafe { *p.add(len) } != 0 {
                // SAFETY: as above.
                units[len] = unsafe { *p.add(len) };
                len += 1;
            }
            len
        };
        Ok(Some(String::from_utf16_lossy(&units[..len])))
    }

    /// Lexilla's `GetLexerCount()`.
    ///
    /// # Safety
    ///
    /// `f` must be the plugin's `GetLexerCount`, its library mapped.
    pub(crate) unsafe fn lexer_count(&self, f: GetLexerCountFn) -> Result<i32, String> {
        #[cfg(codepp_plugin_guard)]
        {
            let (mut answer, mut fault) = (0, native::Fault::new());
            // SAFETY: forwarded; both outlive the call.
            if unsafe { native::codepp_guard_lexer_count(f, &raw mut answer, &raw mut fault) } != 0
            {
                return Err(self.failed(&fault, PluginEntry::GetLexerCount));
            }
            Ok(answer)
        }
        #[cfg(not(codepp_plugin_guard))]
        // SAFETY: forwarded.
        Ok(unsafe { f() })
    }

    /// Lexilla's `GetLexerName(index, buf, buf.len())`, into `buf`.
    ///
    /// # Safety
    ///
    /// `f` must be the plugin's `GetLexerName`, its library mapped.
    pub(crate) unsafe fn lexer_name(
        &self,
        f: GetLexerNameFn,
        index: u32,
        buf: &mut [u8],
    ) -> Result<(), String> {
        let len = i32::try_from(buf.len()).unwrap_or(i32::MAX);
        let name = buf.as_mut_ptr().cast::<core::ffi::c_char>();
        #[cfg(codepp_plugin_guard)]
        {
            let mut fault = native::Fault::new();
            // SAFETY: forwarded; `buf` holds `len` bytes, and it and
            // `fault` outlive the call.
            if unsafe { native::codepp_guard_lexer_name(f, index, name, len, &raw mut fault) } != 0
            {
                return Err(self.failed(&fault, PluginEntry::GetLexerName));
            }
        }
        #[cfg(not(codepp_plugin_guard))]
        // SAFETY: forwarded; `buf` holds `len` bytes.
        unsafe {
            f(index, name, len);
        }
        Ok(())
    }

    /// `setInfo(data)`.
    ///
    /// # Safety
    ///
    /// `f` must be the plugin's `setInfo`, its library mapped.
    pub(crate) unsafe fn set_info(&self, f: SetInfoFn, data: NppData) -> Result<(), String> {
        #[cfg(codepp_plugin_guard)]
        {
            let mut fault = native::Fault::new();
            // SAFETY: forwarded; `data` and `fault` outlive the call, and
            // the C side passes a copy of `data` by value.
            if unsafe { native::codepp_guard_set_info(f, &raw const data, &raw mut fault) } != 0 {
                return Err(self.failed(&fault, PluginEntry::SetInfo));
            }
            Ok(())
        }
        #[cfg(not(codepp_plugin_guard))]
        {
            // SAFETY: forwarded.
            unsafe { f(data) };
            Ok(())
        }
    }

    /// `getFuncsArray(&count)`.
    ///
    /// # Safety
    ///
    /// `f` must be the plugin's `getFuncsArray`, its library mapped.
    pub(crate) unsafe fn get_funcs_array(
        &self,
        f: GetFuncsArrayFn,
        count: &mut i32,
    ) -> Result<*mut FuncItem, String> {
        #[cfg(codepp_plugin_guard)]
        {
            let (mut answer, mut fault) = (std::ptr::null_mut(), native::Fault::new());
            // SAFETY: forwarded; `count`, `answer` and `fault` outlive
            // the call.
            let crashed =
                unsafe { native::codepp_guard_funcs(f, count, &raw mut answer, &raw mut fault) };
            if crashed != 0 {
                return Err(self.failed(&fault, PluginEntry::GetFuncsArray));
            }
            Ok(answer)
        }
        #[cfg(not(codepp_plugin_guard))]
        // SAFETY: forwarded.
        Ok(unsafe { f(count) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crash(code: u32) -> PluginCrash {
        PluginCrash {
            plugin: "Probe.dll".to_string(),
            entry: PluginEntry::Command,
            code,
            address: 0x7ff6_0000_1234,
            location: Some(("Probe.dll".to_string(), 0x1234)),
            access: None,
            what: None,
        }
    }

    #[test]
    fn a_crash_is_described_in_a_few_words() {
        let mut av = crash(0xC000_0005);
        assert_eq!(av.reason(), "access violation");
        av.access = Some((true, 0));
        assert_eq!(av.reason(), "access violation writing address 0x0");
        av.access = Some((false, 0x10));
        assert_eq!(av.reason(), "access violation reading address 0x10");
        assert_eq!(crash(0xC000_0094).reason(), "integer division by zero");
        assert_eq!(crash(0xE043_4352).reason(), ".NET exception");
        assert_eq!(crash(0x1234_5678).reason(), "exception 0x12345678");
        let mut cpp = crash(CPP_EXCEPTION);
        assert_eq!(cpp.reason(), "C++ exception");
        cpp.what = Some("bad thing".to_string());
        assert_eq!(cpp.reason(), "C++ exception: bad thing");
    }

    #[test]
    fn a_report_says_where_unless_windows_raised_it() {
        assert_eq!(
            crash(0xC000_0094).place().as_deref(),
            Some("Probe.dll+0x1234")
        );
        let mut nowhere = crash(0xC000_0094);
        nowhere.location = None;
        assert_eq!(nowhere.place().as_deref(), Some("0x7ff600001234"));
        assert_eq!(crash(CPP_EXCEPTION).place(), None);
        assert_eq!(crash(CLR_EXCEPTION).place(), None);
        let message = crash(CPP_EXCEPTION).message();
        assert!(message.contains("C++ exception."), "{message}");
        assert!(!message.contains(", at "), "{message}");
    }

    #[test]
    fn a_report_says_what_became_of_the_plugin() {
        let running = crash(0xC000_0094).message();
        assert!(running.starts_with(
            "The plugin Probe.dll crashed in one of its menu commands: integer division by \
             zero, at Probe.dll+0x1234.\n\n"
        ));
        assert!(running.contains("goes on running"), "{running}");
        let mut loading = crash(0xC000_0094);
        loading.entry = PluginEntry::SetInfo;
        assert!(loading.message().ends_with("The plugin was not loaded."));
        assert_eq!(
            loading.summary(),
            "crashed in setInfo, while loading: integer division by zero"
        );
        let mut told = crash(0xC000_0094);
        told.entry = PluginEntry::BeNotified { code: 1001 };
        assert!(told
            .message()
            .contains("beNotified, told of notification 1001"));
        told.entry = PluginEntry::MessageProc { msg: 0x111 };
        assert!(told.message().contains("messageProc, sent message 0x0111"));
    }

    /// A plugin's file name, or a `what()` text, is shown with whatever
    /// could reorder it replaced.
    #[test]
    fn a_report_shows_no_text_that_could_reorder_it() {
        let mut hostile = crash(CPP_EXCEPTION);
        hostile.plugin = "evil\u{202E}lld.exe".to_string();
        hostile.what = Some("a\u{202E}b\u{200B}c".to_string());
        let message = hostile.message();
        assert!(!message.contains('\u{202E}'), "{message}");
        assert!(!message.contains('\u{200B}'), "{message}");
        assert!(message.contains("evil\u{FFFD}lld.exe"), "{message}");
    }

    #[test]
    fn only_the_loading_steps_are_loading() {
        for entry in [
            PluginEntry::IsUnicode,
            PluginEntry::GetName,
            PluginEntry::SetInfo,
            PluginEntry::GetFuncsArray,
        ] {
            assert!(entry.while_loading(), "{entry:?}");
        }
        for entry in [
            PluginEntry::Command,
            PluginEntry::BeNotified { code: 1 },
            PluginEntry::MessageProc { msg: 1 },
        ] {
            assert!(!entry.while_loading(), "{entry:?}");
        }
    }

    #[test]
    fn a_plugin_is_named_by_its_file_or_its_index() {
        name_plugin(7, "Seven.dll".to_string());
        assert_eq!(plugin_name(7), "Seven.dll");
        assert_eq!(plugin_name(6), "#6");
        assert_eq!(plugin_name(70), "#70");
    }
}

/// Real crashes, in foreign code: functions of Windows' own `ntdll`,
/// which is outside this test program's image, as a plugin is.
#[cfg(all(test, windows, codepp_plugin_guard))]
mod native_tests {
    use super::*;

    unsafe extern "system" {
        fn GetModuleHandleA(name: *const u8) -> *mut core::ffi::c_void;
        fn GetProcAddress(module: *mut core::ffi::c_void, name: *const u8) -> *const ();
        fn SetErrorMode(mode: u32) -> u32;
    }

    /// An export of `ntdll`.
    fn ntdll(name: &core::ffi::CStr) -> *const () {
        // SAFETY: both names are NUL-terminated; ntdll is always loaded.
        let f = unsafe {
            GetProcAddress(
                GetModuleHandleA(c"ntdll.dll".as_ptr().cast()),
                name.as_ptr().cast(),
            )
        };
        assert!(!f.is_null(), "ntdll exports {name:?}");
        f
    }

    /// `ntdll!strlen`, which reads the string its first argument names.
    fn foreign_strlen() -> *const () {
        ntdll(c"strlen")
    }

    /// `EXCEPTION_RECORD`, for `RtlRaiseException`.
    #[repr(C)]
    struct ExceptionRecord {
        code: u32,
        flags: u32,
        record: usize,
        address: usize,
        count: u32,
        information: [usize; 15],
    }

    impl ExceptionRecord {
        fn new(code: u32, information: &[usize]) -> Self {
            let mut record = Self {
                code,
                flags: 1,
                record: 0,
                address: 0,
                count: u32::try_from(information.len()).expect("a few"),
                information: [0; 15],
            };
            record.information[..information.len()].copy_from_slice(information);
            record
        }
    }

    /// Raise `record` from foreign code, `ntdll!RtlRaiseException`
    /// called through the guard as a plugin's `beNotified` would be.
    fn raise(record: &mut ExceptionRecord) -> native::Fault {
        // SAFETY: `RtlRaiseException` takes one pointer to a record,
        // which `beNotified`'s argument stands for on x64.
        let f: BeNotifiedFn = unsafe { std::mem::transmute(ntdll(c"RtlRaiseException")) };
        let mut fault = native::Fault::new();
        // SAFETY: the exception is what the test is for; the record and
        // the fault outlive the call.
        let crashed = unsafe {
            native::codepp_guard_notify(f, std::ptr::from_mut(record).cast(), &raw mut fault)
        };
        assert_eq!(crashed, 1, "the exception was caught");
        fault
    }

    thread_local! {
        static REPORTS: RefCell<Vec<PluginCrash>> = const { RefCell::new(Vec::new()) };
    }

    fn record(crash: &PluginCrash) {
        REPORTS.with(|r| r.borrow_mut().push(crash.clone()));
    }

    fn reports() -> Vec<PluginCrash> {
        REPORTS.with(|r| r.borrow_mut().drain(..).collect())
    }

    /// `messageProc` stood in for by `strlen`: the message number is
    /// its first argument, so message 0x10 reads address 0x10.
    #[test]
    fn a_crash_in_foreign_code_is_caught_and_reported() {
        set_crash_reporter(record);
        name_plugin(3, "Strlen.dll".to_string());
        // SAFETY: `strlen` takes one pointer and returns a size, which
        // `messageProc`'s first argument and answer stand for on x64;
        // the crash is what the test is for.
        let f: MessageProcFn = unsafe { std::mem::transmute(foreign_strlen()) };
        // SAFETY: as above.
        let answer = unsafe { message(3, f, 0x10, 0, 0) };
        assert_eq!(answer, 0, "a crashed messageProc answers 0");
        let reports = reports();
        assert_eq!(reports.len(), 1, "{reports:?}");
        let crash = &reports[0];
        assert_eq!(crash.plugin, "Strlen.dll");
        assert_eq!(crash.entry, PluginEntry::MessageProc { msg: 0x10 });
        assert_eq!(crash.code, 0xC000_0005);
        // The page the read faulted on, wherever in it `strlen` read.
        assert!(
            matches!(crash.access, Some((false, at)) if at < 0x1000),
            "{:?}",
            crash.access
        );
        let (module, _) = crash.location.as_ref().expect("the module it crashed in");
        assert!(module.eq_ignore_ascii_case("ntdll.dll"), "{module}");
    }

    /// A `beNotified` that returns is answered, and nothing is reported.
    #[test]
    fn a_call_that_returns_is_answered() {
        thread_local! {
            static TOLD: Cell<u32> = const { Cell::new(0) };
        }
        extern "C" fn told(notification: *const SCNotification) {
            // SAFETY: the test hands it a live notification.
            TOLD.with(|t| t.set(unsafe { (*notification).nmhdr.code }));
        }
        set_crash_reporter(record);
        let mut notification = SCNotification::default();
        notification.nmhdr.code = 1001;
        // SAFETY: `told` is a `beNotified`; the notification is live.
        unsafe { notify(0, told, &raw mut notification) };
        assert_eq!(TOLD.with(Cell::get), 1001);
        assert!(reports().is_empty());
    }

    /// A crash while a report is up is only logged: a reporter that
    /// crashes a plugin again does not stack a second report on the
    /// first.
    #[test]
    fn a_crash_during_a_report_is_not_reported_again() {
        fn crash_again(crash: &PluginCrash) {
            record(crash);
            // SAFETY: as in the first test.
            let f: MessageProcFn = unsafe { std::mem::transmute(foreign_strlen()) };
            // SAFETY: as in the first test.
            let _ = unsafe { message(4, f, 0x20, 0, 0) };
        }
        set_crash_reporter(crash_again);
        // SAFETY: as in the first test.
        let f: MessageProcFn = unsafe { std::mem::transmute(foreign_strlen()) };
        // SAFETY: as in the first test.
        let _ = unsafe { message(4, f, 0x10, 0, 0) };
        let first = reports();
        assert_eq!(first.len(), 1, "{first:?}");
        // And the next crash is reported again.
        set_crash_reporter(record);
        // SAFETY: as in the first test.
        let _ = unsafe { message(4, f, 0x30, 0, 0) };
        assert_eq!(reports().len(), 1);
    }

    /// The load steps answer a crash as the load's failure.
    #[test]
    fn a_crash_while_loading_fails_the_step() {
        set_crash_reporter(record);
        let steps = LoadSteps {
            name: "Loading.dll",
        };
        // SAFETY: `strlen` reads its first argument, which `getFuncsArray`
        // passes as the count's address; given a bad one it crashes.
        let f: GetFuncsArrayFn = unsafe { std::mem::transmute(foreign_strlen()) };
        let mut fault = native::Fault::new();
        let mut answer = std::ptr::null_mut();
        // SAFETY: the crash is what the test is for.
        let crashed = unsafe {
            native::codepp_guard_funcs(f, 0x10 as *mut i32, &raw mut answer, &raw mut fault)
        };
        assert_eq!(crashed, 1);
        let failure = steps.failed(&fault, PluginEntry::GetFuncsArray);
        assert!(
            failure
                .starts_with("crashed in getFuncsArray, while loading: access violation reading"),
            "{failure}"
        );
        let reports = reports();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].plugin, "Loading.dll");
    }

    /// A name `getName` points at is read up to its NUL; one that cannot
    /// be read is refused, not followed into a crash.
    #[test]
    fn a_name_is_read_or_refused() {
        let name: Vec<u16> = "Probe\0".encode_utf16().collect();
        let mut out = [0u16; 8];
        // SAFETY: a live string and buffer.
        let len = unsafe { native::codepp_read_wide(name.as_ptr(), out.as_mut_ptr(), 8) };
        assert_eq!(len, 5);
        assert_eq!(String::from_utf16_lossy(&out[..5]), "Probe");
        // SAFETY: as above; the cap stops the copy.
        assert_eq!(
            unsafe { native::codepp_read_wide(name.as_ptr(), out.as_mut_ptr(), 3) },
            3
        );
        // SAFETY: an address nothing is mapped at; the reader catches it.
        assert_eq!(
            unsafe { native::codepp_read_wide(0x10 as *const u16, out.as_mut_ptr(), 8) },
            -1
        );
    }

    /// `std::exception` as the MSVC runtime throws it: the exception's
    /// type information, laid out as `ehdata.h` publishes it, every
    /// pointer an offset from the base the record names.
    #[repr(C, align(16))]
    struct Thrown {
        // ThrowInfo at 0: attributes, unwind, forward_compat, catchable_types.
        info: [i32; 4],
        // CatchableTypeArray at 16: count, one type.
        types: [i32; 2],
        _pad: [i32; 2],
        // CatchableType at 32: properties, type, mdisp, pdisp, vdisp, size, copy.
        catchable: [i32; 7],
        _pad2: i32,
        // TypeDescriptor at 64: vftable, spare, name.
        descriptor: [usize; 2],
        name: [u8; 24],
    }

    fn thrown() -> Thrown {
        let mut name = [0u8; 24];
        name[..20].copy_from_slice(b".?AVexception@std@@\0");
        Thrown {
            info: [0, 0, 0, 16],
            types: [1, 32],
            _pad: [0; 2],
            catchable: [0, 64, 0, -1, 0, 24, 0],
            _pad2: 0,
            descriptor: [0, 0],
            name,
        }
    }

    /// The object thrown: a vtable whose second slot is `what()`.
    #[repr(C)]
    struct Object {
        vtable: *const [usize; 2],
    }

    fn raise_cpp(what: usize) -> native::Fault {
        let info = thrown();
        let vtable = [0usize, what];
        let object = Object {
            vtable: &raw const vtable,
        };
        let base = std::ptr::from_ref::<Thrown>(&info) as usize;
        let mut record = cpp_record(&info, &object, base);
        raise(&mut record)
    }

    /// The record of a C++ throw of `object`, described by `info`.
    fn cpp_record(info: &Thrown, object: &Object, base: usize) -> ExceptionRecord {
        let info = std::ptr::from_ref(info) as usize;
        ExceptionRecord::new(
            0xE06D_7363,
            &[0x1993_0520, std::ptr::from_ref(object) as usize, info, base],
        )
    }

    /// A C++ exception derived from `std::exception` is reported with
    /// its `what()` text, as Notepad++ shows it.
    #[test]
    fn a_cpp_exception_is_reported_with_its_what() {
        extern "C" fn what(_: *const core::ffi::c_void) -> *const core::ffi::c_char {
            c"widget broke".as_ptr()
        }
        let crash = raise_cpp(what as *const () as usize)
            .crash("Cpp.dll".to_string(), PluginEntry::Command);
        assert_eq!(crash.code, 0xE06D_7363);
        assert_eq!(crash.what.as_deref(), Some("widget broke"));
        assert_eq!(crash.reason(), "C++ exception: widget broke");
        assert_eq!(crash.place(), None);
    }

    /// A `what()` whose text cannot be read leaves the text empty, and
    /// the crash is still reported.
    #[test]
    fn an_unreadable_what_is_left_empty() {
        extern "C" fn what(_: *const core::ffi::c_void) -> *const core::ffi::c_char {
            0x10 as *const core::ffi::c_char
        }
        let crash = raise_cpp(what as *const () as usize)
            .crash("Cpp.dll".to_string(), PluginEntry::Command);
        assert_eq!(crash.what, None);
        assert_eq!(crash.reason(), "C++ exception");
    }

    /// An exception record at the front of a buffer as large as a
    /// notification, for `RtlRaiseException` to raise as a `beNotified`.
    #[repr(C)]
    struct Told {
        record: ExceptionRecord,
        rest: [u8; 512],
    }

    /// Raise `record` through [`notify`], as a plugin's `beNotified`
    /// would.
    fn raise_through_notify(owner: usize, record: ExceptionRecord) {
        assert!(size_of::<Told>() >= size_of::<SCNotification>());
        let mut told = Told {
            record,
            rest: [0; 512],
        };
        // SAFETY: as in `raise`.
        let f: BeNotifiedFn = unsafe { std::mem::transmute(ntdll(c"RtlRaiseException")) };
        // SAFETY: the buffer is as large as a notification; the
        // exception is what the test is for.
        unsafe { notify(owner, f, std::ptr::from_mut(&mut told).cast()) };
    }

    /// `notify` catches a crash in a plugin's `beNotified` and reports
    /// it as one: `RtlRaiseException` stands in for the plugin, raising
    /// a division by zero.
    #[test]
    fn a_crash_in_be_notified_is_reported() {
        set_crash_reporter(record);
        name_plugin(5, "Notified.dll".to_string());
        raise_through_notify(5, ExceptionRecord::new(0xC000_0094, &[]));
        let reports = reports();
        assert_eq!(reports.len(), 1, "{reports:?}");
        assert_eq!(reports[0].plugin, "Notified.dll");
        assert!(matches!(reports[0].entry, PluginEntry::BeNotified { .. }));
        assert_eq!(reports[0].reason(), "integer division by zero");
    }

    /// An error raised in foreign code is caught, with its code.
    #[test]
    fn a_division_by_zero_is_caught() {
        let crash = raise(&mut ExceptionRecord::new(0xC000_0094, &[]))
            .crash("Div.dll".to_string(), PluginEntry::Command);
        assert_eq!(crash.reason(), "integer division by zero");
    }

    /// What the child process runs, by `CODEPP_GUARD_CHILD`: an
    /// exception the guard must leave alone, which then ends the child.
    /// It says it reached the guard first, so that a child that died
    /// earlier for another reason cannot pass for one the guard let go.
    fn child(scenario: &str) {
        // SAFETY: no error box or dialog for the crash that ends it.
        unsafe { SetErrorMode(0x0001 | 0x0002) };
        set_crash_reporter(record);
        println!("CODEPP_GUARD_CHILD reached the guard");
        match scenario {
            "host" => {
                /// A frame of this image between the guard and the fault.
                extern "C" fn through_the_host(_: *const SCNotification) {
                    // SAFETY: the crash is what the test is for.
                    let f: unsafe extern "C" fn(usize) -> usize =
                        unsafe { std::mem::transmute(foreign_strlen()) };
                    // SAFETY: as above.
                    let _ = unsafe { f(0x10) };
                }
                let mut copy = SCNotification::default();
                // SAFETY: the crash is what the test is for.
                unsafe { notify(0, through_the_host, &raw mut copy) };
            }
            "what_through_the_host" => {
                /// A `what()` in this image that crashes in foreign code:
                /// its crash would unwind this frame, so it is left alone,
                /// and so is the C++ exception the crash came up through.
                extern "C" fn what(_: *const core::ffi::c_void) -> *const core::ffi::c_char {
                    // SAFETY: the crash is what the test is for.
                    let f: unsafe extern "C" fn(usize) -> usize =
                        unsafe { std::mem::transmute(foreign_strlen()) };
                    // SAFETY: as above.
                    let _ = unsafe { f(0x10) };
                    c"never".as_ptr()
                }
                let info = thrown();
                let vtable = [0usize, what as *const () as usize];
                let object = Object {
                    vtable: &raw const vtable,
                };
                let base = std::ptr::from_ref::<Thrown>(&info) as usize;
                raise_through_notify(0, cpp_record(&info, &object, base));
            }
            "breakpoint" => {
                let mut record = ExceptionRecord::new(0x8000_0003, &[]);
                // SAFETY: as in `raise`.
                let f: BeNotifiedFn = unsafe { std::mem::transmute(ntdll(c"RtlRaiseException")) };
                // SAFETY: the exception is what the test is for.
                unsafe { notify(0, f, std::ptr::from_mut(&mut record).cast()) };
            }
            other => panic!("no scenario {other}"),
        }
        // Not reached when the guard leaves the exception alone.
        std::process::exit(if reports().is_empty() { 3 } else { 4 });
    }

    /// Run `test` again as a child with `scenario`, and answer how it
    /// ended, having checked that it reached the guard.
    fn run_child(test: &str, scenario: &str) -> Option<u32> {
        let output = std::process::Command::new(std::env::current_exe().expect("the test program"))
            .args(["--exact", test, "--test-threads=1", "--nocapture"])
            .env("CODEPP_GUARD_CHILD", scenario)
            .output()
            .expect("the child test process");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("CODEPP_GUARD_CHILD reached the guard"),
            "the child never reached the guard: {output:?}"
        );
        output.status.code().map(i32::cast_unsigned)
    }

    /// A crash that would unwind a frame of this program's own is left
    /// alone, and ends the process, as it did before: unwinding it would
    /// skip that frame's cleanup.
    #[test]
    fn a_crash_through_the_hosts_own_code_is_not_caught() {
        if let Some(scenario) = std::env::var_os("CODEPP_GUARD_CHILD") {
            return child(&scenario.to_string_lossy());
        }
        let ended = run_child(
            "guard::native_tests::a_crash_through_the_hosts_own_code_is_not_caught",
            "host",
        );
        assert_eq!(ended, Some(0xC000_0005));
    }

    /// A `what()` that crashes through a frame of this program's own is
    /// left alone, as the guard leaves any such crash: the process ends
    /// with it, rather than the C++ exception being reported.
    #[test]
    fn a_what_that_crashes_through_the_host_is_not_caught() {
        if let Some(scenario) = std::env::var_os("CODEPP_GUARD_CHILD") {
            return child(&scenario.to_string_lossy());
        }
        let ended = run_child(
            "guard::native_tests::a_what_that_crashes_through_the_host_is_not_caught",
            "what_through_the_host",
        );
        assert_eq!(ended, Some(0xC000_0005));
    }

    /// An exception that is no error, a breakpoint, is left to whatever
    /// else handles it; with nothing else, it ends the process.
    #[test]
    fn a_breakpoint_is_not_caught() {
        if let Some(scenario) = std::env::var_os("CODEPP_GUARD_CHILD") {
            return child(&scenario.to_string_lossy());
        }
        let ended = run_child(
            "guard::native_tests::a_breakpoint_is_not_caught",
            "breakpoint",
        );
        assert_eq!(ended, Some(0x8000_0003));
    }
}

/// Real crashes, in a plugin built by the C++ compiler at test time,
/// which building this crate needs already.
#[cfg(all(test, target_os = "linux", codepp_plugin_guard))]
mod linux_tests {
    use std::path::{Path, PathBuf};

    use super::*;

    const FIXTURE: &str = r#"
#include <csignal>
#include <cstdlib>
#include <cstring>
#include <stdexcept>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>
int *volatile null_int = nullptr;
char *volatile null_text = nullptr;
volatile int zero = 0;
void *volatile bad_block = reinterpret_cast<void *>(0x10);
volatile size_t sink;
extern "C" {
void write_null() { *null_int = 1; }
void read_null_text() { sink = strlen(null_text); }
/* As a library built with _FORTIFY_SOURCE calls strcpy: two frames of
 * libc's. */
extern "C" char *__strcpy_chk(char *, const char *, size_t);
char room[8];
void copy_null_text() { __strcpy_chk(room, null_text, sizeof room); sink = 1; }
void divide() { int n = 1, r; asm volatile("cltd; idivl %2" : "=a"(r) : "a"(n), "r"(int(zero)) : "edx"); sink = r; }
void call_null() { void (*volatile f)() = nullptr; f(); sink = 1; }
void throw_it() { throw std::runtime_error("widget broke"); }
void throw_int() { throw 42; }
void throw_in_catch() { try { throw 1; } catch (...) { throw std::runtime_error("second"); } }
void crash_in_catch() { try { throw 1; } catch (...) { *null_int = 1; } }
void free_bad() { free(bad_block); sink = 1; }
void abort_it() { abort(); }
/* libc's too, in a function that can hold a lock. */
FILE *volatile bad_file = reinterpret_cast<FILE *>(0x10);
void print_bad() { fputs("x", bad_file); sink = 1; }
/* As a signal from outside that comes while the plugin runs: `kill`
 * itself could reach another thread. */
void sent() {
    siginfo_t info = {};
    info.si_signo = SIGSEGV;
    info.si_code = SI_USER;
    syscall(SYS_rt_tgsigqueueinfo, getpid(), gettid(), SIGSEGV, &info);
    sink = 1;
}
/* Return into nowhere, with nonsense where the caller's frame was. */
void smash() { asm volatile("pushq $0x10; pushq $0x20; ret"); }
/* A child that crashes must end, not come back as a second host. */
void crash_a_child() {
    pid_t pid = fork();
    if (pid == 0) *null_int = 1;
    int status = 0;
    waitpid(pid, &status, 0);
    if (!WIFSIGNALED(status) || WTERMSIG(status) != SIGSEGV) throw std::runtime_error("the child came back");
}
static int crash_in_callback(const void *, const void *) { *null_int = 1; return 0; }
static int throw_in_callback(const void *, const void *) { throw 1; }
/* A frame of another library's, libc's qsort, between crash and guard. */
void crash_through_library() { int v[2] = {1, 0}; qsort(v, 2, sizeof *v, crash_in_callback); sink = v[0]; }
void throw_through_library() { int v[2] = {1, 0}; qsort(v, 2, sizeof *v, throw_in_callback); sink = v[0]; }
void recurse() { volatile char pad[64]; pad[0] = 1; recurse(); sink = pad[0]; }
void fine() { sink = 1; }
/* beNotified, handed the host's own function to call back. */
void call_back(void *f) { reinterpret_cast<void (*)()>(f)(); sink = 1; }
const void *bad_name() { return reinterpret_cast<const void *>(0x10); }
}
"#;

    /// The fixture staged as a plugin: `plugins/Probe/libProbe.so`.
    struct Probe {
        dir: PathBuf,
        // Dropped after the last use of the path: the library itself
        // stays mapped, as every plugin's does.
        _tmp: tempfile::TempDir,
        handle: *mut core::ffi::c_void,
    }

    unsafe extern "C" {
        fn dlopen(path: *const core::ffi::c_char, flags: i32) -> *mut core::ffi::c_void;
        fn dlsym(
            handle: *mut core::ffi::c_void,
            name: *const core::ffi::c_char,
        ) -> *mut core::ffi::c_void;
    }

    impl Probe {
        fn build() -> Self {
            let tmp = tempfile::tempdir().expect("a folder");
            let dir = tmp.path().join("plugins");
            let folder = dir.join("Probe");
            std::fs::create_dir_all(&folder).expect("the plugin's folder");
            let (src, lib) = (tmp.path().join("probe.cxx"), folder.join("libProbe.so"));
            std::fs::write(&src, FIXTURE).expect("the source");
            let status = std::process::Command::new("c++")
                .args(["-shared", "-fPIC", "-O1", "-o"])
                .args([&lib, &src])
                .status()
                .expect("a C++ compiler, `c++`, on PATH");
            assert!(status.success(), "the fixture did not compile");
            let path = std::ffi::CString::new(lib.to_str().expect("UTF-8")).expect("no NUL");
            // SAFETY: a library this test just built; 2 is `RTLD_NOW`.
            let handle = unsafe { dlopen(path.as_ptr(), 2) };
            assert!(!handle.is_null(), "the fixture did not load");
            Self {
                dir,
                _tmp: tmp,
                handle,
            }
        }

        fn symbol(&self, name: &str) -> *mut core::ffi::c_void {
            let c_name = std::ffi::CString::new(name).expect("no NUL");
            // SAFETY: a live handle and a NUL-terminated name.
            let f = unsafe { dlsym(self.handle, c_name.as_ptr()) };
            assert!(!f.is_null(), "the fixture has no {name}");
            f
        }

        fn run(&self, name: &str) {
            // SAFETY: each is a `void f()` of the fixture's.
            let f: PluginCmd = unsafe { std::mem::transmute(self.symbol(name)) };
            // SAFETY: as above; the crash is what the test is for.
            unsafe { run_command(1, f) };
        }
    }

    thread_local! {
        static REPORTS: RefCell<Vec<PluginCrash>> = const { RefCell::new(Vec::new()) };
    }

    fn record(crash: &PluginCrash) {
        REPORTS.with(|r| r.borrow_mut().push(crash.clone()));
    }

    fn only_report() -> PluginCrash {
        let mut reports: Vec<_> = REPORTS.with(|r| r.borrow_mut().drain(..).collect());
        assert_eq!(reports.len(), 1, "{reports:?}");
        reports.remove(0)
    }

    #[test]
    fn a_crash_in_the_plugins_own_code_is_caught() {
        set_crash_reporter(record);
        name_plugin(1, "libProbe.so".to_string());
        let probe = Probe::build();
        for (function, reason) in [
            ("write_null", "access violation writing address 0x0"),
            ("read_null_text", "access violation reading address 0x0"),
            ("copy_null_text", "access violation reading address 0x0"),
            ("call_null", "access violation reading address 0x0"),
            ("divide", "integer division by zero"),
            ("throw_it", "C++ exception: widget broke"),
            ("throw_int", "C++ exception"),
            ("throw_in_catch", "C++ exception: second"),
            ("crash_in_catch", "access violation writing address 0x0"),
        ] {
            // Twice: a crash leaves the guard as good as new.
            for _ in 0..2 {
                probe.run(function);
                let crash = only_report();
                assert_eq!(crash.reason(), reason, "{function}");
                assert_eq!(crash.plugin, "libProbe.so");
                assert_eq!(crash.entry, PluginEntry::Command);
                if matches!(function, "write_null" | "call_null" | "divide") {
                    let place = crash.place().expect("a place");
                    assert!(place.starts_with("libProbe.so+0x"), "{place}");
                }
            }
        }
        probe.run("fine");
        probe.run("crash_a_child");
        assert!(REPORTS.with(|r| r.borrow().is_empty()));
        // An exception left behind would be the next one's `what()`.
        // SAFETY: no arguments; asks the C++ runtime for this thread's.
        assert!(!unsafe { exception_in_flight() });
    }

    /// Whether the C++ runtime still holds an exception on this thread.
    unsafe fn exception_in_flight() -> bool {
        unsafe extern "C" {
            fn __cxa_current_exception_type() -> *const core::ffi::c_void;
        }
        // SAFETY: the runtime's own query.
        !unsafe { __cxa_current_exception_type() }.is_null()
    }

    #[test]
    fn a_name_that_cannot_be_read_fails_the_load() {
        set_crash_reporter(record);
        let probe = Probe::build();
        let steps = LoadSteps { name: "Probe" };
        // SAFETY: `bad_name` has `getName`'s signature.
        let f: GetNameFn = unsafe { std::mem::transmute(probe.symbol("bad_name")) };
        // SAFETY: as above; the reader catches the fault.
        let name = unsafe { steps.get_name(f) };
        assert_eq!(
            name,
            Err("getName returned a name that cannot be read".to_string())
        );
        // And the guard still catches the next crash.
        probe.run("write_null");
        let _ = only_report();
    }

    /// A function of this program's for the plugin to call back.
    extern "C" fn host_crash() {
        // SAFETY: not sound: the crash is what the test is for.
        unsafe { std::ptr::null_mut::<i32>().write_volatile(1) };
    }

    fn child(scenario: &str) {
        let probe = Probe::build();
        let marker = PathBuf::from(std::env::var_os("CODEPP_GUARD_MARKER").expect("a marker"));
        set_crash_marker(&marker, &probe.dir);
        set_crash_reporter(record);
        println!("CODEPP_GUARD_CHILD reached the guard");
        match scenario {
            "host" => {
                // SAFETY: `call_back` takes one pointer, as `beNotified`.
                let f: BeNotifiedFn = unsafe { std::mem::transmute(probe.symbol("call_back")) };
                // SAFETY: `notify` reads the code of what it is handed, so
                // the guard itself is called; the function is live.
                let mut fault = native::Fault::new();
                let arg = (host_crash as extern "C" fn() as *mut core::ffi::c_void).cast();
                // SAFETY: as above; the crash is what the test is for.
                let _ = unsafe { native::codepp_guard_notify(f, arg, &raw mut fault) };
            }
            "unguarded" => {
                // As a GTK handler of the plugin's own is called: by no
                // call of the host's into the plugin.
                // SAFETY: a `void f()`; the crash is what the test is for.
                let f: PluginCmd = unsafe { std::mem::transmute(probe.symbol("write_null")) };
                // SAFETY: as above.
                unsafe { f() };
            }
            function => probe.run(function),
        }
        // Not reached when the guard leaves the crash alone.
        std::process::exit(3);
    }

    /// How the child running `scenario` ended, by signal, and what it
    /// left in the marker file.
    fn run_child(scenario: &str) -> (Option<i32>, Option<String>) {
        use std::os::unix::process::ExitStatusExt;
        let tmp = tempfile::tempdir().expect("a folder");
        let marker = tmp.path().join("marker");
        let output = std::process::Command::new(std::env::current_exe().expect("the test program"))
            .args(["--exact", CHILD_TEST, "--test-threads=1", "--nocapture"])
            .env("CODEPP_GUARD_CHILD", scenario)
            .env("CODEPP_GUARD_MARKER", &marker)
            .output()
            .expect("the child test process");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("CODEPP_GUARD_CHILD reached the guard"),
            "{scenario}: the child never reached the guard: {output:?}"
        );
        (output.status.signal(), read_marker(&marker))
    }

    fn read_marker(path: &Path) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }

    const SIGABRT: i32 = 6;
    const SIGSEGV: i32 = 11;
    const CHILD_TEST: &str =
        "guard::linux_tests::a_crash_that_would_skip_other_code_ends_the_process_and_names_the_plugin";

    /// Every crash the guard must leave alone still ends the process by
    /// its own signal, and names the plugin for the next start. One sent
    /// from outside is nobody's.
    #[test]
    fn a_crash_that_would_skip_other_code_ends_the_process_and_names_the_plugin() {
        if let Some(scenario) = std::env::var_os("CODEPP_GUARD_CHILD") {
            return child(&scenario.to_string_lossy());
        }
        let probe = || Some("Probe".to_string());
        for (scenario, signal, marker) in [
            ("host", SIGSEGV, probe()),
            ("crash_through_library", SIGSEGV, probe()),
            ("throw_through_library", SIGABRT, probe()),
            ("free_bad", SIGSEGV, probe()),
            ("print_bad", SIGSEGV, probe()),
            ("abort_it", SIGABRT, probe()),
            ("unguarded", SIGSEGV, probe()),
            ("smash", SIGSEGV, probe()),
            ("sent", SIGSEGV, None),
        ] {
            assert_eq!(run_child(scenario), (Some(signal), marker), "{scenario}");
        }
        // Rust's runtime reports a stack overflow and aborts.
        let (signal, marker) = run_child("recurse");
        assert!(matches!(signal, Some(SIGABRT | SIGSEGV)), "{signal:?}");
        assert_eq!(marker, probe());
    }
}

/// Each crash in a child process of this test's own: it ends by the
/// signal it would have ended by anyway, and names the plugin.
#[cfg(all(test, target_os = "macos"))]
mod macos_tests {
    use std::os::unix::process::ExitStatusExt;
    use std::path::Path;
    use std::process::Command;

    use super::*;

    const FIXTURE: &str = r#"
#include <pthread.h>
#include <signal.h>
#include <stdexcept>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>
int *volatile null_int = nullptr;
char *volatile null_text = nullptr;
volatile size_t sink;
static void *on_a_thread(void *) { *null_int = 1; return nullptr; }
static int crash_in_callback(const void *, const void *) { *null_int = 1; return 0; }
struct AtLoad { AtLoad() { if (getenv("CODEPP_CRASH_AT_LOAD")) *null_int = 1; } } at_load;
extern "C" {
void write_null() { *null_int = 1; }
void read_null_text() { sink = strlen(null_text); }
void call_null() { void (*volatile f)() = nullptr; f(); sink = 1; }
void trap() { __builtin_trap(); }
void abort_it() { abort(); }
/* Signals that returning from the handler does not repeat. */
void crash_once() {
#if defined(__arm64__)
    raise(SIGFPE);
#else
    __builtin_debugtrap();
#endif
    sink = 1;
}
void throw_it() { throw std::runtime_error("widget broke"); }
void crash_through_library() { int v[2] = {1, 0}; qsort(v, 2, sizeof *v, crash_in_callback); sink = v[0]; }
void crash_on_a_thread() { pthread_t t; pthread_create(&t, nullptr, on_a_thread, nullptr); pthread_join(t, nullptr); }
void recurse() { volatile char pad[64]; pad[0] = 1; recurse(); sink = pad[0]; }
/* A frame pointer to nowhere: the walk must stop, not crash. */
void smash() {
#if defined(__arm64__)
    asm volatile("mov x29, #0x10\n mov x30, #0x20\n mov x0, #0x30\n br x0");
#else
    asm volatile("pushq $0x10; popq %rbp; pushq $0x20; ret");
#endif
}
/* A child that crashes blames nobody; then this process ends in peace. */
void crash_a_child() {
    pid_t pid = fork();
    if (pid == 0) *null_int = 1;
    int status = 0;
    waitpid(pid, &status, 0);
    _exit(WIFSIGNALED(status) ? 7 : 8);
}
/* Handed the host's own function to call back. */
void call_back(void (*f)()) { f(); sink = 1; }
}
"#;

    unsafe extern "C" {
        fn dlopen(path: *const core::ffi::c_char, flags: i32) -> *mut core::ffi::c_void;
        fn dlsym(
            handle: *mut core::ffi::c_void,
            name: *const core::ffi::c_char,
        ) -> *mut core::ffi::c_void;
    }

    /// A function of this program's for the plugin to call back.
    extern "C" fn host_crash() {
        // SAFETY: not sound: the crash is what the test is for.
        unsafe { std::ptr::null_mut::<i32>().write_volatile(1) };
    }

    /// Load the fixture in `root` and crash in it as `scenario` says.
    fn child(scenario: &str, root: &Path) {
        set_crash_marker(&root.join("marker"), &root.join("plugins"));
        println!("CODEPP_MARKER_CHILD is ready");
        if scenario == "no_plugin" {
            host_crash();
        }
        let c_string = |text: &str| std::ffi::CString::new(text).expect("no NUL");
        let lib = root.join("plugins/Probe/libProbe.dylib");
        let (symbol, by_host) = match scenario {
            "host" => ("call_back", true),
            other => (other, false),
        };
        // SAFETY: a library this test built; 2 is `RTLD_NOW`.
        let handle = unsafe { dlopen(c_string(lib.to_str().expect("UTF-8")).as_ptr(), 2) };
        assert!(!handle.is_null(), "the fixture did not load");
        // SAFETY: a live handle and a NUL-terminated name.
        let f = unsafe { dlsym(handle, c_string(symbol).as_ptr()) };
        assert!(!f.is_null(), "the fixture has no {symbol}");
        if by_host {
            // SAFETY: `call_back`'s signature.
            let f: unsafe extern "C" fn(extern "C" fn()) = unsafe { std::mem::transmute(f) };
            // SAFETY: as above; the crash is what the test is for.
            unsafe { f(host_crash) };
        } else {
            // SAFETY: each other one is a `void f()`.
            let f: PluginCmd = unsafe { std::mem::transmute(f) };
            // SAFETY: as above.
            unsafe { run_command(1, f) };
        }
        std::process::exit(3);
    }

    const CHILD_TEST: &str =
        "guard::macos_tests::a_crash_ends_the_process_as_before_and_names_the_plugin";

    #[test]
    fn a_crash_ends_the_process_as_before_and_names_the_plugin() {
        if let Some(scenario) = std::env::var_os("CODEPP_MARKER_CHILD") {
            let root = std::env::var_os("CODEPP_MARKER_ROOT").expect("a folder");
            return child(&scenario.to_string_lossy(), Path::new(&root));
        }
        // Under /var/folders, which is a link: the paths dyld gives are
        // not the ones asked for.
        let tmp = tempfile::tempdir().expect("a folder");
        let folder = tmp.path().join("plugins/Probe");
        std::fs::create_dir_all(&folder).expect("the plugin's folder");
        let src = tmp.path().join("probe.cxx");
        std::fs::write(&src, FIXTURE).expect("the source");
        let built = Command::new("c++")
            .args(["-std=c++17", "-dynamiclib", "-O1", "-arch"])
            .arg(if cfg!(target_arch = "aarch64") {
                "arm64"
            } else {
                "x86_64"
            })
            .arg("-o")
            .args([&folder.join("libProbe.dylib"), &src])
            .status()
            .expect("a C++ compiler, `c++`, on PATH");
        assert!(built.success(), "the fixture did not compile");

        let marker = tmp.path().join("marker");
        let run = |scenario: &str, at_load: bool| {
            let _ = std::fs::remove_file(&marker);
            let mut command = Command::new(std::env::current_exe().expect("the test program"));
            command
                .args(["--exact", CHILD_TEST, "--test-threads=1", "--nocapture"])
                .env("CODEPP_MARKER_CHILD", scenario)
                .env("CODEPP_MARKER_ROOT", tmp.path());
            if at_load {
                command.env("CODEPP_CRASH_AT_LOAD", "1");
            }
            let output = command.output().expect("the child test process");
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("CODEPP_MARKER_CHILD is ready"),
                "{scenario}: {output:?}"
            );
            (output.status, std::fs::read_to_string(&marker).ok())
        };

        let (abrt, bus, segv) = (6, 10, 11);
        let (trap, once) = if cfg!(target_arch = "aarch64") {
            (5, 8)
        } else {
            (4, 5)
        };
        for (scenario, signals) in [
            ("write_null", vec![segv]),
            ("read_null_text", vec![segv]),
            ("call_null", vec![segv]),
            ("trap", vec![trap]),
            ("abort_it", vec![abrt]),
            ("crash_once", vec![once]),
            ("crash_through_library", vec![segv]),
            ("crash_on_a_thread", vec![segv]),
            ("host", vec![segv]),
            // Rust's runtime reports a stack overflow and aborts.
            ("recurse", vec![abrt, bus, segv]),
        ] {
            let (status, named) = run(scenario, false);
            let signal = status.signal().unwrap_or_default();
            assert!(signals.contains(&signal), "{scenario}: {status:?}");
            assert_eq!(named.as_deref(), Some("Probe"), "{scenario}");
        }
        let (status, named) = run("write_null", true);
        assert_eq!(
            (status.signal(), named.as_deref()),
            (Some(segv), Some("Probe")),
            "at load"
        );

        // An uncaught exception names its plugin only where a panic aborts,
        // as in a release build. Here Rust unwinds the plugin's frames
        // before it aborts.
        let (status, _) = run("throw_it", false);
        assert_eq!(status.signal(), Some(abrt), "throw_it");

        for scenario in ["no_plugin", "smash"] {
            let (status, named) = run(scenario, false);
            assert!(status.signal().is_some(), "{scenario}: {status:?}");
            assert_eq!(named, None, "{scenario}");
        }
        let (status, named) = run("crash_a_child", false);
        assert_eq!((status.code(), named), (Some(7), None), "a forked child");
    }
}

/// Every call into a plugin goes through this module: that is what makes
/// a crash in one caught wherever it happens. A source check, since a
/// direct call compiles just as well.
#[cfg(test)]
mod every_call_is_guarded {
    /// A file's production code, comments removed: up to its first test
    /// module, which in this crate is where the tests start. A `//` in a
    /// string cuts its line short, which only hides code from the check.
    fn production(src: &str) -> String {
        let end = src
            .find("\n#[cfg(test)]")
            .into_iter()
            .chain(src.find("\n#[cfg(all(test"))
            .min()
            .unwrap_or(src.len());
        src[..end]
            .lines()
            .map(|line| line.split("//").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Every source file of the crate but this one.
    const SOURCES: [(&str, &str); 11] = [
        ("caller.rs", include_str!("caller.rs")),
        ("codepp_ext.rs", include_str!("codepp_ext.rs")),
        ("dispatch.rs", include_str!("dispatch.rs")),
        ("docking.rs", include_str!("docking.rs")),
        ("ffi.rs", include_str!("ffi.rs")),
        ("host.rs", include_str!("host.rs")),
        ("idm.rs", include_str!("idm.rs")),
        ("lib.rs", include_str!("lib.rs")),
        ("menu_checks.rs", include_str!("menu_checks.rs")),
        ("plugin_limits.rs", include_str!("plugin_limits.rs")),
        ("sci_relay.rs", include_str!("sci_relay.rs")),
    ];

    /// A call through a pointer held in a field or behind a reference,
    /// `(self.func)(` or `(*f)(`: how a plugin's function is called when
    /// it is not called here.
    fn calls_through_a_pointer(code: &str) -> Option<String> {
        let bytes = code.as_bytes();
        for (open, _) in code.match_indices('(') {
            let Some(len) = code[open + 1..].find(')') else {
                continue;
            };
            let inner = &code[open + 1..open + 1 + len];
            let after = open + 1 + len + 1;
            let named = !inner.is_empty()
                && inner
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '*' | '&'))
                && (inner.contains('.') || inner.starts_with('*'));
            if named && bytes.get(after) == Some(&b'(') {
                return Some(inner.to_string());
            }
        }
        None
    }

    #[test]
    fn a_call_through_a_pointer_is_found() {
        assert_eq!(
            calls_through_a_pointer("(self.func)(x)").as_deref(),
            Some("self.func")
        );
        assert_eq!(calls_through_a_pointer("(*f)()").as_deref(), Some("*f"));
        assert_eq!(calls_through_a_pointer("(a,b)(c)"), None);
        assert_eq!(calls_through_a_pointer("f(a.b)"), None);
    }

    #[test]
    fn no_plugin_function_is_called_directly() {
        for (name, src) in SOURCES {
            let code = production(src).replace(char::is_whitespace, "");
            if let Some(call) = calls_through_a_pointer(&code) {
                panic!("{name} calls through a pointer ({call}), past the crash guard");
            }
            for direct in [
                "be_notified(&raw",
                "is_unicode()",
                "get_name()",
                "set_info(npp_data)",
                "get_funcs_array(&raw",
            ] {
                assert!(
                    !code.contains(direct),
                    "{name} calls a plugin directly ({direct}), past the crash guard"
                );
            }
        }
    }

    #[test]
    fn each_call_site_goes_through_the_guard() {
        let code = |name: &str| {
            let src = SOURCES
                .iter()
                .find(|(n, _)| *n == name)
                .expect("a source")
                .1;
            production(src).replace(char::is_whitespace, "")
        };
        let caller = code("caller.rs");
        assert!(caller.contains("crate::guard::run_command(self.owner,self.func)"));
        assert!(caller.contains("crate::guard::message(self.owner,self.func,msg,wparam,lparam)"));
        assert!(code("dispatch.rs").contains("crate::guard::notify(*idx,*be_notified,&rawmutcopy)"));
        let host = code("host.rs");
        assert!(host.contains("crate::guard::notify(self.idx,self.be_notified,&rawmutsci)"));
        for step in [
            "steps.is_unicode(is_unicode)",
            "steps.get_name(get_name)",
            "steps.set_info(set_info,npp_data)",
            "steps.get_funcs_array(get_funcs_array,&mutcount)",
        ] {
            assert!(host.contains(step), "the load no longer runs {step}");
        }
        assert!(code("sci_relay.rs").contains("crate::guard::notify(idx,be_notified,&rawmutcopy)"));
    }
}
