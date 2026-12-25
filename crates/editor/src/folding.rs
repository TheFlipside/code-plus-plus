//! The fold margin, and the commands of View that fold.
//!
//! Which lines start a fold, and how deep each line is in one, is the
//! lexer's to say, and belongs to the document. Which folds are contracted is
//! the view's. The margin beside the text shows both, and Scintilla handles a
//! click in it by itself: a plain one folds or unfolds, one with Shift unfolds
//! everything inside too, one with Ctrl folds or unfolds everything inside
//! too, and one with both keys every fold there is.
//!
//! The margin is there only while the view's lexer folds
//! ([`lexer_folds`]), as in Notepad++, so plain text has no empty strip
//! beside it. What it looks like is Preferences → Margins/Border/Edge's
//! ([`FoldMarginStyle`]).

use core::cell::Cell;

use codepp_core::preferences::{FoldMarginStyle, MarginsConfig};
use codepp_scintilla_sys::{
    sptr_t, uptr_t, SCI_COLOURISE, SCI_CONTRACTEDFOLDNEXT, SCI_ENSUREVISIBLE, SCI_FOLDALL,
    SCI_FOLDLINE, SCI_GETCURRENTPOS, SCI_GETENDSTYLED, SCI_GETFIRSTVISIBLELINE,
    SCI_GETFOLDEXPANDED, SCI_GETFOLDLEVEL, SCI_GETFOLDPARENT, SCI_GETLENGTH, SCI_GETLEXERLANGUAGE,
    SCI_GETLINECOUNT, SCI_GETLINEVISIBLE, SCI_GETSELECTIONEND, SCI_GETSELECTIONSTART, SCI_GOTOLINE,
    SCI_GOTOPOS, SCI_LINEFROMPOSITION, SCI_LINESCROLL, SCI_LINESONSCREEN, SCI_POINTYFROMPOSITION,
    SCI_POSITIONFROMLINE, SCI_SCROLLCARET, SCI_TEXTHEIGHT, SC_AUTOMATICFOLD_CHANGE,
    SC_AUTOMATICFOLD_CLICK, SC_AUTOMATICFOLD_SHOW, SC_FOLDACTION_CONTRACT,
    SC_FOLDACTION_CONTRACT_EVERY_LEVEL, SC_FOLDACTION_EXPAND, SC_FOLDFLAG_LINEAFTER_CONTRACTED,
    SC_FOLDLEVELHEADERFLAG, SC_FOLDLEVELNUMBERMASK, SC_FOLDLEVELWHITEFLAG, SC_MARGIN_SYMBOL,
    SC_MARKNUM_FOLDER, SC_MARKNUM_FOLDEREND, SC_MARKNUM_FOLDERMIDTAIL, SC_MARKNUM_FOLDEROPEN,
    SC_MARKNUM_FOLDEROPENMID, SC_MARKNUM_FOLDERSUB, SC_MARKNUM_FOLDERTAIL, SC_MARK_ARROW,
    SC_MARK_ARROWDOWN, SC_MARK_BOXMINUS, SC_MARK_BOXMINUSCONNECTED, SC_MARK_BOXPLUS,
    SC_MARK_BOXPLUSCONNECTED, SC_MARK_CIRCLEMINUS, SC_MARK_CIRCLEMINUSCONNECTED,
    SC_MARK_CIRCLEPLUS, SC_MARK_CIRCLEPLUSCONNECTED, SC_MARK_EMPTY, SC_MARK_LCORNER,
    SC_MARK_LCORNERCURVE, SC_MARK_MINUS, SC_MARK_PLUS, SC_MARK_TCORNER, SC_MARK_TCORNERCURVE,
    SC_MARK_VLINE, SC_MASK_FOLDERS,
};

use crate::EditorHandle;

/// The margin's index: right of the line numbers (0) and left of the change
/// history (4).
pub const FOLD_MARGIN: u32 = 2;

/// The margin's width in pixels, Notepad++'s, on a screen of 96 DPI.
pub const FOLD_MARGIN_PX: i32 = 14;

thread_local! {
    /// The margin's style and width in the user's views. Views are driven
    /// from the UI thread only.
    static MARGIN: Cell<(FoldMarginStyle, i32)> =
        const { Cell::new((FoldMarginStyle::BoxTree, FOLD_MARGIN_PX)) };
}

/// The fold margin's colours, each `0xBBGGRR`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FoldColours {
    /// The markers' outline and sign.
    pub marker_fg: u32,
    /// The markers' fill, and the lines between them.
    pub marker_bg: u32,
    /// [`Self::marker_bg`] of the fold the caret is in.
    pub marker_active: u32,
    /// The margin's background, a pattern of two colours.
    pub margin_bg: u32,
    pub margin_hi: u32,
}

/// The markers Scintilla puts in the margin, in the order [`shapes`] gives
/// their shapes: the start of a fold, expanded and contracted, a line in one,
/// its last line, and for a fold inside another the start, contracted and
/// expanded, and the last line.
const MARKERS: [u32; 7] = [
    SC_MARKNUM_FOLDEROPEN,
    SC_MARKNUM_FOLDER,
    SC_MARKNUM_FOLDERSUB,
    SC_MARKNUM_FOLDERTAIL,
    SC_MARKNUM_FOLDEREND,
    SC_MARKNUM_FOLDEROPENMID,
    SC_MARKNUM_FOLDERMIDTAIL,
];

/// What each of [`MARKERS`] looks like in `style`, or `None` for no margin.
const fn shapes(style: FoldMarginStyle) -> Option<[u32; 7]> {
    /// Only where a fold starts.
    const fn signs(expanded: u32, contracted: u32) -> [u32; 7] {
        const NOTHING: u32 = SC_MARK_EMPTY;
        [
            expanded, contracted, NOTHING, NOTHING, contracted, expanded, NOTHING,
        ]
    }
    match style {
        FoldMarginStyle::Simple => Some(signs(SC_MARK_MINUS, SC_MARK_PLUS)),
        FoldMarginStyle::Arrow => Some(signs(SC_MARK_ARROWDOWN, SC_MARK_ARROW)),
        FoldMarginStyle::CircleTree => Some([
            SC_MARK_CIRCLEMINUS,
            SC_MARK_CIRCLEPLUS,
            SC_MARK_VLINE,
            SC_MARK_LCORNERCURVE,
            SC_MARK_CIRCLEPLUSCONNECTED,
            SC_MARK_CIRCLEMINUSCONNECTED,
            SC_MARK_TCORNERCURVE,
        ]),
        FoldMarginStyle::BoxTree => Some([
            SC_MARK_BOXMINUS,
            SC_MARK_BOXPLUS,
            SC_MARK_VLINE,
            SC_MARK_LCORNER,
            SC_MARK_BOXPLUSCONNECTED,
            SC_MARK_BOXMINUSCONNECTED,
            SC_MARK_TCORNER,
        ]),
        FoldMarginStyle::None => None,
    }
}

/// Give `editor`, one of the user's two views, its fold margin, in the style
/// the views have and in `colours`. View state, so it outlasts a change of
/// document, of language and of styles, but not
/// [`EditorHandle::configure_change_history_margin`], which clears the
/// margins between the line numbers and its own: this goes after it.
pub fn configure(editor: &EditorHandle, colours: &FoldColours) {
    editor.set_margin_type(FOLD_MARGIN, SC_MARGIN_SYMBOL);
    editor.set_margin_mask(FOLD_MARGIN, SC_MASK_FOLDERS);
    editor.set_margin_sensitive(FOLD_MARGIN, true);
    for marker in MARKERS {
        editor.marker_set_fore(marker, colours.marker_fg);
        editor.marker_set_back(marker, colours.marker_bg);
        editor.marker_set_back_selected(marker, colours.marker_active);
    }
    editor.set_fold_margin_colour(true, colours.margin_bg);
    editor.set_fold_margin_hi_colour(true, colours.margin_hi);
    editor.marker_enable_highlight(true);
    // A line under a contracted fold, so that it is seen in the text too.
    editor.set_fold_flags(SC_FOLDFLAG_LINEAFTER_CONTRACTED);
    // Clicks in the margin, and folds that expand where the text in them is
    // edited or has to be shown, are Scintilla's.
    editor.set_automatic_fold(
        SC_AUTOMATICFOLD_SHOW | SC_AUTOMATICFOLD_CLICK | SC_AUTOMATICFOLD_CHANGE,
    );
    draw(editor);
}

/// Draw `editor`'s fold margin as `margins` asks for, `width` pixels wide
/// where there is one.
pub fn apply(editor: &EditorHandle, margins: MarginsConfig, width: i32) {
    MARGIN.set((margins.fold_style, width));
    draw(editor);
}

fn draw(editor: &EditorHandle) {
    if let Some(shapes) = shapes(MARGIN.get().0) {
        for (marker, shape) in MARKERS.into_iter().zip(shapes) {
            editor.marker_define(marker, shape);
        }
    }
    refresh(editor);
}

/// Show `editor`'s fold margin or hide it, by the style and the lexer it has
/// now. For every change of its lexer: with one that does not fold, whatever
/// the last one had contracted is expanded, since nothing could be clicked or
/// chosen to show it again.
pub fn refresh(editor: &EditorHandle) {
    let (style, width) = MARGIN.get();
    let folds = editor.folds();
    if !folds && editor.send(SCI_CONTRACTEDFOLDNEXT, 0, 0) >= 0 {
        editor.send(SCI_FOLDALL, SC_FOLDACTION_EXPAND, 0);
    }
    let shown = style != FoldMarginStyle::None && folds;
    editor.set_margin_width(FOLD_MARGIN, if shown { width } else { 0 });
}

/// Whether the lexer of that name marks folds. Those that do not are the
/// ones in Lexilla's sources without a fold function, or with an empty one.
/// A lexer of a plugin's is taken to fold if it has a name; one without
/// cannot be told from no lexer at all.
fn lexer_folds(name: &str) -> bool {
    !matches!(
        name,
        "" | "null"
            | "ada"
            | "asn1"
            | "batch"
            | "caml"
            | "errorlist"
            | "forth"
            | "kix"
            | "makefile"
            | "mmixal"
            | "nncrontab"
            | "smalltalk"
            | "spice"
            | "srec"
            | "tehex"
            | "txt2tags"
    )
}

/// What a command of View folds or unfolds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FoldTarget {
    /// Every fold.
    All,
    /// The one that starts in the caret's line, or else the innermost one the
    /// line is in.
    Current,
    /// Those with that many folds around them, less one: 1 for the
    /// outermost, up to [`FOLD_LEVELS`].
    Level(u8),
}

/// How many levels the View menu has commands for, as Notepad++'s.
pub const FOLD_LEVELS: u8 = 8;

/// The lines that start a fold with `depth` others around it, in a document
/// whose lines have the fold levels `levels`.
///
/// Counted by which fold is inside which, and not by the number in the level:
/// a lexer that goes by indentation puts the columns there.
fn headers_at_depth(levels: impl Iterator<Item = sptr_t>, depth: usize) -> Vec<usize> {
    let mut around = Vec::new();
    let mut found = Vec::new();
    for (line, level) in levels.enumerate() {
        let is_header = level & SC_FOLDLEVELHEADERFLAG != 0;
        if level & SC_FOLDLEVELWHITEFLAG != 0 && !is_header {
            continue;
        }
        let number = level & SC_FOLDLEVELNUMBERMASK;
        while around.last().is_some_and(|&outer| outer >= number) {
            around.pop();
        }
        if is_header {
            if around.len() == depth {
                found.push(line);
            }
            around.push(number);
        }
    }
    found
}

impl EditorHandle {
    /// Whether the document's lexer marks folds.
    pub(crate) fn folds(&self) -> bool {
        let len = self.send(SCI_GETLEXERLANGUAGE, 0, 0).max(0) as usize;
        // The name and its NUL.
        let mut name = vec![0u8; len + 1];
        self.send(SCI_GETLEXERLANGUAGE, 0, name.as_mut_ptr() as sptr_t);
        name.truncate(len);
        lexer_folds(&String::from_utf8_lossy(&name))
    }

    /// Fold `target` in the view, or unfold it. Nothing in a document whose
    /// lexer does not mark folds.
    pub fn fold(&self, target: FoldTarget, contract: bool) {
        if !self.folds() {
            return;
        }
        self.style_to_the_end();
        match target {
            FoldTarget::All => {
                let action = if contract {
                    SC_FOLDACTION_CONTRACT | SC_FOLDACTION_CONTRACT_EVERY_LEVEL
                } else {
                    SC_FOLDACTION_EXPAND
                };
                self.send(SCI_FOLDALL, action, 0);
            }
            FoldTarget::Current => {
                if let Some(header) = self.current_fold() {
                    let expanded = self.is_expanded(header);
                    // Toggling, the command asked for is the one needed.
                    let toggle = crate::editing::options().toggleable_fold_commands;
                    self.fold_at(header, if toggle { expanded } else { contract });
                }
            }
            FoldTarget::Level(level) => {
                let lines = self.send(SCI_GETLINECOUNT, 0, 0).max(0) as usize;
                let levels = (0..lines).map(|line| self.send(SCI_GETFOLDLEVEL, line, 0));
                let depth = usize::from(level.max(1) - 1);
                for header in headers_at_depth(levels, depth) {
                    self.fold_at(header, contract);
                }
            }
        }
        if !contract {
            self.send(SCI_SCROLLCARET, 0, 0);
        }
    }

    /// Have the lexer go over what it has not seen since the last edit, so
    /// that every line has its fold level.
    fn style_to_the_end(&self) {
        let styled = self.send(SCI_GETENDSTYLED, 0, 0).max(0);
        if styled < self.send(SCI_GETLENGTH, 0, 0) {
            // From the start of a line, where a lexer can begin.
            let line = self.send(SCI_LINEFROMPOSITION, styled as uptr_t, 0);
            let from = self.send(SCI_POSITIONFROMLINE, line.max(0) as uptr_t, 0);
            self.send(SCI_COLOURISE, from.max(0) as uptr_t, -1);
        }
    }

    /// The line that starts the fold [`FoldTarget::Current`] means. With the
    /// caret's line itself hidden, that is the contracted fold which hides it.
    fn current_fold(&self) -> Option<usize> {
        let caret = self.send(SCI_GETCURRENTPOS, 0, 0).max(0) as uptr_t;
        let mut line = self.send(SCI_LINEFROMPOSITION, caret, 0).max(0) as usize;
        let is_header = self.send(SCI_GETFOLDLEVEL, line, 0) & SC_FOLDLEVELHEADERFLAG != 0;
        if is_header && self.is_line_shown(line) {
            return Some(line);
        }
        // Each step goes up in the document, so this ends.
        loop {
            line = usize::try_from(self.send(SCI_GETFOLDPARENT, line, 0)).ok()?;
            if self.is_line_shown(line) {
                return Some(line);
            }
        }
    }

    fn is_expanded(&self, header: usize) -> bool {
        self.send(SCI_GETFOLDEXPANDED, header, 0) != 0
    }

    fn is_line_shown(&self, line: usize) -> bool {
        self.send(SCI_GETLINEVISIBLE, line, 0) != 0
    }

    /// Contract or expand the fold that starts in the line `header`. One to
    /// be expanded is brought into sight first: `SCI_FOLDLINE` would do that
    /// itself, but take the caret there.
    fn fold_at(&self, header: usize, contract: bool) {
        if self.is_expanded(header) != contract {
            return;
        }
        let action = if contract {
            SC_FOLDACTION_CONTRACT
        } else {
            self.show_line(header);
            SC_FOLDACTION_EXPAND
        };
        self.send(SCI_FOLDLINE, header, action as sptr_t);
    }

    /// Expand every fold that hides `line`.
    fn show_line(&self, line: usize) {
        if !self.is_line_shown(line) {
            self.send(SCI_ENSUREVISIBLE, line, 0);
        }
    }

    /// Put the caret at the start of `line`, counted from 0, or of the last
    /// one, expanding what hides it.
    pub fn go_to_line(&self, line: usize) {
        let last = self.send(SCI_GETLINECOUNT, 0, 0).max(1) as usize - 1;
        let line = line.min(last);
        self.show_line(line);
        self.send(SCI_GOTOLINE, line, 0);
    }

    /// Put the caret at `position`, expanding what hides it.
    pub fn go_to_position(&self, position: usize) {
        self.show_line(self.send(SCI_LINEFROMPOSITION, position, 0).max(0) as usize);
        self.send(SCI_GOTOPOS, position, 0);
    }

    /// Show the selection a jump or a search has made: expand every fold that
    /// hides an end of it, and have the caret's row in the middle of the
    /// view. With `only_if_away` the view stays where it is while that row
    /// is on screen, so that a search does not move the text at every match;
    /// without it, a row Scintilla has only just brought in at an edge goes
    /// to the middle too.
    pub fn center_caret(&self, only_if_away: bool) {
        let line_of =
            |position: sptr_t| self.send(SCI_LINEFROMPOSITION, position.max(0) as uptr_t, 0);
        for end in [SCI_GETSELECTIONSTART, SCI_GETSELECTIONEND] {
            self.show_line(line_of(self.send(end, 0, 0)).max(0) as usize);
        }
        // The caret's row on screen, by its height: folds and wrapped lines
        // make the rows fewer or more than the document's lines, and a line
        // can have its first row on screen and the caret's far below.
        let caret = self.send(SCI_GETCURRENTPOS, 0, 0);
        let y = self.send(SCI_POINTYFROMPOSITION, 0, caret);
        let height = self.send(SCI_TEXTHEIGHT, 0, 0).max(1);
        let first = self.send(SCI_GETFIRSTVISIBLELINE, 0, 0).max(0);
        let row = (first + y.div_euclid(height)).max(0);
        let rows = self.send(SCI_LINESONSCREEN, 0, 0).max(1);
        if only_if_away && row >= first && row < first + rows {
            return;
        }
        let delta = (row - rows / 2).max(0) - first;
        if delta != 0 {
            self.send(SCI_LINESCROLL, 0, delta);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: sptr_t = SC_FOLDLEVELHEADERFLAG;
    const BLANK: sptr_t = SC_FOLDLEVELWHITEFLAG;

    /// By which fold is inside which, whatever number a lexer gives a level.
    #[test]
    fn a_fold_is_as_deep_as_the_folds_around_it() {
        // Two functions, a block in the first, and text after each.
        let braces = [
            0x400 | HEADER,
            0x401 | HEADER,
            0x402,
            0x401,
            0x400,
            0x400 | HEADER,
            0x401,
        ];
        // The same by indentation, in columns of 4, with blank lines, which
        // end no fold.
        let columns = [
            0x400 | HEADER,
            0x400 | BLANK,
            0x404 | HEADER,
            0x408,
            0x404,
            0x400 | HEADER,
            0x404,
        ];
        for (levels, outer, inner) in [(braces, [0, 5], 1), (columns, [0, 5], 2)] {
            assert_eq!(headers_at_depth(levels.into_iter(), 0), outer);
            assert_eq!(headers_at_depth(levels.into_iter(), 1), [inner]);
            assert_eq!(headers_at_depth(levels.into_iter(), 2), [0; 0]);
        }
    }

    /// A line that starts nothing ends the folds it is not in.
    #[test]
    fn a_line_outside_ends_a_fold() {
        let levels = [0x401 | HEADER, 0x402, 0x400, 0x402 | HEADER, 0x403];
        assert_eq!(headers_at_depth(levels.into_iter(), 0), [0, 3]);
    }

    /// Held against Lexilla's sources, for every language in the menu: a
    /// lexer folds if the file it is in sets fold levels. One file has three
    /// lexers, of which one does.
    #[test]
    fn a_lexer_folds_where_its_source_sets_fold_levels() {
        let dir = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../scintilla-sys/vendor/lexilla/lexers"
        );
        let sources: Vec<String> = std::fs::read_dir(dir)
            .expect("the vendored lexers")
            .map(|entry| std::fs::read(entry.expect("an entry").path()).expect("a source"))
            .map(|source| String::from_utf8_lossy(&source).into_owned())
            .collect();
        let mut checked = 0;
        for language in codepp_core::lang::LANG_TABLE {
            let Some(name) = language.lexer else { continue };
            let source = sources
                .iter()
                .find(|source| {
                    let quoted = format!("\"{name}\"");
                    let modules = source.split("LexerModule").skip(1);
                    let mut modules = modules.filter_map(|module| module.split(';').next());
                    modules.any(|module| module.contains(&quoted))
                })
                .unwrap_or_else(|| panic!("no source for {name}"));
            let folds = source.contains(".SetLevel") && !matches!(name, "srec" | "tehex");
            assert_eq!(lexer_folds(name), folds, "{name}");
            checked += 1;
        }
        assert!(checked > 80, "{checked}");
        assert!(!lexer_folds("") && !lexer_folds("null"));
    }

    /// Only the trees draw anything but where a fold starts, and every style
    /// draws a contracted fold differently from an expanded one.
    #[test]
    fn each_style_has_its_shapes() {
        assert_eq!(shapes(FoldMarginStyle::None), None);
        let mut seen = Vec::new();
        for style in [
            FoldMarginStyle::Simple,
            FoldMarginStyle::Arrow,
            FoldMarginStyle::CircleTree,
            FoldMarginStyle::BoxTree,
        ] {
            let shapes = shapes(style).expect("a margin");
            let [expanded, contracted, inside, tail, inner_contracted, inner_expanded, inner_tail] =
                shapes;
            assert_ne!(expanded, contracted, "{style:?}");
            assert_ne!(inner_expanded, inner_contracted, "{style:?}");
            let tree = matches!(
                style,
                FoldMarginStyle::CircleTree | FoldMarginStyle::BoxTree
            );
            for line in [inside, tail, inner_tail] {
                assert_eq!(line != SC_MARK_EMPTY, tree, "{style:?}");
            }
            assert!(!seen.contains(&expanded), "{style:?}");
            seen.push(expanded);
        }
    }
}
