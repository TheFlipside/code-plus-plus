//! What the checkboxes of Preferences → Editing 1 do to an editor view
//! ([`codepp_core::preferences::EDITING_CHECKS`]).
//!
//! Most are Scintilla's own and set once ([`apply`]). The rest changes what
//! a command, a click or the mouse wheel does, so the settings are kept here
//! for whatever carries those out ([`options`]).

use core::cell::Cell;

use codepp_core::preferences::EditingConfig;
use codepp_scintilla_sys::{
    sptr_t, uptr_t, SCI_ASSIGNCMDKEY, SCI_COPY, SCI_COPYALLOWLINE, SCI_CUT, SCI_CUTALLOWLINE,
    SCI_GETXOFFSET, SCI_POINTXFROMPOSITION, SCI_RESETELEMENTCOLOUR, SCI_SETDRAGDROPENABLED,
    SCI_SETELEMENTCOLOUR, SCI_SETENDATLASTLINE, SCI_SETFONTQUALITY, SCI_SETVIRTUALSPACEOPTIONS,
    SCK_DELETE, SCK_INSERT, SCMOD_CTRL, SCMOD_SHIFT, SCVS_NOWRAPLINESTART,
    SCVS_RECTANGULARSELECTION, SCVS_USERACCESSIBLE, SC_EFF_QUALITY_DEFAULT,
    SC_EFF_QUALITY_LCD_OPTIMIZED, SC_ELEMENT_SELECTION_ADDITIONAL_TEXT,
    SC_ELEMENT_SELECTION_INACTIVE_TEXT, SC_ELEMENT_SELECTION_TEXT,
};

use crate::EditorHandle;

thread_local! {
    /// What the editor views were last given. `None` until then: the
    /// defaults. Views are driven from the UI thread only.
    static OPTIONS: Cell<Option<EditingConfig>> = const { Cell::new(None) };
}

/// The settings the editor views have.
#[must_use]
pub fn options() -> EditingConfig {
    OPTIONS.get().unwrap_or_default()
}

/// Give `editor`, one of the user's two views, what the checkboxes ask for,
/// selected text in `selected_text` (`0xBBGGRR`) if it is to have one color.
/// View state, so it outlasts a change of document and of styles.
pub fn apply(editor: &EditorHandle, editing: EditingConfig, selected_text: u32) {
    OPTIONS.set(Some(editing));
    set_smooth_font(editor, editing.smooth_font);

    // A rectangle reaches past the ends of short lines whatever is set, as
    // in Notepad++.
    let past_the_end = if editing.virtual_space {
        SCVS_USERACCESSIBLE | SCVS_NOWRAPLINESTART
    } else {
        0
    };
    let space = SCVS_RECTANGULARSELECTION | past_the_end;
    editor.send(SCI_SETVIRTUALSPACEOPTIONS, space, 0);

    let end = uptr_t::from(!editing.scroll_beyond_last_line);
    editor.send(SCI_SETENDATLASTLINE, end, 0);
    let drag = uptr_t::from(!editing.disable_selection_drag);
    editor.send(SCI_SETDRAGDROPENABLED, drag, 0);

    for element in [
        SC_ELEMENT_SELECTION_TEXT,
        SC_ELEMENT_SELECTION_ADDITIONAL_TEXT,
        SC_ELEMENT_SELECTION_INACTIVE_TEXT,
    ] {
        let element = element as uptr_t;
        if editing.selected_text_color {
            let opaque = 0xFF00_0000 | selected_text;
            editor.send(SCI_SETELEMENTCOLOUR, element, opaque as sptr_t);
        } else {
            editor.send(SCI_RESETELEMENTCOLOUR, element, 0);
        }
    }

    // The keys are Scintilla's own, and never come by the host's commands.
    let (copy, cut) = copy_and_cut(editing);
    for (key, modifier, message) in [
        (usize::from(b'C'), SCMOD_CTRL, copy),
        (SCK_INSERT, SCMOD_CTRL, copy),
        (usize::from(b'X'), SCMOD_CTRL, cut),
        (SCK_DELETE, SCMOD_SHIFT, cut),
    ] {
        editor.send(SCI_ASSIGNCMDKEY, key | (modifier << 16), message as sptr_t);
    }
}

/// Draw `editor`'s text smoothed for an LCD screen, or as the system does by
/// default. GTK draws it as the desktop is set to either way.
pub fn set_smooth_font(editor: &EditorHandle, smooth: bool) {
    let quality = if smooth {
        SC_EFF_QUALITY_LCD_OPTIMIZED
    } else {
        SC_EFF_QUALITY_DEFAULT
    };
    editor.send(SCI_SETFONTQUALITY, quality as uptr_t, 0);
}

/// The messages that copy and cut.
fn copy_and_cut(editing: EditingConfig) -> (u32, u32) {
    if editing.copy_line {
        (SCI_COPYALLOWLINE, SCI_CUTALLOWLINE)
    } else {
        (SCI_COPY, SCI_CUT)
    }
}

impl EditorHandle {
    /// Copy what is selected, or with nothing selected the caret's line, if
    /// the user wants that. The host's Copy command, wherever it comes from.
    pub fn copy(&self) {
        self.send(copy_and_cut(options()).0, 0, 0);
    }

    /// Cut, as [`Self::copy`] copies.
    pub fn cut(&self) {
        self.send(copy_and_cut(options()).1, 0, 0);
    }

    /// Whether a right click `x` pixels from the view's left edge is to leave
    /// the caret and the selection alone: one in the text, and not in the
    /// margins, if the user wants that.
    #[must_use]
    pub fn right_click_keeps_selection(&self, x: i32) -> bool {
        let text_starts =
            || self.send(SCI_POINTXFROMPOSITION, 0, 0) + self.send(SCI_GETXOFFSET, 0, 0);
        options().right_click_keeps_selection && x as sptr_t >= text_starts()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::ffi::c_void;

    use super::*;

    thread_local! {
        static SENT: RefCell<Vec<(u32, uptr_t, sptr_t)>> = const { RefCell::new(Vec::new()) };
    }

    /// Stands in for Scintilla: notes what it is sent, and has text that
    /// starts at pixel 40, scrolled 10 to the left.
    unsafe extern "C" fn note(_: *mut c_void, msg: u32, w: uptr_t, l: sptr_t) -> sptr_t {
        SENT.with_borrow_mut(|sent| sent.push((msg, w, l)));
        match msg {
            SCI_POINTXFROMPOSITION => 30,
            SCI_GETXOFFSET => 10,
            _ => 0,
        }
    }

    fn view() -> EditorHandle {
        let nothing = core::ptr::dangling_mut();
        // SAFETY: `note` reads neither pointer.
        unsafe { EditorHandle::new(nothing, note, nothing) }
    }

    fn sent(run: impl FnOnce()) -> Vec<(u32, uptr_t, sptr_t)> {
        SENT.take();
        run();
        SENT.take()
    }

    /// Copy and Cut take the caret's line by default, and only a selection
    /// once that is switched off: as commands, and by each of their keys.
    #[test]
    fn copy_and_cut_take_the_line_if_that_is_wanted() {
        let view = view();
        for (copy_line, copy, cut) in [
            (true, SCI_COPYALLOWLINE, SCI_CUTALLOWLINE),
            (false, SCI_COPY, SCI_CUT),
            (true, SCI_COPYALLOWLINE, SCI_CUTALLOWLINE),
        ] {
            let editing = EditingConfig {
                copy_line,
                ..EditingConfig::default()
            };
            let keys: Vec<_> = sent(|| apply(&view, editing, 0))
                .into_iter()
                .filter(|(msg, ..)| *msg == SCI_ASSIGNCMDKEY)
                .map(|(_, key, message)| (key, message as u32))
                .collect();
            let (ctrl, shift) = (2 << 16, 1 << 16);
            let expected = [
                (0x43 | ctrl, copy),
                (0x135 | ctrl, copy),
                (0x58 | ctrl, cut),
                (0x134 | shift, cut),
            ];
            assert_eq!(keys, expected);
            assert_eq!(sent(|| view.copy()), [(copy, 0, 0)]);
            assert_eq!(sent(|| view.cut()), [(cut, 0, 0)]);
        }
    }

    /// A right click leaves the selection alone in the text and not in the
    /// margins, also while the text is scrolled, and only if that is wanted.
    #[test]
    fn a_right_click_keeps_the_selection_only_in_the_text() {
        let view = view();
        assert!(!view.right_click_keeps_selection(200));
        let editing = EditingConfig {
            right_click_keeps_selection: true,
            ..EditingConfig::default()
        };
        apply(&view, editing, 0);
        assert!(view.right_click_keeps_selection(200));
        assert!(view.right_click_keeps_selection(40));
        assert!(!view.right_click_keeps_selection(39));
    }
}
