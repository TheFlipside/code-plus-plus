//! `UiPlatform` for the GTK backend.
//!
//! 34 of the trait's 48 methods exist on Linux; the other 14 are
//! `#[cfg(target_os = "windows")]` on the trait itself because their
//! signatures name plugin-host types that are Windows-only until the
//! plugin host is ported.
//!
//! Most of what is here is a direct port of `ui_win32`'s
//! implementation, because most of it is not UI code at all — it is
//! Scintilla messages sent through `EditorHandle`, which behaves
//! identically on both backends once the §4.2 direct-call pair is
//! captured. Where the Win32 body touched a Win32 control, the GTK
//! equivalent is used instead; where it touched nothing, the body is
//! the same sequence of messages in the same order, deliberately, so
//! the two backends cannot drift.

use codepp_core::styles::Styles;
use codepp_core::{Encoding, Eol, LangType};
use codepp_editor::{sc_eol_mode, EditorHandle};
use codepp_scintilla_sys::{
    SCI_ADDUNDOACTION, SCI_BEGINUNDOACTION, SCI_COLOURISE, SCI_CONVERTEOLS, SCI_ENDUNDOACTION,
    SCI_GETCOLUMN, SCI_GETCURRENTPOS, SCI_GETDOCPOINTER, SCI_GETLENGTH, SCI_GETLINECOUNT,
    SCI_GETMODIFY, SCI_GETOVERTYPE, SCI_GETSELECTIONEND, SCI_GETSELECTIONSTART, SCI_GETTEXT,
    SCI_GETZOOM, SCI_GOTOPOS, SCI_LINEFROMPOSITION, SCI_POSITIONAFTER, SCI_RELEASEDOCUMENT,
    SCI_SETDOCPOINTER, SCI_SETEMPTYSELECTION, SCI_SETEOLMODE, SCI_SETSAVEPOINT,
    SCI_SETSELECTIONEND, SCI_SETSELECTIONSTART, SCI_SETTABWIDTH, SCI_SETTEXT, SCI_STYLEGETBACK,
    SCI_STYLEGETFORE, SC_DOCUMENTOPTION_DEFAULT, STYLE_DEFAULT,
};

/// Visible width of a TAB, in spaces. Matches `ui_win32`'s tab-width
/// default: 4 is the convention every wired lexer's style guide
/// prescribes, against Scintilla's built-in 8.
const TAB_WIDTH_SPACES: usize = 4;
/// Margin index for line numbers; margin 0 by Scintilla convention.
pub(crate) const LINE_NUMBER_MARGIN: u32 = 0;
/// Margin index for the change-history "edit indicator" strip. 4 sits to
/// the right of the line-number margin (and a future fold margin), the
/// same slot `ui_win32` uses so both backends match.
const CHANGE_HISTORY_MARGIN: u32 = 4;
/// Pixel width of the change-history strip when populated — a thin slice,
/// matching `ui_win32`.
const CHANGE_HISTORY_MARGIN_PX: i32 = 4;

use codepp_shell::{ClipboardData, Pane, SearchFlags, UiPlatform};
use gtk::prelude::*;

use crate::state::GtkUi;

impl GtkUi {
    /// Run `f` with `doc` temporarily bound to the view, restoring the
    /// previous document and the user's scroll/caret afterwards.
    ///
    /// The doc-pointer swap is how a single Scintilla view serves many
    /// tabs (DESIGN.md §7.2 Phase 3). Reading another tab's text is
    /// therefore visible to the *view*, not just the model, which is
    /// why the selection, scroll and folds have to be saved and put back:
    /// the swap clears the selection and expands every fold, so an
    /// autosave would otherwise leave the user staring at a different
    /// line, with their folds open.
    fn with_doc<R>(&mut self, doc: isize, f: impl FnOnce(&mut Self) -> R, absent: R) -> R {
        if doc == 0 {
            return absent;
        }
        let prior = self.editor.send(SCI_GETDOCPOINTER, 0, 0);
        if prior == doc {
            return f(self);
        }
        let view = self.editor.save_view();
        // Another tab's document is in the view from here until the swap
        // back: what Scintilla notifies meanwhile is not about the buffer
        // plugins know as the current one, and is not passed on to them.
        let _plumbing = codepp_editor::HostPlumbing::enter();
        // Hold a reference of our own on the document being swapped away
        // from. `SCI_SETDOCPOINTER` releases the view's reference, and a
        // document the view alone still holds (one a tab has `release_doc`'d)
        // would be freed here and then re-bound below as a dangling pointer.
        if prior != 0 {
            self.editor
                .send(codepp_scintilla_sys::SCI_ADDREFDOCUMENT, 0, prior);
        }
        self.editor.send(SCI_SETDOCPOINTER, 0, doc);
        let editor = self.editor;
        let out = editor.edit_unseen(|| f(self));
        if prior != 0 {
            self.editor.send(SCI_SETDOCPOINTER, 0, prior);
            self.editor
                .send(codepp_scintilla_sys::SCI_RELEASEDOCUMENT, 0, prior);
            self.editor.restore_view(&view);
        }
        out
    }

    /// The editor views that share the user's settings: the main one and,
    /// once it is made, the second one.
    fn editor_views(&self) -> impl Iterator<Item = EditorHandle> {
        [Some(self.main_editor), self.second_view]
            .into_iter()
            .flatten()
    }

    /// Refresh the status bar's caret/length parts from live editor
    /// state. Called by `update_status` and by the editor's own
    /// notification handler.
    pub fn refresh_dynamic_status(&self) {
        let length = self.editor.send(SCI_GETLENGTH, 0, 0).max(0) as u64;
        let lines = self.editor.send(SCI_GETLINECOUNT, 0, 0).max(0) as u64;
        let pos = self.editor.send(SCI_GETCURRENTPOS, 0, 0).max(0) as u64;
        let caret_line = self
            .editor
            .send(SCI_LINEFROMPOSITION, pos as usize, 0)
            .max(0) as u64;
        let caret_col = self.editor.send(SCI_GETCOLUMN, pos as usize, 0).max(0) as u64;
        let overtype = self.editor.send(SCI_GETOVERTYPE, 0, 0) != 0;
        self.status
            .set_dynamic_parts(length, lines, caret_line, caret_col, pos, overtype);
        // No line-number work here: the margin is fitted to the numbers
        // on screen after each paint (`connect_sci_notify`'s
        // `SCN_PAINTED` handler).
    }
}

/// Configure the predefined 32-39 styles that `SCI_STYLECLEARALL`
/// resets — the line-number margin, the change-history strip's
/// definitions, the brace-highlight pair, and the indent-guide colour.
fn apply_predefined_styles(editor: &EditorHandle, palette: &codepp_editor::theme::Palette) {
    // Styles STYLE_LINENUMBER (fore/back) and configures margin 0 as
    // Scintilla's built-in `SC_MARGIN_NUMBER`, as wide as the numbers
    // on screen — identical on all three backends.
    codepp_editor::theme::apply_line_number_margin(editor, palette);
    // The change-history "edit indicator" strip. Shared config so it looks
    // and behaves identically to Win32 (and the coming Cocoa backend);
    // per-document enablement happens in `activate_tab`.
    editor.configure_change_history_margin(CHANGE_HISTORY_MARGIN, CHANGE_HISTORY_MARGIN_PX);
    editor.enable_multiple_carets();
    editor.keep_selections_with_undo();
    // After the change history, which clears the margins up to its own.
    codepp_editor::folding::configure(editor, &palette.fold);
    codepp_editor::theme::apply_brace_styles(editor, palette);
    codepp_editor::theme::apply_indent_guide_style(editor, palette);
    // The caret and the selection: the dark palette's own, or Scintilla's
    // back in the light one. View-level, so `SCI_STYLECLEARALL` leaves
    // them, but set here so the startup styling and every change of
    // scheme both reach them.
    codepp_editor::theme::apply_caret_and_selection(editor, palette);
    editor.style_highlights(&palette.highlights);
}

/// What a fresh document bound to `editor` needs, being per-document state
/// Scintilla starts every one without.
pub(crate) fn prepare_new_document(editor: &EditorHandle) {
    // Tab width: without this a GTK buffer would render tabs at
    // Scintilla's built-in 8 columns while the Win32 build uses 4 — the
    // same file looking different on the two backends.
    editor.send(SCI_SETTABWIDTH, TAB_WIDTH_SPACES, 0);
    // Change-history tracking. The margin itself is view-level
    // (configured once in `apply_predefined_styles`).
    editor.enable_change_history();
}

/// Read the whole document out of `editor` as a `String`.
///
/// Free function rather than a method so `capture_text_from_doc` can
/// reuse it inside `with_doc` without re-borrowing `self`.
fn read_all(editor: &EditorHandle) -> String {
    let len = editor.send(SCI_GETLENGTH, 0, 0);
    if len <= 0 {
        return String::new();
    }
    let cap = len as usize + 1;
    let mut buf = vec![0u8; cap];
    let written = editor.send(SCI_GETTEXT, cap, buf.as_mut_ptr() as isize);
    if written <= 0 {
        return String::new();
    }
    buf.truncate(written as usize);
    // Scintilla stores bytes, not validated UTF-8: a file that failed
    // to decode cleanly can leave invalid sequences in the buffer.
    // Lossy conversion keeps the editor usable instead of panicking.
    String::from_utf8_lossy(&buf).into_owned()
}

impl UiPlatform for GtkUi {
    // The Document Map follows the tab in front from
    // `docmap::sync_to_active_tab`, so `in_front` has nothing to do here.
    fn activate_tab(&mut self, _idx: usize, scintilla_doc: isize, _in_front: bool) -> isize {
        // 0 means "this tab has no document yet" — mint one. Every
        // other value is a live doc pointer from a previous call.
        let fresh = scintilla_doc == 0;
        let doc = if fresh {
            self.editor.send(
                codepp_scintilla_sys::SCI_CREATEDOCUMENT,
                0,
                SC_DOCUMENTOPTION_DEFAULT,
            )
        } else {
            scintilla_doc
        };
        // Skip the swap when this doc is already bound. `SCI_SETDOCPOINTER`
        // clears the caret to 0 on every bind — even a redundant re-point
        // at the current document — so avoiding the no-op swap preserves
        // the caret whenever the view is already showing the target doc
        // (e.g. the trailing `bind_active_view` after a single-tab restore,
        // or re-activating the current tab). When the tab genuinely differs
        // from what is bound, the shell puts the view back at the tab's
        // position after this returns (`Tab::view`). Same shape as
        // `with_doc`'s `prior == doc` short-circuit below. A fresh doc is
        // never the current one, so it always binds.
        if doc != self.editor.send(SCI_GETDOCPOINTER, 0, 0) {
            self.editor.send(SCI_SETDOCPOINTER, 0, doc);
        }
        if fresh {
            prepare_new_document(&self.editor);
        }
        doc
    }

    fn set_buffer_text(&mut self, text: &str, cursor: u64) {
        // A freshly loaded file is not an edit: nothing to undo (or the
        // user could Ctrl+Z their file back to empty), the buffer clean,
        // and no line marked in the change-history strip.
        self.editor.set_loaded_text(text);
        self.editor.send(SCI_GOTOPOS, cursor as usize, 0);
    }

    fn get_buffer_text(&mut self) -> String {
        read_all(&self.editor)
    }

    fn bound_doc(&mut self) -> isize {
        self.editor.send(SCI_GETDOCPOINTER, 0, 0)
    }

    fn bound_doc_is_pristine(&mut self) -> bool {
        crate::editor_is_pristine(&self.editor)
    }

    fn view_position(&mut self) -> codepp_shell::ViewPosition {
        self.editor.view_position()
    }

    fn set_view_position(&mut self, pos: codepp_shell::ViewPosition) {
        self.editor.set_view_position(pos);
    }

    fn contracted_folds(&mut self) -> Vec<u64> {
        self.editor.contracted_folds()
    }

    fn apply_folds(&mut self, lines: &[u64]) {
        self.editor.apply_folds(lines);
    }

    fn token_styles(&mut self) -> Vec<codepp_shell::StyledPiece> {
        self.editor.token_styles()
    }

    fn apply_token_styles(&mut self, pieces: &[codepp_shell::StyledPiece]) {
        self.editor.apply_token_styles(pieces);
    }

    fn cursor_text(&mut self, which: codepp_shell::CursorText) -> String {
        self.editor.cursor_text(which)
    }

    fn caret_line_column(&self) -> (isize, isize) {
        self.editor.caret_line_column()
    }

    fn update_status(&mut self, lang: LangType, encoding: &Encoding, eol: Eol, _byte_len: u64) {
        // Keep Scintilla's own EOL mode in step, so newly typed lines
        // use the same ending as the rest of the file.
        self.editor.send(SCI_SETEOLMODE, sc_eol_mode(eol), 0);
        // Resolve the language label: a UDL id shows the UDL's own name
        // (from the registry), a built-in shows its `language_name`, both
        // falling back to "Normal Text". Mirrors Win32's `resolve_lang_label`
        // so a UDL buffer doesn't read as "Normal Text" while UDL-styled.
        let lang_label = crate::udl::resolve_lang_label(lang, self.udl_registry);
        self.status
            .set_static_parts(&lang_label, eol.long_label(), encoding.label());
        self.refresh_dynamic_status();
    }

    fn set_plugin_status(&mut self, section: usize, text: &str) {
        self.status.set_plugin_part(section, text);
    }

    fn mark_saved(&mut self) {
        self.editor.send(SCI_SETSAVEPOINT, 0, 0);
    }

    fn apply_lang(&mut self, lang: LangType) {
        // UDL buffers take the container-lexer path (SCLEX_CONTAINER +
        // host-side `SCN_STYLENEEDED` painting via `crate::udl`); every
        // other language uses the shared Lexilla theme table. `apply_lang`
        // returns `false` for a non-UDL id, falling through below.
        if crate::udl::apply_lang(&self.editor, self.udl_registry, lang, self.colour_scheme) {
            return;
        }
        // Both branches route through `apply_default_styles`, whose
        // `apply_line_number_margin` re-configures the built-in number
        // margin after the style clear — no per-backend fixup needed.
        codepp_editor::theme::apply_lang_theme(
            &self.editor,
            lang,
            codepp_editor::theme::palette(self.colour_scheme),
        );
    }

    fn apply_default_style(&mut self, styles: &Styles) {
        let entry = styles.effective_default();
        // The scheme's own pair from styles.xml, each colour falling back
        // to the scheme's default where it does not parse
        // (`StyleEntry::colours`), rather than refusing to style at all.
        let (fg_rgb, bg_rgb) = entry.colours(self.colour_scheme);
        let fg = codepp_core::colour::to_colorref(fg_rgb);
        let bg = codepp_core::colour::to_colorref(bg_rgb);
        let palette = codepp_editor::theme::palette(self.colour_scheme);

        for view in self.editor_views() {
            view.style_set_font(STYLE_DEFAULT, &entry.font_name);
            view.style_set_size(STYLE_DEFAULT, i32::from(entry.font_size));
            view.style_set_fore(STYLE_DEFAULT, fg);
            view.style_set_back(STYLE_DEFAULT, bg);
            view.style_set_bold(STYLE_DEFAULT, entry.bold);
            view.style_set_italic(STYLE_DEFAULT, entry.italic);
            view.style_set_underline(STYLE_DEFAULT, entry.underline);

            // Propagate to every other index, then put back the predefined
            // 32-39 styles that `SCI_STYLECLEARALL` just reset.
            view.style_clear_all();
            apply_predefined_styles(&view, palette);
        }

        // The Document Map's miniature takes the same pair, so in the dark
        // scheme it is not a white strip beside a dark editor. Its margins
        // are collapsed and its caret hidden, so the pair is all it shows.
        self.docmap_editor.style_set_fore(STYLE_DEFAULT, fg);
        self.docmap_editor.style_set_back(STYLE_DEFAULT, bg);
        self.docmap_editor.style_clear_all();
        self.docmap_editor.style_highlights(&palette.highlights);

        // Win32 applies window transparency via WS_EX_LAYERED; the GTK
        // equivalent is the toplevel's opacity, which the compositor
        // honours when one is running and ignores otherwise. `Styles::clamp`
        // already floors `percent` to the documented 20..=100 range on both
        // the load and write paths; the clamp here is defence-in-depth
        // against a `Styles` that never went through it, and states the
        // field's invariant at the point of use.
        let transparency = styles.effective_transparency();
        self.window.set_opacity(if transparency.enabled {
            f64::from(transparency.percent.clamp(
                codepp_core::styles::TRANSPARENCY_PERCENT_MIN,
                codepp_core::styles::TRANSPARENCY_PERCENT_MAX,
            )) / 100.0
        } else {
            1.0
        });

        self.editor.send(SCI_COLOURISE, 0, -1);
    }

    fn search_next(&mut self, query: &str, flags: SearchFlags) -> Option<u64> {
        let end = self.editor.send(SCI_GETSELECTIONEND, 0, 0).max(0) as usize;
        self.editor.send(SCI_SETEMPTYSELECTION, end, 0);
        self.editor.search_anchor();
        match self.editor.search_next(query, flags.bits()) {
            -1 => None,
            pos => {
                self.editor.center_caret(true);
                Some(pos as u64)
            }
        }
    }

    fn search_prev(&mut self, query: &str, flags: SearchFlags) -> Option<u64> {
        let start = self.editor.send(SCI_GETSELECTIONSTART, 0, 0).max(0) as usize;
        self.editor.send(SCI_SETEMPTYSELECTION, start, 0);
        self.editor.search_anchor();
        match self.editor.search_prev(query, flags.bits()) {
            -1 => None,
            pos => {
                self.editor.center_caret(true);
                Some(pos as u64)
            }
        }
    }

    fn replace_current(&mut self, query: &str, replacement: &str, flags: SearchFlags) -> bool {
        if query.is_empty() {
            return false;
        }
        let sel_start = self.editor.send(SCI_GETSELECTIONSTART, 0, 0).max(0) as u64;
        let sel_end = self.editor.send(SCI_GETSELECTIONEND, 0, 0).max(0) as u64;
        if sel_start == sel_end {
            return false;
        }
        // Only replace if the *selection itself* matches — the user may
        // have reselected arbitrary text since the last Find, and
        // Scintilla will not check that for us.
        self.editor.set_search_flags(flags.bits());
        self.editor.set_target_range(sel_start, sel_end);
        if self.editor.search_in_target(query) < 0 {
            return false;
        }
        let _ = self
            .editor
            .replace_target_with(replacement, flags.contains(SearchFlags::REGEX));
        let new_end = self.editor.target_end();
        self.editor
            .send(SCI_SETSELECTIONSTART, sel_start as usize, 0);
        self.editor.send(SCI_SETSELECTIONEND, new_end as usize, 0);
        true
    }

    fn replace_all(&mut self, query: &str, replacement: &str, flags: SearchFlags) -> usize {
        if query.is_empty() {
            return 0;
        }
        self.editor.set_search_flags(flags.bits());
        // One undo group so the whole Replace All reverses in a single
        // Ctrl+Z, as the user expects.
        self.editor.send(SCI_BEGINUNDOACTION, 0, 0);
        let mut count = 0usize;
        let mut cursor = 0u64;
        loop {
            let doc_len = self.editor.send(SCI_GETLENGTH, 0, 0).max(0) as u64;
            self.editor.set_target_range(cursor, doc_len);
            if self.editor.search_in_target(query) < 0 {
                break;
            }
            let _ = self
                .editor
                .replace_target_with(replacement, flags.contains(SearchFlags::REGEX));
            let next = self.editor.target_end();
            // A zero-width match (`x*`, `^`, `\b`, …) with an empty
            // replacement leaves `target_end` exactly where the search
            // started. Without this step the same range is re-searched
            // forever and the UI thread wedges with no way out but a
            // kill. `count_matches` already guards this way; these two
            // loops did not, in either backend.
            cursor = if next > cursor {
                next
            } else {
                self.editor.send(SCI_POSITIONAFTER, next as usize, 0).max(0) as u64
            };
            count += 1;
        }
        self.editor.send(SCI_ENDUNDOACTION, 0, 0);
        count
    }

    fn count_matches(&mut self, query: &str, flags: SearchFlags) -> usize {
        if query.is_empty() {
            return 0;
        }
        self.editor.set_search_flags(flags.bits());
        let doc_len = self.editor.send(SCI_GETLENGTH, 0, 0).max(0) as u64;
        let mut count = 0usize;
        let mut cursor = 0u64;
        while cursor < doc_len {
            self.editor.set_target_range(cursor, doc_len);
            if self.editor.search_in_target(query) < 0 {
                break;
            }
            count += 1;
            let next = self.editor.target_end();
            // A zero-width match would leave `cursor` unchanged and spin
            // forever; step past it explicitly.
            cursor = if next > cursor {
                next
            } else {
                self.editor.send(SCI_POSITIONAFTER, next as usize, 0).max(0) as u64
            };
        }
        count
    }

    fn search_next_in_range(
        &mut self,
        query: &str,
        flags: SearchFlags,
        start: u64,
        end: u64,
    ) -> Option<u64> {
        if query.is_empty() || end <= start {
            return None;
        }
        self.editor.set_search_flags(flags.bits());
        let caret = self.editor.send(SCI_GETSELECTIONEND, 0, 0).max(0) as u64;
        let lo = if caret >= start && caret < end {
            caret
        } else {
            start
        };
        self.editor.set_target_range(lo, end);
        if self.editor.search_in_target(query) < 0 {
            return None;
        }
        let pos = self.editor.target_start();
        let match_end = self.editor.target_end();
        self.editor.send(SCI_SETSELECTIONSTART, pos as usize, 0);
        self.editor.send(SCI_SETSELECTIONEND, match_end as usize, 0);
        self.editor.center_caret(true);
        Some(pos)
    }

    fn search_prev_in_range(
        &mut self,
        query: &str,
        flags: SearchFlags,
        start: u64,
        end: u64,
    ) -> Option<u64> {
        if query.is_empty() || end <= start {
            return None;
        }
        self.editor.set_search_flags(flags.bits());
        let caret = self.editor.send(SCI_GETSELECTIONSTART, 0, 0).max(0) as u64;
        let upper = if caret > start && caret <= end {
            caret
        } else {
            end
        };
        // Scintilla has no "search backwards within a target range", so
        // walk forwards keeping the last hit.
        let mut last: Option<(u64, u64)> = None;
        let mut cursor = start;
        while cursor < upper {
            self.editor.set_target_range(cursor, upper);
            if self.editor.search_in_target(query) < 0 {
                break;
            }
            let pos = self.editor.target_start();
            let me = self.editor.target_end();
            last = Some((pos, me));
            cursor = if me > cursor {
                me
            } else {
                self.editor.send(SCI_POSITIONAFTER, me as usize, 0).max(0) as u64
            };
        }
        let (pos, match_end) = last?;
        self.editor.send(SCI_SETSELECTIONSTART, pos as usize, 0);
        self.editor.send(SCI_SETSELECTIONEND, match_end as usize, 0);
        self.editor.center_caret(true);
        Some(pos)
    }

    fn replace_all_in_range(
        &mut self,
        query: &str,
        replacement: &str,
        flags: SearchFlags,
        start: u64,
        end: u64,
    ) -> (usize, u64) {
        if query.is_empty() || end <= start {
            return (0, end);
        }
        self.editor.set_search_flags(flags.bits());
        self.editor.send(SCI_BEGINUNDOACTION, 0, 0);
        let mut count = 0usize;
        let mut cursor = start;
        let mut range_end = end;
        loop {
            self.editor.set_target_range(cursor, range_end);
            if self.editor.search_in_target(query) < 0 {
                break;
            }
            let match_start = self.editor.target_start();
            let match_end = self.editor.target_end();
            let _ = self
                .editor
                .replace_target_with(replacement, flags.contains(SearchFlags::REGEX));
            let new_target_end = self.editor.target_end();
            // Same zero-width guard as `replace_all` above: a match
            // that does not advance would pin `cursor` and spin.
            let advanced_end = if new_target_end > cursor {
                new_target_end
            } else {
                self.editor
                    .send(SCI_POSITIONAFTER, new_target_end as usize, 0)
                    .max(0) as u64
            };
            // Every replacement shifts the range's far edge by the
            // length difference; the caller needs the corrected end to
            // keep its own bookkeeping in sync.
            let actual_replacement_len = new_target_end.saturating_sub(match_start);
            let delta = actual_replacement_len as i64 - (match_end as i64 - match_start as i64);
            cursor = advanced_end;
            range_end = (range_end as i64 + delta).max(cursor as i64) as u64;
            count += 1;
            if cursor >= range_end {
                break;
            }
        }
        self.editor.send(SCI_ENDUNDOACTION, 0, 0);
        (count, range_end)
    }

    // --- Chrome visibility -------------------------------------------
    //
    // The tab strip and the toolbar are real, so each pair reports and
    // toggles its live widget; `set_*` returns the *previous* hidden state
    // the trait documents as its result.

    fn is_tabbar_hidden(&self) -> bool {
        !self.tabs.notebook.get_visible()
    }

    fn set_tabbar_hidden(&mut self, hidden: bool) -> bool {
        let prev = !self.tabs.notebook.get_visible();
        // Both views' strips, and the main one's says whether they are
        // hidden: a view with no tab hides with its column.
        self.tabs.notebook.set_visible(!hidden);
        if let Some(second) = &self.second_tabs {
            second.notebook.set_visible(!hidden);
        }
        prev
    }

    fn is_toolbar_hidden(&self) -> bool {
        !self.toolbar.is_visible()
    }

    fn set_toolbar_hidden(&mut self, hidden: bool) -> bool {
        let prev = !self.toolbar.is_visible();
        self.toolbar.set_visible(!hidden);
        prev
    }

    fn is_menu_hidden(&self) -> bool {
        !self.menu_row.is_visible()
    }

    fn set_menu_hidden(&mut self, hidden: bool) -> bool {
        let prev = !self.menu_row.is_visible();
        self.menu_row.set_visible(!hidden);
        prev
    }

    fn is_statusbar_hidden(&self) -> bool {
        !self.status.container.is_visible()
    }

    fn set_statusbar_hidden(&mut self, hidden: bool) -> bool {
        let prev = !self.status.container.is_visible();
        self.status.container.set_visible(!hidden);
        prev
    }

    fn editor_zoom_level(&self) -> i32 {
        self.editor.send(SCI_GETZOOM, 0, 0) as i32
    }

    fn editor_default_fg_color(&self) -> i32 {
        self.editor.send(SCI_STYLEGETFORE, STYLE_DEFAULT, 0) as i32
    }

    fn editor_default_bg_color(&self) -> i32 {
        self.editor.send(SCI_STYLEGETBACK, STYLE_DEFAULT, 0) as i32
    }

    fn set_smooth_font(&mut self, smooth: bool) {
        for view in self.editor_views() {
            codepp_editor::editing::set_smooth_font(&view, smooth);
        }
    }

    fn set_editor_border_edge(&mut self, enable: bool) {
        // Win32 toggles WS_EX_CLIENTEDGE. The GTK analogue is a frame
        // shadow on the scrolled container; m2 packs the view directly
        // into the layout box, so there is nothing to toggle yet.
        tracing::trace!(enable, "NPPM_SETEDITORBORDEREDGE: no GTK equivalent in m2");
    }

    fn set_line_number_width_mode(&mut self, mode: i32) -> bool {
        tracing::trace!(
            mode,
            "NPPM_SETLINENUMBERWIDTHMODE: recorded, not yet applied"
        );
        true
    }

    fn capture_text_from_doc(&mut self, scintilla_doc: isize) -> String {
        self.with_doc(scintilla_doc, |s| read_all(&s.editor), String::new())
    }

    fn is_doc_dirty(&mut self, scintilla_doc: isize) -> bool {
        self.with_doc(
            scintilla_doc,
            |s| s.editor.send(SCI_GETMODIFY, 0, 0) != 0,
            false,
        )
    }

    fn replace_doc_text(&mut self, doc: isize, text: &str) -> bool {
        if doc == 0 {
            return false;
        }
        self.with_doc(
            doc,
            |s| {
                let mut bytes = Vec::with_capacity(text.len() + 1);
                bytes.extend_from_slice(text.as_bytes());
                bytes.push(0);
                // `SCI_SETTEXT` alone, deliberately. `set_buffer_text`
                // follows it with `SCI_EMPTYUNDOBUFFER` and
                // `SCI_SETSAVEPOINT`, which is right when installing
                // freshly-loaded file content and wrong here: the user
                // must be able to undo a Replace-in-Files, and the
                // buffer must read as modified so the change is not
                // lost when the tab closes.
                s.editor.send(SCI_SETTEXT, 0, bytes.as_ptr() as isize);
                true
            },
            false,
        )
    }

    fn release_doc(&mut self, doc: isize) {
        if doc == 0 {
            // "Never materialized" sentinel — nothing to release.
            return;
        }
        // Drops the tab-owned reference. A still-bound document only
        // goes 2→1 here: the view holds its own reference, and the next
        // real rebind frees it. Not a temporary swap: `with_doc` takes a
        // reference of its own on the document it returns to. An unbound
        // one is freed immediately. Same call `close_active_tab`'s
        // `ClosedTab` path makes in `lib.rs` — see the trait docs.
        self.editor.send(SCI_RELEASEDOCUMENT, 0, doc);
    }

    fn convert_doc_eols(&mut self, doc: isize, eol: Eol) -> bool {
        self.with_doc(
            doc,
            |s| {
                let mode = sc_eol_mode(eol);
                // Mode first, so a document with nothing to convert
                // still ends up inserting the requested ending. The
                // conversion is one undo group and leaves the save
                // point alone (`Document::ConvertLineEnds`), which is
                // what the trait requires — see `replace_doc_text` for
                // why a `set_buffer_text`-style reinstall would be wrong.
                s.editor.send(SCI_SETEOLMODE, mode, 0);
                s.editor.send(SCI_CONVERTEOLS, mode, 0);
                true
            },
            false,
        )
    }

    fn mark_active_buffer_dirty(&mut self) {
        if self.editor.send(SCI_GETMODIFY, 0, 0) != 0 {
            return;
        }
        // An empty undo action is the documented way to move a buffer
        // off its save point without changing a byte of text.
        self.editor.send(SCI_ADDUNDOACTION, 0, 0);
    }

    fn set_clipboard(&mut self, payloads: &[ClipboardData]) -> bool {
        set_clipboard_payloads(payloads)
    }

    fn register_dock_dialog(
        &mut self,
        params: codepp_plugin_host::DockDialogParams,
    ) -> Option<codepp_core::dock::DockPanel> {
        // `hClient` is a `GtkWidget*` on this backend; the checks and the
        // adoption live beside the plugin bridge. See
        // `crate::plugin::register_dock_dialog`.
        crate::plugin::register_dock_dialog(params)
    }

    fn record_panel_open_command(
        &mut self,
        panel: codepp_core::dock::DockPanel,
        command: i32,
        seal: Option<codepp_core::dock::CommandSeal>,
    ) {
        crate::dock::set_open_command(panel, command, seal);
    }

    fn show_dock_dialog(&mut self, h_client: codepp_plugin_host::Hwnd) -> bool {
        crate::dock::show_plugin_panel(h_client)
    }

    fn hide_dock_dialog(&mut self, h_client: codepp_plugin_host::Hwnd) -> bool {
        crate::dock::hide_plugin_panel(h_client)
    }

    fn view_other_dock_tab(&mut self, name: &str) -> bool {
        crate::dock::view_plugin_panel(name)
    }

    fn update_dock_disp_info(&mut self, h_client: codepp_plugin_host::Hwnd) -> bool {
        crate::plugin::update_dock_disp_info(h_client)
    }

    fn dock_hwnd_by_module(
        &self,
        module_name: &str,
        window_name: Option<&str>,
    ) -> codepp_plugin_host::Hwnd {
        crate::dock::plugin_panel_handle_by_module(module_name, window_name)
            .unwrap_or(std::ptr::null_mut())
    }

    fn set_npp_menu_item_check(&mut self, idm: i32, checked: bool) -> bool {
        // A plugin's own commands only: a built-in `IDM_*` id marks nothing
        // on this backend, and the View menu's own toggles repaint from live state on every open anyway. Unlike the dock
        // overrides above, this one touches widgets from inside the
        // dispatch's borrow — the menu item, if the menu is up, and the
        // command's toolbar button, if it has one — which is safe because
        // each one's own handler returns at once while the mark is being
        // set. See `crate::plugin::set_menu_check`.
        crate::plugin::set_menu_check(idm, checked)
    }

    fn register_modeless_dialog(&mut self, dlg: codepp_plugin_host::Hwnd, register: bool) -> bool {
        // `dlg` is a `GtkWindow*` on this backend, and registering makes it
        // transient for the main window; see
        // `crate::plugin::register_modeless_dialog`.
        crate::plugin::register_modeless_dialog(dlg, register, &self.window)
    }

    fn add_toolbar_icon(
        &mut self,
        cmd_id: i32,
        hicon: codepp_plugin_host::Hwnd,
        dark_hicon: codepp_plugin_host::Hwnd,
    ) -> bool {
        // `hicon` and `dark_hicon` are `GdkPixbuf*`s on this backend.
        // Adding the button touches the toolbar from inside the dispatch's
        // borrow, which is safe for the reason `set_npp_menu_item_check`
        // gives.
        crate::plugin::add_toolbar_icon(
            &self.toolbar,
            cmd_id,
            hicon,
            dark_hicon,
            self.colour_scheme,
        )
    }

    fn apply_vertical_edge(&mut self, edge: &codepp_core::preferences::EdgeConfig) {
        // Not the Document Map's miniature or a plugin's own views.
        let colour = codepp_editor::theme::palette(self.colour_scheme).edge;
        for view in self.editor_views() {
            codepp_editor::theme::apply_vertical_edge(&view, edge, colour);
        }
    }

    fn apply_margins(&mut self, margins: codepp_core::preferences::MarginsConfig) {
        use codepp_editor::folding::{self, FOLD_MARGIN_PX};
        // The same views as the edge.
        for view in self.editor_views() {
            folding::apply(&view, margins, FOLD_MARGIN_PX);
        }
    }

    fn apply_editing(&mut self, editing: codepp_core::preferences::EditingConfig, preview: bool) {
        // The same views as the edge.
        let palette = codepp_editor::theme::palette(self.colour_scheme);
        for view in self.editor_views() {
            let colour = palette.current_line;
            codepp_editor::theme::apply_current_line(&view, editing, colour, preview);
            codepp_editor::theme::apply_caret(&view, editing);
            codepp_editor::theme::apply_line_wrap(&view, editing);
            codepp_editor::editing::apply(&view, editing, palette.selected_text);
        }
    }

    fn pane(&self) -> Pane {
        self.pane
    }

    fn use_pane(&mut self, pane: Pane) -> bool {
        let view = match pane {
            Pane::Main => Some(self.main_editor),
            Pane::Second => self.second_view,
        };
        let Some(view) = view else {
            return false;
        };
        self.editor = view;
        self.pane = pane;
        true
    }

    fn bind_empty_doc(&mut self) {
        // A null pointer has Scintilla make the view an empty document of
        // its own.
        self.editor.send(SCI_SETDOCPOINTER, 0, 0);
        prepare_new_document(&self.editor);
    }

    fn set_colour_scheme(&mut self, scheme: codepp_shell::ColourScheme) {
        // The palette `apply_default_style` and `apply_lang` use next, which
        // the shell calls straight after this. The tab strip is repainted
        // in the scheme's tints by the drain that follows the change
        // (`crate::scheme`), which rebuilds every label.
        self.colour_scheme = scheme;
        crate::toolbar::show_plugin_images_for(scheme, self.toolbar.scale_factor());
    }

    fn dark_mode_colors(&self, out: &mut codepp_plugin_host::NppDarkModeColors) -> bool {
        // The theme's own colours while it is dark; the shell answers with
        // Code++'s own otherwise.
        match crate::scheme::dark_colours() {
            Some(colours) => {
                *out = colours;
                true
            }
            None => false,
        }
    }

    fn create_plugin_scintilla(
        &mut self,
        parent: codepp_plugin_host::Hwnd,
    ) -> codepp_plugin_host::Hwnd {
        // `parent` is a `GtkContainer*`, or the npp handle for a widget in
        // no container; see `crate::plugin::create_plugin_scintilla`.
        crate::plugin::create_plugin_scintilla(parent)
    }
}

/// One planned clipboard target: how the bytes for a given target atom
/// should be served when a pasting app requests it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ClipSlot {
    /// Served via `SelectionData::set_text` (GTK encodes for whichever
    /// text target was requested). Holds the UTF-8 text.
    Text(String),
    /// Raw bytes served for a specific MIME atom (format 8).
    Bytes(Vec<u8>),
}

/// Decide the `(target-atom, content)` pairs to advertise on the
/// clipboard for `payloads`. Pure (no GTK / no display) so the target set
/// is unit-testable. A `Plain` payload registers the standard text atoms
/// (`UTF8_STRING` / `text/plain…`); `Html`/`Rtf` register their MIME
/// atoms.
///
/// The "single rich copy pastes nothing into a text target" fix lives one
/// layer up in `HostBridge::set_clipboard` (shell), which ensures a
/// `Plain` payload is always present so both backends stay pasteable —
/// see the note there. This planner therefore just maps whatever it is
/// handed.
pub(crate) fn plan_clipboard_targets(payloads: &[ClipboardData]) -> Vec<(String, ClipSlot)> {
    let mut plan: Vec<(String, ClipSlot)> = Vec::new();
    for payload in payloads {
        match payload {
            ClipboardData::Plain(bytes) => {
                let text = String::from_utf8_lossy(bytes).into_owned();
                for atom in ["UTF8_STRING", "text/plain;charset=utf-8", "text/plain"] {
                    plan.push((atom.to_owned(), ClipSlot::Text(text.clone())));
                }
            }
            ClipboardData::Html(bytes) => {
                plan.push(("text/html".to_owned(), ClipSlot::Bytes(bytes.clone())));
            }
            ClipboardData::Rtf(bytes) => {
                for atom in ["text/rtf", "application/rtf"] {
                    plan.push((atom.to_owned(), ClipSlot::Bytes(bytes.clone())));
                }
            }
        }
    }
    plan
}

/// Place the abstract clipboard `payloads` on the system clipboard via
/// [`plan_clipboard_targets`]. Self-contained (no `GtkUi` state).
pub(crate) fn set_clipboard_payloads(payloads: &[ClipboardData]) -> bool {
    use gtk::gdk;
    use gtk::{TargetEntry, TargetFlags};

    let plan = plan_clipboard_targets(payloads);
    if plan.is_empty() {
        return false;
    }
    // `info` is the plan index; the callback looks the slot back up by it.
    let targets: Vec<TargetEntry> = plan
        .iter()
        .enumerate()
        .map(|(i, (atom, _))| {
            TargetEntry::new(
                atom,
                TargetFlags::empty(),
                u32::try_from(i).unwrap_or(u32::MAX),
            )
        })
        .collect();
    // Pair each slot with its atom so a `Bytes` slot can name the exact
    // target it serves; moved into the `'static` callback.
    let slots: Vec<(String, ClipSlot)> = plan;

    let clipboard = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
    // NB: `set_with_data` keeps the payload only while this process owns
    // the selection — a paste after Code++ exits won't see it (no
    // clipboard-manager `store`, matching a plain in-app copy).
    clipboard.set_with_data(&targets, move |_clip, sel, info| {
        let Some((atom, slot)) = slots.get(info as usize) else {
            return;
        };
        match slot {
            ClipSlot::Text(s) => {
                sel.set_text(s);
            }
            ClipSlot::Bytes(data) => {
                sel.set(&gdk::Atom::intern(atom), 8, data);
            }
        }
    })
}

/// Regression tests for the doc-pointer discipline that makes one
/// Scintilla view serve many tabs.
///
/// These exist because the first cut of this backend got it wrong in a
/// way that silently corrupted user files: `Shell` moves `active_tab`
/// synchronously for an already-open path and for a tab close, but the
/// view was left bound to the *previous* tab's document. Since
/// `get_buffer_text` reads whatever is bound while the save path takes
/// the path from whatever is active, Ctrl+S then wrote one buffer's
/// bytes over a different file. The invariant asserted below —
/// "`activate_tab(doc)` means the very next read sees `doc`" — is the
/// one that has to hold for `rebind_active_view` to be correct.
///
/// Requires a display, for the same reason `scintilla-sys`'s FFI smoke
/// test does: `scintilla_new` builds a `GtkWidget`. Driven by
/// `crate::display_tests`, not a `#[test]` of its own — that module owns
/// the invocation and the reason every GTK scenario in this crate has to
/// share one test function. Deliberately a pointer rather than a second
/// copy of the rationale: the earlier version argued the case here *and*
/// in `print.rs`, and both copies were wrong in the same way for the
/// same reason nobody reconciled them.
#[cfg(test)]
pub(crate) mod doc_binding_tests {
    use super::{GtkUi, UiPlatform};
    use crate::status::StatusBar;
    use crate::tabs::TabStrip;
    use codepp_editor::EditorHandle;
    use codepp_scintilla_sys::scintilla_new;
    use codepp_shell::Pane;
    use gtk::glib::translate::FromGlibPtrNone;

    /// Build a real editor over a real Scintilla widget.
    fn fixture() -> GtkUi {
        gtk::init().expect("gtk::init failed — no display?");
        // SAFETY: GTK is initialised, `scintilla_new`'s only
        // precondition.
        let ptr = unsafe { scintilla_new() };
        assert!(!ptr.is_null(), "scintilla_new returned null");
        // Leak a reference for the test's duration, exactly as
        // `GtkUiState.sci_widget` holds one in the real program — the
        // `EditorHandle` below carries raw pointers into this widget.
        let widget: gtk::Widget =
            unsafe { gtk::Widget::from_glib_none(ptr.cast::<gtk::ffi::GtkWidget>()) };
        std::mem::forget(widget);
        // SAFETY: `ptr` is the live widget leaked just above.
        let editor: EditorHandle =
            unsafe { EditorHandle::from_gtk_widget(ptr) }.expect("no direct-call pair");
        GtkUi {
            window: gtk::Window::new(gtk::WindowType::Toplevel),
            editor,
            pane: Pane::Main,
            main_editor: editor,
            status: StatusBar::new(),
            menu_row: gtk::Box::new(gtk::Orientation::Horizontal, 0),
            toolbar: gtk::Toolbar::new(),
            tabs: TabStrip::new(),
            // Tests here don't exercise the UDL path; a null registry
            // pointer is never dereferenced (apply_lang short-circuits on
            // non-UDL ids before reaching it).
            udl_registry: std::ptr::null(),
            colour_scheme: codepp_shell::ColourScheme::Light,
            // The tests have no Document Map; the main view stands in.
            docmap_editor: editor,
            second_view: None,
            second_tabs: None,
        }
    }

    fn refs(tabs: &[codepp_shell::Tab]) -> Vec<&codepp_shell::Tab> {
        tabs.iter().collect()
    }

    /// Several ranges, and a rectangle, survive another document being
    /// shown for a moment.
    fn a_swap_keeps_the_whole_selection(ui: &mut GtkUi, other: isize) {
        use codepp_scintilla_sys as sys;
        let editor = ui.editor;
        let shape = || {
            (
                editor.send(sys::SCI_GETSELECTIONS, 0, 0),
                editor.send(sys::SCI_SELECTIONISRECTANGLE, 0, 0),
            )
        };
        let text = "abc def\nghi jkl\nmno pqr";
        ui.set_buffer_text(text, 0);
        editor.enable_multiple_carets();
        editor.send(sys::SCI_SETSELECTION, 3, 0);
        editor.send(sys::SCI_ADDSELECTION, 11, 8);
        assert_eq!(shape(), (2, 0));
        let several = editor.save_view();
        let _ = ui.capture_text_from_doc(other);
        assert_eq!(shape(), (2, 0), "several ranges");
        assert_eq!(editor.save_view(), several, "several ranges");

        editor.send(sys::SCI_SETRECTANGULARSELECTIONANCHOR, 4, 0);
        editor.send(sys::SCI_SETRECTANGULARSELECTIONCARET, 23, 0);
        assert_eq!(shape(), (3, 1));
        let rectangle = editor.save_view();
        let _ = ui.capture_text_from_doc(other);
        assert_eq!(shape(), (3, 1), "a rectangle");
        assert_eq!(editor.save_view(), rectangle, "a rectangle");

        // Edited meanwhile, as a Replace in Files does: the caret does not
        // go back into the middle of a character.
        ui.set_buffer_text("ab\u{e9}", 0);
        editor.send(sys::SCI_SETSELECTION, 2, 2);
        let before = editor.save_view();
        editor.send(sys::SCI_SETTEXT, 0, c"x\u{e9}y".as_ptr() as isize);
        editor.restore_view(&before);
        assert_eq!(editor.view_position().caret, 1);
        // The same with nothing kept to undo, as a plugin can have it.
        ui.set_buffer_text("ab\u{e9}", 0);
        editor.send(sys::SCI_SETSELECTION, 2, 2);
        editor.send(sys::SCI_SETUNDOCOLLECTION, 0, 0);
        let before = editor.save_view();
        editor.send(sys::SCI_SETTEXT, 0, c"x\u{e9}y".as_ptr() as isize);
        editor.restore_view(&before);
        editor.send(sys::SCI_SETUNDOCOLLECTION, 1, 0);
        assert_eq!(editor.view_position().caret, 1);
        ui.set_buffer_text("AAAA-file-A-contents", 0);
    }

    /// Driven by `crate::display_tests`, not a `#[test]` of its own —
    /// see that module for why every GTK scenario in this crate has to
    /// share one test function.
    pub(crate) fn view_binding_follows_the_requested_document() {
        let mut ui = fixture();

        let doc_a = ui.activate_tab(0, 0, true);
        ui.set_buffer_text("AAAA-file-A-contents", 0);
        let doc_b = ui.activate_tab(1, 0, true);
        ui.set_buffer_text("BBBB-file-B-contents", 0);
        assert_ne!(doc_a, doc_b, "each tab must get its own document");

        // The view is on B, which is what a read must return.
        assert_eq!(ui.get_buffer_text(), "BBBB-file-B-contents");

        // Switching back to an already-materialised document — the
        // exact step `rebind_active_view` performs after
        // `SwitchedToExisting` or a tab close. Before the fix this step
        // was missing at those call sites, and this is the assertion
        // that would have failed: a save of "tab A" wrote B's bytes.
        assert_eq!(ui.activate_tab(0, doc_a, true), doc_a);
        assert_eq!(
            ui.get_buffer_text(),
            "AAAA-file-A-contents",
            "after rebinding to A, reads must see A — not the previously bound buffer"
        );

        // Reading another tab's text while the view sits on A is what
        // Save All does...
        assert_eq!(ui.capture_text_from_doc(doc_b), "BBBB-file-B-contents");
        // ...and it must put the view back, or the user would find
        // themselves looking at a different buffer than before.
        assert_eq!(
            ui.get_buffer_text(),
            "AAAA-file-A-contents",
            "capture_text_from_doc must restore the previously bound document"
        );
        // The user's whole selection too: the autosave makes this swap,
        // and so does the save before every plugin command.
        a_swap_keeps_the_whole_selection(&mut ui, doc_b);
        // A never-materialised document reads as empty, not as whatever
        // happens to be bound.
        assert_eq!(ui.capture_text_from_doc(0), "");

        tab_strip_scenarios(&ui);
        single_view_invariant(&ui);
        regex_replace_expands_groups(&mut ui);
        a_document_only_the_view_holds_survives_every_swap();
        the_second_view_is_styled_with_the_main_one_and_used_in_its_place();
    }

    /// Styles, the vertical edge, the current line's indicator, the caret and
    /// the line wrap reach both views, whichever is in front; `use_pane` makes
    /// the other methods act on the one it names, and answers that there is no
    /// second view before it is made; and a view given an empty document shows
    /// none of the other's.
    fn the_second_view_is_styled_with_the_main_one_and_used_in_its_place() {
        use codepp_core::styles::{StyleEntry, Styles};
        use codepp_scintilla_sys::{
            SCI_GETCARETLINEFRAME, SCI_GETCARETPERIOD, SCI_GETDRAGDROPENABLED, SCI_GETEDGECOLUMN,
            SCI_GETWRAPINDENTMODE, SCI_STYLEGETSIZE, SC_WRAPINDENT_INDENT, STYLE_LINENUMBER,
        };
        let mut ui = fixture();
        assert!(!ui.use_pane(Pane::Second), "no second view yet");
        assert_eq!(ui.pane(), Pane::Main);
        let main_doc = ui.activate_tab(0, 0, true);
        ui.set_buffer_text("in the main view", 0);
        let second = fixture().editor;
        ui.second_view = Some(second);
        assert!(ui.use_pane(Pane::Second));
        ui.apply_default_style(&Styles {
            default: Some(StyleEntry {
                font_size: 17,
                ..StyleEntry::default()
            }),
            ..Styles::default()
        });
        ui.apply_vertical_edge(&codepp_core::preferences::EdgeConfig {
            columns: vec![72],
            background_mode: true,
        });
        ui.apply_editing(
            codepp_core::preferences::EditingConfig {
                current_line: codepp_core::preferences::CurrentLineIndicator::Frame,
                frame_width: 3,
                caret_blink_ms: 700,
                line_wrap: codepp_core::preferences::LineWrap::Indent,
                disable_selection_drag: true,
                ..codepp_core::preferences::EditingConfig::default()
            },
            false,
        );
        for (what, view) in [("main", ui.main_editor), ("second", second)] {
            assert_eq!(view.send(SCI_GETCARETLINEFRAME, 0, 0), 3, "{what}");
            assert_eq!(view.send(SCI_GETCARETPERIOD, 0, 0), 700, "{what}");
            assert_eq!(view.send(SCI_GETDRAGDROPENABLED, 0, 0), 0, "{what}");
            assert_eq!(
                view.send(SCI_GETWRAPINDENTMODE, 0, 0),
                SC_WRAPINDENT_INDENT as isize,
                "{what}"
            );
            assert_eq!(
                view.send(SCI_STYLEGETSIZE, STYLE_LINENUMBER, 0),
                17,
                "{what}"
            );
            assert_eq!(view.send(SCI_GETEDGECOLUMN, 0, 0), 72, "{what}");
        }
        assert_eq!(ui.pane(), Pane::Second);
        assert_ne!(ui.bound_doc(), main_doc);
        // Both views can show one document, and one of them leave it.
        ui.activate_tab(0, main_doc, false);
        assert_eq!(ui.get_buffer_text(), "in the main view");
        ui.bind_empty_doc();
        assert_eq!(ui.get_buffer_text(), "");
        assert!(ui.use_pane(Pane::Main));
        assert_eq!(ui.bound_doc(), main_doc);
        assert_eq!(ui.get_buffer_text(), "in the main view");
    }

    /// A document only the view still holds survives every helper that
    /// swaps the view to another document and back.
    ///
    /// A confirmed reload landing on a background tab releases that
    /// tab's document, and the view can still be showing it: the active
    /// tab is a fresh open still loading, so nothing has rebound the
    /// view. The swap away drops the view's reference, so a helper
    /// without one of its own freed the document and then bound the
    /// freed pointer — a crash in `Editor::SetDocPointer` from the next
    /// auto-save. Found by the third code review of the tab-switch
    /// change, which reproduced it 3 of 3.
    fn a_document_only_the_view_holds_survives_every_swap() {
        use codepp_scintilla_sys::SCI_GETDOCPOINTER;
        let mut ui = fixture();
        let doc_a = ui.activate_tab(0, 0, true);
        ui.set_buffer_text("AAAA-file-A-contents", 0);
        let doc_b = ui.activate_tab(1, 0, true);
        ui.set_buffer_text("BBBB-file-B-contents", 0);
        assert_eq!(ui.activate_tab(0, doc_a, true), doc_a);
        // The tab lets go of A, and only the view holds it now.
        ui.release_doc(doc_a);

        // Each helper swaps away and back; the view must come back to A,
        // with A's text.
        let back_on_a = |ui: &mut GtkUi, after: &str| {
            assert_eq!(
                ui.editor.send(SCI_GETDOCPOINTER, 0, 0),
                doc_a,
                "{after} left the view on another document"
            );
            assert_eq!(
                ui.get_buffer_text(),
                "AAAA-file-A-contents",
                "{after} lost the document only the view held"
            );
        };
        let _ = ui.is_doc_dirty(doc_b);
        back_on_a(&mut ui, "is_doc_dirty");
        assert_eq!(ui.capture_text_from_doc(doc_b), "BBBB-file-B-contents");
        back_on_a(&mut ui, "capture_text_from_doc");
        let _ = ui.convert_doc_eols(doc_b, codepp_core::Eol::CrLf);
        back_on_a(&mut ui, "convert_doc_eols");
        assert!(ui.replace_doc_text(doc_b, "BBBB-replaced"));
        back_on_a(&mut ui, "replace_doc_text");

        // A real rebind lets go of A at last.
        assert_eq!(ui.activate_tab(1, doc_b, true), doc_b);
        assert_eq!(ui.get_buffer_text(), "BBBB-replaced");
    }

    /// `replace_all` with the REGEX flag must expand `\1` against the
    /// match; without it, the replacement is literal.
    ///
    /// This is the end-to-end check behind the `replace_target_with`
    /// change: the flag has to reach `SCI_REPLACETARGETRE` for the
    /// group to expand, and `SCI_REPLACETARGET` for it to stay literal.
    /// Only a real Scintilla can prove that, since the substitution
    /// happens inside vendored C++.
    fn regex_replace_expands_groups(ui: &mut GtkUi) {
        use codepp_shell::SearchFlags;

        // Regex mode: `\1` is the captured digits.
        ui.activate_tab(90, 0, true);
        ui.set_buffer_text("item12 = x\nitem34 = y\n", 0);
        let n = ui.replace_all(r"item(\d+)", r"key_\1", SearchFlags::REGEX);
        assert_eq!(n, 2, "both lines match");
        assert_eq!(
            ui.get_buffer_text(),
            "key_12 = x\nkey_34 = y\n",
            "regex replace must expand the capture group, not insert `\\1` literally"
        );

        // Literal mode: `\1` is two characters, and the query is not a
        // pattern — so nothing matches `item(\d+)` as literal text.
        ui.activate_tab(91, 0, true);
        ui.set_buffer_text("a\\1b\n", 0);
        let n = ui.replace_all(r"\1", "Z", SearchFlags::NONE);
        assert_eq!(n, 1, "the literal two-char string `\\1` occurs once");
        assert_eq!(
            ui.get_buffer_text(),
            "aZb\n",
            "literal replace must treat `\\1` as text, not a group reference"
        );
    }

    /// Exercises the pattern the single-view model makes safe: a
    /// handle copied *before* a burst of tab-like document churn is
    /// still usable after it, because only documents were created and
    /// released — the view underneath was not.
    ///
    /// Be clear about what this does **not** cover. It cannot detect a
    /// future change that destroys the view, because that would fault
    /// inside vendored C++ rather than fail an assertion. The check
    /// that catches *that* is the source-level one in
    /// `single_view_source_invariant`, which is why both exist.
    fn single_view_invariant(ui: &GtkUi) {
        // A copy, taken before the churn — the shape that goes wrong.
        let stale_copy = ui.editor;
        let mut churn = GtkUi { ..fixture_from(ui) };
        let mut docs = Vec::new();
        for i in 0..8 {
            let doc = churn.activate_tab(i, 0, true);
            churn.set_buffer_text(&format!("buffer {i}"), 0);
            docs.push(doc);
        }
        // Release them all, as closing every tab would.
        for doc in docs {
            if doc != 0 {
                churn
                    .editor
                    .send(codepp_scintilla_sys::SCI_RELEASEDOCUMENT, 0, doc);
            }
        }
        // The copy taken before all of that must still be usable,
        // because the *view* was never destroyed — only documents were.
        let len = stale_copy.send(codepp_scintilla_sys::SCI_GETLENGTH, 0, 0);
        assert!(
            len >= 0,
            "a handle copied before document churn must still address a live view"
        );
    }

    /// Rebuild a `GtkUi` around the same editor, mirroring what
    /// `GtkUiState::split` hands out per drain.
    fn fixture_from(ui: &GtkUi) -> GtkUi {
        GtkUi {
            window: ui.window.clone(),
            editor: ui.editor,
            pane: ui.pane,
            main_editor: ui.main_editor,
            status: ui.status.clone(),
            menu_row: ui.menu_row.clone(),
            toolbar: ui.toolbar.clone(),
            tabs: ui.tabs.clone(),
            udl_registry: ui.udl_registry,
            colour_scheme: ui.colour_scheme,
            docmap_editor: ui.docmap_editor,
            second_view: ui.second_view,
            second_tabs: ui.second_tabs.clone(),
        }
    }

    /// Tab-strip behaviour, sequenced inside the single GTK test
    /// function above rather than given its own `#[test]` — see the
    /// module docs for why a second concurrent GTK test segfaults.
    fn tab_strip_scenarios(ui: &GtkUi) {
        use codepp_shell::Tab;
        use gtk::prelude::*;
        use std::cell::Cell;
        use std::path::PathBuf;
        use std::rc::Rc;

        let strip = &ui.tabs;
        let tab = |name: &str| Tab {
            path: Some(PathBuf::from(format!("/tmp/{name}"))),
            ..Tab::default()
        };

        // Count any `switch-page` that arrives *without* the sync guard
        // set. Every one of those would re-enter `Shell` and move
        // `active_tab` behind the user's back — the specific trap the
        // suppression exists for, and the one thing here that a
        // reviewer cannot verify by reading.
        let leaked = Rc::new(Cell::new(0usize));
        let leaked_probe = Rc::clone(&leaked);
        strip.notebook.connect_switch_page(move |_, _, _| {
            if !crate::tabs::is_suppressed() {
                leaked_probe.set(leaked_probe.get() + 1);
            }
        });

        // Grow.
        let tabs = vec![tab("a.rs"), tab("b.rs"), tab("c.rs")];
        strip.sync(Pane::Main, &refs(&tabs), Some(0), true);
        assert_eq!(strip.notebook.n_pages(), 3, "one page per tab");
        assert_eq!(strip.notebook.current_page(), Some(0));

        // Select a different tab.
        strip.sync(Pane::Main, &refs(&tabs), Some(2), true);
        assert_eq!(strip.notebook.current_page(), Some(2));

        // Shrink. `remove_page` shifts the selection without emitting
        // `switch-page`, which is exactly why `sync` sets the selection
        // explicitly instead of trusting a signal.
        let fewer = vec![tab("a.rs")];
        strip.sync(Pane::Main, &refs(&fewer), Some(0), true);
        assert_eq!(strip.notebook.n_pages(), 1, "pages follow the model down");
        assert_eq!(strip.notebook.current_page(), Some(0));

        // Empty.
        strip.sync(Pane::Main, &[], None, true);
        assert_eq!(strip.notebook.n_pages(), 0);

        // An out-of-range active index must not panic or select
        // anything — `Shell` and the strip can disagree for one call
        // while a load is in flight.
        strip.sync(Pane::Main, &refs(&fewer), Some(99), true);
        assert_eq!(strip.notebook.n_pages(), 1);

        // Not one unsuppressed `switch-page` across all of the above.
        // Without the guard, the first `append_page` and every
        // `set_current_page` would each have produced one.
        assert_eq!(
            leaked.get(),
            0,
            "sync leaked switch-page signals; handlers would re-enter Shell"
        );

        // The reorder handler's pre-drag lookup. `sync` records page
        // order, so each page reports the index it currently occupies;
        // an unknown widget reports nothing rather than a wrong index.
        let three = vec![tab("a.rs"), tab("b.rs"), tab("c.rs")];
        strip.sync(Pane::Main, &refs(&three), Some(0), true);
        for i in 0..3u32 {
            let page = strip.notebook.nth_page(Some(i)).expect("page exists");
            assert_eq!(strip.index_before_reorder(&page), Some(i as usize));
        }
        let stranger: gtk::Widget = gtk::Label::new(None).upcast();
        assert_eq!(strip.index_before_reorder(&stranger), None);

        // Labels carry the display name, and are rebuilt from the model
        // on every sync — a renamed tab must not keep its old label.
        let renamed = vec![Tab {
            custom_name: Some("renamed".to_string()),
            ..tab("a.rs")
        }];
        strip.sync(Pane::Main, &refs(&renamed), Some(0), true);
        let page = strip.notebook.nth_page(Some(0)).expect("page exists");
        let label = strip.notebook.tab_label(&page).expect("tab has a label");
        assert!(
            label_text(&label).is_some_and(|t| t == "renamed"),
            "label should show the resolved display name"
        );
    }

    /// Depth-first search for the first `GtkLabel`'s text inside a tab
    /// label widget, which is an `EventBox` wrapping a box of icon +
    /// label + close button.
    fn label_text(widget: &gtk::Widget) -> Option<String> {
        use gtk::prelude::*;
        if let Some(label) = widget.downcast_ref::<gtk::Label>() {
            return Some(label.text().to_string());
        }
        let container = widget.downcast_ref::<gtk::Container>()?;
        container.children().iter().find_map(label_text)
    }
}

/// Pure tests for the clipboard target planner — no GTK / no display, so
/// they run in the default `cargo test` (unlike the `#[ignore]`d
/// GDK-dependent tests above).
#[cfg(test)]
mod clipboard_plan_tests {
    use super::{plan_clipboard_targets, ClipSlot};
    use codepp_shell::ClipboardData;

    fn text_for(plan: &[(String, ClipSlot)], atom: &str) -> Option<String> {
        plan.iter().find_map(|(a, s)| match s {
            ClipSlot::Text(t) if a == atom => Some(t.clone()),
            _ => None,
        })
    }
    fn bytes_for(plan: &[(String, ClipSlot)], atom: &str) -> Option<Vec<u8>> {
        plan.iter().find_map(|(a, s)| match s {
            ClipSlot::Bytes(b) if a == atom => Some(b.clone()),
            _ => None,
        })
    }

    #[test]
    fn plain_payload_registers_the_standard_text_atoms() {
        let plan = plan_clipboard_targets(&[ClipboardData::Plain(b"code".to_vec())]);
        assert_eq!(text_for(&plan, "text/plain").as_deref(), Some("code"));
        assert_eq!(text_for(&plan, "UTF8_STRING").as_deref(), Some("code"));
    }

    #[test]
    fn html_and_rtf_register_their_mime_atoms() {
        let plan = plan_clipboard_targets(&[
            ClipboardData::Html(b"<b>x</b>".to_vec()),
            ClipboardData::Rtf(b"{\\rtf1 x}".to_vec()),
        ]);
        assert_eq!(
            bytes_for(&plan, "text/html").as_deref(),
            Some(&b"<b>x</b>"[..])
        );
        assert_eq!(
            bytes_for(&plan, "text/rtf").as_deref(),
            Some(&b"{\\rtf1 x}"[..])
        );
        assert_eq!(
            bytes_for(&plan, "application/rtf").as_deref(),
            Some(&b"{\\rtf1 x}"[..])
        );
    }

    #[test]
    fn full_set_serves_the_plain_text_and_both_rich_targets() {
        // The shape a "Copy All" (or the fallback-augmented single copy)
        // hands the planner: one plain payload → the text atoms, plus the
        // rich MIME targets.
        let plan = plan_clipboard_targets(&[
            ClipboardData::Plain(b"code".to_vec()),
            ClipboardData::Html(b"<b>code</b>".to_vec()),
            ClipboardData::Rtf(b"{\\rtf1 code}".to_vec()),
        ]);
        let plain_atoms: Vec<_> = plan.iter().filter(|(a, _)| a == "text/plain").collect();
        assert_eq!(plain_atoms.len(), 1, "exactly one text/plain target");
        assert_eq!(text_for(&plan, "text/plain").as_deref(), Some("code"));
        assert_eq!(
            bytes_for(&plan, "text/html").as_deref(),
            Some(&b"<b>code</b>"[..])
        );
        assert_eq!(
            bytes_for(&plan, "text/rtf").as_deref(),
            Some(&b"{\\rtf1 code}"[..])
        );
    }

    #[test]
    fn empty_payload_set_plans_nothing() {
        assert!(plan_clipboard_targets(&[]).is_empty());
    }
}

#[cfg(test)]
mod swap_guard {
    use crate::source_scan::{fn_body, production_code};

    /// `with_doc` swaps the view to another document and back, and holds
    /// a reference of its own on the one it returns to across the swap.
    /// The swap away drops the view's reference, and a document only the
    /// view still held — one a tab has released — would be freed there
    /// and then bound again, dangling. The display scenario
    /// `a_document_only_the_view_holds_survives_every_swap` exercises it
    /// against a real Scintilla; this pins it where no display runs.
    #[test]
    fn with_doc_holds_the_document_it_returns_to() {
        let body = fn_body(&production_code(), "with_doc<R>");
        let at = |needle: &str| {
            body.find(needle)
                .unwrap_or_else(|| panic!("`with_doc` no longer has `{needle}`"))
        };
        let held = at("SCI_ADDREFDOCUMENT, 0, prior)");
        let away = at("SCI_SETDOCPOINTER, 0, doc)");
        let back = at("SCI_SETDOCPOINTER, 0, prior)");
        let let_go = at("SCI_RELEASEDOCUMENT, 0, prior)");
        assert!(
            held < away && away < back && back < let_go,
            "hold the document before swapping away, let go after swapping back"
        );
        let edited = at("editor.edit_unseen(|| f(self))");
        assert!(
            away < edited && edited < back,
            "an edit made behind the front keeps the start of the text as its selection"
        );
    }
}
