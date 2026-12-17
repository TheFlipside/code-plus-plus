//! Passing Scintilla's notifications on to plugins, on Win32.
//!
//! The shared engine is `codepp_plugin_host::sci_relay`. It needs one
//! thing from a backend: whether the host is *free* when a notification
//! arrives — whether a plugin's `NPPM_*`, sent from its handler, may take
//! the window's state. On this backend that is not something the type
//! system knows: [`state_from_hwnd`](crate::state_from_hwnd) hands out a
//! `&mut WindowState` from a raw pointer, and Scintilla notifies its
//! parent synchronously from inside whatever caused the notification,
//! which is often a host command that has the state borrowed (Edit →
//! Undo, a Replace All, a save's save point).
//!
//! # How "free" is known
//!
//! Every borrow of the state is made by `state_from_hwnd`, which counts
//! them ([`note_borrow`]). A point where no borrow is live is
//! *certified*: the count at that moment is remembered. The host is free
//! for as long as the count has not moved since ([`is_free`]): no borrow
//! was live then, and none has been made.
//!
//! Three places certify:
//!
//! * **The top-level message loop**, before it hands a message on and
//!   after ([`certify_top_level`]). Nothing of the host's is on the stack
//!   there but the loop itself.
//! * **`main_wnd_proc` on its way out**, if the host was free when the
//!   procedure was entered ([`MainFrame`]): every borrow made since is in
//!   a frame that has returned.
//! * **A call into plugin code** made from such a frame, at a place the
//!   host calls plugins with no borrow of its own ([`claim_borrow_free`]).
//!
//! Anything else reads as not free, and a notification that arrives then
//! is queued, not lost: the queue is delivered as the outermost free
//! frame of `main_wnd_proc` returns, or by the loop. So a mistake in
//! this bookkeeping in the cautious direction costs a delay, and the
//! other direction needs a certification where a borrow is live, which
//! is what the three places are chosen to exclude.

use std::cell::Cell;

use codepp_plugin_host::ffi::SCNotification;
use codepp_plugin_host::sci_relay;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{GetClassLongPtrW, GetClassNameW, GCW_ATOM};

thread_local! {
    /// How many times the window's state has been borrowed on this
    /// thread.
    static BORROWS: Cell<u64> = const { Cell::new(0) };
    /// [`BORROWS`] as it stood at the last point known to have no borrow
    /// live. Starts at a value the count never reaches.
    static CERTIFIED: Cell<u64> = const { Cell::new(u64::MAX) };
    /// Whether the host was free as the innermost `main_wnd_proc` frame
    /// on the stack was entered. False outside any.
    static FRAME_FREE: Cell<bool> = const { Cell::new(false) };
    /// The atom of Scintilla's window class, once [`is_scintilla`] has
    /// seen a window of it; 0 until then, which is no class's atom.
    static SCINTILLA_ATOM: Cell<usize> = const { Cell::new(0) };
}

/// Count a borrow of the window's state. Called by `state_from_hwnd` for
/// every reference it hands out, and by `PluginCallGuard::enter`, which
/// is armed by code that holds one.
pub(crate) fn note_borrow() {
    BORROWS.with(|b| b.set(b.get().wrapping_add(1)));
}

/// Whether no borrow of the window's state is live on this thread, as
/// far as the certifications say. False is the answer in doubt.
pub(crate) fn is_free() -> bool {
    CERTIFIED.with(Cell::get) == BORROWS.with(Cell::get)
}

/// Whether the host was free as the `main_wnd_proc` frame on the stack was
/// entered, and no guarded plugin call holds the state: what is done from
/// here, with every borrow of this frame's own ended, may take it.
pub(crate) fn frame_is_free() -> bool {
    FRAME_FREE.with(Cell::get)
        && !crate::PLUGIN_CALL_ACTIVE.load(std::sync::atomic::Ordering::Acquire)
}

fn certify() {
    CERTIFIED.with(|c| c.set(BORROWS.with(Cell::get)));
}

/// Certify from the top-level message loop, which holds no borrow where
/// it calls this, and deliver whatever notifications waited for it.
pub(crate) fn certify_top_level() {
    certify();
    flush_if_free(true);
}

/// Deliver the queued notifications if the host is free and still
/// running. `free` is the caller's knowledge of it.
fn flush_if_free(free: bool) {
    if !free
        || !sci_relay::has_queued()
        || crate::quitting()
        || crate::PLUGIN_CALL_ACTIVE.load(std::sync::atomic::Ordering::Acquire)
    {
        return;
    }
    // The handlers run with the host free, so what they raise in turn
    // is delivered at once.
    certify();
    sci_relay::flush();
    certify();
}

/// Deliver the Scintilla notifications that waited, from a place where
/// the host is about to deliver its own queued `NPPN_*` with no borrow
/// live: what Scintilla raised during the work now ending comes first,
/// as it did in time. A save's `SCN_SAVEPOINTREACHED` so reaches plugins
/// before its `NPPN_FILESAVED`, as in Notepad++.
///
/// Not once the quit has begun: what still waits then is dropped. The
/// quit runs from the top-level loop, which delivers what waited after
/// every message, so that is only what a delivery left behind at its
/// budget.
pub(crate) fn flush_before_delivery() {
    flush_if_free(FRAME_FREE.with(Cell::get));
}

/// One `main_wnd_proc` frame. Made first in the procedure, so that it is
/// dropped last, when every borrow the frame made is gone.
#[must_use = "the frame lasts only as long as the guard; bind it to a named variable"]
pub(crate) struct MainFrame {
    outer_free: bool,
}

impl MainFrame {
    pub(crate) fn enter() -> Self {
        let free = is_free();
        Self {
            outer_free: FRAME_FREE.with(|f| f.replace(free)),
        }
    }
}

impl Drop for MainFrame {
    fn drop(&mut self) {
        if FRAME_FREE.with(Cell::get) {
            // Free on the way in, and every borrow made since is in a
            // frame that has returned.
            certify();
            // Not while unwinding: a panic is on its way to the
            // procedure's boundary, and plugin code is not run under it.
            flush_if_free(!std::thread::panicking());
        }
        FRAME_FREE.with(|f| f.set(self.outer_free));
    }
}

/// Say that the host holds no borrow of the window's state here, right
/// before it calls plugin code: a notification delivery, a plugin's menu
/// command, a load.
///
/// From here on the host counts as free, provided the `main_wnd_proc`
/// frame this is called in was entered free; so a notification the
/// plugin's own `SCI_*` message raises is delivered inside that message,
/// as in Notepad++. A frame typically borrows the state to read what it
/// needs, lets go, and then calls the plugin: this is what says it let
/// go. Called anywhere else it changes nothing, and such a notification
/// waits in the queue.
///
/// Nothing is undone as the plugin's code returns. A `main_wnd_proc`
/// frame the plugin's own messages entered was entered free, and
/// certifies again on its way out; a borrow made outside one leaves the
/// host reading as busy, which is the cautious direction, until this
/// frame ends.
///
/// The claim is the one these call sites already make for the plugin's
/// `NPPM_*` messages, which take the state: that the host holds no borrow
/// there.
pub(crate) fn claim_borrow_free() {
    if FRAME_FREE.with(Cell::get) {
        certify();
    }
}

/// Pass one notification that reached `main_wnd_proc` as `WM_NOTIFY` on
/// to the loaded plugins: at once if the host is free, and through the
/// queue if not. Called before the host acts on the notification itself,
/// as Notepad++ tells its plugins first.
///
/// Every notification in Scintilla's block is passed on, whichever
/// Scintilla control of the main window sent it: the editor, or one a
/// plugin asked for there (`NPPM_CREATESCINTILLAHANDLE` with no parent),
/// as in Notepad++.
///
/// Only from a Scintilla control, though. Anything can send the main
/// window a `WM_NOTIFY` with a code in Scintilla's block, behind an
/// `NMHDR` and nothing more, and the engine reads a whole
/// `SCNotification`. So the sender's window class is looked at first
/// ([`is_scintilla`]); Notepad++ passes the pointer on unread. That
/// catches a mistake, not a plugin that names a Scintilla control as
/// the sender of a structure it made up (DESIGN.md §6.5).
///
/// # Safety
///
/// `notification` points at least at the `NMHDR` of a `WM_NOTIFY`, valid
/// for the call, and at a whole `SCNotification` when a Scintilla
/// control sent it. `main` is the main window.
pub(crate) unsafe fn relay(main: HWND, notification: *const SCNotification) {
    if !sci_relay::is_active() || crate::quitting() {
        return;
    }
    // SAFETY: the header is the structure's first field, and readable
    // by the contract.
    let sender = HWND(unsafe { (*notification).nmhdr.hwnd_from });
    if !is_scintilla(sender) {
        return;
    }
    // Free when this frame was entered free, since the `WM_NOTIFY` arm
    // calls this before it takes the state, and no guarded plugin call
    // holds it.
    let free = frame_is_free();
    // A handler may run a message loop. What the workers bring would land
    // in it, and a load that lands can take the document that is raising
    // this off the view (`document_is_notifying`).
    // SAFETY: as above.
    let code = unsafe { (*notification).nmhdr.code };
    let freeze = sci_relay::is_documents(code).then(|| crate::DrainFreeze::new(main));
    // SAFETY: the caller's contract is the engine's.
    unsafe { sci_relay::relay(notification, None, free) };
    drop(freeze);
    // What a handler asked for inside the document's notification waited
    // for it to end.
    crate::plugin_command::post_deferred();
}

/// Whether `hwnd` is a window of Scintilla's class.
///
/// Asked for every notification passed on while a plugin is loaded, a
/// handful for each keystroke, so by the class's atom: reading a
/// window's class atom took about 0.4 µs where asking its class name
/// took 12 µs (timed from a script). The name is asked only of a
/// window whose atom is not the remembered one: once for Scintilla,
/// whose atom is remembered from then on, and each time for a window of
/// another class, which sends a code in Scintilla's block only by
/// mistake. A class's atom is its name's, so the same atom is the same
/// name.
fn is_scintilla(hwnd: HWND) -> bool {
    /// The class Scintilla's Win32 backend registers.
    const CLASS: &[u16] = &[
        b'S' as u16,
        b'c' as u16,
        b'i' as u16,
        b'n' as u16,
        b't' as u16,
        b'i' as u16,
        b'l' as u16,
        b'l' as u16,
        b'a' as u16,
    ];
    // SAFETY: a query on a handle; one that names no window gives 0.
    let atom = unsafe { GetClassLongPtrW(hwnd, GCW_ATOM) } & 0xFFFF;
    if atom == 0 {
        return false;
    }
    if atom == SCINTILLA_ATOM.with(Cell::get) {
        return true;
    }
    let mut name = [0u16; 16];
    // SAFETY: `name` is a live buffer of the length the slice says; a
    // handle that names no window gives 0.
    let len = unsafe { GetClassNameW(hwnd, &mut name) };
    let is = usize::try_from(len).is_ok_and(|len| name.get(..len) == Some(CLASS));
    if is {
        SCINTILLA_ATOM.with(|a| a.set(atom));
    }
    is
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh() {
        BORROWS.with(|b| b.set(0));
        CERTIFIED.with(|c| c.set(u64::MAX));
        FRAME_FREE.with(|f| f.set(false));
    }

    #[test]
    fn nothing_is_free_until_something_certifies() {
        fresh();
        assert!(!is_free());
        certify();
        assert!(is_free());
        note_borrow();
        assert!(!is_free(), "a borrow since the certification left it free");
    }

    #[test]
    fn a_frame_entered_free_is_free_again_on_its_way_out() {
        fresh();
        certify();
        {
            let _frame = MainFrame::enter();
            assert!(FRAME_FREE.with(Cell::get));
            note_borrow();
            assert!(!is_free());
        }
        assert!(is_free());
        assert!(!FRAME_FREE.with(Cell::get));
    }

    #[test]
    fn a_frame_entered_under_a_borrow_certifies_nothing() {
        fresh();
        certify();
        let _outer = MainFrame::enter();
        // The outer frame borrows, and sends the window a message.
        note_borrow();
        {
            let _inner = MainFrame::enter();
            assert!(!FRAME_FREE.with(Cell::get));
            // A plugin call made from here claims nothing.
            claim_borrow_free();
            assert!(!is_free());
        }
        assert!(
            !is_free(),
            "a nested frame's end certified over a live borrow"
        );
        // The outer frame is still the free one.
        assert!(FRAME_FREE.with(Cell::get));
    }

    #[test]
    fn a_plugin_call_from_a_free_frame_is_free_and_leaves_the_frame_free() {
        fresh();
        certify();
        let _frame = MainFrame::enter();
        // The frame borrowed, and let go, before it calls the plugin.
        note_borrow();
        assert!(!is_free());
        claim_borrow_free();
        assert!(is_free());
        // The plugin sends `NPPM_*`: a nested frame that borrows.
        {
            let _nested = MainFrame::enter();
            assert!(FRAME_FREE.with(Cell::get));
            note_borrow();
            assert!(!is_free());
        }
        assert!(is_free(), "the plugin's own message left the host busy");
    }

    #[test]
    fn a_plugin_call_outside_any_frame_claims_nothing() {
        fresh();
        note_borrow();
        claim_borrow_free();
        assert!(!is_free());
        // Nor under a frame that was entered with a borrow live.
        certify();
        note_borrow();
        let _frame = MainFrame::enter();
        claim_borrow_free();
        assert!(!is_free());
    }

    thread_local! {
        static TOLD: Cell<usize> = const { Cell::new(0) };
    }

    unsafe extern "C" fn count_it(_: *const SCNotification) {
        TOLD.with(|t| t.set(t.get() + 1));
    }

    /// A notification that waited is delivered as a free frame ends, and
    /// not by one a panic is unwinding through: plugin code is not run
    /// under a panic on its way to the procedure's boundary.
    #[test]
    fn a_free_frame_delivers_what_waited_on_its_way_out_unless_it_unwinds() {
        fresh();
        sci_relay::add_test_targets(&[count_it]);
        let waiting = SCNotification {
            nmhdr: codepp_plugin_host::ffi::SciNotifyHeader {
                hwnd_from: std::ptr::null_mut(),
                id_from: 0,
                code: sci_relay::SCN_UPDATEUI,
            },
            ..SCNotification::default()
        };
        let queue_one = || {
            // SAFETY: a whole `SCNotification`, live for the call.
            let relayed = unsafe { sci_relay::relay(&raw const waiting, None, false) };
            assert_eq!(relayed, sci_relay::Relayed::Queued);
        };
        certify();

        queue_one();
        let caught = std::panic::catch_unwind(|| {
            let _frame = MainFrame::enter();
            panic!("in a free frame");
        });
        assert!(caught.is_err());
        assert_eq!(
            TOLD.with(Cell::get),
            0,
            "a plugin was told during an unwind"
        );
        assert!(sci_relay::has_queued());

        // A frame entered under a borrow leaves it waiting too.
        note_borrow();
        drop(MainFrame::enter());
        assert_eq!(TOLD.with(Cell::get), 0);

        certify();
        drop(MainFrame::enter());
        assert_eq!(TOLD.with(Cell::get), 1);
        assert!(!sci_relay::has_queued());
    }

    #[test]
    fn an_unwinding_frame_still_puts_the_outer_frame_back() {
        fresh();
        certify();
        let _outer = MainFrame::enter();
        note_borrow();
        let caught = std::panic::catch_unwind(|| {
            let _inner = MainFrame::enter();
            panic!("in a nested frame");
        });
        assert!(caught.is_err());
        assert!(FRAME_FREE.with(Cell::get));
    }
}
