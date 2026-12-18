//! Telling the user that a plugin crashed.
//!
//! `codepp_plugin_host::guard` catches a crash in a plugin where
//! Notepad++ catches one, and hands it to [`report`]. The box that says
//! so is not shown there, as Notepad++ shows it, but from the main
//! window's procedure once the window is free ([`show_pending`]). Where
//! the plugin was called, the host can be inside a notification of
//! Scintilla's document, or inside an `NPPM_*` dispatch that holds the
//! window's state (a dispatch that moves a plugin's window runs its
//! procedure so). A box's message loop there would dispatch messages
//! that take the state a second time.
//!
//! One box at a time: a crash while one is waiting or up is only
//! logged, so that a plugin that crashes on every paint cannot stack one
//! box on another. And at most [`MAX_BOXES_PER_PLUGIN`] for a plugin in
//! a session; its later crashes are only logged, and the last box says
//! so.

use std::cell::{Cell, RefCell};
use std::sync::atomic::Ordering;

use windows::core::HSTRING;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowThreadProcessId, KillTimer, MessageBoxW, PostMessageW, SetTimer, MB_ICONERROR, MB_OK,
    MB_SETFOREGROUND, WM_APP,
};

/// Posted to the main window when a box is waiting to be shown.
pub(crate) const WM_APP_PLUGIN_CRASH: u32 = WM_APP + 8;

/// The timer that asks again when the window was not free ("CPPC").
pub(crate) const RETRY_TIMER_ID: usize = 0x4350_5043;
const _: () = assert!(
    RETRY_TIMER_ID > 0xFFFF
        && RETRY_TIMER_ID != crate::dock_panels::PLACEMENT_TIMER_ID
        && RETRY_TIMER_ID != crate::instance::FORWARDED_TIMER_ID
        && RETRY_TIMER_ID != crate::panes::VIEW_FOCUS_TIMER_ID
        && RETRY_TIMER_ID != crate::scheme::RETRY_TIMER_ID,
    "the retry timer's id is a plugin's or another of the host's",
);

/// How long the timer waits before asking again.
const RETRY_AFTER_MS: u32 = 250;

/// The most boxes one plugin raises in a session.
pub(crate) const MAX_BOXES_PER_PLUGIN: u32 = 3;

/// The box's title.
pub(crate) const TITLE: &str = "Plugin crash";

/// What the last box for a plugin adds.
const LAST_BOX: &str = "Further crashes of this plugin are written to the log only.";

thread_local! {
    /// The main window, which shows the box.
    static OWNER: Cell<usize> = const { Cell::new(0) };
    /// The text of a box waiting to be shown.
    static PENDING: RefCell<Option<String>> = const { RefCell::new(None) };
    /// True while a box is up.
    static SHOWING: Cell<bool> = const { Cell::new(false) };
    /// The boxes each plugin raised, by its file name.
    static SHOWN: RefCell<Vec<(String, u32)>> = const { RefCell::new(Vec::new()) };
}

/// Install the reporter, on the UI thread, before any plugin is loaded.
pub(crate) fn install(main_hwnd: HWND) {
    OWNER.with(|o| o.set(main_hwnd.0 as usize));
    codepp_plugin_host::set_crash_reporter(report);
}

/// The main window, while it is one of this thread's windows.
fn owner() -> Option<HWND> {
    let hwnd = HWND(OWNER.with(Cell::get) as *mut core::ffi::c_void);
    if hwnd.0.is_null() {
        return None;
    }
    let mut process = 0;
    // SAFETY: the call reads nothing through the handle, and answers 0
    // for one that names no window; `process` is live.
    let ours = unsafe {
        GetWindowThreadProcessId(hwnd, Some(&raw mut process)) == GetCurrentThreadId()
            && process == GetCurrentProcessId()
    };
    ours.then_some(hwnd)
}

/// Queue a box for `crash`, and ask the main window to show it. The
/// guard has logged the crash already.
fn report(crash: &codepp_plugin_host::PluginCrash) {
    if super::quitting() || SHOWING.with(Cell::get) || PENDING.with(|p| p.borrow().is_some()) {
        return;
    }
    let shown = SHOWN.with(|s| {
        s.borrow()
            .iter()
            .find(|(plugin, _)| *plugin == crash.plugin)
            .map_or(0, |(_, n)| *n)
    });
    if shown >= MAX_BOXES_PER_PLUGIN {
        return;
    }
    let Some(owner) = owner() else {
        return;
    };
    let mut text = crash.message();
    if shown + 1 == MAX_BOXES_PER_PLUGIN {
        text.push_str("\n\n");
        text.push_str(LAST_BOX);
    }
    PENDING.with(|p| *p.borrow_mut() = Some(text));
    // SAFETY: `owner` is this thread's window; the message carries
    // nothing.
    if unsafe { PostMessageW(Some(owner), WM_APP_PLUGIN_CRASH, WPARAM(0), LPARAM(0)) }.is_err() {
        PENDING.with(|p| p.borrow_mut().take());
        return;
    }
    SHOWN.with(|s| {
        let mut s = s.borrow_mut();
        match s.iter_mut().find(|(plugin, _)| *plugin == crash.plugin) {
            Some((_, n)) => *n += 1,
            None => s.push((crash.plugin.clone(), 1)),
        }
    });
}

/// Whether a box may run its message loop now: when the host may act
/// ([`crate::panes::host_may_act`]: no state borrow below this frame, no
/// `NPPM_*` dispatch, no notification of Scintilla's document and no
/// prompt holding the drain back), no call into a plugin holds the
/// window's state, and no dialog of the host's has the window disabled.
fn may_show(hwnd: HWND) -> bool {
    crate::panes::host_may_act()
        && !super::PLUGIN_CALL_ACTIVE.load(Ordering::Acquire)
        // SAFETY: `hwnd` is the main window; nothing is read through it.
        && unsafe { IsWindowEnabled(hwnd) }.as_bool()
}

/// Show the box that is waiting, if the window is free; otherwise ask
/// again a little later. From the main window's procedure, for
/// [`WM_APP_PLUGIN_CRASH`] and for the [`RETRY_TIMER_ID`] timer.
///
/// # Safety
///
/// `hwnd` is the main window, on its own thread.
pub(crate) unsafe fn show_pending(hwnd: HWND) {
    if PENDING.with(|p| p.borrow().is_none()) {
        // SAFETY: `hwnd` is the main window; a timer it lacks is no error.
        let _ = unsafe { KillTimer(Some(hwnd), RETRY_TIMER_ID) };
        return;
    }
    if super::quitting() {
        PENDING.with(|p| p.borrow_mut().take());
        // SAFETY: as above.
        let _ = unsafe { KillTimer(Some(hwnd), RETRY_TIMER_ID) };
        return;
    }
    if !may_show(hwnd) {
        // SAFETY: `hwnd` is the main window.
        if unsafe { SetTimer(Some(hwnd), RETRY_TIMER_ID, RETRY_AFTER_MS, None) } == 0 {
            tracing::warn!("could not set the timer for a plugin crash's box; it is not shown");
            PENDING.with(|p| p.borrow_mut().take());
        }
        return;
    }
    // SAFETY: as above.
    let _ = unsafe { KillTimer(Some(hwnd), RETRY_TIMER_ID) };
    let Some(text) = PENDING.with(|p| p.borrow_mut().take()) else {
        return;
    };
    struct Showing;
    impl Drop for Showing {
        fn drop(&mut self) {
            SHOWING.with(|s| s.set(false));
        }
    }
    SHOWING.with(|s| s.set(true));
    let _showing = Showing;
    let text = HSTRING::from(text);
    let title = HSTRING::from(TITLE);
    // SAFETY: on the main window's thread, with the window free; the
    // strings outlive the call.
    unsafe {
        MessageBoxW(
            Some(hwnd),
            &text,
            &title,
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codepp_plugin_host::{PluginCrash, PluginEntry};
    use windows::core::w;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, PeekMessageW, MSG, PM_REMOVE, WINDOW_EX_STYLE, WS_POPUP,
    };

    fn crash(plugin: &str) -> PluginCrash {
        PluginCrash {
            plugin: plugin.to_string(),
            entry: PluginEntry::Command,
            code: 0xC000_0005,
            address: 0x1000,
            location: None,
            access: Some((true, 0)),
            what: None,
        }
    }

    /// The posted asks for a box, taken off the queue.
    fn posted(hwnd: HWND) -> usize {
        let mut msg = MSG::default();
        let mut n = 0;
        // SAFETY: `msg` is live; `hwnd` is this thread's window.
        while unsafe {
            PeekMessageW(
                &raw mut msg,
                Some(hwnd),
                WM_APP_PLUGIN_CRASH,
                WM_APP_PLUGIN_CRASH,
                PM_REMOVE,
            )
        }
        .as_bool()
        {
            n += 1;
        }
        n
    }

    fn take_pending() -> Option<String> {
        PENDING.with(|p| p.borrow_mut().take())
    }

    /// A crash queues one box and posts one ask; a second while it waits
    /// is only logged; a plugin raises at most three, the last saying so.
    #[test]
    fn a_crash_queues_one_box_and_a_plugin_raises_at_most_three() {
        // SAFETY: a plain hidden window of a system class, on this thread.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                None,
                None,
            )
        }
        .expect("a window");
        OWNER.with(|o| o.set(hwnd.0 as usize));

        report(&crash("A.dll"));
        report(&crash("B.dll"));
        assert_eq!(posted(hwnd), 1, "one ask while a box waits");
        let first = take_pending().expect("a box waits");
        assert!(first.contains("A.dll"), "{first}");
        assert!(!first.contains(LAST_BOX), "{first}");

        report(&crash("A.dll"));
        assert_eq!(posted(hwnd), 1);
        assert!(!take_pending().expect("a second box").contains(LAST_BOX));
        report(&crash("A.dll"));
        assert_eq!(posted(hwnd), 1);
        assert!(take_pending().expect("a third box").contains(LAST_BOX));
        report(&crash("A.dll"));
        assert_eq!(posted(hwnd), 0, "no fourth box");
        assert!(take_pending().is_none());

        // Another plugin still gets its own.
        report(&crash("B.dll"));
        assert_eq!(posted(hwnd), 1);
        assert!(take_pending().expect("B's box").contains("B.dll"));

        // SAFETY: the window made above.
        unsafe { DestroyWindow(hwnd) }.expect("destroyed");
        report(&crash("C.dll"));
        assert!(take_pending().is_none(), "no box once the window is gone");

        // A window of another thread, as a reused handle could name, is
        // no owner either.
        let (made, take) = std::sync::mpsc::channel();
        let (done, wait) = std::sync::mpsc::channel::<()>();
        let other = std::thread::spawn(move || {
            // SAFETY: a plain hidden window of a system class, on this
            // thread, which keeps it until the test is done.
            let hwnd = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    w!(""),
                    WS_POPUP,
                    0,
                    0,
                    1,
                    1,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .expect("a window");
            made.send(hwnd.0 as usize).expect("sent");
            let _ = wait.recv();
        });
        OWNER.with(|o| o.set(take.recv().expect("the other thread's window")));
        report(&crash("D.dll"));
        assert!(
            take_pending().is_none(),
            "no box for another thread's window"
        );
        done.send(()).expect("sent");
        other.join().expect("the other thread");
        OWNER.with(|o| o.set(0));
    }

    /// The reporter is installed before the startup restore, the first
    /// thing that can load a plugin. Installed later, a crash while the
    /// restore loads one would only be logged.
    #[test]
    fn the_reporter_is_installed_before_any_plugin_is_loaded() {
        let src = include_str!("lib.rs");
        let run = &src[src.find("pub fn run(").expect("run")..];
        let install = run
            .find("plugin_crash::install(main_hwnd);")
            .expect("run installs the crash reporter");
        let restore = run
            .find("load_plugins_where(main_hwnd, PluginLoadScope::RestoredPanels)")
            .expect("the startup restore");
        assert!(
            install < restore,
            "the reporter is installed after a plugin may load"
        );
    }

    /// The box is shown from the main window's procedure, never where
    /// the plugin was called, and the window asks again by its timer.
    #[test]
    fn the_box_is_shown_only_from_the_main_windows_procedure() {
        let own = include_str!("plugin_crash.rs");
        let report = &own[own.find("fn report(").expect("report")..];
        let report = &report[..report.find("\nfn may_show").expect("may_show follows")];
        assert!(
            !report.contains("MessageBox"),
            "report shows the box itself"
        );
        // Code only, comments removed, so a comment between a brace and
        // the call cannot hide it and cannot stand in for it.
        let src: String = include_str!("lib.rs")
            .lines()
            .map(|line| line.split("//").next().unwrap_or(""))
            .flat_map(str::split_whitespace)
            .collect();
        assert!(
            src.contains("plugin_crash::WM_APP_PLUGIN_CRASH=>{plugin_crash::show_pending(hwnd);"),
            "the main window does not show a waiting box"
        );
        assert!(
            src.contains(
                "ifwparam.0==plugin_crash::RETRY_TIMER_ID{plugin_crash::show_pending(hwnd);"
            ),
            "the retry timer does not show a waiting box"
        );
    }
}
