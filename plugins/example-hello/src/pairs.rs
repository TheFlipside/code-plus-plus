//! "Close Brackets While Typing": what a plugin does from one of
//! Scintilla's own notifications.
//!
//! The host passes every `SCN_*` notification of the editor on to
//! `beNotified`, as Notepad++ does, and answers the plugin's `SCI_*` and
//! `NPPM_*` from inside it (DESIGN.md §7.4). `SCN_CHARADDED` is the one
//! auto-completion and bracket plugins are written against: it arrives
//! after each character the user types, with the character in `ch`. This
//! command, off until the user ticks it, answers an opening bracket or
//! quote with its closing one, and leaves the caret between the two.
//!
//! It is a sketch of the mechanism, not a finished feature. It does not
//! type over a closing character that is already there, so `f("x")`
//! typed in full ends with one of each too many; the closing character
//! is an undo step of its own; and with several carets it does nothing,
//! since a Scintilla set to type at all of them (Code++ does not set its so)
//! sends one `SCN_CHARADDED` for them all.

use codepp_plugin_sdk::{self as sdk, SCNotification};
use std::sync::atomic::{AtomicBool, Ordering};

/// `SCI_GETCURRENTPOS`: the caret's position.
const SCI_GETCURRENTPOS: u32 = 2008;
/// `SCI_INSERTTEXT(pos, text)`: insert a NUL-terminated string at `pos`.
/// Text inserted at the caret leaves the caret before it.
const SCI_INSERTTEXT: u32 = 2003;
/// `SCI_GETSELECTIONS`: how many selections there are, carets included.
const SCI_GETSELECTIONS: u32 = 2570;
/// `SC_CHARACTERSOURCE_TENTATIVE_INPUT`: `characterSource` of a
/// character an input method is still composing.
const SC_CHARACTERSOURCE_TENTATIVE_INPUT: i32 = 1;

/// Whether the user ticked the command.
static CLOSE_BRACKETS: AtomicBool = AtomicBool::new(false);

/// The menu command: turn bracket closing on or off, and tick the item to
/// match.
pub(crate) fn toggle() {
    let on = !CLOSE_BRACKETS.load(Ordering::Relaxed);
    CLOSE_BRACKETS.store(on, Ordering::Relaxed);
    crate::imp::set_item_check(crate::imp::CMD_CLOSE_BRACKETS, on);
    sdk::set_status(if on {
        "Example Hello: an opening bracket or quote is closed as it is typed"
    } else {
        "Example Hello: brackets are left as typed"
    });
}

/// `SCN_CHARADDED`: close the bracket just typed, if the user asked and
/// the notification is the editor's.
///
/// The check of `hwndFrom` is not optional. The host passes on the
/// notifications of every Scintilla it is the parent of, and on Windows
/// that includes one a plugin asked for with no parent of its own
/// (`NPPM_CREATESCINTILLAHANDLE`), as in Notepad++.
///
/// Nor is the check of `characterSource`: Scintilla also sends
/// `SCN_CHARADDED` for a character an input method is still composing,
/// which it takes back and replaces as the composition goes on.
pub(crate) fn char_added(notification: &SCNotification) {
    if !CLOSE_BRACKETS.load(Ordering::Relaxed) {
        return;
    }
    let sci = sdk::active_scintilla();
    if sci.is_null() || notification.nmhdr.hwnd_from != sci {
        return;
    }
    let Some(closing) = closing_wanted(notification) else {
        return;
    };
    // SAFETY: `sci` is the host's Scintilla handle; `closing` is a static
    // NUL-terminated string, which `SCI_INSERTTEXT` does not keep.
    unsafe {
        // One notification for every caret's character, where Scintilla
        // types at all of them (`SCI_SETADDITIONALSELECTIONTYPING`):
        // closing the main caret's alone would leave the rest unbalanced.
        if sdk::SendMessageW(sci, SCI_GETSELECTIONS, 0, 0) != 1 {
            return;
        }
        let caret = sdk::SendMessageW(sci, SCI_GETCURRENTPOS, 0, 0);
        let Ok(caret) = usize::try_from(caret) else {
            return;
        };
        sdk::SendMessageW(sci, SCI_INSERTTEXT, caret, closing.as_ptr() as isize);
    }
}

/// What closes the character an `SCN_CHARADDED` reports, or `None` for
/// one that opens nothing and for one an input method is still
/// composing.
fn closing_wanted(notification: &SCNotification) -> Option<&'static core::ffi::CStr> {
    if notification.character_source == SC_CHARACTERSOURCE_TENTATIVE_INPUT {
        return None;
    }
    closing_for(notification.ch)
}

/// What closes the character `ch`, as `SCN_CHARADDED` carries it: a
/// NUL-terminated string, or `None` for a character that opens nothing.
fn closing_for(ch: i32) -> Option<&'static core::ffi::CStr> {
    Some(match u8::try_from(ch).ok()? {
        b'(' => c")",
        b'[' => c"]",
        b'{' => c"}",
        b'"' => c"\"",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::{closing_for, closing_wanted, SC_CHARACTERSOURCE_TENTATIVE_INPUT};
    use codepp_plugin_sdk::SCNotification;

    /// A character an input method is still composing is not closed: the
    /// composition takes it back and types another.
    #[test]
    fn a_character_still_being_composed_is_not_closed() {
        let mut typed = SCNotification {
            ch: i32::from(b'('),
            ..SCNotification::default()
        };
        assert_eq!(closing_wanted(&typed), Some(c")"));
        typed.character_source = SC_CHARACTERSOURCE_TENTATIVE_INPUT;
        assert_eq!(closing_wanted(&typed), None);
        // An input method's finished character (2) is typed text.
        for source in [0, 2] {
            typed.character_source = source;
            assert_eq!(closing_wanted(&typed), Some(c")"), "{source}");
        }
    }

    #[test]
    fn each_opening_character_has_its_closing_one() {
        assert_eq!(closing_for(i32::from(b'(')), Some(c")"));
        assert_eq!(closing_for(i32::from(b'[')), Some(c"]"));
        assert_eq!(closing_for(i32::from(b'{')), Some(c"}"));
        assert_eq!(closing_for(i32::from(b'"')), Some(c"\""));
    }

    #[test]
    fn nothing_else_is_closed() {
        for ch in [
            0,
            i32::from(b')'),
            i32::from(b'a'),
            0x28 + 0x100,
            -1,
            0x20AC,
        ] {
            assert_eq!(closing_for(ch), None, "{ch:#x}");
        }
    }
}
