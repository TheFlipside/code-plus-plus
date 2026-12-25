//! Session model and `session.xml` round-trip.
//!
//! On clean shutdown the editor writes the open tabs and per-tab cursor
//! position to a single XML file under the user's config directory; on
//! the next start it reads that file back and reconstructs the tab
//! list. See DESIGN.md §7.2 Phase 2.
//!
//! The XML schema is Code++-native — we deliberately do **not** match
//! Notepad++'s `session.xml` shape, because the binary plugin ABI is
//! the only Notepad++ compatibility surface (DESIGN.md §6.1). Internal
//! state files like the session index are ours to design.
//!
//! Schema (stable from Phase 2 onward):
//!
//! ```xml
//! <?xml version="1.0" encoding="UTF-8"?>
//! <session active="0">
//!   <window width="1280" height="720" maximized="false"/>
//!   <tab path="C:\path\to\file.txt" cursor="42"
//!        encoding="UTF-8" eol="LF"/>
//! </session>
//! ```
//!
//! The `<window>` element is optional. A session.xml written before
//! the window-geometry feature shipped, or by a future build that
//! drops it, parses cleanly with `window: None` and the UI falls
//! back to its built-in default size. Width/height are pixel
//! dimensions of the *restored* (non-maximized) outer window —
//! storing the restored geometry alongside the maximized flag is
//! what lets the next launch start maximized but still know the
//! "small" size to fall back to when the user un-maximizes.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::encoding::Encoding;
use crate::eol::Eol;
use crate::styled_text::{styled_pieces, styled_records, StyledPiece, StyledRecord};
use crate::view_position::{kept_folds, ViewPosition};

/// One open tab's persistent state.
///
/// Two flavours:
///
/// 1. **Saved file**: `path` is `Some(...)`, `untitled_seq` is `None`,
///    `backup` is normally `None`. The on-disk file is the source of
///    truth; restore re-reads it. (A future iteration may also write
///    a backup for *dirty* saved files so unsaved edits survive the
///    next launch — not yet implemented.)
/// 2. **Untitled buffer ("new N")**: `path` is `None`,
///    `untitled_seq` is `Some(N)`, `backup` is `Some(filename)`. The
///    backup file under `platform::backups_dir()` carries the buffer's
///    text content. Restore re-creates the tab as untitled and seeds
///    its Scintilla document from the backup file. This is the
///    Notepad++-style "unsaved work always survives a restart"
///    behaviour the user relies on indefinitely.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tab {
    /// Full path to the file this tab represents. `Some` for saved
    /// files; `None` for untitled buffers (which are tracked via
    /// `untitled_seq` instead).
    #[serde(rename = "@path", skip_serializing_if = "Option::is_none", default)]
    pub path: Option<PathBuf>,
    /// Caret byte position within the buffer. Defaults to 0 for files
    /// we've never opened. With [`Self::anchor`], [`Self::top_line`],
    /// [`Self::top_subline`] and [`Self::x_offset`] it makes the tab's
    /// [`ViewPosition`] ([`Self::view_position`]).
    #[serde(rename = "@cursor", default)]
    pub cursor: u64,
    /// Detected encoding when the tab was last opened. Persisted so a
    /// session restore picks up where the user left off without redoing
    /// detection on every file.
    #[serde(rename = "@encoding", default)]
    pub encoding: Encoding,
    /// EOL style. Same rationale as `encoding`.
    #[serde(rename = "@eol", default)]
    pub eol: Eol,
    /// `Some(N)` for unsaved "new N" buffers; `None` for saved
    /// files. The number is round-tripped verbatim so a user who
    /// closes with `new 3` open and `new 1`/`new 2` already saved
    /// reopens with `new 3` rather than the system reassigning
    /// numbers.
    #[serde(
        rename = "@untitled_seq",
        skip_serializing_if = "Option::is_none",
        default
    )]
    pub untitled_seq: Option<u32>,
    /// Filename (relative to `platform::backups_dir()`) of the backup
    /// file that holds this tab's text content. `Some` for any tab
    /// whose content can't be reproduced from disk on next launch
    /// (currently every untitled buffer). The backup file is the
    /// raw UTF-8 text of the buffer; the `encoding` and `eol` fields
    /// describe the *target* encoding the user wants applied when
    /// they eventually save to a real path.
    #[serde(rename = "@backup", skip_serializing_if = "Option::is_none", default)]
    pub backup: Option<String>,
    /// User-chosen display name for an untitled buffer, set via
    /// File → Rename... and persisted so a renamed "new 3"
    /// (relabelled e.g. "release notes") comes back with that
    /// label rather than reverting to its sequence number after a
    /// restart. Always `None` for path-bound buffers — those
    /// derive their display name from `path` and the rename UI
    /// routes them to Save-As instead. Older session.xml files
    /// (written before this field shipped) round-trip cleanly
    /// thanks to `default`.
    #[serde(
        rename = "@custom_name",
        skip_serializing_if = "Option::is_none",
        default
    )]
    pub custom_name: Option<String>,
    /// The built-in language of this buffer, by name:
    /// `LangType::session_name`, such as `L_CPP`. `None` means "no stored
    /// override": the load path falls back to extension-based
    /// auto-detection for path-bound tabs, or `L_TEXT` for untitled. On
    /// save the value comes from `shell::Tab.lang`, which the Language
    /// menu writes when the user picks a different language; the next
    /// restore brings the choice back, so manual overrides survive
    /// relaunches.
    ///
    /// A name and not Notepad++'s number for the language, which is what
    /// plugins see: a number is only as stable as the list it indexes, and
    /// Code++'s own list was renumbered once ([`Self::legacy_lang`]). A
    /// name no language of this build has, as a session written by a
    /// newer one may hold, resolves to nothing, and the tab takes its
    /// extension's language. Longer than [`MAX_LANG_NAME_CHARS`] it is
    /// dropped as it is read. A Code++ from before this attribute does
    /// not know it and passes over it, so it shows each tab of a session
    /// this build wrote in its extension's language.
    ///
    /// Never set for a User Defined Language, which [`Self::udl`] keeps
    /// by its own name, nor for a language with no name: `L_USER`, and
    /// the numbers a plugin's external lexer or a newer Notepad++ may
    /// have set.
    #[serde(rename = "@language", skip_serializing_if = "Option::is_none", default)]
    pub language: Option<String>,
    /// The language as a number, the `lang` attribute of a session
    /// written before languages were kept by name. Read only: never
    /// written, and [`Session::read_from`] moves it into
    /// [`Self::language`] as it reads, so it is `None` in every session
    /// the reader hands back.
    ///
    /// The number is read as Code++ numbered languages then
    /// (`LangType::from_legacy_session_number`), which from 86 up is not
    /// how it numbers them now. One that named no language a tab may
    /// have is dropped, and the tab takes its extension's language: a
    /// negative number, `L_USER`, a User Defined Language's scan-order
    /// id from before those were kept by name, and a number past the
    /// languages Code++ had.
    #[serde(rename = "@lang", skip_serializing, default)]
    pub legacy_lang: Option<i32>,
    /// `<UserLang name="...">` of the User Defined Language this
    /// buffer uses — the durable identity of a UDL, as opposed to
    /// its dynamic `LangType` id, which is assigned in scan order at
    /// every startup and therefore means nothing across a change to
    /// the `userDefineLangs/` directory.
    ///
    /// Set only for an *explicit* UDL choice, on the same "diverges
    /// from the extension-derived default" rule that governs
    /// [`Self::language`] — a `.md` file auto-detected as the Markdown
    /// UDL re-detects by extension on the next load and stores
    /// nothing here.
    ///
    /// **Authoritative when present**: the load path resolves the
    /// name against the live registry and ignores [`Self::language`]
    /// entirely, so the two can never disagree about which language
    /// a tab restores under. A name no longer in the registry (the
    /// UDL was deleted or renamed) resolves to nothing and the tab
    /// falls back to extension detection, which is the honest
    /// degradation — the alternative, resolving a stale id, is a
    /// buffer silently restored under someone else's rules.
    #[serde(rename = "@udl", skip_serializing_if = "Option::is_none", default)]
    pub udl: Option<String>,
    /// `true` iff the user pinned this tab. Pinned tabs stay
    /// clustered at the left edge of the tab strip in insertion
    /// order and cannot be moved by drag; unpinned tabs occupy the
    /// slots to their right and remain freely draggable. The Shell
    /// enforces the "pinned-before-unpinned" invariant at every
    /// mutation. Older session.xml files (written before this
    /// field shipped) round-trip cleanly thanks to `default` —
    /// tabs come back unpinned, matching pre-pin behaviour.
    #[serde(rename = "@pinned", default, skip_serializing_if = "is_false")]
    pub pinned: bool,
    /// The number of the color the user gave this tab from its context
    /// menu, 1 to 5 (`codepp_shell::TabColor`). Absent for a tab with no
    /// color, and in a session written before colors were recorded. A
    /// number no color has, as a hand-edited file can hold, is read back
    /// as no color by the shell; anything that is not a number from 0 to
    /// 255 is read as no color here ([`lenient_number`]), so one bad value
    /// never makes the whole session unreadable.
    #[serde(
        rename = "@color",
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "lenient_number"
    )]
    pub color: Option<u8>,
    /// The anchor end of the selection, when something was selected; the
    /// caret is [`Self::cursor`]. Absent reads as nothing selected, which
    /// is also how a session written before this was recorded reads.
    #[serde(rename = "@anchor", skip_serializing_if = "Option::is_none", default)]
    pub anchor: Option<u64>,
    /// The document line at the top of the view
    /// ([`ViewPosition::top_line`]). Absent when it was not known, and in a
    /// session written before it was recorded; the caret is then scrolled
    /// into view.
    #[serde(rename = "@top_line", skip_serializing_if = "Option::is_none", default)]
    pub top_line: Option<u64>,
    /// How many display lines into a wrapped [`Self::top_line`] the view
    /// started ([`ViewPosition::top_subline`]).
    #[serde(rename = "@top_subline", default, skip_serializing_if = "is_zero")]
    pub top_subline: u64,
    /// The horizontal scroll in pixels ([`ViewPosition::x_offset`]).
    #[serde(rename = "@x_offset", default, skip_serializing_if = "is_zero")]
    pub x_offset: u64,
    /// The fold headers whose folds were contracted, one `<fold line="N"/>`
    /// child each. Read back through [`Self::fold_lines`], which bounds them.
    #[serde(rename = "fold", default, skip_serializing_if = "Vec::is_empty")]
    pub folds: Vec<Fold>,
    /// `true` for a tab of the second editor view, beside the main one. The
    /// main view's tabs are written before the second's. Absent in a session
    /// written before views were recorded, whose tabs were all in the main
    /// one; a Code++ from before it shows every tab there.
    #[serde(rename = "@second_view", default, skip_serializing_if = "is_false")]
    pub second_view: bool,
    /// The tab's place in the other view, for a tab that was cloned there.
    #[serde(rename = "clone", default, skip_serializing_if = "Option::is_none")]
    pub cloned: Option<ClonedTab>,
    /// The pieces of its text that were given a style, one `<styled>` child
    /// for those that are alike. Read back through [`Self::styled_pieces`].
    #[serde(rename = "styled", default, skip_serializing_if = "Vec::is_empty")]
    pub styled: Vec<StyledRecord>,
}

/// Where a tab that is in both editor views stands in the view that
/// [`Tab::second_view`] does not name. The buffer itself is recorded once.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClonedTab {
    /// Its place in that view's tab strip, counted from 0. One past the end
    /// is read as the end.
    #[serde(rename = "@place", default)]
    pub place: usize,
    /// As [`Tab::cursor`], for that view, and so on below.
    #[serde(rename = "@cursor", default)]
    pub cursor: u64,
    /// [`Tab::anchor`].
    #[serde(rename = "@anchor", skip_serializing_if = "Option::is_none", default)]
    pub anchor: Option<u64>,
    /// [`Tab::top_line`].
    #[serde(rename = "@top_line", skip_serializing_if = "Option::is_none", default)]
    pub top_line: Option<u64>,
    /// [`Tab::top_subline`].
    #[serde(rename = "@top_subline", default, skip_serializing_if = "is_zero")]
    pub top_subline: u64,
    /// [`Tab::x_offset`].
    #[serde(rename = "@x_offset", default, skip_serializing_if = "is_zero")]
    pub x_offset: u64,
    /// [`Tab::folds`].
    #[serde(rename = "fold", default, skip_serializing_if = "Vec::is_empty")]
    pub folds: Vec<Fold>,
}

impl ClonedTab {
    /// The record of a tab at `place` of the other view's strip, standing at
    /// `pos` with the fold headers `folds` contracted.
    #[must_use]
    pub fn new(place: usize, pos: ViewPosition, folds: &[u64]) -> Self {
        Self {
            place,
            cursor: pos.caret,
            anchor: anchor_of(pos),
            top_line: pos.top_line,
            top_subline: pos.top_subline,
            x_offset: pos.x_offset,
            folds: folds.iter().map(|&line| Fold { line }).collect(),
        }
    }

    /// Where that view stood in the tab's document, as recorded.
    #[must_use]
    pub fn view_position(&self) -> ViewPosition {
        ViewPosition {
            anchor: self.anchor.unwrap_or(self.cursor),
            caret: self.cursor,
            top_line: self.top_line,
            top_subline: self.top_subline,
            x_offset: self.x_offset,
        }
    }

    /// As [`Tab::fold_lines`].
    #[must_use]
    pub fn fold_lines(&self) -> Vec<u64> {
        kept_folds(self.folds.iter().map(|f| f.line).collect())
    }
}

/// The anchor a record keeps: only of a selection that holds something.
fn anchor_of(pos: ViewPosition) -> Option<u64> {
    (pos.anchor != pos.caret).then_some(pos.anchor)
}

/// An optional number read from an attribute's text, `None` for
/// text that is not one: a hand-edited or truncated `session.xml` must not
/// lose every tab over one attribute.
pub(crate) fn lenient_number<'de, D, N>(deserializer: D) -> Result<Option<N>, D::Error>
where
    D: serde::Deserializer<'de>,
    N: std::str::FromStr,
{
    let text: Option<String> = Option::deserialize(deserializer)?;
    Ok(text.and_then(|t| t.trim().parse().ok()))
}

/// A contracted fold in a [`Tab`]: the document line of its header.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fold {
    /// The fold header's document line, 0-based.
    #[serde(rename = "@line")]
    pub line: u64,
}

impl Tab {
    /// Where the view stood in this tab's document, as recorded.
    #[must_use]
    pub fn view_position(&self) -> ViewPosition {
        ViewPosition {
            anchor: self.anchor.unwrap_or(self.cursor),
            caret: self.cursor,
            top_line: self.top_line,
            top_subline: self.top_subline,
            x_offset: self.x_offset,
        }
    }

    /// Record `pos` as where the view stood: the caret in [`Self::cursor`],
    /// the anchor only when something is selected, and the scroll.
    pub fn set_view_position(&mut self, pos: ViewPosition) {
        self.cursor = pos.caret;
        self.anchor = anchor_of(pos);
        self.top_line = pos.top_line;
        self.top_subline = pos.top_subline;
        self.x_offset = pos.x_offset;
    }

    /// The contracted fold headers recorded, ordered, each once, and at most
    /// [`crate::MAX_KEPT_FOLDS`] of them ([`kept_folds`]).
    #[must_use]
    pub fn fold_lines(&self) -> Vec<u64> {
        kept_folds(self.folds.iter().map(|f| f.line).collect())
    }

    /// The styled pieces recorded, in the order of the text and bounded
    /// ([`styled_pieces`]).
    #[must_use]
    pub fn styled_pieces(&self) -> Vec<StyledPiece> {
        styled_pieces(&self.styled)
    }

    /// Record `pieces` as the ones that have a style.
    pub fn set_styled_pieces(&mut self, pieces: &[StyledPiece]) {
        self.styled = styled_records(pieces);
    }

    /// Record `lines` as the contracted fold headers.
    pub fn set_fold_lines(&mut self, lines: &[u64]) {
        self.folds = lines.iter().map(|&line| Fold { line }).collect();
    }
}

/// Persisted main-window geometry. Pixel dimensions are positive in
/// practice; signed `i32` matches the Win32 / GTK / Cocoa native
/// types so the UI can pass values straight through without
/// arithmetic on unsigned widths producing surprising results when
/// the OS reports negative work-area coordinates on multi-monitor
/// setups (a left-of-primary monitor has negative `x`).
///
/// Position (`x`, `y`) is intentionally not stored in this initial
/// cut — the user's request was about size. Adding position later
/// is purely additive (new `Option<i32>` fields default to `None`
/// and existing session.xml files round-trip unchanged).
///
/// `Default` produces `{ width: None, height: None, x: None, y: None,
/// maximized: false }` — which is *load-bearing*: the UI's runtime
/// tracking calls `Shell::saved_window_geometry().unwrap_or_default()`
/// on every `WM_SIZE`, so flipping any field to a non-zero default would
/// silently rewrite the saved state on every interaction. Keep the
/// all-zero default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowGeometry {
    /// Restored (non-maximized) outer width in pixels. The UI is
    /// expected to clamp against the actual screen size and any
    /// minimum-width floor (e.g. "wide enough to show every
    /// toolbar button") before applying.
    #[serde(rename = "@width", skip_serializing_if = "Option::is_none", default)]
    pub width: Option<i32>,
    /// Restored outer height in pixels. Same UI-side clamp
    /// expectation as `width`.
    #[serde(rename = "@height", skip_serializing_if = "Option::is_none", default)]
    pub height: Option<i32>,
    /// Restored (non-maximized) outer X position in pixels — the
    /// window's top-left in root/screen coordinates. **May be
    /// negative** (a monitor left of the primary has negative X), so
    /// unlike `width`/`height` the UI must not positive-filter it. The
    /// UI is expected to apply it only if it still lands on a connected
    /// monitor, so unplugging a monitor or changing resolution can't
    /// strand the window off-screen. `None` when unknown or when the
    /// platform can't place its own windows (Wayland — a no-op there).
    #[serde(rename = "@x", skip_serializing_if = "Option::is_none", default)]
    pub x: Option<i32>,
    /// Restored outer Y position in pixels. Same semantics (and same
    /// may-be-negative, apply-only-if-on-a-monitor caveat) as `x`.
    #[serde(rename = "@y", skip_serializing_if = "Option::is_none", default)]
    pub y: Option<i32>,
    /// True iff the window was maximized at the moment session.xml
    /// was last written. The UI restores this by showing
    /// maximized while still using the `width`/`height` (and
    /// `x`/`y`) as the "un-maximize back to this" fallback.
    #[serde(rename = "@maximized", default, skip_serializing_if = "is_false")]
    pub maximized: bool,
}

/// `skip_serializing_if` predicate for the maximized flag — so the
/// common `maximized="false"` case isn't serialized at all,
/// matching how the other `Option` fields elide their default.
///
/// serde calls predicates via `&T`, so the signature must be
/// `&bool`. The clippy `trivially_copy_pass_by_ref` lint would
/// prefer `bool`-by-value for a 1-byte type; the by-ref shape
/// is mandated by serde here, not the API's choice.
#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(b: &bool) -> bool {
    !*b
}

/// `skip_serializing_if` predicate for the scroll fields, which are 0
/// when there is nothing to record. By reference for serde, as
/// [`is_false`] is.
#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// Persisted "Folder as Workspace" panel state — the left-column
/// tree view reachable via `File → Open Folder as Workspace...`.
/// Only present on sessions that had the panel opened at least
/// once; a session.xml written before the feature shipped or by
/// a build that drops it deserialises to `None`, which the UI
/// reads as "no workspace to restore, start fresh."
///
/// The `root` field uses serde's blanket `Option<PathBuf>`
/// support — same mechanism `Tab.path` uses. Kept as `Option`
/// so the "panel was opened but never rooted at a real folder"
/// state (impossible today, but not ruled out by the ABI)
/// serialises as no `root` attribute rather than `root=""`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSession {
    /// Absolute path of the folder the panel was rooted at when
    /// this session was saved. `None` if the user closed the
    /// panel without opening a folder this session; in practice
    /// the UI only writes this field when a root has been
    /// picked, so `None` after a load means "no restore."
    #[serde(rename = "@root", skip_serializing_if = "Option::is_none", default)]
    pub root: Option<PathBuf>,
    /// True iff the panel was visible when the session was
    /// saved. Cold-start restore only pops the panel open when
    /// this is true — a user who closed the panel expects it to
    /// stay closed next launch even if `root` is remembered.
    #[serde(rename = "@visible", default, skip_serializing_if = "is_false")]
    pub visible: bool,
    /// Panel width in pixels when the session was saved. `None`
    /// means "use the built-in default" — same fallback shape
    /// as [`WindowGeometry::width`].
    #[serde(rename = "@width", skip_serializing_if = "Option::is_none", default)]
    pub width: Option<i32>,
}

/// Persisted right-side "Document Map" panel state. `None` on a
/// session written before the feature shipped or by a build that
/// drops it — cold-start restore treats that as "no map panel this
/// session." Structurally symmetric with [`WorkspaceSession`]'s
/// visible / width fields; a `root`-equivalent field is deliberately
/// absent because the docmap always mirrors the active buffer rather
/// than binding to a caller-supplied resource.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocMapSession {
    /// True iff the map panel was visible when the session was
    /// saved. Cold-start restore only pops the panel open when
    /// this is true — a user who closed the panel expects it to
    /// stay closed next launch.
    #[serde(rename = "@visible", default, skip_serializing_if = "is_false")]
    pub visible: bool,
    /// Panel width in pixels when the session was saved. `None`
    /// means "use the built-in default" — same fallback shape as
    /// [`WorkspaceSession::width`] and [`WindowGeometry::width`].
    #[serde(rename = "@width", skip_serializing_if = "Option::is_none", default)]
    pub width: Option<i32>,
}

/// Persisted dock layout — the plugin-panel docking subsystem's
/// on-disk shape (`<dock>` element). The *semantic* layer lives in
/// [`crate::dock::DockLayout`]; these structs are the dumb wire
/// format, kept separate so serde derives stay trivial and the
/// model's validation (`DockLayout::from_session`) is the single
/// place hostile input is bounded — `session.xml` is hand-editable
/// and a crash can truncate it mid-write, so nothing here is
/// trusted as-is.
///
/// `None` on sessions written before the docking subsystem shipped;
/// the loader then falls back to migrating the legacy `<workspace>`
/// / `<docmap>` elements (see `DockLayout::from_legacy`), which are
/// still written for the workspace *root* path and for downgrade
/// tolerance.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DockSession {
    /// Band thickness per side, pixels. `None` = default.
    #[serde(rename = "@left", skip_serializing_if = "Option::is_none", default)]
    pub left: Option<i32>,
    /// See [`Self::left`].
    #[serde(rename = "@right", skip_serializing_if = "Option::is_none", default)]
    pub right: Option<i32>,
    /// See [`Self::left`].
    #[serde(rename = "@top", skip_serializing_if = "Option::is_none", default)]
    pub top: Option<i32>,
    /// See [`Self::left`].
    #[serde(rename = "@bottom", skip_serializing_if = "Option::is_none", default)]
    pub bottom: Option<i32>,
    /// Visible groups, in stack order.
    #[serde(rename = "group", default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<DockGroupSession>,
    /// Remembered locations of hidden panels, so a re-toggle after
    /// a restart reopens where the user last had the panel.
    #[serde(rename = "remember", default, skip_serializing_if = "Vec::is_empty")]
    pub remembered: Vec<DockRememberSession>,
}

/// One visible group in the persisted dock layout.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DockGroupSession {
    /// `"left"` / `"right"` / `"top"` / `"bottom"` / `"float"`.
    /// A string rather than an enum so an unknown value (future
    /// build, hand edit) degrades to "drop this group" instead of
    /// failing the whole session parse.
    #[serde(rename = "@side", default)]
    pub side: String,
    /// Floating rect, present only when `side == "float"`.
    #[serde(rename = "@x", skip_serializing_if = "Option::is_none", default)]
    pub x: Option<i32>,
    /// See [`Self::x`].
    #[serde(rename = "@y", skip_serializing_if = "Option::is_none", default)]
    pub y: Option<i32>,
    /// See [`Self::x`].
    #[serde(rename = "@w", skip_serializing_if = "Option::is_none", default)]
    pub w: Option<i32>,
    /// See [`Self::x`].
    #[serde(rename = "@h", skip_serializing_if = "Option::is_none", default)]
    pub h: Option<i32>,
    /// Index of the active tab. Clamped on load.
    #[serde(rename = "@active", default)]
    pub active: usize,
    /// The group's panels in tab order.
    #[serde(rename = "panel", default)]
    pub panels: Vec<DockPanelSession>,
}

/// One panel reference inside a persisted group.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DockPanelSession {
    /// The panel's stable key — see `dock::DockPanel::persist_key`.
    #[serde(rename = "@kind", default)]
    pub kind: String,
    /// For a plugin panel: the index of the plugin's `FuncItem` that
    /// opens it (`tTbData.dlgID`), which the host runs at the next
    /// start to bring the panel back — Notepad++'s restore. Absent for
    /// the host's own panels and for a plugin panel whose command was
    /// never recorded.
    #[serde(rename = "@cmd", skip_serializing_if = "Option::is_none", default)]
    pub cmd: Option<i32>,
    /// Code++'s signature over [`Self::cmd`], as 64 hex digits — see
    /// `dock::CommandSeal`. Present only when the plugin the panel is
    /// named for registered it; with Preferences → Security's guard on,
    /// a command without a signature that checks out is not run.
    #[serde(rename = "@seal", skip_serializing_if = "Option::is_none", default)]
    pub seal: Option<String>,
}

/// A hidden panel's remembered location.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DockRememberSession {
    /// The panel's stable key.
    #[serde(rename = "@kind", default)]
    pub kind: String,
    /// Same encoding as [`DockGroupSession::side`].
    #[serde(rename = "@side", default)]
    pub side: String,
    /// Floating rect, present only when `side == "float"`.
    #[serde(rename = "@x", skip_serializing_if = "Option::is_none", default)]
    pub x: Option<i32>,
    /// See [`Self::x`].
    #[serde(rename = "@y", skip_serializing_if = "Option::is_none", default)]
    pub y: Option<i32>,
    /// See [`Self::x`].
    #[serde(rename = "@w", skip_serializing_if = "Option::is_none", default)]
    pub w: Option<i32>,
    /// See [`Self::x`].
    #[serde(rename = "@h", skip_serializing_if = "Option::is_none", default)]
    pub h: Option<i32>,
}

/// Persisted global (view-level) editor toggles. Room to grow —
/// every one of these fields corresponds to a Scintilla view-style
/// property (`viewIndentationGuides`, `wrap`, `viewWhitespace`,
/// `viewEOL`) that lives per-`Scintilla` control, not per-document,
/// so applying the persisted values once at cold start covers the
/// whole session — doc-pointer swaps do not reset them.
///
/// `Default` produces the "everything off" baseline, which matches
/// Scintilla's built-in defaults so a session with no `<view>`
/// element (first launch, or a `session.xml` written before this
/// feature shipped) behaves identically to a session with an empty
/// `<view/>` element.
// Each field is an independent Scintilla view-style toggle with
// distinct semantics (indent-guide mode / wrap mode / whitespace
// visibility / EOL visibility) — collapsing to an enum or bitflags
// would obscure the wire-format shape (`<view @indent_guide @word_wrap
// @show_whitespace @show_eol/>`) and force the serde attribute plumbing
// to route through custom (de)serialisers. Multiple bools is the
// correct model here; the pedantic lint's assumption ("N booleans is
// often a smell") doesn't apply.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewSettings {
    /// True iff the indent-guide mode is on (Scintilla's
    /// `SC_IV_LOOKBOTH`). False maps to `SC_IV_NONE`. Toggled by
    /// View → Show Symbol and the toolbar, and persisted on
    /// the next session save so the next launch reopens with the
    /// user's chosen state instead of Scintilla's default (off).
    #[serde(rename = "@indent_guide", default, skip_serializing_if = "is_false")]
    pub indent_guide: bool,
    /// True iff word wrap is on (Scintilla's `SC_WRAP_WORD`).
    /// False maps to `SC_WRAP_NONE`. Toggled by `ID_VIEW_WORDWRAP`
    /// (menu + toolbar). No `SC_WRAP_CHAR` / `SC_WRAP_WHITESPACE`
    /// distinction persisted — the toolbar toggle only walks
    /// between `SC_WRAP_NONE` and `SC_WRAP_WORD`, so a bool is
    /// the full expressive range of the user-facing surface.
    #[serde(rename = "@word_wrap", default, skip_serializing_if = "is_false")]
    pub word_wrap: bool,
    /// True iff whitespace glyphs are visible (Scintilla's
    /// `SCWS_VISIBLEALWAYS`). False maps to `SCWS_INVISIBLE`.
    /// Toggled by the `View → Show Symbol → Show Whitespace` menu, the
    /// individual `ID_VIEW_SHOWWS` toggle, AND the composite
    /// toolbar `Show All Chars` button (which flips this in
    /// lockstep with `show_eol` — see the handler comments).
    #[serde(rename = "@show_whitespace", default, skip_serializing_if = "is_false")]
    pub show_whitespace: bool,
    /// True iff end-of-line glyphs are visible (Scintilla's
    /// `SCI_SETVIEWEOL`). Same two-way + composite toggle wiring
    /// as `show_whitespace`.
    #[serde(rename = "@show_eol", default, skip_serializing_if = "is_false")]
    pub show_eol: bool,
}

/// The whole of the width the two editor views share, in the unit
/// [`ViewsSession::split`] is written in.
pub const WHOLE_SPLIT: u32 = 10_000;

/// The two editor views beside their tabs: the `<views>` element, absent
/// where there is nothing to say, as in every session with one view whose
/// splitter was never moved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewsSession {
    /// Whether the second view was the one in front. Says something only for
    /// a tab in front that is in both; any other is in front in its own.
    #[serde(rename = "@second_in_front", default, skip_serializing_if = "is_false")]
    pub second_in_front: bool,
    /// Index into [`Session::tabs`] of the tab the view not in front showed.
    #[serde(
        rename = "@other_active",
        skip_serializing_if = "Option::is_none",
        default
    )]
    pub other_active: Option<usize>,
    /// The main view's share of the width, out of [`WHOLE_SPLIT`], once the
    /// user has moved the splitter. Read through [`Self::main_share`].
    #[serde(rename = "@split", skip_serializing_if = "Option::is_none", default)]
    pub split: Option<u32>,
}

impl ViewsSession {
    /// The main view's recorded share of the width, out of [`WHOLE_SPLIT`]:
    /// `None` for none, and for one that leaves a view no width at all. How
    /// narrow a view may get is the backend's to say.
    #[must_use]
    pub fn main_share(&self) -> Option<u32> {
        self.split.filter(|s| (1..WHOLE_SPLIT).contains(s))
    }
}

/// [`is_default_view`] for [`Session::views`].
#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_default_views(v: &ViewsSession) -> bool {
    *v == ViewsSession::default()
}

/// The whole session. The active-tab index is `Option<usize>` rather
/// than `usize` so an empty session round-trips cleanly (no spurious
/// `active="0"` when there are no tabs).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename = "session")]
pub struct Session {
    /// Index into `tabs` of the currently focused tab, or `None` if
    /// no tabs are open.
    #[serde(rename = "@active", skip_serializing_if = "Option::is_none", default)]
    pub active: Option<usize>,
    /// Persisted main-window geometry. `None` on a session.xml
    /// written before this feature shipped (or by a build that
    /// drops it) — UI falls back to its built-in default size.
    #[serde(rename = "window", skip_serializing_if = "Option::is_none", default)]
    pub window: Option<WindowGeometry>,
    /// Persisted "Folder as Workspace" panel state. `None` on
    /// sessions written before the feature shipped or by a build
    /// that drops it — cold-start restore treats that as "no
    /// panel this session."
    #[serde(rename = "workspace", skip_serializing_if = "Option::is_none", default)]
    pub workspace: Option<WorkspaceSession>,
    /// Persisted right-side Document Map panel state. Same
    /// discipline as `workspace`: `None` deserialises as "no map
    /// panel this session" so pre-feature session.xml files
    /// round-trip cleanly.
    #[serde(rename = "docmap", skip_serializing_if = "Option::is_none", default)]
    pub docmap: Option<DocMapSession>,
    /// Persisted dock layout for the plugin-panel docking
    /// subsystem. `None` on sessions written before it shipped —
    /// the loader migrates the legacy `workspace` / `docmap`
    /// fields instead (`dock::DockLayout::from_legacy`).
    #[serde(rename = "dock", skip_serializing_if = "Option::is_none", default)]
    pub dock: Option<DockSession>,
    /// Persisted global editor view toggles (indent guide, and
    /// future siblings). Round-trips as a `<view/>` element via
    /// [`ViewSettings`]; absence deserialises to the all-off
    /// default.
    #[serde(rename = "view", default, skip_serializing_if = "is_default_view")]
    pub view: ViewSettings,
    /// Which of the two editor views was in front, what the other showed,
    /// and how they shared the width.
    #[serde(rename = "views", default, skip_serializing_if = "is_default_views")]
    pub views: ViewsSession,
    /// All open tabs, in the order they appear in the tab strip, the main
    /// view's before the second's ([`Tab::second_view`]).
    #[serde(rename = "tab", default)]
    pub tabs: Vec<Tab>,
}

/// `skip_serializing_if` predicate for [`Session::view`] — elides the
/// `<view/>` element from serialised session.xml when every toggle
/// carries its default value (there's nothing to write). Same
/// discipline the `Option`-typed sibling fields use for their
/// "absent" case.
///
/// serde calls predicates via `&T`, so the signature must be
/// `&ViewSettings` even though the type is `Copy` — same reason the
/// sibling `is_false` predicate above pins the `&bool` shape.
#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_default_view(v: &ViewSettings) -> bool {
    *v == ViewSettings::default()
}

/// Hard cap on the size of a session file [`Session::read_from`] will read,
/// the same as the Notepad++ session reader's. It bounds what a plugin can
/// make the host read on the UI thread by naming a file (`NPPM_LOADSESSION`,
/// `NPPM_GETNBSESSIONFILES`, `NPPM_GETSESSIONFILES`). It bounds the read, not
/// the parse: 8 MiB of empty records, crafted, takes about 0.9 s and 230 MB
/// to parse (measured, release build).
///
/// A `session.xml` over it is refused like a corrupt one, and the editor
/// starts with an empty session, so the cap sits well above what Code++
/// writes: a record per open tab, at most 1024, each a path and a few
/// attributes. Even with every path as long as Linux opens, 4096 bytes, that
/// comes to under 5 MiB, and the contracted folds the tabs record add at
/// most [`crate::MAX_SESSION_FOLDS`] short children, under 3 MB. Only paths
/// full of characters XML escapes, `&` or a line break at five or six bytes
/// each, or the longest names a session keeps ([`MAX_UDL_NAME_CHARS`],
/// [`MAX_CUSTOM_NAME_CHARS`]) on every tab, could make a session that
/// large, and
/// [`Session::save_to_xml`] refuses to write one, so Code++ never writes a
/// `session.xml` it would refuse.
pub const MAX_SESSION_FILE_BYTES: u64 = 8 * 1024 * 1024;

/// Longest path, in UTF-16 units, a session record keeps: Windows' longest
/// path, `\\?\` paths included, and longer than any path Linux (4096 bytes)
/// or macOS (1024) opens. A record naming a longer path names no file Code++
/// could have had open; [`Session::clamp`] retires it as
/// [`Session::retire_paths`] does.
pub const MAX_SESSION_PATH_UNITS: usize = 32_767;

/// Longest recovery-backup name, in UTF-16 units, a record keeps: the 255 a
/// file name may take on Windows, which is no fewer than the 255 bytes it
/// may take on Linux and macOS. Code++ makes names of at most 229 bytes, and
/// a longer name names no file, so [`Session::clamp`] drops it, and the
/// record restores as it would have with a backup it could not read.
pub const MAX_BACKUP_NAME_UNITS: usize = 255;

/// Longest label, in characters, a tab's [`Tab::custom_name`] keeps: as long
/// as a file name may be, which a label is offered as by Save As. Longer
/// labels are cut to it, on read by [`Session::clamp`] and on write by the
/// shell's rename, so that what is saved is what is read back.
pub const MAX_CUSTOM_NAME_CHARS: usize = 255;

/// Longest User Defined Language name, in characters, a record's
/// [`Tab::udl`] keeps. Generous against any real UDL's name. A longer one is
/// dropped, never cut short, since a cut name could match another UDL; the
/// tab then takes its extension's language, as for a UDL no longer
/// installed. The shell writes no longer name.
pub const MAX_UDL_NAME_CHARS: usize = 1024;

/// Longest built-in language name, in characters, a record's
/// [`Tab::language`] keeps: well past any `LangType::session_name`. A
/// longer one is dropped, and the tab takes its extension's language, as
/// for a name no language has.
pub const MAX_LANG_NAME_CHARS: usize = 64;

/// What [`Session::retire_paths`] did with a path it retired.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetiredPath {
    /// The tab had a recovery backup, and is kept as an untitled buffer
    /// named after its file, so its text comes back.
    Untitled,
    /// The tab had no backup and is left out: the file on disk holds what
    /// it holds.
    LeftOut,
    /// The workspace folder, which is dropped.
    Workspace,
}

/// Cut `text` to at most `max` characters, never inside one. Returns whether
/// anything was cut.
fn truncate_chars(text: &mut String, max: usize) -> bool {
    match text.char_indices().nth(max) {
        Some((cut, _)) => {
            text.truncate(cut);
            true
        }
        None => false,
    }
}

/// Whether `path` is longer than [`MAX_SESSION_PATH_UNITS`].
fn path_too_long(path: &Path) -> bool {
    // A string never has more UTF-16 units than UTF-8 bytes, so a path of
    // no more bytes than the cap is within it without counting.
    let text = path.as_os_str().to_string_lossy();
    text.len() > MAX_SESSION_PATH_UNITS && text.encode_utf16().count() > MAX_SESSION_PATH_UNITS
}

/// [`Session::clamp`]'s part for the dock layout; returns how many values
/// it dropped or cleared. Each is one `dock::DockLayout::from_session`
/// would skip anyway, so this frees their text without changing the
/// layout.
fn clamp_dock(dock: &mut DockSession) -> usize {
    let usable_kind = |kind: &str| kind.len() <= crate::dock::MAX_PANEL_KEY_LEN;
    // An empty side names nothing already, and is left as it is.
    let clear_side = |side: &mut String| {
        let names_a_side =
            side == "float" || crate::dock::DockSide::from_persist_key(side).is_some();
        let clear = !names_a_side && !side.is_empty();
        if clear {
            side.clear();
        }
        clear
    };
    let mut changed = 0;
    for group in &mut dock.groups {
        let before = group.panels.len();
        group.panels.retain(|p| usable_kind(&p.kind));
        changed += before - group.panels.len();
        for panel in &mut group.panels {
            if panel
                .seal
                .as_deref()
                .is_some_and(|s| crate::dock::CommandSeal::from_hex(s).is_none())
            {
                panel.seal = None;
                changed += 1;
            }
        }
        changed += usize::from(clear_side(&mut group.side));
    }
    let before = dock.remembered.len();
    dock.remembered.retain(|r| usable_kind(&r.kind));
    changed += before - dock.remembered.len();
    for remembered in &mut dock.remembered {
        changed += usize::from(clear_side(&mut remembered.side));
    }
    changed
}

/// At most this many characters of a parse error are shown.
const PARSE_ERROR_MAX_CHARS: usize = 300;

/// What a parse error says, cut to [`PARSE_ERROR_MAX_CHARS`]: quick-xml
/// quotes the text it could not make sense of, which can be the whole file,
/// and the message ends up in a dialog.
pub(crate) fn parse_error_text(e: &quick_xml::DeError) -> String {
    let text = e.to_string();
    match text.char_indices().nth(PARSE_ERROR_MAX_CHARS) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text,
    }
}

/// Errors from reading or writing `session.xml`.
#[derive(Debug)]
pub enum SessionError {
    /// I/O error reading or writing the file.
    Io(std::io::Error),
    /// The file existed but wasn't valid XML, or didn't match the
    /// expected schema.
    Parse(quick_xml::DeError),
    /// Serialization to XML failed (extremely rare — usually only on
    /// non-UTF-8 content in attributes, which we don't produce).
    Serialize(quick_xml::SeError),
    /// The file exceeds [`MAX_SESSION_FILE_BYTES`] and was refused before
    /// being parsed.
    TooLarge {
        /// The byte cap that was exceeded.
        limit: u64,
    },
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SessionError::Io(e) => write!(f, "session I/O error: {e}"),
            SessionError::Parse(e) => write!(f, "session parse error: {}", parse_error_text(e)),
            SessionError::Serialize(e) => write!(f, "session serialize error: {e}"),
            SessionError::TooLarge { limit } => {
                write!(f, "session file exceeds the {limit}-byte size limit")
            }
        }
    }
}

impl std::error::Error for SessionError {}

impl From<std::io::Error> for SessionError {
    fn from(e: std::io::Error) -> Self {
        SessionError::Io(e)
    }
}

impl Session {
    /// Convenience constructor for an empty session.
    #[must_use]
    pub fn new() -> Self {
        Session::default()
    }

    /// Keep at most `budget` contracted folds across every tab, the first
    /// tabs' first, and drop the rest; returns how many were dropped. A tab
    /// over what is left keeps the folds nearest its start, since a tab's
    /// are recorded in line order. A cloned tab's other view counts as a tab
    /// right after it. See [`crate::MAX_SESSION_FOLDS`].
    pub fn limit_folds(&mut self, budget: usize) -> usize {
        let mut left = budget;
        let mut dropped = 0;
        for tab in &mut self.tabs {
            let other = tab.cloned.as_mut().map(|clone| &mut clone.folds);
            for folds in std::iter::once(&mut tab.folds).chain(other) {
                let keep = folds.len().min(left);
                dropped += folds.len() - keep;
                folds.truncate(keep);
                left -= keep;
            }
        }
        dropped
    }

    /// Keep at most `budget` bytes of styled pieces across every tab, the
    /// first tabs' first; returns how many records were cut or dropped. See
    /// [`crate::MAX_SESSION_STYLED_BYTES`].
    pub fn limit_styled(&mut self, budget: usize) -> usize {
        let mut left = budget;
        let mut changed = 0;
        for tab in &mut self.tabs {
            tab.styled.retain_mut(|record| {
                let before = record.at.len();
                let taken = record.cut_to(left);
                left -= taken.unwrap_or(0);
                changed += usize::from(record.at.len() != before || taken.is_none());
                taken.is_some()
            });
        }
        changed
    }

    /// Point everything that names a tab by its index at where `to` says the
    /// tab is now, or at nothing where it is gone: for whatever leaves out or
    /// reorders [`Self::tabs`].
    pub fn follow_tabs(&mut self, to: impl Fn(usize) -> Option<usize>) {
        self.active = self.active.and_then(&to);
        self.views.other_active = self.views.other_active.and_then(&to);
    }

    /// Take out of the session every path `retire` answers true for, and
    /// return them with what became of each. A tab with a recovery backup is
    /// kept as an untitled buffer named after its file, so its text comes
    /// back; one with none is left out, the file on disk holding what it
    /// holds; a workspace folder is dropped. [`Self::active`] and the tab
    /// the other view showed follow their tabs, and are `None` when that tab
    /// was left out.
    ///
    /// The shell retires a path `session.xml` cannot hold before it saves;
    /// [`Self::clamp`] retires one longer than any file system opens as it
    /// reads.
    pub fn retire_paths(&mut self, retire: impl Fn(&Path) -> bool) -> Vec<(PathBuf, RetiredPath)> {
        let mut retired = Vec::new();
        let tabs = std::mem::take(&mut self.tabs);
        let mut now = vec![None; tabs.len()];
        for (idx, mut tab) in tabs.into_iter().enumerate() {
            if let Some(path) = tab.path.take_if(|p| retire(p)) {
                if tab.backup.is_none() {
                    retired.push((path, RetiredPath::LeftOut));
                    continue;
                }
                let mut name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                if let Some(name) = &mut name {
                    truncate_chars(name, MAX_CUSTOM_NAME_CHARS);
                }
                tab.custom_name = name;
                retired.push((path, RetiredPath::Untitled));
            }
            now[idx] = Some(self.tabs.len());
            self.tabs.push(tab);
        }
        self.follow_tabs(|idx| now.get(idx).copied().flatten());
        if let Some(workspace) = &mut self.workspace {
            if let Some(root) = workspace.root.take_if(|r| retire(r)) {
                retired.push((root, RetiredPath::Workspace));
            }
        }
        retired
    }

    /// Bound the names and paths a session file carries, as [`Self::read_from`]
    /// reads it, and log once when something did not survive as written.
    /// `session.xml` is hand-editable and a crash can truncate it, and the
    /// shell keeps the session it read for the rest of the run, so nothing
    /// in it is trusted to be the size Code++ writes. Within the
    /// [`MAX_SESSION_FILE_BYTES`] a read takes:
    ///
    ///   * a [`Tab::backup`] longer than [`MAX_BACKUP_NAME_UNITS`] is
    ///     dropped, so at restore an untitled record holding one is left
    ///     out and a file's record opens the file from disk, as with a
    ///     backup that cannot be read;
    ///   * a [`Tab::path`] or workspace folder longer than
    ///     [`MAX_SESSION_PATH_UNITS`] is retired ([`Self::retire_paths`]);
    ///   * a [`Tab::custom_name`] is cut to [`MAX_CUSTOM_NAME_CHARS`];
    ///   * a [`Tab::udl`] longer than [`MAX_UDL_NAME_CHARS`] is dropped;
    ///   * a [`Tab::language`] longer than [`MAX_LANG_NAME_CHARS`] is
    ///     dropped, and a [`Tab::legacy_lang`], the number an older session
    ///     holds, becomes the name of the language it meant, or nothing
    ///     ([`Self::name_legacy_langs`]);
    ///   * the contracted folds are limited to [`crate::MAX_SESSION_FOLDS`]
    ///     ([`Self::limit_folds`]) and the styled pieces to
    ///     [`crate::MAX_SESSION_STYLED_BYTES`] ([`Self::limit_styled`]), as a
    ///     save limits them;
    ///   * in the dock layout, a panel whose key is longer than any panel's
    ///     can be is dropped, a command seal that is not 64 hex digits is
    ///     dropped, and a side that names no side is cleared. Each is what
    ///     `dock::DockLayout::from_session` would make of it anyway.
    ///
    /// A path or a UDL name, which something is looked up by, is dropped
    /// and never cut short: a cut one could name something else. Not
    /// bounded here: an unknown [`Tab::encoding`] label, which saving
    /// refuses as it would any unknown label, and the number of tabs: the restore notes the backups that
    /// records past its cap name, and keeps them for the run, before it
    /// drops those records.
    pub fn clamp(&mut self) {
        let mut backups = 0usize;
        let mut labels = 0usize;
        let mut udls = 0usize;
        let mut langs = self.name_legacy_langs();
        for tab in &mut self.tabs {
            if tab
                .language
                .as_deref()
                .is_some_and(|n| n.chars().count() > MAX_LANG_NAME_CHARS)
            {
                tab.language = None;
                langs += 1;
            }
            if tab
                .backup
                .as_deref()
                .is_some_and(|b| b.encode_utf16().count() > MAX_BACKUP_NAME_UNITS)
            {
                tab.backup = None;
                backups += 1;
            }
            if let Some(name) = &mut tab.custom_name {
                if truncate_chars(name, MAX_CUSTOM_NAME_CHARS) {
                    labels += 1;
                }
            }
            if tab
                .udl
                .as_deref()
                .is_some_and(|n| n.chars().count() > MAX_UDL_NAME_CHARS)
            {
                tab.udl = None;
                udls += 1;
            }
        }
        // After the backups: a record whose backup was dropped has nothing
        // to keep as an untitled buffer.
        // Only when there is something to retire: `retire_paths` rebuilds
        // the active index, which would read a hand-edited one past the
        // last tab as none, where the session as written is left alone.
        let paths = if self
            .tabs
            .iter()
            .any(|t| t.path.as_deref().is_some_and(path_too_long))
            || self
                .workspace
                .as_ref()
                .and_then(|w| w.root.as_deref())
                .is_some_and(path_too_long)
        {
            self.retire_paths(path_too_long).len()
        } else {
            0
        };
        let folds = self.limit_folds(crate::MAX_SESSION_FOLDS);
        let styled = self.limit_styled(crate::MAX_SESSION_STYLED_BYTES);
        let dock = self.dock.as_mut().map_or(0, clamp_dock);
        if backups + labels + udls + langs + paths + folds + styled + dock > 0 {
            tracing::warn!(
                backups,
                labels,
                udls,
                langs,
                paths,
                folds,
                styled,
                dock,
                "session.xml held values past their bounds; they were not kept as written",
            );
        }
    }

    /// Give every record that holds a language as a number, from a
    /// session written before languages were kept by name, the name of
    /// the language the number meant then, and take the number away.
    /// Returns how many numbers named no language a session keeps; those
    /// records keep no language.
    ///
    /// A record that already names its language, or a User Defined
    /// Language, keeps that: the name is the newer statement.
    fn name_legacy_langs(&mut self) -> usize {
        let (mut named, mut dropped) = (0_usize, 0_usize);
        for tab in &mut self.tabs {
            let Some(number) = tab.legacy_lang.take() else {
                continue;
            };
            if tab.language.is_some() || tab.udl.is_some() {
                continue;
            }
            let name = crate::lang::LangType::from_legacy_session_number(number)
                .and_then(crate::lang::LangType::session_name);
            match name {
                Some(name) => {
                    tab.language = Some(name.to_owned());
                    named += 1;
                }
                None => dropped += 1,
            }
        }
        if named > 0 {
            tracing::info!(
                named,
                "session: read languages kept as numbers, by an older Code++, as names",
            );
        }
        dropped
    }

    /// Read a session in Code++'s own format from `reader`: `session.xml`,
    /// or a session file a plugin names. Opening the file is the caller's.
    /// The shell opens it with `codepp_platform::open_regular_file`, because
    /// a plain `File::open` of a named pipe waits for a writer. It reads a
    /// missing `session.xml` as an empty session, as on a first launch. An
    /// empty or blank file is an empty session too.
    ///
    /// # Errors
    ///
    /// Returns `SessionError::Io` on a read failure or on bytes that are
    /// not UTF-8, `SessionError::TooLarge` past [`MAX_SESSION_FILE_BYTES`],
    /// and `SessionError::Parse` when the bytes don't deserialise into the
    /// `Session`/`Tab` shape (a corrupt or hand-edited file).
    pub fn read_from(reader: impl std::io::Read) -> Result<Self, SessionError> {
        Self::read_within(reader, MAX_SESSION_FILE_BYTES)
    }

    /// [`Self::read_from`] with the cap passed in, so that the tests reach
    /// its boundary with a few bytes.
    fn read_within(reader: impl std::io::Read, cap: u64) -> Result<Self, SessionError> {
        use std::io::Read;
        // Bounded by the read itself rather than by a length looked up
        // first: a file can grow between the two.
        let mut bytes = Vec::new();
        reader.take(cap.saturating_add(1)).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > cap {
            return Err(SessionError::TooLarge { limit: cap });
        }
        let contents = String::from_utf8(bytes).map_err(|e| {
            SessionError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e))
        })?;
        if contents.trim().is_empty() {
            return Ok(Session::default());
        }
        let mut session: Session =
            quick_xml::de::from_str(&contents).map_err(SessionError::Parse)?;
        session.clamp();
        Ok(session)
    }

    /// Write `session.xml` atomically.
    ///
    /// Uses `tempfile::NamedTempFile` to create a sibling temp file
    /// with restrictive permissions (owner-only on Unix; a private
    /// handle on Windows), writes and `sync_all`s it to disk, then
    /// `persist`s with an atomic rename. Three guarantees follow:
    ///
    ///   - **Power-loss safety:** `sync_all` flushes the write to
    ///     stable storage before the rename, so a crash mid-save
    ///     leaves either the old session.xml intact or the new one
    ///     fully written, never a torn file.
    ///   - **No stale tmp files:** if any step fails, dropping the
    ///     `NamedTempFile` removes it. Earlier hand-rolled `.tmp`
    ///     siblings would accumulate forever on a failed rename.
    ///   - **No TOCTOU substitution:** a local attacker can't replace
    ///     the temp file between write and rename — the file has
    ///     restrictive permissions and a randomized name.
    ///
    /// # Errors
    ///
    /// Returns `SessionError::Serialize` if quick-xml fails to
    /// emit the document; `SessionError::TooLarge`, writing nothing, for
    /// a document over [`MAX_SESSION_FILE_BYTES`]; `SessionError::Io` on
    /// parent-directory creation, temp-file creation/write/sync, or the
    /// final atomic rename failing.
    pub fn save_to_xml(&self, path: &Path) -> Result<(), SessionError> {
        self.save_within(path, MAX_SESSION_FILE_BYTES)
    }

    /// [`Self::save_to_xml`] with the cap passed in, so that the tests reach
    /// its boundary with a small session.
    fn save_within(&self, path: &Path, cap: u64) -> Result<(), SessionError> {
        let xml = crate::xml::to_document(self).map_err(SessionError::Serialize)?;
        // A session the reader would refuse is not written, and the file on
        // disk stays as it was ([`MAX_SESSION_FILE_BYTES`]).
        if xml.len() as u64 > cap {
            return Err(SessionError::TooLarge { limit: cap });
        }

        // Ensure the parent directory exists (first-run case where
        // %APPDATA%\Code++ has not been created yet). The
        // tempfile is anchored to this directory so persist() is a
        // same-filesystem rename and therefore atomic.
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
        if let Some(parent) = parent {
            std::fs::create_dir_all(parent)?;
        }
        let parent_dir = parent.unwrap_or_else(|| Path::new("."));

        let mut tmp = tempfile::Builder::new()
            .prefix(".session-")
            .suffix(".xml.tmp")
            .tempfile_in(parent_dir)?;
        tmp.write_all(xml.as_bytes())?;
        tmp.as_file_mut().sync_all()?;
        tmp.persist(path).map_err(|e| SessionError::Io(e.error))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eol::Ending;

    /// Open `path` and read the session in it, as the shell does with its
    /// own opener.
    fn read_file(path: &Path) -> Result<Session, SessionError> {
        Session::read_from(std::fs::File::open(path)?)
    }

    fn temp_session_path() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.xml");
        (dir, path)
    }

    #[test]
    fn round_trip_empty_session() {
        let (_dir, path) = temp_session_path();
        let session = Session::default();
        session.save_to_xml(&path).unwrap();
        let loaded = read_file(&path).unwrap();
        assert_eq!(session, loaded);
    }

    #[test]
    fn round_trip_session_with_tabs() {
        let (_dir, path) = temp_session_path();
        let session = Session {
            active: Some(1),
            window: None,
            workspace: None,
            docmap: None,

            dock: None,
            view: ViewSettings::default(),
            views: ViewsSession::default(),
            tabs: vec![
                Tab {
                    path: Some(PathBuf::from(r"C:\users\alice\hello.txt")),
                    cursor: 0,
                    encoding: Encoding::Utf8,
                    eol: Eol::Lf,
                    untitled_seq: None,
                    backup: None,
                    custom_name: None,
                    language: None,
                    udl: None,
                    pinned: false,
                    ..Tab::default()
                },
                Tab {
                    path: Some(PathBuf::from(r"C:\users\alice\config.toml")),
                    cursor: 142,
                    encoding: Encoding::Utf8Bom,
                    eol: Eol::CrLf,
                    untitled_seq: None,
                    backup: None,
                    custom_name: None,
                    language: None,
                    udl: None,
                    pinned: false,
                    ..Tab::default()
                },
            ],
        };
        session.save_to_xml(&path).unwrap();
        let loaded = read_file(&path).unwrap();
        assert_eq!(session, loaded);
    }

    /// A tab's selection, scroll and contracted folds round-trip; a tab
    /// with nothing selected, no scroll and no folds writes none of it.
    #[test]
    fn a_tabs_view_position_and_folds_round_trip() {
        let (_dir, path) = temp_session_path();
        let pos = ViewPosition {
            anchor: 120,
            caret: 98,
            top_line: Some(40),
            top_subline: 2,
            x_offset: 64,
        };
        let mut tab = Tab {
            path: Some(PathBuf::from("/tmp/a.rs")),
            ..Tab::default()
        };
        tab.set_view_position(pos);
        tab.set_fold_lines(&[3, 17]);
        let plain = Tab {
            path: Some(PathBuf::from("/tmp/b.rs")),
            cursor: 7,
            ..Tab::default()
        };
        let session = Session {
            tabs: vec![tab, plain],
            ..Session::default()
        };
        session.save_to_xml(&path).unwrap();
        let xml = std::fs::read_to_string(&path).unwrap();
        assert!(
            xml.contains(r#"<fold line="3"/><fold line="17"/>"#),
            "{xml}"
        );
        let plain = xml
            .split("<tab ")
            .find(|element| element.contains("b.rs"))
            .expect("b.rs's record");
        for absent in ["anchor=", "top_line=", "top_subline=", "x_offset=", "<fold"] {
            assert!(!plain.contains(absent), "{absent} written for b.rs: {xml}");
        }

        let loaded = read_file(&path).unwrap();
        assert_eq!(loaded, session);
        assert_eq!(loaded.tabs[0].view_position(), pos);
        assert_eq!(loaded.tabs[0].fold_lines(), [3, 17]);
        assert_eq!(loaded.tabs[1].view_position(), ViewPosition::at(7));
        assert!(loaded.tabs[1].fold_lines().is_empty());
    }

    /// The largest values a hand-edited file can hold come back as they
    /// were, for the editor to clamp; and a tab listing more folds than are
    /// kept gives the first [`MAX_KEPT_FOLDS`] in line order.
    #[test]
    fn extreme_view_values_and_too_many_folds_round_trip() {
        let (_dir, path) = temp_session_path();
        let pos = ViewPosition {
            anchor: u64::MAX,
            caret: u64::MAX - 1,
            top_line: Some(u64::MAX),
            top_subline: u64::MAX,
            x_offset: u64::MAX,
        };
        let mut tab = Tab::default();
        tab.set_view_position(pos);
        let lines: Vec<u64> = (0..=crate::MAX_KEPT_FOLDS as u64).rev().collect();
        tab.set_fold_lines(&lines);
        let session = Session {
            tabs: vec![tab],
            ..Session::default()
        };
        session.save_to_xml(&path).unwrap();
        let loaded = read_file(&path).unwrap();
        assert_eq!(loaded.tabs[0].view_position(), pos);
        let folds = loaded.tabs[0].fold_lines();
        assert_eq!(folds.len(), crate::MAX_KEPT_FOLDS);
        assert_eq!(folds.first(), Some(&0));
        assert_eq!(folds.last(), Some(&(crate::MAX_KEPT_FOLDS as u64 - 1)));
    }

    /// The two views round-trip: which one a tab is in, a cloned tab's place
    /// and position in the other, the tab each shows and the splitter. A
    /// session with one view writes none of it.
    #[test]
    fn the_two_views_round_trip() {
        let (_dir, path) = temp_session_path();
        let there = ViewPosition {
            anchor: 5,
            caret: 9,
            top_line: Some(3),
            top_subline: 1,
            x_offset: 2,
        };
        let mut cloned = Tab {
            path: Some(PathBuf::from("/a.txt")),
            cursor: 20,
            cloned: Some(ClonedTab::new(1, there, &[4, 8])),
            ..Tab::default()
        };
        cloned.set_fold_lines(&[6]);
        let second = Tab {
            path: Some(PathBuf::from("/b.md")),
            second_view: true,
            ..Tab::default()
        };
        let session = Session {
            active: Some(0),
            views: ViewsSession {
                second_in_front: true,
                other_active: Some(0),
                split: Some(3_000),
            },
            tabs: vec![cloned, second],
            ..Session::default()
        };
        session.save_to_xml(&path).unwrap();
        let read = read_file(&path).unwrap();
        assert_eq!(read, session);
        let clone = read.tabs[0].cloned.as_ref().unwrap();
        assert_eq!(clone.view_position(), there);
        assert_eq!(clone.fold_lines(), [4, 8]);
        assert_eq!(read.tabs[0].view_position(), ViewPosition::at(20));
        assert_eq!(read.tabs[0].fold_lines(), [6]);

        let one = Session {
            active: Some(0),
            tabs: vec![Tab::default()],
            ..Session::default()
        };
        one.save_to_xml(&path).unwrap();
        let xml = std::fs::read_to_string(&path).unwrap();
        for absent in ["<views", "second_view", "<clone"] {
            assert!(!xml.contains(absent), "{absent} in {xml}");
        }
        assert_eq!(read_file(&path).unwrap(), one);
    }

    /// A clone that says nothing is at the start of everything, and a share
    /// that would leave a view no width is none.
    #[test]
    fn hand_edited_views_are_read_as_far_as_they_go() {
        let xml = r#"<session active="0"><views split="10000" other_active="7"/>
            <tab path="/a"><clone/></tab></session>"#;
        let read = Session::read_from(xml.as_bytes()).unwrap();
        let clone = read.tabs[0].cloned.as_ref().unwrap();
        assert_eq!(
            (clone.place, clone.view_position()),
            (0, ViewPosition::at(0))
        );
        assert!(clone.fold_lines().is_empty());
        assert_eq!(read.views.main_share(), None);
        let share = |split| {
            let views = ViewsSession {
                split,
                ..ViewsSession::default()
            };
            views.main_share()
        };
        assert_eq!(
            [None, Some(0), Some(1), Some(9_999), Some(u32::MAX)].map(share),
            [None, None, Some(1), Some(9_999), None]
        );
    }

    /// The tab the other view showed follows its tab as the one in front
    /// does, and a cloned tab's folds count towards the session's.
    #[test]
    fn the_other_view_follows_what_a_session_drops() {
        let tab = |path: &str| Tab {
            path: Some(PathBuf::from(path)),
            ..Tab::default()
        };
        let mut session = Session {
            active: Some(2),
            views: ViewsSession {
                other_active: Some(1),
                ..ViewsSession::default()
            },
            tabs: vec![tab("/gone"), tab("/b"), tab("/c")],
            ..Session::default()
        };
        session.retire_paths(|p| p == Path::new("/gone"));
        assert_eq!(
            (session.active, session.views.other_active),
            (Some(1), Some(0))
        );
        session.retire_paths(|p| p == Path::new("/b"));
        assert_eq!(
            (session.active, session.views.other_active),
            (Some(0), None)
        );

        session.tabs[0].set_fold_lines(&[1, 2]);
        session.tabs[0].cloned = Some(ClonedTab::new(0, ViewPosition::at(0), &[3, 4, 5]));
        session.tabs.push(tab("/d"));
        session.tabs[1].set_fold_lines(&[6]);
        assert_eq!(session.limit_folds(4), 2);
        assert_eq!(session.tabs[0].fold_lines(), [1, 2]);
        assert_eq!(
            session.tabs[0].cloned.as_ref().unwrap().fold_lines(),
            [3, 4]
        );
        assert!(session.tabs[1].fold_lines().is_empty());
    }

    /// The folds a session records are bounded across its tabs: the first
    /// tabs keep theirs, a tab over what is left keeps the ones nearest its
    /// start, and the tabs after keep none.
    #[test]
    fn a_sessions_folds_are_limited_across_its_tabs() {
        let tab_with = |lines: std::ops::Range<u64>| {
            let mut tab = Tab::default();
            tab.set_fold_lines(&lines.collect::<Vec<_>>());
            tab
        };
        let mut session = Session {
            tabs: vec![tab_with(0..4), tab_with(10..16), tab_with(20..23)],
            ..Session::default()
        };
        assert_eq!(session.limit_folds(7), 6);
        assert_eq!(session.tabs[0].fold_lines(), [0, 1, 2, 3]);
        assert_eq!(session.tabs[1].fold_lines(), [10, 11, 12]);
        assert!(session.tabs[2].fold_lines().is_empty());
        assert_eq!(session.limit_folds(7), 0, "already within it");
    }

    /// The largest session Code++ writes fits under the cap its reader
    /// applies: 1024 tabs with paths as long as Linux opens, every view
    /// attribute at its widest, and the session's whole fold budget on the
    /// highest lines a fold is kept on. A `session.xml` over the cap is one
    /// Code++ declines to write, so the session would stop being saved at all.
    #[test]
    fn the_largest_session_code_plus_plus_writes_fits_under_the_cap() {
        let (_dir, path) = temp_session_path();
        let per_tab = crate::MAX_SESSION_FOLDS / 1024 + 1;
        let tabs = (0..1024u64)
            .map(|n| {
                let mut tab = Tab {
                    path: Some(PathBuf::from(format!("/{n:0>4095}"))),
                    backup: Some(format!("{n:0>200}@2026-10-26_123456")),
                    ..Tab::default()
                };
                tab.set_view_position(ViewPosition {
                    anchor: u64::MAX,
                    caret: u64::MAX - 1,
                    top_line: Some(u64::MAX),
                    top_subline: u64::MAX,
                    x_offset: u64::MAX,
                });
                let lines: Vec<u64> = (0..per_tab as u64)
                    .map(|l| crate::MAX_FOLD_LINE - l)
                    .collect();
                tab.set_fold_lines(&lines);
                // Alike in no two, so that each is a record of its own.
                let styled: Vec<_> = (0..200)
                    .map(|i| crate::StyledPiece {
                        style: 4,
                        start: u64::MAX,
                        len: u64::MAX - i,
                        check: u32::MAX,
                    })
                    .collect();
                tab.set_styled_pieces(&styled);
                tab.second_view = true;
                tab.cloned = Some(ClonedTab::new(usize::MAX, tab.view_position(), &lines));
                tab
            })
            .collect();
        let mut session = Session {
            tabs,
            ..Session::default()
        };
        session.limit_folds(crate::MAX_SESSION_FOLDS);
        assert!(session.limit_styled(crate::MAX_SESSION_STYLED_BYTES) > 0);
        session.save_within(&path, MAX_SESSION_FILE_BYTES).unwrap();
        let written = std::fs::metadata(&path).unwrap().len();
        assert!(written <= MAX_SESSION_FILE_BYTES, "{written} bytes");
        let folds: usize = read_file(&path)
            .unwrap()
            .tabs
            .iter()
            .map(|t| {
                let clone = t.cloned.as_ref().map_or(0, |c| c.fold_lines().len());
                t.fold_lines().len() + clone
            })
            .sum();
        assert_eq!(folds, crate::MAX_SESSION_FOLDS);
    }

    /// A tab recorded before the selection, scroll and folds were reads as
    /// its caret alone, scrolled into view.
    #[test]
    fn an_older_tab_reads_as_its_caret_alone() {
        let session = Session::read_from(
            br#"<session active="0"><tab path="/tmp/a.rs" cursor="42"/></session>"#.as_slice(),
        )
        .unwrap();
        assert_eq!(session.tabs[0].view_position(), ViewPosition::at(42));
        assert!(session.tabs[0].fold_lines().is_empty());
    }

    /// A path with a tab or a line break in it, legal on Linux and macOS,
    /// comes back as itself: written as it was, an XML reader turned each
    /// into a space, so the restored tab named a different file.
    #[test]
    fn a_path_with_tabs_and_line_breaks_round_trips() {
        let (_dir, path) = temp_session_path();
        let session = Session {
            tabs: vec![Tab {
                path: Some(PathBuf::from("/home/u/tab\there\nline\r\nend.txt")),
                ..Tab::default()
            }],
            workspace: Some(WorkspaceSession {
                root: Some(PathBuf::from("/home/u/a\tfolder")),
                ..WorkspaceSession::default()
            }),
            ..Session::default()
        };
        session.save_to_xml(&path).unwrap();
        assert_eq!(read_file(&path).unwrap(), session);
    }

    #[test]
    fn round_trip_preserves_other_encoding() {
        let (_dir, path) = temp_session_path();
        let session = Session {
            active: Some(0),
            window: None,
            workspace: None,
            docmap: None,

            dock: None,
            view: ViewSettings::default(),
            views: ViewsSession::default(),
            tabs: vec![Tab {
                path: Some(PathBuf::from("legacy.txt")),
                cursor: 0,
                encoding: Encoding::Other("windows-1252".into()),
                eol: Eol::CrLf,
                untitled_seq: None,
                backup: None,
                custom_name: None,
                language: None,
                udl: None,
                pinned: false,
                ..Tab::default()
            }],
        };
        session.save_to_xml(&path).unwrap();
        let loaded = read_file(&path).unwrap();
        assert_eq!(session, loaded);
    }

    /// A mixed buffer's first ending is written with it, so a buffer
    /// restored from its backup goes on inserting that ending.
    #[test]
    fn a_mixed_buffers_first_ending_round_trips() {
        let (_dir, path) = temp_session_path();
        let mut session = Session::default();
        for first in [Ending::Lf, Ending::CrLf, Ending::Cr] {
            session.tabs.push(Tab {
                path: Some(PathBuf::from("mixed.txt")),
                eol: Eol::Mixed(first),
                ..Tab::default()
            });
        }
        session.save_to_xml(&path).unwrap();
        let xml = std::fs::read_to_string(&path).unwrap();
        for label in ["eol=\"Mixed LF\"", "eol=\"Mixed CRLF\"", "eol=\"Mixed CR\""] {
            assert!(xml.contains(label), "{label} in {xml}");
        }
        assert_eq!(read_file(&path).unwrap(), session);
    }

    /// A session written before a mixed buffer kept its first ending
    /// says only `Mixed`; that buffer inserted LF, and goes on doing so.
    #[test]
    fn a_bare_mixed_in_an_older_session_reads_as_lf_first() {
        let (_dir, path) = temp_session_path();
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<session active="0"><tab path="hello.txt" cursor="0" encoding="UTF-8" eol="Mixed"/></session>"#;
        std::fs::write(&path, xml).unwrap();
        let loaded = read_file(&path).unwrap();
        assert_eq!(loaded.tabs[0].eol, Eol::Mixed(Ending::Lf));
    }

    /// Untitled buffers carry `path: None`, an `untitled_seq`, and a
    /// `backup` filename. Round-trip exercises the new schema fields
    /// in isolation from saved-file tabs.
    #[test]
    fn round_trip_untitled_with_backup() {
        let (_dir, path) = temp_session_path();
        let session = Session {
            active: Some(0),
            window: None,
            workspace: None,
            docmap: None,

            dock: None,
            view: ViewSettings::default(),
            views: ViewsSession::default(),
            tabs: vec![Tab {
                path: None,
                cursor: 17,
                encoding: Encoding::Utf8,
                eol: Eol::Lf,
                untitled_seq: Some(1),
                backup: Some("new 1@2026-05-04_215750".into()),
                custom_name: None,
                language: None,
                udl: None,
                pinned: false,
                ..Tab::default()
            }],
        };
        session.save_to_xml(&path).unwrap();
        let loaded = read_file(&path).unwrap();
        assert_eq!(session, loaded);
    }

    /// Mixed session: a saved file, two untitled buffers, and a saved
    /// active index that points at one of the untitled tabs. The
    /// active-index → list-position mapping must round-trip
    /// regardless of where the untitled tabs sit in the list.
    #[test]
    fn round_trip_mixed_saved_and_untitled() {
        let (_dir, path) = temp_session_path();
        let session = Session {
            active: Some(1),
            window: None,
            workspace: None,
            docmap: None,

            dock: None,
            view: ViewSettings::default(),
            views: ViewsSession::default(),
            tabs: vec![
                Tab {
                    path: Some(PathBuf::from("/tmp/a.txt")),
                    cursor: 0,
                    encoding: Encoding::Utf8,
                    eol: Eol::Lf,
                    untitled_seq: None,
                    backup: None,
                    custom_name: None,
                    language: None,
                    udl: None,
                    pinned: false,
                    ..Tab::default()
                },
                Tab {
                    path: None,
                    cursor: 0,
                    encoding: Encoding::Utf8,
                    eol: Eol::Lf,
                    untitled_seq: Some(1),
                    backup: Some("new 1@2026-05-04_215800".into()),
                    custom_name: None,
                    language: None,
                    udl: None,
                    pinned: false,
                    ..Tab::default()
                },
                Tab {
                    path: None,
                    cursor: 0,
                    encoding: Encoding::Utf8,
                    eol: Eol::Lf,
                    untitled_seq: Some(2),
                    backup: Some("new 2@2026-05-04_215800".into()),
                    custom_name: None,
                    language: None,
                    udl: None,
                    pinned: false,
                    ..Tab::default()
                },
            ],
        };
        session.save_to_xml(&path).unwrap();
        let loaded = read_file(&path).unwrap();
        assert_eq!(session, loaded);
    }

    /// `custom_name` round-trips on an untitled buffer. Verifies the
    /// File → Rename... label survives a session save/load cycle so
    /// a user-renamed `new 1` (relabelled e.g. "release notes")
    /// comes back with the chosen name rather than reverting to the
    /// sequence number.
    #[test]
    fn round_trip_untitled_with_custom_name() {
        let (_dir, path) = temp_session_path();
        let session = Session {
            active: Some(0),
            window: None,
            workspace: None,
            docmap: None,

            dock: None,
            view: ViewSettings::default(),
            views: ViewsSession::default(),
            tabs: vec![Tab {
                path: None,
                cursor: 0,
                encoding: Encoding::Utf8,
                eol: Eol::Lf,
                untitled_seq: Some(3),
                backup: Some("new 3@2026-05-09_141500".into()),
                custom_name: Some("release notes".into()),
                language: None,
                udl: None,
                pinned: false,
                ..Tab::default()
            }],
        };
        session.save_to_xml(&path).unwrap();
        let loaded = read_file(&path).unwrap();
        assert_eq!(session, loaded);
        assert_eq!(loaded.tabs[0].custom_name.as_deref(), Some("release notes"));
    }

    /// `language` round-trips on a saved-file tab. Verifies a user's
    /// Language-menu override survives the session save/load cycle so
    /// the manual choice persists across relaunches instead of
    /// reverting to extension-based auto-detection, and that it is
    /// written by name, with no number beside it.
    #[test]
    fn round_trip_tab_with_manual_lang() {
        let (_dir, path) = temp_session_path();
        let session = Session {
            active: Some(0),
            window: None,
            workspace: None,
            docmap: None,

            dock: None,
            view: ViewSettings::default(),
            views: ViewsSession::default(),
            tabs: vec![Tab {
                path: Some(PathBuf::from("notes.txt")),
                cursor: 0,
                encoding: Encoding::Utf8,
                eol: Eol::Lf,
                untitled_seq: None,
                backup: None,
                custom_name: None,
                // The point of the test is that the user manually
                // picked Rust for a `.txt` file — extension-based
                // detection would yield Text, so the persisted
                // override must dominate on restore.
                language: Some("L_RUST".to_string()),
                udl: None,
                pinned: false,
                ..Tab::default()
            }],
        };
        session.save_to_xml(&path).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("language=\"L_RUST\""), "{raw}");
        assert!(!raw.contains(" lang="), "no number is written: {raw}");
        let loaded = read_file(&path).unwrap();
        assert_eq!(session, loaded);
        assert_eq!(loaded.tabs[0].language.as_deref(), Some("L_RUST"));
        assert_eq!(loaded.tabs[0].legacy_lang, None);
    }

    /// A session written before languages were kept by name holds a
    /// number, which is read as the language Code++ meant by it then,
    /// named, and never written back as a number.
    #[test]
    fn a_legacy_lang_number_is_read_as_a_name_and_not_written_back() {
        let (_dir, path) = temp_session_path();
        // 88 was Go and is GDScript's number now; 94 was JSON5; 3 is C++
        // then and now. 15 (`L_USER`), 93 (the old `L_EXTERNAL`), a User
        // Defined Language's scan-order id and a negative number name
        // nothing a session keeps. A name beside a number wins, and so
        // does a User Defined Language's.
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<session active="0">
<tab path="a.txt" cursor="0" encoding="UTF-8" eol="LF" lang="88"/>
<tab path="b.txt" cursor="0" encoding="UTF-8" eol="LF" lang="94"/>
<tab path="c.txt" cursor="0" encoding="UTF-8" eol="LF" lang="3"/>
<tab path="d.txt" cursor="0" encoding="UTF-8" eol="LF" lang="15"/>
<tab path="e.txt" cursor="0" encoding="UTF-8" eol="LF" lang="93"/>
<tab path="f.txt" cursor="0" encoding="UTF-8" eol="LF" lang="1024"/>
<tab path="g.txt" cursor="0" encoding="UTF-8" eol="LF" lang="-3"/>
<tab path="h.txt" cursor="0" encoding="UTF-8" eol="LF" lang="88" language="L_PYTHON"/>
<tab path="i.txt" cursor="0" encoding="UTF-8" eol="LF" lang="88" udl="Mine"/>
</session>"#;
        std::fs::write(&path, xml).unwrap();
        let loaded = read_file(&path).unwrap();
        let languages: Vec<_> = loaded.tabs.iter().map(|t| t.language.as_deref()).collect();
        assert_eq!(
            languages,
            [
                Some("L_GOLANG"),
                Some("L_JSON5"),
                Some("L_CPP"),
                None,
                None,
                None,
                None,
                Some("L_PYTHON"),
                None,
            ]
        );
        assert_eq!(loaded.tabs[8].udl.as_deref(), Some("Mine"));
        assert!(loaded.tabs.iter().all(|t| t.legacy_lang.is_none()));

        loaded.save_to_xml(&path).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains(" lang="), "{raw}");
        assert!(raw.contains("language=\"L_GOLANG\""), "{raw}");
        assert_eq!(read_file(&path).unwrap(), loaded);
    }

    /// A number set on a record in memory is not written: the attribute
    /// is for reading older sessions only.
    #[test]
    fn a_legacy_lang_number_is_never_written() {
        let session = Session {
            tabs: vec![Tab {
                path: Some(PathBuf::from("a.txt")),
                legacy_lang: Some(3),
                ..Tab::default()
            }],
            ..Session::default()
        };
        let xml = crate::xml::to_document(&session).unwrap();
        assert!(!xml.contains("lang"), "{xml}");
    }

    /// `pinned` round-trips on a saved-file tab. Confirms the
    /// user's pin choice persists across the session save/load
    /// cycle so a pinned tab comes back pinned on next launch.
    #[test]
    fn round_trip_tab_with_pinned_true() {
        let (_dir, path) = temp_session_path();
        let session = Session {
            active: Some(0),
            window: None,
            workspace: None,
            docmap: None,

            dock: None,
            view: ViewSettings::default(),
            views: ViewsSession::default(),
            tabs: vec![Tab {
                path: Some(PathBuf::from("pinned.txt")),
                cursor: 42,
                encoding: Encoding::Utf8,
                eol: Eol::Lf,
                untitled_seq: None,
                backup: None,
                custom_name: None,
                language: None,
                udl: None,
                pinned: true,
                ..Tab::default()
            }],
        };
        session.save_to_xml(&path).unwrap();
        let loaded = read_file(&path).unwrap();
        assert_eq!(session, loaded);
        assert!(loaded.tabs[0].pinned, "pinned=true must round-trip");
    }

    /// A tab's color round-trips as `@color`, and a tab without one
    /// writes no attribute, so a session written before colors reads
    /// back as no color.
    #[test]
    fn round_trip_tab_color() {
        let (_dir, path) = temp_session_path();
        let session = Session {
            tabs: vec![
                Tab {
                    path: Some(PathBuf::from("a.txt")),
                    color: Some(3),
                    ..Tab::default()
                },
                Tab {
                    path: Some(PathBuf::from("b.txt")),
                    ..Tab::default()
                },
            ],
            ..Session::default()
        };
        session.save_to_xml(&path).unwrap();
        let xml = std::fs::read_to_string(&path).unwrap();
        assert_eq!(xml.matches("color=").count(), 1, "{xml}");
        let loaded = read_file(&path).unwrap();
        assert_eq!(loaded.tabs[0].color, Some(3));
        assert_eq!(loaded.tabs[1].color, None);
    }

    /// The styled pieces round-trip, a bad value costs its own record only,
    /// and what a session holds of them is bounded, the first tabs' first.
    #[test]
    fn styled_pieces_round_trip_and_are_bounded() {
        let (_dir, path) = temp_session_path();
        let piece = |start| crate::StyledPiece {
            style: 4,
            start,
            len: 5,
            check: u32::MAX,
        };
        let mut session = Session {
            tabs: vec![Tab::default(), Tab::default()],
            ..Session::default()
        };
        session.tabs[0].set_styled_pieces(&[piece(3), piece(10)]);
        session.save_to_xml(&path).unwrap();
        let xml = std::fs::read_to_string(&path).unwrap();
        let record = r#"<styled style="5" len="5" check="4294967295" at="3 7"/>"#;
        assert_eq!(xml.matches("<styled").count(), 1, "{xml}");
        assert!(xml.contains(record), "{xml}");
        let loaded = read_file(&path).unwrap();
        assert_eq!(loaded, session);
        assert_eq!(loaded.tabs[0].styled_pieces(), [piece(3), piece(10)]);

        for bad in ["999", "-1", "", "x"] {
            let xml = xml.replace("4294967295", bad).replace("style=\"5\"", "");
            std::fs::write(&path, xml).unwrap();
            let loaded = read_file(&path).unwrap();
            assert_eq!(loaded.tabs.len(), 2);
            assert!(loaded.tabs[0].styled_pieces().is_empty());
        }

        session.tabs[1].set_styled_pieces(&[piece(1), piece(2)]);
        assert_eq!(session.limit_styled(80 + 3 + 80 + 1), 1);
        assert_eq!(session.tabs[0].styled_pieces(), [piece(3), piece(10)]);
        assert_eq!(session.tabs[1].styled_pieces(), [piece(1)]);
        assert_eq!(session.limit_styled(100), 1);
        assert!(session.tabs[1].styled.is_empty());
    }

    /// A `@color` that is no small number reads as no color, and the rest
    /// of the session is read as written.
    #[test]
    fn a_bad_tab_color_reads_as_none() {
        let (_dir, path) = temp_session_path();
        let xml = r#"<session><tab path="a.txt" color="300"/><tab path="b.txt" color="abc"/><tab path="c.txt" color="-1"/><tab path="d.txt" color=" 2 "/></session>"#;
        std::fs::write(&path, xml).unwrap();
        let loaded = read_file(&path).unwrap();
        let colors: Vec<Option<u8>> = loaded.tabs.iter().map(|t| t.color).collect();
        assert_eq!(colors, [None, None, None, Some(2)]);
    }

    /// The `@pinned="false"` default is elided from the wire —
    /// `skip_serializing_if = "is_false"` should keep the XML
    /// clean the same way `@maximized` does. Loading the same
    /// bytes must still yield `pinned: false`.
    #[test]
    fn round_trip_pinned_false_is_omitted_from_xml() {
        let (_dir, path) = temp_session_path();
        let session = Session {
            active: Some(0),
            window: None,
            workspace: None,
            docmap: None,

            dock: None,
            view: ViewSettings::default(),
            views: ViewsSession::default(),
            tabs: vec![Tab {
                path: Some(PathBuf::from("plain.txt")),
                cursor: 0,
                encoding: Encoding::Utf8,
                eol: Eol::Lf,
                untitled_seq: None,
                backup: None,
                custom_name: None,
                language: None,
                udl: None,
                pinned: false,
                ..Tab::default()
            }],
        };
        session.save_to_xml(&path).unwrap();
        let xml = std::fs::read_to_string(&path).unwrap();
        assert!(
            !xml.contains("pinned"),
            "pinned=false must be elided from the wire; got:\n{xml}"
        );
        let loaded = read_file(&path).unwrap();
        assert!(!loaded.tabs[0].pinned);
    }

    /// A session.xml written before the `@pinned` attribute
    /// shipped must still parse — old files come back with
    /// `pinned: false` and untouched by every other feature.
    #[test]
    fn pre_pinned_session_xml_loads_with_none_pinned() {
        let (_dir, path) = temp_session_path();
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<session active="0"><tab path="hello.txt" cursor="0" encoding="UTF-8" eol="LF"/></session>"#;
        std::fs::write(&path, xml).unwrap();
        let loaded = read_file(&path).unwrap();
        assert_eq!(loaded.tabs.len(), 1);
        assert!(
            !loaded.tabs[0].pinned,
            "missing @pinned must default to false"
        );
    }

    /// A session.xml written before any language attribute shipped
    /// (`@lang`, then `@language`, and `@udl`) must still parse — the
    /// load path falls back to extension detection (or `L_TEXT` for
    /// untitled) when none is there.
    #[test]
    fn pre_lang_session_xml_loads_with_none_lang() {
        let (_dir, path) = temp_session_path();
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<session active="0"><tab path="hello.txt" cursor="0" encoding="UTF-8" eol="LF"/></session>"#;
        std::fs::write(&path, xml).unwrap();
        let loaded = read_file(&path).unwrap();
        assert_eq!(loaded.tabs.len(), 1);
        assert_eq!(loaded.tabs[0].language, None);
        assert_eq!(loaded.tabs[0].legacy_lang, None);
        assert_eq!(loaded.tabs[0].udl, None);
    }

    /// The serialized form of `Tab::udl`, spelled out so the round-trip
    /// test below pins the wire name rather than re-deriving it from serde.
    const UDL_ATTR: &str = "udl=\"Markdown (preinstalled)\"";

    /// `udl` round-trips, and is independent of `language` on the wire:
    /// the two attributes carry different kinds of name (a User Defined
    /// Language's own, and a built-in language's constant) and the reader
    /// has to be able to tell which one a tab used.
    #[test]
    fn round_trip_tab_with_udl_name() {
        let (_dir, path) = temp_session_path();
        let original = Session {
            tabs: vec![Tab {
                path: Some(PathBuf::from("/tmp/notes.txt")),
                udl: Some("Markdown (preinstalled)".to_string()),
                ..Tab::default()
            }],
            ..Session::default()
        };
        original.save_to_xml(&path).unwrap();

        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains(UDL_ATTR), "{raw}");
        assert!(!raw.contains("lang"), "a UDL tab writes no language: {raw}");

        let loaded = read_file(&path).unwrap();
        assert_eq!(
            loaded.tabs[0].udl.as_deref(),
            Some("Markdown (preinstalled)")
        );
        assert_eq!(loaded.tabs[0].language, None);
    }

    /// A session.xml written before the untitled-buffer feature
    /// shipped only carries `<tab path="..."/>` entries. Confirm
    /// they parse cleanly with `untitled_seq` and `backup`
    /// defaulting to `None`.
    #[test]
    fn pre_untitled_session_xml_loads_with_none_fields() {
        let (_dir, path) = temp_session_path();
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<session active="0"><tab path="hello.txt" cursor="0" encoding="UTF-8" eol="LF"/></session>"#;
        std::fs::write(&path, xml).unwrap();
        let loaded = read_file(&path).unwrap();
        assert_eq!(loaded.tabs.len(), 1);
        assert_eq!(
            loaded.tabs[0].path.as_deref(),
            Some(std::path::Path::new("hello.txt"))
        );
        assert_eq!(loaded.tabs[0].untitled_seq, None);
        assert_eq!(loaded.tabs[0].backup, None);
    }

    #[test]
    fn round_trip_window_geometry() {
        let (_dir, path) = temp_session_path();
        let session = Session {
            active: None,
            window: Some(WindowGeometry {
                width: Some(1440),
                height: Some(900),
                // Negative X exercises the "monitor left of primary"
                // case the UI must preserve verbatim (no positive-filter).
                x: Some(-120),
                y: Some(48),
                maximized: false,
            }),
            workspace: None,
            docmap: None,

            dock: None,
            view: ViewSettings::default(),
            views: ViewsSession::default(),
            tabs: vec![],
        };
        session.save_to_xml(&path).unwrap();
        let loaded = read_file(&path).unwrap();
        assert_eq!(session, loaded);
    }

    #[test]
    fn round_trip_window_geometry_maximized() {
        let (_dir, path) = temp_session_path();
        let session = Session {
            active: None,
            window: Some(WindowGeometry {
                width: Some(1280),
                height: Some(720),
                x: Some(200),
                y: Some(100),
                maximized: true,
            }),
            workspace: None,
            docmap: None,

            dock: None,
            view: ViewSettings::default(),
            views: ViewsSession::default(),
            tabs: vec![],
        };
        session.save_to_xml(&path).unwrap();
        let loaded = read_file(&path).unwrap();
        assert_eq!(session, loaded);
    }

    /// A `<window>` element written by a build that predates the `x`/`y`
    /// position attributes must still parse — the two new attributes
    /// default to `None` and every other field loads unchanged. This is
    /// the narrower, more likely real-world back-compat case than a
    /// session with no `<window>` element at all (covered above).
    #[test]
    fn pre_position_window_element_loads_with_none_xy() {
        let (_dir, path) = temp_session_path();
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<session active="0"><window width="1024" height="768" maximized="true"/></session>"#;
        std::fs::write(&path, xml).unwrap();
        let loaded = read_file(&path).unwrap();
        let g = loaded.window.expect("window element should parse");
        assert_eq!(g.width, Some(1024));
        assert_eq!(g.height, Some(768));
        assert!(g.maximized);
        assert_eq!(g.x, None, "missing @x must default to None");
        assert_eq!(g.y, None, "missing @y must default to None");
    }

    /// A session.xml written before the window-geometry feature
    /// shipped must still parse — the UI is expected to fall back
    /// to its built-in default size when `window` is `None`.
    #[test]
    fn pre_window_session_xml_loads_without_geometry() {
        let (_dir, path) = temp_session_path();
        // Verbatim shape of the old schema (no <window> element).
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<session active="0"><tab path="hello.txt" cursor="0" encoding="UTF-8" eol="LF"/></session>"#;
        std::fs::write(&path, xml).unwrap();
        let loaded = read_file(&path).unwrap();
        assert_eq!(loaded.active, Some(0));
        assert_eq!(loaded.window, None);
        assert_eq!(loaded.tabs.len(), 1);
    }

    /// Default `WindowGeometry` (all `None` / `false`) shouldn't
    /// emit any `<window>` element — `skip_serializing_if` on the
    /// outer `Session.window` field handles that, but only when
    /// the field is `None`. Confirm the elision so a future change
    /// that swaps the field type is caught.
    #[test]
    fn empty_window_geometry_not_serialized() {
        let (_dir, path) = temp_session_path();
        let session = Session {
            active: None,
            window: None,
            workspace: None,
            docmap: None,

            dock: None,
            view: ViewSettings::default(),
            views: ViewsSession::default(),
            tabs: vec![],
        };
        session.save_to_xml(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("<window"),
            "<window> element should be elided when None: {text}"
        );
    }

    /// Round-trip a session with a populated `WorkspaceSession` —
    /// root, visible, and width all preserved.
    #[test]
    fn round_trip_workspace_session() {
        let (_dir, path) = temp_session_path();
        let session = Session {
            active: None,
            window: None,
            workspace: Some(WorkspaceSession {
                root: Some(PathBuf::from(r"C:\Users\Max\Projects\code-plus-plus")),
                visible: true,
                width: Some(280),
            }),
            docmap: None,

            dock: None,
            view: ViewSettings::default(),
            views: ViewsSession::default(),
            tabs: vec![],
        };
        session.save_to_xml(&path).unwrap();
        let loaded = read_file(&path).unwrap();
        assert_eq!(session, loaded);
        let ws = loaded.workspace.expect("workspace should round-trip");
        assert_eq!(
            ws.root.as_deref(),
            Some(std::path::Path::new(
                r"C:\Users\Max\Projects\code-plus-plus"
            ))
        );
        assert!(ws.visible);
        assert_eq!(ws.width, Some(280));
    }

    /// Workspace `visible=false` is the default state — it must
    /// elide from the XML the same way `@maximized="false"` does
    /// on `WindowGeometry`. Load must still recover it as `false`.
    #[test]
    fn workspace_visible_false_is_elided() {
        let (_dir, path) = temp_session_path();
        let session = Session {
            active: None,
            window: None,
            workspace: Some(WorkspaceSession {
                root: Some(PathBuf::from(r"C:\code")),
                visible: false,
                width: None,
            }),
            docmap: None,

            dock: None,
            view: ViewSettings::default(),
            views: ViewsSession::default(),
            tabs: vec![],
        };
        session.save_to_xml(&path).unwrap();
        let xml = std::fs::read_to_string(&path).unwrap();
        assert!(
            !xml.contains("visible"),
            "visible=false must be elided from the wire; got:\n{xml}"
        );
        let loaded = read_file(&path).unwrap();
        assert!(!loaded.workspace.unwrap().visible);
    }

    /// A `WorkspaceSession` with no root — pathological but not
    /// impossible — must serialise as `<workspace/>` (or
    /// `<workspace></workspace>`) with no `root` attribute, and
    /// load back as `WorkspaceSession { root: None, .. }`.
    #[test]
    fn workspace_root_none_elides_attribute() {
        let (_dir, path) = temp_session_path();
        let session = Session {
            active: None,
            window: None,
            workspace: Some(WorkspaceSession {
                root: None,
                visible: false,
                width: None,
            }),
            docmap: None,

            dock: None,
            view: ViewSettings::default(),
            views: ViewsSession::default(),
            tabs: vec![],
        };
        session.save_to_xml(&path).unwrap();
        let xml = std::fs::read_to_string(&path).unwrap();
        assert!(
            !xml.contains(" root="),
            "root=None must be elided from the wire; got:\n{xml}"
        );
        let loaded = read_file(&path).unwrap();
        assert_eq!(loaded.workspace.unwrap().root, None);
    }

    /// A session.xml written before the `<workspace>` feature
    /// shipped must still parse. Cold-start restore treats a
    /// `None` workspace as "no panel this session" — no runtime
    /// error, no behavioural change relative to pre-feature.
    #[test]
    fn pre_workspace_session_xml_loads_with_none_workspace() {
        let (_dir, path) = temp_session_path();
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<session active="0"><tab path="hello.txt" cursor="0" encoding="UTF-8" eol="LF"/></session>"#;
        std::fs::write(&path, xml).unwrap();
        let loaded = read_file(&path).unwrap();
        assert_eq!(loaded.workspace, None);
        // Tabs still parse cleanly — the added field doesn't
        // disturb any pre-existing round-trip.
        assert_eq!(loaded.tabs.len(), 1);
    }

    /// A session with no workspace (`None` field) must elide the
    /// `<workspace>` element entirely, same discipline as the
    /// `<window>` element.
    #[test]
    fn empty_workspace_not_serialized() {
        let (_dir, path) = temp_session_path();
        let session = Session {
            active: None,
            window: None,
            workspace: None,
            docmap: None,

            dock: None,
            view: ViewSettings::default(),
            views: ViewsSession::default(),
            tabs: vec![],
        };
        session.save_to_xml(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("workspace"),
            "<workspace> element should be elided when None: {text}"
        );
    }

    #[test]
    fn save_creates_missing_parent_directory() {
        let dir = tempfile::tempdir().unwrap();
        // Two layers of not-yet-existing directories below the tempdir.
        let path = dir.path().join("config").join("codepp").join("session.xml");
        let session = Session::default();
        session.save_to_xml(&path).unwrap();
        assert!(path.exists());
    }

    #[test]
    fn malformed_xml_returns_parse_error() {
        let (_dir, path) = temp_session_path();
        std::fs::write(&path, b"<not-a-session-file>").unwrap();
        let err = read_file(&path).unwrap_err();
        assert!(matches!(err, SessionError::Parse(_)));
    }

    #[test]
    fn empty_file_treated_as_empty_session() {
        let (_dir, path) = temp_session_path();
        std::fs::write(&path, b"").unwrap();
        let session = read_file(&path).unwrap();
        assert!(session.tabs.is_empty());
    }

    /// A file over the cap is refused before it is parsed, and one of
    /// exactly the cap is read: blank, it is an empty session.
    #[test]
    fn a_file_over_the_cap_is_refused_and_one_at_it_is_read() {
        use std::io::Read;
        let blank = |len| Session::read_within(std::io::repeat(b' ').take(len), 4);
        let err = blank(5).unwrap_err();
        assert!(
            matches!(err, SessionError::TooLarge { limit: 4 }),
            "{err:?}"
        );
        assert_eq!(
            err.to_string(),
            "session file exceeds the 4-byte size limit"
        );
        assert!(blank(4).unwrap().tabs.is_empty());
    }

    /// [`Session::read_from`]'s cap is [`MAX_SESSION_FILE_BYTES`].
    #[test]
    fn read_from_refuses_a_file_one_byte_over_max_session_file_bytes() {
        use std::io::Read;
        let err =
            Session::read_from(std::io::repeat(b' ').take(MAX_SESSION_FILE_BYTES + 1)).unwrap_err();
        assert!(
            matches!(err, SessionError::TooLarge { limit } if limit == MAX_SESSION_FILE_BYTES),
            "{err:?}"
        );
    }

    /// A session the reader would refuse is not written: the file on disk
    /// stays as it was. One of exactly the cap is written, and read back.
    #[test]
    fn a_session_over_the_cap_is_not_written() {
        let (_dir, path) = temp_session_path();
        std::fs::write(&path, "before").unwrap();
        let session = Session {
            tabs: vec![Tab {
                path: Some(PathBuf::from("/w/a.rs")),
                ..Tab::default()
            }],
            ..Session::default()
        };
        let len = crate::xml::to_document(&session).unwrap().len() as u64;
        let err = session.save_within(&path, len - 1).unwrap_err();
        assert!(
            matches!(err, SessionError::TooLarge { limit } if limit == len - 1),
            "{err:?}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "before");
        session.save_within(&path, len).unwrap();
        assert_eq!(
            Session::read_within(std::fs::File::open(&path).unwrap(), len).unwrap(),
            session
        );
    }

    /// [`Session::save_to_xml`]'s cap is [`MAX_SESSION_FILE_BYTES`].
    #[test]
    fn save_to_xml_refuses_a_session_over_max_session_file_bytes() {
        let (_dir, path) = temp_session_path();
        let session = Session {
            tabs: vec![Tab {
                path: Some(PathBuf::from(
                    "a".repeat(usize::try_from(MAX_SESSION_FILE_BYTES).unwrap()),
                )),
                ..Tab::default()
            }],
            ..Session::default()
        };
        let err = session.save_to_xml(&path).unwrap_err();
        assert!(
            matches!(err, SessionError::TooLarge { limit } if limit == MAX_SESSION_FILE_BYTES),
            "{err:?}"
        );
        assert!(!path.exists());
    }

    /// A parse error is cut short when shown: quick-xml quotes the text it
    /// could not make sense of, which can be the whole file.
    #[test]
    fn a_parse_error_is_cut_short_when_shown() {
        let text = "x".repeat(10_000);
        let err = Session::read_from(text.as_bytes()).unwrap_err();
        assert!(matches!(err, SessionError::Parse(_)), "{err:?}");
        let shown = err.to_string();
        assert!(
            shown.chars().count() < 400,
            "{} characters",
            shown.chars().count()
        );
        assert!(shown.ends_with('…'), "{shown}");
    }

    /// Bytes that are not UTF-8 are an I/O error, as `read_to_string`
    /// reports them, rather than decoded lossily.
    #[test]
    fn bytes_that_are_not_utf8_are_an_error() {
        let err = Session::read_from(&b"<session>\xff</session>"[..]).unwrap_err();
        assert!(
            matches!(&err, SessionError::Io(e) if e.kind() == std::io::ErrorKind::InvalidData),
            "{err:?}"
        );
    }

    #[test]
    fn atomic_write_does_not_leave_tmp_file() {
        let (dir, path) = temp_session_path();
        let session = Session::default();
        session.save_to_xml(&path).unwrap();

        // After a successful save, the only file in the directory must
        // be `session.xml` itself. tempfile uses a randomized name like
        // `.session-abcdef.xml.tmp`; persist() should have renamed it,
        // not left it behind.
        let entries: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(std::result::Result::ok)
            .map(|e| e.file_name())
            .collect();
        assert_eq!(entries.len(), 1, "stray files left in dir: {entries:?}");
        assert_eq!(entries[0], "session.xml");
    }

    #[test]
    fn session_xml_starts_with_declaration() {
        let (_dir, path) = temp_session_path();
        Session::default().save_to_xml(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("<?xml"));
    }

    /// Round-trip a session with every `ViewSettings` field flipped
    /// on — the flags survive XML serialisation and reparse to the
    /// same values. One combined test rather than one per field
    /// because the fields are structurally identical and a bug that
    /// broke one (serde derive, elision predicate, or attribute
    /// naming) would almost certainly break the others; one covering
    /// test is enough signal. The single-field
    /// `round_trip_view_settings_word_wrap_only` pin below catches
    /// the "one field's `#[serde(default)]` leaks into a sibling"
    /// class of bug.
    #[test]
    fn round_trip_view_settings_all_on() {
        let (_dir, path) = temp_session_path();
        let session = Session {
            view: ViewSettings {
                indent_guide: true,
                word_wrap: true,
                show_whitespace: true,
                show_eol: true,
            },
            ..Session::default()
        };
        session.save_to_xml(&path).unwrap();
        let loaded = read_file(&path).unwrap();
        assert_eq!(session, loaded);
        assert!(loaded.view.indent_guide);
        assert!(loaded.view.word_wrap);
        assert!(loaded.view.show_whitespace);
        assert!(loaded.view.show_eol);
    }

    /// Round-trip a session with only one field flipped — each
    /// field is independent, so flipping one must not spuriously
    /// flip the others on load (would happen if the serde-derived
    /// deserialisation mis-shared defaults across attributes).
    #[test]
    fn round_trip_view_settings_word_wrap_only() {
        let (_dir, path) = temp_session_path();
        let session = Session {
            view: ViewSettings {
                word_wrap: true,
                ..ViewSettings::default()
            },
            ..Session::default()
        };
        session.save_to_xml(&path).unwrap();
        let loaded = read_file(&path).unwrap();
        assert!(loaded.view.word_wrap);
        assert!(!loaded.view.indent_guide);
        assert!(!loaded.view.show_whitespace);
        assert!(!loaded.view.show_eol);
    }

    /// `ViewSettings::default()` (indent guide off) must NOT emit a
    /// `<view/>` element or an `indent_guide` attribute — same
    /// discipline the other `Option`-typed and `bool`-default fields
    /// on `Session` observe. Reloading with no `<view>` element
    /// yields the default `ViewSettings` back.
    #[test]
    fn empty_view_not_serialized() {
        let (_dir, path) = temp_session_path();
        let session = Session::default();
        session.save_to_xml(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("<view"),
            "<view> element must be elided when default: {text}"
        );
        assert!(
            !text.contains("indent_guide"),
            "indent_guide attribute must be elided when default: {text}"
        );
        let loaded = read_file(&path).unwrap();
        assert_eq!(loaded.view, ViewSettings::default());
    }

    /// Round-trip a session with a populated `<dock>` element —
    /// nested `<group>`/`<panel>`/`<remember>` children plus the
    /// four band-size attributes, exactly as `DockLayout::to_session`
    /// produces them. Pins the quick-xml wire shape: attributes on
    /// the elements, panels as child elements (order significant —
    /// it IS the tab order).
    #[test]
    fn round_trip_dock_session() {
        let (_dir, path) = temp_session_path();
        let session = Session {
            dock: Some(DockSession {
                left: Some(260),
                right: Some(160),
                top: None,
                bottom: Some(200),
                groups: vec![
                    DockGroupSession {
                        side: "left".into(),
                        x: None,
                        y: None,
                        w: None,
                        h: None,
                        active: 1,
                        panels: vec![
                            DockPanelSession {
                                kind: "workspace".into(),
                                cmd: None,
                                seal: None,
                            },
                            DockPanelSession {
                                kind: "docmap".into(),
                                cmd: None,
                                seal: None,
                            },
                        ],
                    },
                    DockGroupSession {
                        side: "float".into(),
                        x: Some(-20),
                        y: Some(64),
                        w: Some(300),
                        h: Some(420),
                        active: 0,
                        panels: vec![DockPanelSession {
                            kind: "docmap".into(),
                            cmd: None,
                            seal: None,
                        }],
                    },
                ],
                remembered: vec![DockRememberSession {
                    kind: "workspace".into(),
                    side: "bottom".into(),
                    x: None,
                    y: None,
                    w: None,
                    h: None,
                }],
            }),
            ..Session::default()
        };
        session.save_to_xml(&path).unwrap();
        let loaded = read_file(&path).unwrap();
        assert_eq!(session, loaded);
        let dock = loaded.dock.expect("dock should round-trip");
        assert_eq!(dock.groups.len(), 2);
        assert_eq!(dock.groups[0].panels.len(), 2);
        assert_eq!(dock.groups[0].panels[0].kind, "workspace");
        assert_eq!(dock.groups[0].active, 1);
        assert_eq!(dock.groups[1].x, Some(-20));
        assert_eq!(dock.remembered[0].side, "bottom");
    }

    /// A session with no dock layout must elide the `<dock>` element
    /// entirely — same discipline as `<window>` / `<workspace>` /
    /// `<docmap>` — and a pre-dock session.xml must load with
    /// `dock == None` so the loader can route to legacy migration.
    #[test]
    fn empty_dock_not_serialized_and_legacy_loads_as_none() {
        let (_dir, path) = temp_session_path();
        let session = Session::default();
        session.save_to_xml(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("<dock"),
            "<dock> element should be elided when None: {text}"
        );
        std::fs::write(&path, "<session><tab path=\"C:/a.txt\"/></session>").unwrap();
        let loaded = read_file(&path).unwrap();
        assert_eq!(loaded.dock, None);
    }

    /// Round-trip a session with a populated `DocMapSession` —
    /// visible + width preserved end-to-end.
    #[test]
    fn round_trip_docmap_session() {
        let (_dir, path) = temp_session_path();
        let session = Session {
            docmap: Some(DocMapSession {
                visible: true,
                width: Some(220),
            }),
            ..Session::default()
        };
        session.save_to_xml(&path).unwrap();
        let loaded = read_file(&path).unwrap();
        assert_eq!(session, loaded);
        let dm = loaded.docmap.expect("docmap should round-trip");
        assert!(dm.visible);
        assert_eq!(dm.width, Some(220));
    }

    /// `visible=false` on `DocMapSession` must elide from the wire
    /// (same convention every other bool-default field on `Session`
    /// observes). Reload still recovers it as `false`.
    #[test]
    fn docmap_visible_false_is_elided() {
        let (_dir, path) = temp_session_path();
        let session = Session {
            docmap: Some(DocMapSession {
                visible: false,
                width: Some(180),
            }),
            ..Session::default()
        };
        session.save_to_xml(&path).unwrap();
        let xml = std::fs::read_to_string(&path).unwrap();
        assert!(
            !xml.contains("visible"),
            "docmap visible=false must be elided; got:\n{xml}"
        );
        let loaded = read_file(&path).unwrap();
        assert!(!loaded.docmap.unwrap().visible);
    }

    /// A session with no docmap (`None` field) must elide the
    /// `<docmap>` element entirely — same discipline as `<window>`
    /// and `<workspace>`.
    #[test]
    fn empty_docmap_not_serialized() {
        let (_dir, path) = temp_session_path();
        let session = Session::default();
        session.save_to_xml(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("docmap"),
            "<docmap> element should be elided when None: {text}"
        );
    }

    /// A session.xml written before the `<docmap>` feature shipped
    /// must still parse. Cold-start restore treats a `None` docmap
    /// as "no map panel this session" — no runtime error.
    #[test]
    fn pre_docmap_session_xml_loads_with_none_docmap() {
        let (_dir, path) = temp_session_path();
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<session active="0"><tab path="hello.txt" cursor="0" encoding="UTF-8" eol="LF"/></session>"#;
        std::fs::write(&path, xml).unwrap();
        let loaded = read_file(&path).unwrap();
        assert_eq!(loaded.docmap, None);
        assert_eq!(loaded.tabs.len(), 1);
    }

    /// A session.xml written before the `<view>` feature shipped
    /// must still parse. The loaded `view` field falls back to
    /// `ViewSettings::default()` — no runtime error, no behavioural
    /// change relative to pre-feature.
    #[test]
    fn pre_view_session_xml_loads_with_default_view() {
        let (_dir, path) = temp_session_path();
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<session active="0"><tab path="hello.txt" cursor="0" encoding="UTF-8" eol="LF"/></session>"#;
        std::fs::write(&path, xml).unwrap();
        let loaded = read_file(&path).unwrap();
        assert_eq!(loaded.view, ViewSettings::default());
        assert_eq!(loaded.tabs.len(), 1);
    }

    /// A path of exactly `units` UTF-16 units, made of `ch`.
    fn path_of(units: usize, ch: char) -> PathBuf {
        PathBuf::from(std::iter::repeat_n(ch, units / ch.len_utf16()).collect::<String>())
    }

    /// The string fields of a tab, each at its cap or one past it, through
    /// a real read: past the cap is bounded, at the cap survives verbatim.
    #[test]
    fn read_from_bounds_each_tab_string_and_keeps_one_at_its_cap() {
        let at = |n: usize| "a".repeat(n);
        let session = Session {
            active: Some(3),
            views: ViewsSession::default(),
            tabs: vec![
                // 0: untitled, a backup one unit past the cap: dropped.
                Tab {
                    untitled_seq: Some(1),
                    backup: Some(at(MAX_BACKUP_NAME_UNITS + 1)),
                    ..Tab::default()
                },
                // 1: untitled, a backup at the cap: kept.
                Tab {
                    untitled_seq: Some(2),
                    backup: Some(at(MAX_BACKUP_NAME_UNITS)),
                    custom_name: Some("é".repeat(MAX_CUSTOM_NAME_CHARS)),
                    ..Tab::default()
                },
                // 2: a label past the cap, cut at a character; a UDL name
                //    and a language name past their caps, dropped.
                Tab {
                    untitled_seq: Some(3),
                    custom_name: Some("é".repeat(MAX_CUSTOM_NAME_CHARS + 5)),
                    udl: Some(at(MAX_UDL_NAME_CHARS + 1)),
                    language: Some(at(MAX_LANG_NAME_CHARS + 1)),
                    ..Tab::default()
                },
                // 3 (active): a UDL name and a language name at their
                //    caps: kept.
                Tab {
                    path: Some(PathBuf::from("a.md")),
                    udl: Some(at(MAX_UDL_NAME_CHARS)),
                    language: Some(at(MAX_LANG_NAME_CHARS)),
                    ..Tab::default()
                },
            ],
            ..Session::default()
        };
        let xml = crate::xml::to_document(&session).unwrap();
        let read = Session::read_from(xml.as_bytes()).unwrap();

        assert_eq!(read.tabs.len(), 4);
        assert_eq!(read.tabs[0].backup, None);
        assert_eq!(read.tabs[1].backup, Some(at(MAX_BACKUP_NAME_UNITS)));
        assert_eq!(
            read.tabs[1].custom_name,
            Some("é".repeat(MAX_CUSTOM_NAME_CHARS))
        );
        assert_eq!(
            read.tabs[2].custom_name,
            Some("é".repeat(MAX_CUSTOM_NAME_CHARS))
        );
        assert_eq!(read.tabs[2].udl, None);
        assert_eq!(read.tabs[3].udl, Some(at(MAX_UDL_NAME_CHARS)));
        assert_eq!(read.tabs[2].language, None);
        assert_eq!(read.tabs[3].language, Some(at(MAX_LANG_NAME_CHARS)));
        assert_eq!(read.active, Some(3));
    }

    /// A backup name is counted in UTF-16 units, as a file name is on
    /// Windows: characters outside the BMP take two units each, so 128 of
    /// them are past the cap, while 255 two-byte characters are within it.
    #[test]
    fn clamp_counts_a_backup_name_in_utf16_units() {
        let astral = '\u{1F600}';
        let mut session = Session {
            tabs: vec![
                Tab {
                    untitled_seq: Some(1),
                    backup: Some(astral.to_string().repeat(MAX_BACKUP_NAME_UNITS / 2 + 1)),
                    ..Tab::default()
                },
                Tab {
                    untitled_seq: Some(2),
                    backup: Some("é".repeat(MAX_BACKUP_NAME_UNITS)),
                    ..Tab::default()
                },
            ],
            ..Session::default()
        };
        session.clamp();
        assert_eq!(session.tabs[0].backup, None);
        assert_eq!(
            session.tabs[1].backup,
            Some("é".repeat(MAX_BACKUP_NAME_UNITS))
        );
    }

    /// A path past [`MAX_SESSION_PATH_UNITS`] is retired: a tab with a
    /// backup becomes an untitled buffer named after its file, one without
    /// is left out and the active index follows; a path at the cap, and one
    /// of more bytes than the cap but no more units, are kept.
    #[test]
    fn clamp_retires_a_path_past_the_cap_and_keeps_one_at_it() {
        let long = path_of(MAX_SESSION_PATH_UNITS + 1, 'a');
        let mut with_name = long.clone();
        with_name.push("notes.txt");
        let at_cap = path_of(MAX_SESSION_PATH_UNITS, 'b');
        // Two bytes of UTF-8 and one UTF-16 unit each.
        let wide = path_of(MAX_SESSION_PATH_UNITS, 'é');
        assert!(wide.as_os_str().len() > MAX_SESSION_PATH_UNITS);
        let mut session = Session {
            active: Some(4),
            workspace: Some(WorkspaceSession {
                root: Some(long.clone()),
                visible: true,
                width: None,
            }),
            tabs: vec![
                Tab {
                    path: Some(long.clone()),
                    ..Tab::default()
                },
                Tab {
                    path: Some(with_name),
                    backup: Some("notes.txt@2026-01-01_000000".to_string()),
                    ..Tab::default()
                },
                Tab {
                    path: Some(at_cap.clone()),
                    ..Tab::default()
                },
                Tab {
                    path: Some(wide.clone()),
                    ..Tab::default()
                },
                Tab {
                    path: Some(PathBuf::from("front.txt")),
                    ..Tab::default()
                },
            ],
            ..Session::default()
        };
        session.clamp();

        assert_eq!(session.tabs.len(), 4, "the tab with no backup is left out");
        assert_eq!(session.tabs[0].path, None);
        assert_eq!(session.tabs[0].custom_name.as_deref(), Some("notes.txt"));
        assert!(session.tabs[0].backup.is_some());
        assert_eq!(session.tabs[1].path, Some(at_cap));
        assert_eq!(session.tabs[2].path, Some(wide));
        assert_eq!(session.active, Some(3), "the active index follows its tab");
        assert_eq!(
            session.tabs[3].path.as_deref(),
            Some(Path::new("front.txt"))
        );
        assert_eq!(session.workspace.unwrap().root, None);
    }

    /// A tab whose backup is past its cap and whose path is past its cap
    /// has nothing left to restore, and is left out rather than kept as an
    /// untitled buffer with no text.
    #[test]
    fn clamp_drops_the_backup_before_it_retires_the_path() {
        let mut session = Session {
            tabs: vec![Tab {
                path: Some(path_of(MAX_SESSION_PATH_UNITS + 1, 'a')),
                backup: Some("b".repeat(MAX_BACKUP_NAME_UNITS + 1)),
                ..Tab::default()
            }],
            ..Session::default()
        };
        session.clamp();
        assert!(session.tabs.is_empty());
    }

    /// The active tab left out leaves no tab recorded in front, rather
    /// than another.
    #[test]
    fn clamp_leaving_out_the_active_tab_records_no_front() {
        let mut session = Session {
            active: Some(0),
            tabs: vec![
                Tab {
                    path: Some(path_of(MAX_SESSION_PATH_UNITS + 1, 'a')),
                    ..Tab::default()
                },
                Tab {
                    path: Some(PathBuf::from("b.txt")),
                    ..Tab::default()
                },
            ],
            ..Session::default()
        };
        session.clamp();
        assert_eq!(session.tabs.len(), 1);
        assert_eq!(session.active, None);
    }

    /// A retired path's file name is cut to a label's cap when it becomes
    /// one.
    #[test]
    fn retire_paths_cuts_a_file_name_to_a_label() {
        let mut path = PathBuf::from("dir");
        path.push("n".repeat(MAX_CUSTOM_NAME_CHARS + 10));
        let mut session = Session {
            tabs: vec![Tab {
                path: Some(path.clone()),
                backup: Some("b".to_string()),
                ..Tab::default()
            }],
            ..Session::default()
        };
        let retired = session.retire_paths(|_| true);
        assert_eq!(retired, vec![(path, RetiredPath::Untitled)]);
        assert_eq!(
            session.tabs[0].custom_name,
            Some("n".repeat(MAX_CUSTOM_NAME_CHARS))
        );
    }

    /// A session read with more folds than a save keeps is held to the same
    /// budget, the first tabs' first.
    #[test]
    fn read_from_limits_the_folds_as_a_save_does() {
        let folds: Vec<Fold> = (0..=crate::MAX_SESSION_FOLDS as u64)
            .map(|line| Fold { line })
            .collect();
        let session = Session {
            tabs: vec![
                Tab {
                    path: Some(PathBuf::from("a.rs")),
                    folds,
                    ..Tab::default()
                },
                Tab {
                    path: Some(PathBuf::from("b.rs")),
                    folds: vec![Fold { line: 1 }],
                    ..Tab::default()
                },
            ],
            ..Session::default()
        };
        let xml = crate::xml::to_document(&session).unwrap();
        let read = Session::read_from(xml.as_bytes()).unwrap();
        assert_eq!(read.tabs[0].folds.len(), crate::MAX_SESSION_FOLDS);
        assert!(read.tabs[1].folds.is_empty());
    }

    /// In the dock layout, a key longer than any panel's, a seal that is
    /// not 64 hex digits and a side that names none are dropped or cleared;
    /// the values a layout can use are kept as written.
    #[test]
    fn clamp_bounds_the_dock_layout_to_what_it_can_use() {
        let longest = format!(
            "plugin:{}|{}",
            "m".repeat(crate::dock::MAX_PLUGIN_PANEL_FIELD_LEN),
            "n".repeat(crate::dock::MAX_PLUGIN_PANEL_FIELD_LEN)
        );
        assert_eq!(longest.len(), crate::dock::MAX_PANEL_KEY_LEN);
        let too_long = format!("{longest}x");
        let good_seal = "0".repeat(64);
        let panel = |kind: &str, seal: Option<&str>| DockPanelSession {
            kind: kind.to_string(),
            cmd: Some(1),
            seal: seal.map(str::to_string),
        };
        let mut session = Session {
            dock: Some(DockSession {
                groups: vec![
                    DockGroupSession {
                        side: "bottom".to_string(),
                        panels: vec![
                            panel(&too_long, None),
                            panel(&longest, Some(&good_seal)),
                            panel("workspace", Some(&"0".repeat(65))),
                            panel("docmap", Some("ABCD")),
                        ],
                        ..DockGroupSession::default()
                    },
                    DockGroupSession {
                        side: "float".to_string(),
                        ..DockGroupSession::default()
                    },
                    DockGroupSession {
                        side: "sideways".to_string(),
                        ..DockGroupSession::default()
                    },
                ],
                remembered: vec![
                    DockRememberSession {
                        kind: too_long.clone(),
                        side: "left".to_string(),
                        ..DockRememberSession::default()
                    },
                    DockRememberSession {
                        kind: "docmap".to_string(),
                        side: "x".repeat(100),
                        ..DockRememberSession::default()
                    },
                ],
                ..DockSession::default()
            }),
            ..Session::default()
        };
        session.clamp();
        let dock = session.dock.unwrap();
        let kinds: Vec<&str> = dock.groups[0]
            .panels
            .iter()
            .map(|p| p.kind.as_str())
            .collect();
        assert_eq!(kinds, [longest.as_str(), "workspace", "docmap"]);
        assert_eq!(dock.groups[0].panels[0].seal, Some(good_seal));
        assert_eq!(dock.groups[0].panels[1].seal, None);
        assert_eq!(dock.groups[0].panels[2].seal, None);
        assert_eq!(dock.groups[0].side, "bottom");
        assert_eq!(dock.groups[1].side, "float");
        assert_eq!(dock.groups[2].side, "");
        assert_eq!(dock.remembered.len(), 1);
        assert_eq!(dock.remembered[0].kind, "docmap");
        assert_eq!(dock.remembered[0].side, "");
    }

    /// A session within every bound comes back from the clamp as it was:
    /// it changes nothing Code++ itself saves.
    #[test]
    fn clamp_leaves_a_session_within_its_bounds_alone() {
        let mut session = Session {
            active: Some(1),
            tabs: vec![
                Tab {
                    untitled_seq: Some(1),
                    backup: Some("new 1@2026-01-01_000000".to_string()),
                    custom_name: Some("notes".to_string()),
                    ..Tab::default()
                },
                Tab {
                    path: Some(PathBuf::from("a.md")),
                    udl: Some("Markdown (preinstalled)".to_string()),
                    folds: vec![Fold { line: 3 }],
                    ..Tab::default()
                },
            ],
            dock: Some(DockSession {
                groups: vec![DockGroupSession {
                    side: "left".to_string(),
                    panels: vec![DockPanelSession {
                        kind: "workspace".to_string(),
                        cmd: None,
                        seal: None,
                    }],
                    ..DockGroupSession::default()
                }],
                ..DockSession::default()
            }),
            ..Session::default()
        };
        let before = session.clone();
        session.clamp();
        assert_eq!(session, before);
    }

    /// The clamp retires nothing when no path is too long, so an active
    /// index past the last tab, as a hand edit can leave, is read as it
    /// was written; the shell decides what it means.
    #[test]
    fn clamp_with_no_path_to_retire_leaves_the_active_index_alone() {
        let mut session = Session {
            active: Some(7),
            tabs: vec![Tab {
                path: Some(PathBuf::from("a.txt")),
                ..Tab::default()
            }],
            ..Session::default()
        };
        session.clamp();
        assert_eq!(session.active, Some(7));
    }

    /// What the clamp drops from a hostile dock layout is what the layout
    /// skips anyway: the layout read from the clamped session is the one
    /// read from the session as written, a group whose active tab follows a
    /// dropped panel included.
    #[test]
    fn clamp_leaves_the_dock_layout_it_reads_unchanged() {
        let too_long = format!(
            "plugin:{}|x",
            "m".repeat(crate::dock::MAX_PLUGIN_PANEL_FIELD_LEN + 1)
        );
        let panel = |kind: &str, seal: Option<&str>| DockPanelSession {
            kind: kind.to_string(),
            cmd: None,
            seal: seal.map(str::to_string),
        };
        let raw = Session {
            dock: Some(DockSession {
                groups: vec![
                    DockGroupSession {
                        side: "right".to_string(),
                        active: 2,
                        panels: vec![
                            panel(&too_long, None),
                            panel("workspace", Some("not a seal")),
                            panel("docmap", None),
                        ],
                        ..DockGroupSession::default()
                    },
                    DockGroupSession {
                        side: "sideways".to_string(),
                        panels: vec![panel("docmap", None)],
                        ..DockGroupSession::default()
                    },
                ],
                remembered: vec![DockRememberSession {
                    kind: too_long.clone(),
                    side: "left".to_string(),
                    ..DockRememberSession::default()
                }],
                ..DockSession::default()
            }),
            ..Session::default()
        };
        let mut clamped = raw.clone();
        clamped.clamp();
        assert_ne!(
            clamped.dock, raw.dock,
            "the fixture must give the clamp work"
        );
        let layout = |s: &Session| {
            crate::dock::DockLayout::from_session(s.dock.as_ref().unwrap()).to_session()
        };
        assert_eq!(layout(&clamped), layout(&raw));
    }
}
