//! The mouse in the user's two editor views, where Preferences → Editing 1
//! has a say before Scintilla ([`install`]):
//!
//! * a right click in the text leaves the caret and the selection where they
//!   are, if the user wants that. Scintilla would move the caret on the press
//!   already; the context menu comes from the release, so it opens as usual;
//! * the wheel goes to the control of Code++'s under the pointer. Windows does that by
//!   itself while "Scroll inactive windows when hovering over them" is on, and
//!   otherwise gives it to the window with the keyboard. "Disable advanced
//!   scrolling feature due to touchpad issue" leaves it to Windows.

use std::cell::Cell;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowThreadProcessId, SendMessageW, WindowFromPoint, WM_MOUSEHWHEEL, WM_MOUSEWHEEL,
    WM_NCDESTROY, WM_RBUTTONDOWN,
};

use codepp_editor::EditorHandle;

/// The subclass's id on an editor view.
const SUBCLASS_ID: usize = 0x4350_5649;

thread_local! {
    /// Whether a turn of the wheel is being handed on. The Document Map hands
    /// it back to the editor, which then has to keep it.
    static HANDING_ON: Cell<bool> = const { Cell::new(false) };
}

/// Give `editor`, one of the user's views, this handling of the mouse.
pub(crate) fn install(editor: &EditorHandle) {
    // SAFETY: a live control of this thread. The subclass removes itself as
    // the control is destroyed.
    let installed =
        unsafe { SetWindowSubclass(HWND(editor.hwnd()), Some(subclass_proc), SUBCLASS_ID, 0) };
    if !installed.as_bool() {
        tracing::warn!("the editor's mouse handling could not be installed");
    }
}

unsafe extern "system" fn subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    let ours = || match msg {
        WM_RBUTTONDOWN => right_press(hwnd, lparam),
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => hand_on(hwnd, msg, wparam, lparam),
        _ => None,
    };
    let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(ours));
    if let Some(answer) = answer.ok().flatten() {
        return answer;
    }
    // SAFETY: the arguments Windows gave this procedure.
    unsafe {
        if msg == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(hwnd, Some(subclass_proc), id);
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

/// The two halves of a point, as mouse messages have it.
fn point_of(lparam: LPARAM) -> POINT {
    let half = |bits: isize| i32::from(bits as u16 as i16);
    POINT {
        x: half(lparam.0),
        y: half(lparam.0 >> 16),
    }
}

/// Answer a right press that is to change nothing: the view gets the
/// keyboard, as with any other. `None` leaves it to Scintilla.
fn right_press(hwnd: HWND, lparam: LPARAM) -> Option<LRESULT> {
    // SAFETY: the live control this message is for, on its thread.
    unsafe {
        let editor = crate::capture_editor(hwnd).ok()?;
        if !editor.right_click_keeps_selection(point_of(lparam).x) {
            return None;
        }
        if GetFocus() != hwnd {
            let _ = SetFocus(Some(hwnd));
        }
    }
    Some(LRESULT(0))
}

/// Give a turn of the wheel to the window under the pointer.
fn hand_on(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    // SAFETY: a plain query.
    let under = unsafe { WindowFromPoint(point_of(lparam)) };
    hand_to(under, hwnd, msg, wparam, lparam)
}

/// Give a turn of the wheel that came to `hwnd` to `target`, if that is
/// another control of Code++'s. `None` leaves it to Scintilla.
///
/// Not to a plugin's window: one that posts the wheel on to the editor would
/// get it back, again and again. Nor to another program's, or one a
/// touchpad's driver puts under the pointer while two fingers scroll.
fn hand_to(target: HWND, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    let off = codepp_editor::editing::options().disable_advanced_scrolling;
    if off || HANDING_ON.get() || target == hwnd || !crate::dark_chrome::is_host_control(target) {
        return None;
    }
    // SAFETY: a plain query.
    if unsafe { GetWindowThreadProcessId(target, None) != GetCurrentThreadId() } {
        return None;
    }
    let _reset = Reset;
    HANDING_ON.set(true);
    // SAFETY: a window of this thread, and the message as Windows gave it.
    Some(unsafe { SendMessageW(target, msg, Some(wparam), Some(lparam)) })
}

/// Clears [`HANDING_ON`] when dropped.
struct Reset;

impl Drop for Reset {
    fn drop(&mut self) {
        HANDING_ON.set(false);
    }
}

#[cfg(test)]
mod tests {
    //! Against real Scintilla controls: what the checkboxes set in one
    //! (`codepp_editor::editing::apply`, which every backend calls), and what
    //! the mouse does in one.

    use codepp_core::preferences::EditingConfig;
    use codepp_editor::editing::apply;
    use codepp_scintilla_sys::{
        SCI_GETANCHOR, SCI_GETCURRENTPOS, SCI_GETDRAGDROPENABLED, SCI_GETELEMENTCOLOUR,
        SCI_GETELEMENTISSET, SCI_GETENDATLASTLINE, SCI_GETFIRSTVISIBLELINE, SCI_GETFONTQUALITY,
        SCI_GETVIRTUALSPACEOPTIONS, SCI_LINESCROLL, SCI_POINTXFROMPOSITION, SCI_POINTYFROMPOSITION,
        SCI_SETDOCPOINTER, SCI_SETMARGINWIDTHN, SCI_SETSEL, SCI_STYLECLEARALL,
    };

    use super::*;
    use crate::view_position_tests::scintilla;

    /// Each setting reaches the view, is taken back, and outlasts a style
    /// reset and a document swap.
    #[test]
    fn the_checkboxes_set_the_view() {
        let control = scintilla(400, 300, b"text");
        let view = &control.editor;
        let read = || {
            let ask = |msg, element| view.send(msg, element, 0);
            (
                ask(SCI_GETFONTQUALITY, 0),
                ask(SCI_GETVIRTUALSPACEOPTIONS, 0),
                ask(SCI_GETENDATLASTLINE, 0),
                ask(SCI_GETDRAGDROPENABLED, 0),
                [10, 12, 16].map(|element| {
                    (ask(SCI_GETELEMENTISSET, element) != 0)
                        .then(|| ask(SCI_GETELEMENTCOLOUR, element) as u32)
                }),
            )
        };
        let defaults = EditingConfig::default();
        let mut flipped = defaults;
        flipped.set_checks(defaults.checks().map(|on| !on));
        let as_set = (0, 1, 0, 1, [None; 3]);
        let as_flipped = (3, 7, 1, 0, [Some(0xFF12_3456); 3]);

        apply(view, defaults, 0x12_3456);
        assert_eq!(read(), as_set);
        apply(view, flipped, 0x12_3456);
        assert_eq!(read(), as_flipped);
        view.send(SCI_STYLECLEARALL, 0, 0);
        view.send(SCI_SETDOCPOINTER, 0, 0);
        assert_eq!(read(), as_flipped);
        apply(view, defaults, 0x12_3456);
        assert_eq!(read(), as_set);
    }

    /// The view scrolls on until the last line is at its top, unless it is
    /// to end with the text.
    #[test]
    fn the_view_scrolls_beyond_the_last_line() {
        let text = "line\n".repeat(99) + "line";
        let control = scintilla(400, 300, text.as_bytes());
        let view = &control.editor;
        let mut editing = EditingConfig::default();
        let mut top = |beyond| {
            editing.scroll_beyond_last_line = beyond;
            apply(view, editing, 0);
            view.send(SCI_LINESCROLL, 0, 1000);
            view.send(SCI_GETFIRSTVISIBLELINE, 0, 0)
        };
        assert_eq!(top(true), 99);
        let end = top(false);
        assert!((50..99).contains(&end), "{end}");
        assert_eq!(top(true), 99);
    }

    /// A right press in the text moves the caret there, or changes nothing if
    /// that is wanted, with a selection or without; one in the margin moves
    /// it either way.
    #[test]
    fn a_right_press_moves_the_caret_unless_it_is_to_stay() {
        let control = scintilla(400, 300, b"one two three\nfour five six");
        let view = &control.editor;
        crate::configure_editor_view(view);
        view.send(SCI_SETMARGINWIDTHN, 0, 40);
        let press = |anchor: usize, caret, x: isize, y: isize| {
            view.send(SCI_SETSEL, anchor, caret);
            let at = LPARAM((x & 0xFFFF) | (y << 16));
            // SAFETY: the live control of this thread.
            unsafe { SendMessageW(control.hwnd(), WM_RBUTTONDOWN, None, Some(at)) };
            let ask = |msg| view.send(msg, 0, 0);
            (ask(SCI_GETANCHOR), ask(SCI_GETCURRENTPOS))
        };
        let point = |pos| {
            let ask = |msg| view.send(msg, 0, pos) + 1;
            (ask(SCI_POINTXFROMPOSITION), ask(SCI_POINTYFROMPOSITION))
        };
        let ((x, y), (_, below)) = (point(8), point(18));
        for (keeps, selected, caret) in [
            (false, (8, 8), (8, 8)),
            (true, (0, 3), (2, 2)),
            (false, (8, 8), (8, 8)),
        ] {
            let editing = EditingConfig {
                right_click_keeps_selection: keeps,
                ..EditingConfig::default()
            };
            apply(view, editing, 0);
            assert_eq!(press(0, 3, x, y), selected, "{keeps}");
            assert_eq!(press(2, 2, x, y), caret, "{keeps}");
            assert_eq!(press(0, 3, 5, below), (14, 14), "the margin, {keeps}");
            assert_eq!(press(4, 9, x, y), (4, 9), "in the selection, {keeps}");
        }
    }

    thread_local! {
        static WAS_HANDING_ON: Cell<bool> = const { Cell::new(false) };
    }

    /// Notes whether the wheel arrives as one handed on.
    unsafe extern "system" fn watch(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _: usize,
        _: usize,
    ) -> LRESULT {
        if msg == WM_MOUSEWHEEL {
            WAS_HANDING_ON.set(HANDING_ON.get());
        }
        // SAFETY: the arguments this procedure was given.
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }

    /// The wheel goes to another control of the host's, which scrolls and
    /// cannot send it round again; and stays with the view where the user
    /// wants that, and for any other window.
    #[test]
    fn the_wheel_goes_to_another_of_the_hosts_controls() {
        let text = "line\n".repeat(200);
        let (from, to) = (
            scintilla(400, 300, text.as_bytes()),
            scintilla(400, 300, text.as_bytes()),
        );
        let hand = |target| {
            // Three notches down.
            let turn = WPARAM(((-360_i16) as u16 as usize) << 16);
            hand_to(target, from.hwnd(), WM_MOUSEWHEEL, turn, LPARAM(0)).is_some()
        };
        let tops = || [&from, &to].map(|c| c.editor.send(SCI_GETFIRSTVISIBLELINE, 0, 0));
        assert!(!hand(to.hwnd()), "not one the host has recorded");
        for control in [&from, &to] {
            let kind = crate::dark_chrome::Kind::Themed;
            crate::dark_chrome::register(control.hwnd(), kind);
        }
        // SAFETY: a live control of this thread.
        assert!(unsafe { SetWindowSubclass(to.hwnd(), Some(watch), 1, 0) }.as_bool());
        assert!(!hand(from.hwnd()), "the view itself");
        assert!(!hand(HWND::default()));
        assert_eq!(tops(), [0, 0]);
        assert!(hand(to.hwnd()));
        assert!(WAS_HANDING_ON.get() && !HANDING_ON.get());
        let [stayed, scrolled] = tops();
        assert!(stayed == 0 && scrolled > 0, "{:?}", tops());

        HANDING_ON.set(true);
        assert!(!hand(to.hwnd()), "handed on already");
        HANDING_ON.set(false);
        let editing = EditingConfig {
            disable_advanced_scrolling: true,
            ..EditingConfig::default()
        };
        apply(&from.editor, editing, 0);
        assert!(!hand(to.hwnd()), "the user wants it left");
        assert_eq!(tops(), [0, scrolled]);
        assert_eq!(point_of(LPARAM(0xFFFE_FFFD)), POINT { x: -3, y: -2 });
    }
}
