//! Loading the plugins that supply lexers once the window has first
//! painted (DESIGN.md §7.4, the entry on lexers that plugins supply).
//!
//! A file a plugin's lexer claims shows plain text until its plugin is
//! loaded, and plugins load lazily (§6.4): at the Plugins menu's first
//! opening, by a hotkey, or for a restored dock panel. So the plugins
//! whose lexer file names a lexer ([`codepp_shell::Shell::lexer_plugin_modules`])
//! are loaded in a pass of their own, after the first paint, and the
//! files are shown in their lexers as that pass ends.
//!
//! The paint only asks ([`after_paint`]), and posts [`WM_APP_LOAD_LEXER_PLUGINS`]:
//! the notification can arrive below a frame that has the window's
//! state borrowed. The message's handler runs the pass when the window
//! is free, as a handed-over file is opened, and otherwise tries again
//! on a timer ([`RETRY_TIMER_ID`]).

use std::cell::Cell;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, PostMessageW, SetTimer, WM_APP};

/// Posted by the first paint: run the lexer plugins' load pass.
pub(crate) const WM_APP_LOAD_LEXER_PLUGINS: u32 = WM_APP + 9;

/// Asks again for the pass while the window is busy: "CPLX".
pub(crate) const RETRY_TIMER_ID: usize = 0x4350_4C58;

/// How long a busy window is left before it is asked again.
const RETRY_MS: u32 = 200;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// No frame has been painted.
    BeforeFirstPaint,
    /// A paint has asked for the pass, which has not run.
    Asked,
    /// The pass has run, or the quit began first.
    Done,
}

thread_local! {
    static STAGE: Cell<Stage> = const { Cell::new(Stage::BeforeFirstPaint) };
}

/// Called after each paint of the main editor, outside the startup
/// restore: posts [`WM_APP_LOAD_LEXER_PLUGINS`] the first time, and is one
/// comparison after.
///
/// # Safety
///
/// `hwnd` is the main window; UI thread only.
pub(crate) unsafe fn after_paint(hwnd: HWND) {
    if STAGE.with(Cell::get) != Stage::BeforeFirstPaint {
        return;
    }
    STAGE.with(|stage| stage.set(Stage::Asked));
    // SAFETY: only enqueues a message for a window of this thread.
    if unsafe { PostMessageW(Some(hwnd), WM_APP_LOAD_LEXER_PLUGINS, WPARAM(0), LPARAM(0)) }.is_err()
    {
        // Nothing would run it; the next paint asks again.
        STAGE.with(|stage| stage.set(Stage::BeforeFirstPaint));
    }
}

/// Run the pass if a paint asked for it and the window is free now; ask
/// again on [`RETRY_TIMER_ID`] if it is not. The handler of
/// [`WM_APP_LOAD_LEXER_PLUGINS`] and of the timer.
///
/// # Safety
///
/// `hwnd` is the main window; UI thread only, with no `WindowState`
/// borrow held.
pub(crate) unsafe fn on_message(hwnd: HWND) {
    if STAGE.with(Cell::get) != Stage::Asked {
        // SAFETY: a timer of this thread's window, perhaps not set.
        let _ = unsafe { KillTimer(Some(hwnd), RETRY_TIMER_ID) };
        return;
    }
    if crate::quit_requested() || crate::quitting() {
        STAGE.with(|stage| stage.set(Stage::Done));
        // SAFETY: as above.
        let _ = unsafe { KillTimer(Some(hwnd), RETRY_TIMER_ID) };
        return;
    }
    // SAFETY: `hwnd` is the main window and no borrow is held, per this
    // function's contract.
    if !(unsafe { crate::instance::quiet(hwnd) } && crate::panes::host_may_act()) {
        // SAFETY: a timer of this thread's window.
        let _ = unsafe { SetTimer(Some(hwnd), RETRY_TIMER_ID, RETRY_MS, None) };
        return;
    }
    // SAFETY: as above.
    let _ = unsafe { KillTimer(Some(hwnd), RETRY_TIMER_ID) };
    STAGE.with(|stage| stage.set(Stage::Done));
    // SAFETY: `hwnd` is the main window, with no borrow held.
    unsafe { crate::load_plugins_where(hwnd, crate::PluginLoadScope::LexerPlugins) };
    // What showing the lexers queued (`NPPN_EXTERNALLEXERBUFFER`,
    // `NPPN_LANGCHANGED`), now rather than at whatever wake comes next.
    if !crate::quit_requested() && !crate::quitting() {
        // SAFETY: the UI thread that owns `hwnd`, with no borrow held.
        unsafe { crate::fire_queued_notifications(hwnd) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without whitespace, so rustfmt's layout cannot move a match.
    fn squashed(text: &str) -> String {
        text.chars().filter(|c| !c.is_whitespace()).collect()
    }

    #[test]
    fn the_pass_runs_only_once_the_window_is_free() {
        let module = squashed(include_str!("lexer_plugins.rs"));
        let module = &module[..module.find("#[cfg(test)]").unwrap()];
        let body = &module[module.find("pub(crate)unsafefnon_message(").unwrap()..];
        let free = body
            .find("crate::instance::quiet(hwnd)}&&crate::panes::host_may_act())")
            .expect("the pass no longer asks whether the window is free");
        let retry = body
            .find("SetTimer(Some(hwnd),RETRY_TIMER_ID,RETRY_MS,None)")
            .expect("a busy window is no longer asked again");
        let pass = body
            .find("crate::load_plugins_where(hwnd,crate::PluginLoadScope::LexerPlugins)")
            .expect("the pass is no longer run");
        let delivered = body
            .find("unsafe{crate::fire_queued_notifications(hwnd)};")
            .expect("what the pass queued is no longer delivered after it");
        assert!(pass < delivered);
        let quit = body
            .find("crate::quit_requested()||crate::quitting()")
            .unwrap();
        assert!(quit < free && free < retry && retry < pass);
        assert!(
            body.starts_with(
                "pub(crate)unsafefnon_message(hwnd:HWND){ifSTAGE.with(Cell::get)!=Stage::Asked{"
            ),
            "the pass runs only once a paint has asked for it, and once"
        );
    }

    #[test]
    fn the_first_paint_outside_the_startup_restore_asks() {
        let lib = squashed(include_str!("lib.rs"));
        assert_eq!(
            lib.matches("lexer_plugins::after_paint(hwnd)").count(),
            1,
            "one place asks"
        );
        assert!(lib.contains(
            "if!STARTUP_RESTORE.with(std::cell::Cell::get)&&!quit_requested(){lexer_plugins::after_paint(hwnd);}"
        ));
        let paint = lib.find("lexer_plugins::after_paint(hwnd)").unwrap();
        let arm = lib[..paint].rfind("SCN_PAINTED").unwrap();
        assert!(
            !lib[arm..paint].contains("elseifnmhdr.code=="),
            "asked from the main editor's paint"
        );
        assert!(lib.contains(
            "lexer_plugins::WM_APP_LOAD_LEXER_PLUGINS=>{lexer_plugins::on_message(hwnd);LRESULT(0)}"
        ));
        let timer = lib
            .find("ifwparam.0==lexer_plugins::RETRY_TIMER_ID{")
            .expect("the retry timer is not answered");
        let arm = &lib[timer..timer + 200];
        assert!(
            arm.contains("lexer_plugins::on_message(hwnd);returnLRESULT(0);}"),
            "the retry timer runs the pass's check: {arm}"
        );
    }

    #[test]
    fn the_paint_asks_once() {
        use windows::Win32::UI::WindowsAndMessaging::{PeekMessageW, MSG, PM_REMOVE};
        let posted = || {
            let mut msg = MSG::default();
            let mut n = 0;
            // SAFETY: `msg` is live; this thread's own queue.
            while unsafe {
                PeekMessageW(
                    &raw mut msg,
                    None,
                    WM_APP_LOAD_LEXER_PLUGINS,
                    WM_APP_LOAD_LEXER_PLUGINS,
                    PM_REMOVE,
                )
            }
            .as_bool()
            {
                n += 1;
            }
            n
        };
        STAGE.with(|stage| stage.set(Stage::BeforeFirstPaint));
        let _ = posted();
        // A null window posts to this thread's queue.
        // SAFETY: this thread; the null window touches no window.
        unsafe { after_paint(HWND::default()) };
        assert!(STAGE.with(Cell::get) == Stage::Asked);
        // SAFETY: as above.
        unsafe { after_paint(HWND::default()) };
        assert_eq!(posted(), 1, "a paint after the first asks nothing");
        // Not asked: the message does nothing, and nothing is loaded.
        STAGE.with(|stage| stage.set(Stage::Done));
        // SAFETY: as above; with the stage done it only kills a timer.
        unsafe { on_message(HWND::default()) };
        assert!(STAGE.with(Cell::get) == Stage::Done);
    }
}
