//! What the editor marks behind the text (Preferences → Highlighting):
//!
//! * **Smart highlighting:** every other occurrence of what is selected. By
//!   default that is whole words only, upper and lower case alike. What
//!   counts is the characters around a match, so with the `a` of `ends a
//!   command` selected, the `a` of `that` is left alone and the one in
//!   `"\\a["` is marked. More than one selection, a rectangle and a
//!   selection over several lines mark nothing, and neither does one that is
//!   not exactly a word while whole words are asked for.
//! * **Matching tags:** in HTML and XML, the tag the caret is in and the one
//!   it goes with ([`crate::tags`]).
//! * **The token styles,** which commands give: Style All Occurrences of
//!   Token to every occurrence of the selection or the word at the caret,
//!   Style One Token to the selection alone. A piece of text has one of the
//!   five styles or none, until it is cleared. They stay with the document:
//!   the shell keeps them ([`EditorHandle::token_styles`]) and puts them back
//!   where its text is loaded anew. Smart highlighting goes over them, but
//!   for the selection a style was just given to.
//!
//! All are Scintilla indicators. Indicators belong to the *document*, so a
//! tab shown in both views and the Document Map show them too; how they look
//! belongs to each view ([`EditorHandle::style_highlights`]). They are no
//! edit: neither undo nor the save point sees them.
//!
//! For smart highlighting a document of up to [`WHOLE_DOCUMENT_BYTES`] is
//! marked whole. In a larger one, or where there are more than [`MAX_MARKS`]
//! occurrences, only the part around what the view shows is, and it follows
//! the view as it scrolls.

use core::cell::{Cell, RefCell};

use codepp_core::preferences::HighlightingConfig;
pub use codepp_core::styled_text::TOKEN_STYLES;
use codepp_core::styled_text::{StyledPiece, CHECKED_BYTES, MAX_KEPT_STYLED};
use codepp_scintilla_sys::{
    sptr_t, uptr_t, Sci_CharacterRangeFull, Sci_TextRangeFull, Sci_TextToFindFull, INDIC_FULLBOX,
    INDIC_HIDDEN, SCFIND_MATCHCASE, SCFIND_WHOLEWORD, SCI_CANPASTE, SCI_CANREDO, SCI_CANUNDO,
    SCI_DOCLINEFROMVISIBLE, SCI_FINDTEXTFULL, SCI_GETCURRENTPOS, SCI_GETDOCPOINTER,
    SCI_GETFIRSTVISIBLELINE, SCI_GETINDICATORCURRENT, SCI_GETINDICATORVALUE, SCI_GETLENGTH,
    SCI_GETLEXER, SCI_GETMODEVENTMASK, SCI_GETREADONLY, SCI_GETSELECTIONEMPTY, SCI_GETSELECTIONEND,
    SCI_GETSELECTIONNEND, SCI_GETSELECTIONNSTART, SCI_GETSELECTIONS, SCI_GETSELECTIONSTART,
    SCI_GETSTYLEDTEXTFULL, SCI_INDICATORALLONFOR, SCI_INDICATORCLEARRANGE, SCI_INDICATOREND,
    SCI_INDICATORFILLRANGE, SCI_INDICATORVALUEAT, SCI_INDICSETALPHA, SCI_INDICSETFORE,
    SCI_INDICSETOUTLINEALPHA, SCI_INDICSETSTYLE, SCI_INDICSETUNDER, SCI_ISRANGEWORD,
    SCI_LINEFROMPOSITION, SCI_LINESONSCREEN, SCI_POINTXFROMPOSITION, SCI_POINTYFROMPOSITION,
    SCI_POSITIONFROMLINE, SCI_POSITIONFROMPOINT, SCI_SELECTIONISRECTANGLE, SCI_SETEMPTYSELECTION,
    SCI_SETINDICATORCURRENT, SCI_SETINDICATORVALUE, SCI_SETMODEVENTMASK, SCI_TEXTHEIGHT,
    SCI_WORDENDPOSITION, SCI_WORDSTARTPOSITION, SCLEX_HTML, SCLEX_XML, SC_UPDATE_CONTENT,
    SC_UPDATE_SELECTION, SC_UPDATE_TEXT,
};

use crate::tags::{self, Search, TagMatch};
use crate::theme::Highlights;
use crate::{EditorHandle, HostPlumbing};

/// The indicator the other occurrences use. Like the ones below, the number
/// Notepad++ uses for the same thing, outside the ones handed to plugins
/// (`NPPM_ALLOCATEINDICATOR`).
pub const OCCURRENCE_INDICATOR: uptr_t = 29;

/// The indicator of a tag and the one it goes with.
pub const TAG_INDICATOR: uptr_t = 27;

/// The indicator of those tags' attributes.
pub const TAG_ATTRIBUTE_INDICATOR: uptr_t = 26;

/// The token styles' indicators, the first style's first.
pub const TOKEN_STYLE_INDICATORS: [uptr_t; TOKEN_STYLES] = [25, 24, 23, 22, 21];

/// The largest document marked whole, and the most text searched at once in
/// a larger one.
pub const WHOLE_DOCUMENT_BYTES: sptr_t = 1024 * 1024;

/// The most marks smart highlighting makes at once.
pub const MAX_MARKS: usize = 5000;

/// The longest selection smart highlighting looks for. A longer run of word
/// characters is data, such as base64.
const MAX_WORD_BYTES: sptr_t = 256;

/// The longest token Style All Occurrences of Token looks for.
const MAX_TOKEN_BYTES: sptr_t = 4096;

/// The most places one Style All Occurrences of Token styles.
pub const MAX_STYLED: usize = 200_000;

/// And the most in one line: every paint of a line draws all its marks, those
/// out of sight too.
pub const MAX_STYLED_IN_LINE: usize = 5000;

/// How far from the caret a tag's counterpart is looked for at every update:
/// most are this near.
const NEAR_TAGS: sptr_t = 32 * 1024;
/// And if it is not there. Once for a tag, until the text changes.
const FAR_TAGS: sptr_t = 1024 * 1024;
/// Instead of that while the text is changing, so that typing in a tag that
/// has no counterpart, or none yet, stays quick.
const FAR_TAGS_TYPING: sptr_t = 64 * 1024;

/// What there is to do in a view: [`EditorHandle::can_do`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // one for each entry of a menu
pub struct CanDo {
    /// Undo.
    pub undo: bool,
    /// Redo.
    pub redo: bool,
    /// [`EditorHandle::cut`].
    pub cut: bool,
    /// [`EditorHandle::copy`].
    pub copy: bool,
    /// Delete.
    pub delete: bool,
    /// Paste.
    pub paste: bool,
    /// [`EditorHandle::style_token`].
    pub style_token: bool,
    /// [`EditorHandle::style_one_token`].
    pub style_one_token: bool,
}

/// What a document is marked for.
struct Marked {
    doc: sptr_t,
    /// The view whose selection it is.
    view: EditorHandle,
    /// The view that shows the document, and found the marks. Another than
    /// `view` for "Highlight another view".
    shown_in: EditorHandle,
    word: Vec<u8>,
    /// The search's `SCFIND_*` flags.
    flags: uptr_t,
    /// Where the selected occurrence starts. It is not marked, so that it
    /// keeps looking selected. `None` in another view's document.
    at: Option<sptr_t>,
    /// The part of the document that was searched.
    scope: (sptr_t, sptr_t),
    /// Whether text with a token style was left out: the selection is the
    /// one its style was given to, which is to be seen at once. Any later
    /// selection is marked over the styles, until it is gone.
    beside_styles: bool,
}

impl Marked {
    /// Whether these are marks in one document for a selection in another.
    fn is_for_another_view(&self) -> bool {
        self.at.is_none()
    }
}

/// The tags marked in a document.
struct Tagged {
    doc: sptr_t,
    /// The view whose caret they are for.
    view: EditorHandle,
    found: TagMatch,
}

/// What the search far from a tag came to.
struct FarTag {
    view: EditorHandle,
    doc: sptr_t,
    /// The document's length then.
    len: sptr_t,
    xml: bool,
    /// Where the tag starts.
    open: usize,
    found: Option<TagMatch>,
}

thread_local! {
    /// What is marked, one entry for a document at most. Kept here rather
    /// than on the handle, which is `Copy`. Views are driven from the UI
    /// thread only.
    static MARKED: RefCell<Vec<Marked>> = const { RefCell::new(Vec::new()) };
    /// The same for tags.
    static TAGGED: RefCell<Vec<Tagged>> = const { RefCell::new(Vec::new()) };
    /// The last search far from a tag, until the text changes.
    static FAR_TAG: RefCell<Option<FarTag>> = const { RefCell::new(None) };
    /// Preferences → Highlighting. `None` until set: the defaults.
    static OPTIONS: Cell<Option<HighlightingConfig>> = const { Cell::new(None) };
    /// The Find dialog's "Match case" and "Match whole word only".
    static FIND_OPTIONS: Cell<(bool, bool)> = const { Cell::new((false, false)) };
}

/// Mark by `options` from here on. What is marked follows at the next
/// [`EditorHandle::highlight`] or [`EditorHandle::refresh_highlights`].
pub fn set_options(options: HighlightingConfig) {
    OPTIONS.set(Some(options));
}

/// The Find dialog's two checkboxes were set to this. They count while "Use
/// Find dialog settings" is on.
pub fn set_find_options(match_case: bool, whole_word: bool) {
    FIND_OPTIONS.set((match_case, whole_word));
}

fn options() -> HighlightingConfig {
    OPTIONS.get().unwrap_or_default()
}

/// Scintilla's flags for a search.
fn search_flags(match_case: bool, whole_word: bool) -> uptr_t {
    let flag = |on: bool, flag: u32| if on { flag as uptr_t } else { 0 };
    flag(match_case, SCFIND_MATCHCASE) | flag(whole_word, SCFIND_WHOLEWORD)
}

/// Take the entry `is` finds out of `entries`, so nothing is borrowed while
/// Scintilla notifies.
fn take<T>(entries: &RefCell<Vec<T>>, is: impl Fn(&T) -> bool) -> Option<T> {
    let mut entries = entries.borrow_mut();
    let at = entries.iter().position(is)?;
    Some(entries.swap_remove(at))
}

impl EditorHandle {
    /// Draw the marks in this view's colours, behind the text.
    pub fn style_highlights(&self, colours: &Highlights) {
        let set = |indicator, back: u32| {
            let set = |msg, value: usize| {
                self.send(msg, indicator, value as sptr_t);
            };
            set(SCI_INDICSETSTYLE, INDIC_FULLBOX);
            set(SCI_INDICSETFORE, back as usize);
            set(SCI_INDICSETALPHA, 255);
            set(SCI_INDICSETOUTLINEALPHA, 255);
            set(SCI_INDICSETUNDER, 1);
        };
        set(OCCURRENCE_INDICATOR, colours.occurrence);
        set(TAG_INDICATOR, colours.tag);
        set(TAG_ATTRIBUTE_INDICATOR, colours.tag_attribute);
        for (indicator, back) in TOKEN_STYLE_INDICATORS.into_iter().zip(colours.tokens) {
            set(indicator, back);
        }
    }

    /// Mark what this view's selection and caret ask for, and unmark what
    /// they no longer do. Call it from the view's `SCN_UPDATEUI` with that
    /// notification's `updated` flags; `other` is the other view, if it is
    /// shown. With nothing selected and nothing marked, which is the case
    /// while typing, it costs a few direct calls.
    pub fn highlight(&self, updated: i32, other: Option<&EditorHandle>) {
        self.mark_occurrences(updated, other);
        self.mark_tags(updated);
    }

    /// Mark both views anew, after [`set_options`]. This one, the view in
    /// front, comes last, so that its selection counts.
    pub fn refresh_highlights(&self, other: Option<&EditorHandle>) {
        let everything = SC_UPDATE_SELECTION | SC_UPDATE_TEXT;
        if let Some(other) = other {
            other.highlight(everything, Some(self));
        }
        self.highlight(everything, other);
        // The text has not changed, so a counterpart far away counts too.
        for view in other.into_iter().chain([self]) {
            view.mark_tags(SC_UPDATE_SELECTION);
        }
    }

    fn doc(&self) -> sptr_t {
        self.send(SCI_GETDOCPOINTER, 0, 0)
    }

    fn is(&self, other: &EditorHandle) -> bool {
        self.view_key() == other.view_key()
    }

    fn mark_occurrences(&self, updated: i32, other: Option<&EditorHandle>) {
        let options = options().smart;
        let (match_case, whole_word) = if options.find_settings {
            FIND_OPTIONS.get()
        } else {
            (options.match_case, options.whole_word)
        };
        let flags = search_flags(match_case, whole_word);
        let both = options.enabled && options.another_view;
        let doc = self.doc();
        let selected = options
            .enabled
            .then(|| self.selected_text(whole_word))
            .flatten();
        let old = MARKED.with(|marked| take(marked, |m| m.doc == doc));
        // Marked for a selection in the other view, which shows this
        // document too or marks this one as well. Asked of that view itself,
        // which may have been given another document without a paint, and so
        // without a notification, since.
        let theirs = old.as_ref().is_some_and(|m| {
            !m.view.is(self)
                && if m.is_for_another_view() {
                    both && other.is_some_and(|other| m.view.is(other)) && Self::still_selected(m)
                } else {
                    m.view.doc() == doc
                }
        });

        // Only something newly selected here takes the marks over: were any
        // notification enough, two views with a selection in each would take
        // turns for ever, each one's marks notifying the other.
        let takes_over = selected.is_some() && updated & SC_UPDATE_SELECTION != 0;
        let new = if theirs && !takes_over {
            old.map(|m| {
                let current = !m.is_for_another_view()
                    || (updated & SC_UPDATE_TEXT == 0 && self.covers_what_shows(m.scope));
                if current {
                    m
                } else {
                    self.mark_text(m.view, doc, None, m.word, m.flags, m.beside_styles)
                }
            })
        } else {
            match (old, selected) {
                (None, None) => None,
                (Some(_), None) => {
                    self.replace_marks(OCCURRENCE_INDICATOR, &[]);
                    None
                }
                (old, Some((at, word))) => {
                    let edited = updated & SC_UPDATE_TEXT != 0;
                    let same =
                        old.filter(|m| m.view.is(self) && m.word == word && m.flags == flags);
                    // An edit can have moved the selection, which is not a
                    // new one for that.
                    let beside_styles = same
                        .as_ref()
                        .is_some_and(|m| m.beside_styles && (edited || m.at == Some(at)));
                    let current = same
                        .filter(|m| !edited && m.at == Some(at) && self.covers_what_shows(m.scope));
                    Some(current.unwrap_or_else(|| {
                        self.mark_text(*self, doc, Some(at), word, flags, beside_styles)
                    }))
                }
            }
        };
        // Nothing of its own, in a document this view has only now been given
        // say: what is selected in the other view.
        let new = new.or_else(|| {
            let other = other.filter(|_| both)?;
            let there = other.doc();
            let (word, flags) = MARKED.with(|marked| {
                let marked = marked.borrow();
                let own =
                    |m: &&Marked| m.doc == there && m.view.is(other) && !m.is_for_another_view();
                marked.iter().find(own).map(|m| (m.word.clone(), m.flags))
            })?;
            (there != doc).then(|| self.mark_text(*other, doc, None, word, flags, false))
        });
        let mine = new
            .as_ref()
            .filter(|m| both && m.view.is(self) && !m.is_for_another_view())
            .map(|m| (m.word.clone(), m.flags));
        if let Some(new) = new {
            MARKED.with(|marked| marked.borrow_mut().push(new));
        }
        self.mark_other_view(other, mine, takes_over);
    }

    /// Whether the selection `m` was made for is still marked in its own
    /// view's document.
    fn still_selected(m: &Marked) -> bool {
        let doc = m.view.doc();
        MARKED.with(|marked| {
            marked.borrow().iter().any(|own| {
                own.doc == doc
                    && own.view.is(&m.view)
                    && !own.is_for_another_view()
                    && own.word == m.word
                    && own.flags == m.flags
            })
        })
    }

    /// "Highlight another view": mark `mine`, what is selected here and how
    /// it is searched for, in the document `other` shows, and unmark what
    /// was marked elsewhere for an earlier selection here. A selection of
    /// that view's own stays marked until something new is selected here.
    fn mark_other_view(
        &self,
        other: Option<&EditorHandle>,
        mine: Option<(Vec<u8>, uptr_t)>,
        takes_over: bool,
    ) {
        let mut wanted = None;
        if let (Some(other), Some((word, flags))) = (other, mine) {
            let there = other.doc();
            if there != self.doc() {
                wanted = Some(there);
                let keep = MARKED.with(|marked| {
                    marked.borrow().iter().any(|m| {
                        m.doc == there
                            && if m.is_for_another_view() {
                                m.view.is(self) && m.word == word && m.flags == flags
                            } else {
                                m.view.is(other) && !takes_over
                            }
                    })
                });
                if !keep {
                    drop(MARKED.with(|marked| take(marked, |m| m.doc == there)));
                    let new = other.mark_text(*self, there, None, word, flags, false);
                    MARKED.with(|marked| marked.borrow_mut().push(new));
                }
            }
        }
        // A document no view shows any more keeps its entry, and is unmarked
        // when it is shown again.
        while let Some(stale) = MARKED.with(|marked| {
            take(marked, |m| {
                m.is_for_another_view()
                    && m.view.is(self)
                    && Some(m.doc) != wanted
                    && m.shown_in.doc() == m.doc
            })
        }) {
            stale.shown_in.replace_marks(OCCURRENCE_INDICATOR, &[]);
        }
    }

    /// Mark the tag the caret is in and the one it goes with.
    fn mark_tags(&self, updated: i32) {
        if updated & (SC_UPDATE_SELECTION | SC_UPDATE_TEXT | SC_UPDATE_CONTENT) == 0 {
            return;
        }
        let doc = self.doc();
        let found = self.tags_at_caret(doc, updated & SC_UPDATE_TEXT != 0);
        let old = TAGGED.with(|tagged| take(tagged, |t| t.doc == doc));
        // As for the occurrences.
        let theirs = old
            .as_ref()
            .is_some_and(|t| !t.view.is(self) && t.view.doc() == doc);
        let takes_over = found.is_some() && updated & SC_UPDATE_SELECTION != 0;
        let new = if theirs && !takes_over {
            old
        } else {
            let same =
                updated & SC_UPDATE_TEXT == 0 && old.as_ref().map(|t| &t.found) == found.as_ref();
            if !same {
                let (tags, attributes) = found
                    .as_ref()
                    .map_or((&[][..], &[][..]), |f| (&f.tags, &f.attributes));
                let marks = |ranges: &[tags::Range]| -> Vec<(sptr_t, sptr_t)> {
                    ranges
                        .iter()
                        .map(|(a, b)| (*a as sptr_t, *b as sptr_t))
                        .collect()
                };
                self.replace_marks(TAG_INDICATOR, &marks(tags));
                self.replace_marks(TAG_ATTRIBUTE_INDICATOR, &marks(attributes));
            }
            found.map(|found| Tagged {
                doc,
                view: *self,
                found,
            })
        };
        if let Some(new) = new {
            TAGGED.with(|tagged| tagged.borrow_mut().push(new));
        }
    }

    /// What to mark for the tag the caret is in, in the document's
    /// positions, by the preferences. `changed` says that the text has
    /// changed since the last time.
    fn tags_at_caret(&self, doc: sptr_t, changed: bool) -> Option<TagMatch> {
        if changed {
            FAR_TAG.take();
        }
        if !options().tags.enabled {
            return None;
        }
        let lexer = self.send(SCI_GETLEXER, 0, 0);
        if lexer != SCLEX_HTML && lexer != SCLEX_XML {
            return None;
        }
        let xml = lexer == SCLEX_XML;
        let open = match self.find_tags(NEAR_TAGS, xml) {
            Search::NoTag => return None,
            Search::Found(found) => return Some(found),
            Search::Unmatched(open) => open,
        };
        let far = |reach| match self.find_tags(reach, xml) {
            Search::Found(found) => Some(found),
            Search::NoTag | Search::Unmatched(_) => None,
        };
        if changed {
            return far(FAR_TAGS_TYPING);
        }
        let len = self.send(SCI_GETLENGTH, 0, 0);
        let known = FAR_TAG
            .take()
            .filter(|t| t.view.is(self) && (t.doc, t.len, t.xml, t.open) == (doc, len, xml, open));
        let known = known.unwrap_or_else(|| FarTag {
            view: *self,
            doc,
            len,
            xml,
            open,
            found: far(FAR_TAGS),
        });
        let found = known.found.clone();
        FAR_TAG.set(Some(known));
        found
    }

    /// The tag the caret is in and its counterpart, both at most `reach`
    /// bytes away, in the document's positions.
    fn find_tags(&self, reach: sptr_t, xml: bool) -> Search {
        let options = options().tags;
        let caret = self.send(SCI_GETCURRENTPOS, 0, 0);
        let start = (caret - reach).max(0);
        let end = (caret + reach).min(self.send(SCI_GETLENGTH, 0, 0));
        // Far from what shows, the styles can be from before an edit. They
        // moved with the text.
        let (text, styles) = self.styled_text(start, end);
        let at = (caret - start) as usize;
        let start = start as usize;
        match tags::find(&text, &styles, at, options.other_zones, xml) {
            Search::NoTag => Search::NoTag,
            Search::Unmatched(open) => Search::Unmatched(open + start),
            Search::Found(mut found) => {
                if !options.attributes {
                    found.attributes.clear();
                }
                for range in found.tags.iter_mut().chain(&mut found.attributes) {
                    range.0 += start;
                    range.1 += start;
                }
                Search::Found(found)
            }
        }
    }

    /// The bytes from `start` to `end`, and the style of each.
    fn styled_text(&self, start: sptr_t, end: sptr_t) -> (Vec<u8>, Vec<u8>) {
        let mut cells = vec![0u8; (end - start) as usize * 2 + 2];
        let mut range = Sci_TextRangeFull {
            chrg: Sci_CharacterRangeFull {
                cp_min: start,
                cp_max: end,
            },
            text: cells.as_mut_ptr().cast(),
        };
        self.send(SCI_GETSTYLEDTEXTFULL, 0, &raw mut range as sptr_t);
        cells.truncate(cells.len() - 2);
        (
            cells.iter().step_by(2).copied().collect(),
            cells.iter().skip(1).step_by(2).copied().collect(),
        )
    }

    /// Style All Occurrences of Token: put `style`, counted from 0, behind
    /// every occurrence of the selection, or of the word at the caret where
    /// nothing is selected, the first [`MAX_STYLED`] of them, and the first
    /// [`MAX_STYLED_IN_LINE`] of a line.
    pub fn style_token(&self, style: usize) {
        let options = options().style_all;
        let Some(mut token) = self.token() else {
            return;
        };
        token.push(0);
        let flags = search_flags(options.match_case, options.whole_word);
        let everything = (0, self.send(SCI_GETLENGTH, 0, 0));
        let mut found = self.find_text(&token, flags, everything, MAX_STYLED);
        let (mut line, mut in_line) = (-1, 0);
        found.retain(|(start, _)| {
            let of = self.send(SCI_LINEFROMPOSITION, *start as uptr_t, 0);
            in_line = if of == line { in_line + 1 } else { 1 };
            line = of;
            in_line <= MAX_STYLED_IN_LINE
        });
        self.give_style(style, &found);
        token.pop();
        self.mark_anew(Some(&token));
    }

    /// Style One Token: put `style`, counted from 0, behind what is
    /// selected, each selection of several, or behind the word at the main
    /// caret where nothing is.
    pub fn style_one_token(&self, style: usize) {
        self.give_style(style, &self.selected_ranges());
    }

    /// Put the caret at a right click at (`x`, `y`), as
    /// `SCI_POSITIONFROMPOINT` takes them, unless that is in what is selected.
    /// Scintilla does it itself on Windows and Linux.
    pub fn caret_to_right_click(&self, x: i32, y: i32) {
        let at = self.send(SCI_POSITIONFROMPOINT, x.max(0) as uptr_t, y as sptr_t);
        let selected = self.send(SCI_GETSELECTIONS, 0, 0) as uptr_t;
        let inside = (0..selected).any(|n| {
            let (start, end) = (
                self.send(SCI_GETSELECTIONNSTART, n, 0),
                self.send(SCI_GETSELECTIONNEND, n, 0),
            );
            start < end && (start..=end).contains(&at)
        });
        if !inside {
            self.send(SCI_SETEMPTYSELECTION, at as uptr_t, 0);
        }
    }

    /// The point below the caret, in the view's own pixels, for a menu the
    /// keyboard asked for. Inside the text the view shows, also where the
    /// caret has been scrolled out of it.
    #[must_use]
    pub fn point_below_caret(&self) -> (i32, i32) {
        let caret = self.send(SCI_GETCURRENTPOS, 0, 0);
        let line = usize::try_from(self.send(SCI_LINEFROMPOSITION, caret as uptr_t, 0));
        let height = self.send(SCI_TEXTHEIGHT, line.unwrap_or(0), 0);
        let bottom = self.send(SCI_LINESONSCREEN, 0, 0).saturating_mul(height);
        let x = self.send(SCI_POINTXFROMPOSITION, 0, caret).max(0);
        let y = self.send(SCI_POINTYFROMPOSITION, 0, caret);
        let y = y.saturating_add(height).clamp(0, bottom.max(0));
        let whole = |v| i32::try_from(v).unwrap_or(0);
        (whole(x), whole(y))
    }

    /// What there is to do in this view as it stands, for its context menu.
    #[must_use]
    pub fn can_do(&self) -> CanDo {
        let yes = |message| self.send(message, 0, 0) != 0;
        let writable = !yes(SCI_GETREADONLY);
        let selected = !yes(SCI_GETSELECTIONEMPTY);
        let line = crate::editing::options().copy_line;
        CanDo {
            undo: writable && yes(SCI_CANUNDO),
            redo: writable && yes(SCI_CANREDO),
            cut: writable && (selected || line),
            copy: selected || line,
            delete: writable && selected,
            paste: yes(SCI_CANPASTE),
            style_token: self.token().is_some(),
            style_one_token: !self.selected_ranges().is_empty(),
        }
    }

    /// Clear Style: take `style`, counted from 0, or every style off the
    /// document.
    pub fn clear_token_styles(&self, style: Option<usize>) {
        for (i, indicator) in TOKEN_STYLE_INDICATORS.into_iter().enumerate() {
            if style.is_none_or(|style| style == i) {
                self.replace_marks(indicator, &[]);
            }
        }
        self.mark_anew(None);
    }

    /// The pieces of the document that have a token style, in order, the
    /// first [`MAX_KEPT_STYLED`] of them.
    #[must_use]
    pub fn token_styles(&self) -> Vec<StyledPiece> {
        let len = self.send(SCI_GETLENGTH, 0, 0);
        let mut pieces = Vec::new();
        for (style, indicator) in (0_u8..).zip(TOKEN_STYLE_INDICATORS) {
            let (mut at, mut kept) = (0, 0);
            while at < len && kept < MAX_KEPT_STYLED {
                let end = self.send(SCI_INDICATOREND, indicator, at);
                // The document has it nowhere.
                if end <= at {
                    break;
                }
                if self.send(SCI_INDICATORVALUEAT, indicator, at) != 0 {
                    pieces.push(StyledPiece {
                        style,
                        start: at as u64,
                        len: (end - at) as u64,
                        check: 0,
                    });
                    kept += 1;
                }
                at = end;
            }
        }
        pieces.sort_unstable_by_key(|piece| (piece.start, piece.style));
        pieces.truncate(MAX_KEPT_STYLED);
        // Reading the text is what takes time: only for those that are kept.
        for piece in &mut pieces {
            piece.check = self.check_piece(piece.start as usize, piece.len as usize);
        }
        pieces
    }

    /// Give the document the styles `pieces` names, where the text is still
    /// what it was: the file can have changed since, and `session.xml` can
    /// name anything.
    pub fn apply_token_styles(&self, pieces: &[StyledPiece]) {
        let len = self.send(SCI_GETLENGTH, 0, 0);
        for (style, indicator) in (0_u8..).zip(TOKEN_STYLE_INDICATORS) {
            let still_there = |piece: &&StyledPiece| {
                let end = piece.start.checked_add(piece.len);
                piece.style == style
                    && piece.len > 0
                    && end.is_some_and(|end| end <= len as u64)
                    && self.check_piece(piece.start as usize, piece.len as usize) == piece.check
            };
            let marks: Vec<_> = pieces
                .iter()
                .take(MAX_KEPT_STYLED)
                .filter(still_there)
                .map(|p| (p.start as sptr_t, (p.start + p.len) as sptr_t))
                .collect();
            if !marks.is_empty() {
                self.with_indicator(indicator, || self.fill(&marks));
            }
        }
    }

    /// The check of the document's text from `start`, `len` bytes of it.
    fn check_piece(&self, start: usize, len: usize) -> u32 {
        let end = len.min(CHECKED_BYTES);
        let text = |at| self.get_range_bytes(at, end).unwrap_or_default();
        let tail = if len > CHECKED_BYTES {
            text(start + len - end)
        } else {
            Vec::new()
        };
        StyledPiece::check_of(&text(start), &tail)
    }

    /// Give `ranges` the token style `style` and no other.
    fn give_style(&self, style: usize, ranges: &[(sptr_t, sptr_t)]) {
        let Some(&indicator) = TOKEN_STYLE_INDICATORS.get(style) else {
            return;
        };
        if ranges.is_empty() {
            return;
        }
        for other in TOKEN_STYLE_INDICATORS {
            if other != indicator && self.has_indicator(other) {
                self.with_indicator(other, || {
                    for (start, end) in ranges {
                        self.send(SCI_INDICATORCLEARRANGE, *start as uptr_t, end - start);
                    }
                });
            }
        }
        self.with_indicator(indicator, || self.fill(ranges));
    }

    /// Whether the document may have `indicator` somewhere.
    fn has_indicator(&self, indicator: uptr_t) -> bool {
        self.send(SCI_INDICATOREND, indicator, 0) != 0
    }

    /// Mark the document's occurrences again, once their token styles have
    /// come or gone: from here on beside the styles, if the marks are for the
    /// token one was `given` to.
    fn mark_anew(&self, given: Option<&[u8]>) {
        let doc = self.doc();
        if let Some(m) = MARKED.with(|marked| take(marked, |m| m.doc == doc)) {
            let given = given.is_some_and(|token| token.eq_ignore_ascii_case(&m.word));
            let beside_styles = given || m.beside_styles;
            let new = self.mark_text(m.view, doc, m.at, m.word, m.flags, beside_styles);
            MARKED.with(|marked| marked.borrow_mut().push(new));
        }
    }

    /// The word at `at`, empty if there is none.
    fn word_at(&self, at: sptr_t) -> (sptr_t, sptr_t) {
        (
            self.send(SCI_WORDSTARTPOSITION, at as uptr_t, 1),
            self.send(SCI_WORDENDPOSITION, at as uptr_t, 1),
        )
    }

    /// What Style All Occurrences of Token looks for: the selection, or the
    /// word at the caret.
    fn token(&self) -> Option<Vec<u8>> {
        let mut start = self.send(SCI_GETSELECTIONSTART, 0, 0);
        let mut end = self.send(SCI_GETSELECTIONEND, 0, 0);
        if start == end {
            (start, end) = self.word_at(start);
        }
        self.one_selection(start, end, MAX_TOKEN_BYTES)
    }

    /// Everything selected, or the word at the main caret where nothing is.
    fn selected_ranges(&self) -> Vec<(sptr_t, sptr_t)> {
        let count = self.send(SCI_GETSELECTIONS, 0, 0) as uptr_t;
        let mut ranges: Vec<_> = (0..count.min(MAX_STYLED))
            .map(|n| {
                (
                    self.send(SCI_GETSELECTIONNSTART, n, 0),
                    self.send(SCI_GETSELECTIONNEND, n, 0),
                )
            })
            .filter(|(start, end)| start < end)
            .collect();
        if ranges.is_empty() {
            ranges.push(self.word_at(self.send(SCI_GETCURRENTPOS, 0, 0)));
            ranges.retain(|(start, end)| start < end);
        }
        ranges
    }

    /// Forget what is marked for this view, which is about to be destroyed.
    /// Another view of the document asks it which one it shows. The
    /// backends' own views live as long as the process and need no call.
    pub fn forget_highlights(&self) {
        MARKED.with(|marked| {
            marked
                .borrow_mut()
                .retain(|m| !m.view.is(self) && !m.shown_in.is(self));
        });
        TAGGED.with(|tagged| tagged.borrow_mut().retain(|t| !t.view.is(self)));
        FAR_TAG.take();
    }

    /// Run `print` with the marks that follow the selection and the caret
    /// not drawn by this view: they are for the screen, and paper would show
    /// them for wherever the caret happens to be. The styles the user gave
    /// to tokens are printed.
    pub fn without_highlights<R>(&self, print: impl FnOnce() -> R) -> R {
        let doc = self.doc();
        let set = |style: usize| {
            for indicator in [OCCURRENCE_INDICATOR, TAG_INDICATOR, TAG_ATTRIBUTE_INDICATOR] {
                self.send(SCI_INDICSETSTYLE, indicator, style as sptr_t);
            }
        };
        // Setting a style makes Scintilla work out every style again, so
        // only where there is something to hide.
        if !MARKED.with(|marked| marked.borrow().iter().any(|m| m.doc == doc))
            && !TAGGED.with(|tagged| tagged.borrow().iter().any(|t| t.doc == doc))
        {
            return print();
        }
        set(INDIC_HIDDEN);
        let out = print();
        set(INDIC_FULLBOX);
        out
    }

    /// The text from `start` to `end`, if there is one plain selection or
    /// caret, and the text is not empty, at most `longest` bytes, and one a
    /// search can take.
    fn one_selection(&self, start: sptr_t, end: sptr_t, longest: sptr_t) -> Option<Vec<u8>> {
        let usable = start < end
            && end - start <= longest
            && self.send(SCI_GETSELECTIONS, 0, 0) == 1
            && self.send(SCI_SELECTIONISRECTANGLE, 0, 0) == 0;
        if !usable {
            return None;
        }
        let text = self.get_range_bytes(start as usize, (end - start) as usize)?;
        // The search takes a C string.
        (!text.contains(&0)).then_some(text)
    }

    /// Where the selection starts and its text, if it is what smart
    /// highlighting takes: on one line, and exactly one word if
    /// `whole_word`.
    fn selected_text(&self, whole_word: bool) -> Option<(sptr_t, Vec<u8>)> {
        let start = self.send(SCI_GETSELECTIONSTART, 0, 0);
        let end = self.send(SCI_GETSELECTIONEND, 0, 0);
        let text = self.one_selection(start, end, MAX_WORD_BYTES)?;
        let one_word = || {
            // Word edges at both ends. Asked first, because the two calls
            // below walk to the ends of the run the selection is in, which
            // in a file of base64 can be megabytes away.
            self.send(SCI_ISRANGEWORD, start as uptr_t, end) != 0
                // 1: a run of word characters, and not of blanks or
                // punctuation.
                && self.send(SCI_WORDENDPOSITION, start as uptr_t, 1) == end
                && self.send(SCI_WORDSTARTPOSITION, end as uptr_t, 1) == start
        };
        let usable = if whole_word {
            one_word()
        } else {
            !text.iter().any(|b| matches!(b, b'\r' | b'\n'))
        };
        usable.then_some((start, text))
    }

    /// Find `word`, mark it everywhere in this view's document but at `at`,
    /// for the selection of `view`, and say what was done. With
    /// `beside_styles`, what has a token style is left out.
    fn mark_text(
        &self,
        view: EditorHandle,
        doc: sptr_t,
        at: Option<sptr_t>,
        word: Vec<u8>,
        flags: uptr_t,
        beside_styles: bool,
    ) -> Marked {
        let mut needle = word.clone();
        needle.push(0);
        let find = |scope| self.find_text(&needle, flags, scope, MAX_MARKS + 1);
        let len = self.send(SCI_GETLENGTH, 0, 0);
        let mut scope = (0, len);
        let whole = (len <= WHOLE_DOCUMENT_BYTES)
            .then(|| find(scope))
            .filter(|found| found.len() <= MAX_MARKS);
        let mut found = whole.unwrap_or_else(|| {
            // With a screen either side, so that not every line scrolled is
            // a new search.
            if let Some(lines) = self.shown_lines(1) {
                let found = find(lines);
                // More than are marked could be used up before what shows.
                if found.len() <= MAX_MARKS {
                    scope = lines;
                    return found;
                }
            }
            scope = self.shown_range();
            find(scope)
        });
        found.truncate(MAX_MARKS);
        let styles = TOKEN_STYLE_INDICATORS
            .into_iter()
            .filter(|&indicator| beside_styles && self.has_indicator(indicator))
            .fold(0, |bits, indicator| bits | 1 << indicator);
        found.retain(|(start, _)| {
            let on = || self.send(SCI_INDICATORALLONFOR, *start as uptr_t, 0);
            Some(*start) != at && (styles == 0 || on() & styles == 0)
        });
        self.replace_marks(OCCURRENCE_INDICATOR, &found);
        Marked {
            doc,
            view,
            shown_in: *self,
            word,
            flags,
            at,
            scope,
            beside_styles,
        }
    }

    /// The places the NUL-terminated `needle` is found in `scope`, at most
    /// `most`. Leaves the search target, which a plugin may be using, alone.
    fn find_text(
        &self,
        needle: &[u8],
        flags: uptr_t,
        scope: (sptr_t, sptr_t),
        most: usize,
    ) -> Vec<(sptr_t, sptr_t)> {
        debug_assert_eq!(needle.last(), Some(&0));
        let mut found = Vec::new();
        let mut from = scope.0;
        while found.len() < most {
            let mut find = Sci_TextToFindFull {
                chrg: Sci_CharacterRangeFull {
                    cp_min: from,
                    cp_max: scope.1,
                },
                text: needle.as_ptr().cast(),
                chrg_text: Sci_CharacterRangeFull::default(),
            };
            let at = self.send(SCI_FINDTEXTFULL, flags, &raw mut find as sptr_t);
            let end = find.chrg_text.cp_max;
            if at < 0 || end <= from {
                break;
            }
            found.push((at, end));
            from = end;
        }
        found
    }

    /// The lines the view shows, whole, and `screens` screens more either
    /// side; `None` if that is more than [`WHOLE_DOCUMENT_BYTES`].
    fn shown_lines(&self, screens: sptr_t) -> Option<(sptr_t, sptr_t)> {
        let rows = self.send(SCI_LINESONSCREEN, 0, 0).max(1);
        let first = self.send(SCI_GETFIRSTVISIBLELINE, 0, 0);
        let line = |row: sptr_t| self.send(SCI_DOCLINEFROMVISIBLE, row.max(0) as uptr_t, 0);
        let start = self.send(
            SCI_POSITIONFROMLINE,
            line(first - rows * screens) as uptr_t,
            0,
        );
        // The row after the last whole one may show in part.
        let last = line(first + rows * (screens + 1));
        let end = match self.send(SCI_POSITIONFROMLINE, last as uptr_t + 1, 0) {
            // The document has no such line.
            end if end < 0 => self.send(SCI_GETLENGTH, 0, 0),
            end => end,
        };
        (end - start <= WHOLE_DOCUMENT_BYTES).then_some((start, end))
    }

    /// The part of the document the view shows. One long line can hold
    /// megabytes, so where whole lines are too much it starts and ends
    /// inside a line where the view does, and is cut to
    /// [`WHOLE_DOCUMENT_BYTES`]. Asking for a point lays its line out, so
    /// only lines on screen are asked for.
    fn shown_range(&self) -> (sptr_t, sptr_t) {
        if let Some(lines) = self.shown_lines(0) {
            return lines;
        }
        let rows = self.send(SCI_LINESONSCREEN, 0, 0).max(1);
        let bottom = self.send(SCI_TEXTHEIGHT, 0, 0).max(1) * rows - 1;
        let start = self.send(SCI_POSITIONFROMPOINT, 0, 0);
        // Far right of any window, so the last line counts to its end.
        let end = self.send(SCI_POSITIONFROMPOINT, 1 << 20, bottom);
        // A word cut by the left edge starts before it.
        let start = (start - MAX_WORD_BYTES).max(0);
        (start, end.clamp(start, start + WHOLE_DOCUMENT_BYTES))
    }

    /// Whether everything the view shows was searched.
    fn covers_what_shows(&self, scope: (sptr_t, sptr_t)) -> bool {
        if scope == (0, self.send(SCI_GETLENGTH, 0, 0)) {
            return true;
        }
        let (start, end) = self.shown_range();
        scope.0 <= start && end <= scope.1
    }

    /// Make `marks` the document's only ones of `indicator`.
    fn replace_marks(&self, indicator: uptr_t, marks: &[(sptr_t, sptr_t)]) {
        self.with_indicator(indicator, || {
            self.send(SCI_INDICATORCLEARRANGE, 0, self.send(SCI_GETLENGTH, 0, 0));
            self.fill(marks);
        });
    }

    /// Give `marks` the current indicator.
    fn fill(&self, marks: &[(sptr_t, sptr_t)]) {
        for (start, end) in marks {
            self.send(SCI_INDICATORFILLRANGE, *start as uptr_t, end - start);
        }
    }

    /// Run `fill` with `indicator` as the current one.
    fn with_indicator(&self, indicator: uptr_t, fill: impl FnOnce()) {
        // Not an edit anybody made: plugins are not told, and this view
        // does not notify the host once for every mark either. The mask is
        // emptied, because any one of a change's flags gets it through, and
        // marks have one more than their own (`SC_PERFORMED_USER`).
        let _plumbing = HostPlumbing::enter();
        let mask = self.send(SCI_GETMODEVENTMASK, 0, 0);
        self.send(SCI_SETMODEVENTMASK, 0, 0);
        // Which indicator is current is the document's, and a plugin may
        // have chosen one. Choosing one resets the value it is filled with.
        let current = self.send(SCI_GETINDICATORCURRENT, 0, 0);
        let value = self.send(SCI_GETINDICATORVALUE, 0, 0);
        self.send(SCI_SETINDICATORCURRENT, indicator, 0);
        fill();
        self.send(SCI_SETINDICATORCURRENT, current as uptr_t, 0);
        self.send(SCI_SETINDICATORVALUE, value as uptr_t, 0);
        self.send(SCI_SETMODEVENTMASK, mask as uptr_t, 0);
    }
}

#[cfg(test)]
mod tests {
    /// The code of a backend's source file, without whitespace and comment
    /// lines. Read here because each backend builds on its own platform only.
    fn code(source: &str) -> String {
        source
            .lines()
            .map(str::trim)
            .filter(|line| !line.starts_with("//"))
            .flat_map(str::split_whitespace)
            .collect()
    }

    /// Whether `parts` follow each other in `code`, the first at most
    /// `within` bytes before the last.
    fn in_order(code: &str, parts: &[&str], within: usize) -> bool {
        code.match_indices(parts[0]).any(|(start, _)| {
            let mut at = start;
            parts.iter().all(|part| {
                let found = code[at..].find(part).map(|i| at + i);
                at = found.map_or(at, |i| i + part.len());
                found.is_some()
            }) && at - start <= within
        })
    }

    #[test]
    fn every_backend_marks_and_follows_the_settings() {
        let win32 = code(include_str!("../../ui_win32/src/lib.rs"));
        let gtk = code(include_str!("../../ui_gtk/src/lib.rs"));
        let gtk_search = code(include_str!("../../ui_gtk/src/search.rs"));
        let gtk_prefs = code(include_str!("../../ui_gtk/src/preferences.rs"));
        let cocoa = code(include_str!("../../ui_cocoa/src/lib.rs"));
        let cocoa_search = code(include_str!("../../ui_cocoa/src/search.rs"));
        let cocoa_prefs = code(include_str!("../../ui_cocoa/src/preferences.rs"));
        // The marks, on every update of either view, once the state's borrow
        // has ended.
        for (source, parts) in [
            (
                &win32,
                [
                    "elseifnmhdr.code==SCN_UPDATEUI{",
                    "});ifletSome((view,other,",
                    "view.highlight(updated,other.as_ref());",
                    "elseifnmhdr.code==SCN_FOCUSIN",
                ],
            ),
            (
                &gtk,
                [
                    "ifletSome(updated)=ui_updated(values){",
                    "letother=with_state(|st|st.shown_beside(pane)).flatten();",
                    "editor.highlight(updated,other.as_ref());",
                    "}",
                ],
            ),
            (
                &cocoa,
                [
                    "ifcode==codepp_scintilla_sys::SCN_UPDATEUI{",
                    "with_state(|st|Some((st.view(pane)?,st.shown_beside(pane)))).flatten(){",
                    "editor.highlight(updated,other.as_ref());",
                    "}",
                ],
            ),
        ] {
            assert!(in_order(source, &parts, 2500), "{}", parts[2]);
        }
        // Marked anew when Preferences closes and when a Find option they
        // can follow is clicked, again with no borrow.
        for (source, parts) in [
            (
                &win32,
                [
                    "shell.apply_editor_preferences(&mutui);Some(changed)}",
                    "unsafe{refresh_highlights(hwnd)};",
                ],
            ),
            (
                &gtk_prefs,
                [
                    "shell.apply_editor_preferences(&mutui);});",
                    "crate::menu::refresh_highlights();",
                ],
            ),
            (
                &cocoa_prefs,
                [
                    "shell.apply_editor_preferences(&mutui);});",
                    "crate::refresh_highlights();",
                ],
            ),
            (
                &win32,
                [
                    "occurrences::set_find_options(",
                    "refresh_highlights(state.main_hwnd);",
                ],
            ),
            (
                &gtk_search,
                [
                    "occurrences::set_find_options(",
                    "crate::menu::refresh_highlights();",
                ],
            ),
            (
                &cocoa_search,
                [
                    "occurrences::set_find_options(",
                    "crate::refresh_highlights();",
                ],
            ),
        ] {
            assert!(in_order(source, &parts, 220), "{parts:?}");
        }
    }
}
