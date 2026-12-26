//! Safe Scintilla wrapper for Code++.
//!
//! Phase 1: `EditorHandle` carries the raw native control handle plus
//! the direct-call `(fn_ptr, instance_ptr)` pair captured once at
//! construction. Hot operations route through `send` (the direct call);
//! window-managed ones still use `SendMessage` from the UI crate. See
//! DESIGN.md §4.2.
//!
//! # Portability
//!
//! This crate contains no platform code — it holds three opaque
//! pointers and translates Rust types into Scintilla's
//! `wparam`/`lparam` shapes. The handle's first field is a Win32
//! `HWND` on Windows, a `GtkWidget*` on GTK and a `ScintillaView*` on
//! Cocoa; `editor` never dereferences it, so the same code serves all
//! three.
//!
//! What carries a `#[cfg]` does so for concrete link-level reasons
//! rather than any behavioural difference:
//!
//! - `EditorHandle::from_gtk_widget` (Linux) and
//!   `EditorHandle::from_cocoa_view` (macOS) — the per-backend
//!   construction paths; the Win32 side captures the same pair via
//!   `SendMessage` in `ui_win32` and calls [`EditorHandle::new`].
//! - `EditorHandle::set_lexer_by_name` (Windows + Linux + macOS) — the
//!   only method that references a Lexilla symbol, and Lexilla is only
//!   built on targets with a Scintilla backend.
//! - [`theme`] and [`udl_paint`] (Windows + Linux + macOS) — every
//!   target with a Scintilla backend, since both reach Lexilla through
//!   `set_lexer_by_name`. macOS joined at Phase 5 m2 rather than m4 as
//!   originally planned: `apply_lang` and `apply_default_style` are
//!   required `UiPlatform` methods, so a Cocoa backend has to answer
//!   them the moment it wires `Shell`, and `theme::apply_line_number_margin`
//!   is what gives it a line-number gutter. Sharing the table was
//!   cheaper than stubbing it twice, and it also means `theme`'s 88
//!   tests now run on the macOS runner.
//!
//! # Allowed pedantic lints, with rationale
//!
//! - `clippy::cast_possible_truncation`
//! - `clippy::cast_possible_wrap`
//! - `clippy::cast_sign_loss`
//!
//! This crate's job is to translate between Rust types and
//! Scintilla's `wparam`/`lparam`/`sptr_t` shapes — every one of
//! those is a deliberate `as` cast between integer widths, and
//! the Scintilla ABI semantics (documented in `Scintilla.h`)
//! gate the value range, not Rust's type system. Marking each
//! cast `#[allow(...)]` individually would add ~30 attribute
//! lines to a thin wrapper crate with no real reader-defence
//! value; the inner attributes here document the trade-off once.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

// Per-language lexer themes. Gated to the targets that build Lexilla,
// for the same reason `set_lexer_by_name` is — the module's entry
// point calls it, so on a target with an empty Scintilla archive the
// whole table is unreachable anyway.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
pub mod theme;
// UDL container-lexer painting, shared by every UI backend. Gated to the
// platforms that build a real editor for the same reason as `theme` (it
// calls `theme::apply_default_styles`). A comment rather than a doc: the
// module documents itself, and an outer doc here would make rustdoc
// resolve that module doc's links from this scope instead of its own.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
pub mod udl_paint;

pub mod editing;
pub mod folding;
pub mod occurrences;
pub mod plumbing;
mod tags;
pub use plumbing::{host_plumbing, HostPlumbing};

pub mod external;

use core::ffi::c_void;

use codepp_core::{Ending, Eol, ViewPosition, MAX_KEPT_FOLDS};

// Lexilla is only built on the backends that have a Scintilla build,
// so `CreateLexer` exists on exactly those targets — see the gate on
// its declaration in `scintilla-sys`. Imported separately so the
// dependency is visible rather than buried in the bulk list below.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
use codepp_scintilla_sys::CreateLexer;
use codepp_scintilla_sys::{
    sptr_t, uptr_t, ScintillaDirectFunction, SCI_BRACEBADLIGHT, SCI_BRACEHIGHLIGHT, SCI_BRACEMATCH,
    SCI_CONTRACTEDFOLDNEXT, SCI_DOCLINEFROMVISIBLE, SCI_EMPTYUNDOBUFFER, SCI_FOLDLINE,
    SCI_GETANCHOR, SCI_GETCHARAT, SCI_GETCODEPAGE, SCI_GETCOLUMN, SCI_GETCURRENTPOS,
    SCI_GETDOCPOINTER, SCI_GETENDSTYLED, SCI_GETEOLMODE, SCI_GETFIRSTVISIBLELINE, SCI_GETFOLDLEVEL,
    SCI_GETLENGTH, SCI_GETLINECOUNT, SCI_GETLINEVISIBLE, SCI_GETRANGEPOINTER, SCI_GETSCROLLWIDTH,
    SCI_GETSELECTIONEND, SCI_GETSELECTIONNEND, SCI_GETSELECTIONNSTART, SCI_GETSELECTIONS,
    SCI_GETSELECTIONSTART, SCI_GETTARGETEND, SCI_GETTARGETSTART, SCI_GETWRAPMODE, SCI_GETXOFFSET,
    SCI_GETZOOM, SCI_LINEFROMPOSITION, SCI_LINELENGTH, SCI_LINESONSCREEN, SCI_MARKERDEFINE,
    SCI_MARKERENABLEHIGHLIGHT, SCI_MARKERSETBACK, SCI_MARKERSETBACKSELECTED, SCI_MARKERSETFORE,
    SCI_POSITIONFROMLINE, SCI_REPLACETARGET, SCI_REPLACETARGETRE, SCI_SEARCHANCHOR,
    SCI_SEARCHINTARGET, SCI_SEARCHNEXT, SCI_SEARCHPREV, SCI_SELECTIONISRECTANGLE,
    SCI_SETAUTOMATICFOLD, SCI_SETCHANGEHISTORY, SCI_SETFIRSTVISIBLELINE, SCI_SETFOLDEXPANDED,
    SCI_SETFOLDFLAGS, SCI_SETFOLDMARGINCOLOUR, SCI_SETFOLDMARGINHICOLOUR, SCI_SETILEXER,
    SCI_SETKEYWORDS, SCI_SETMARGINMASKN, SCI_SETMARGINSENSITIVEN, SCI_SETMARGINTYPEN,
    SCI_SETMARGINWIDTHN, SCI_SETPROPERTY, SCI_SETSAVEPOINT, SCI_SETSEARCHFLAGS, SCI_SETSEL,
    SCI_SETSELECTIONEND, SCI_SETSELECTIONSTART, SCI_SETSTYLING, SCI_SETTARGETRANGE, SCI_SETTEXT,
    SCI_SETXOFFSET, SCI_STARTSTYLING, SCI_STYLECLEARALL, SCI_STYLESETBACK, SCI_STYLESETBOLD,
    SCI_STYLESETFONT, SCI_STYLESETFORE, SCI_STYLESETITALIC, SCI_STYLESETSIZE,
    SCI_STYLESETUNDERLINE, SCI_TEXTWIDTH, SCI_VISIBLEFROMDOCLINE, SCI_WORDENDPOSITION,
    SCI_WORDSTARTPOSITION, SCI_WRAPCOUNT, SC_CHANGE_HISTORY_ENABLED, SC_CHANGE_HISTORY_MARKERS,
    SC_CP_UTF8, SC_EOL_CR, SC_EOL_CRLF, SC_EOL_LF, SC_FOLDACTION_CONTRACT, SC_FOLDLEVELHEADERFLAG,
    SC_MARGIN_NUMBER, SC_MARGIN_SYMBOL, SC_MARKNUM_HISTORY_MODIFIED,
    SC_MARKNUM_HISTORY_REVERTED_TO_MODIFIED, SC_MARKNUM_HISTORY_REVERTED_TO_ORIGIN,
    SC_MARKNUM_HISTORY_SAVED, SC_MARK_FULLRECT, SC_WRAP_NONE, STYLE_LINENUMBER,
};

/// The change-history strip's colour for a line changed since the last
/// save: Material orange 400 (`#FFA726`) in Scintilla's `0x00BBGGRR` order,
/// the shade the active-tab indicator uses.
pub const CHANGE_HISTORY_MODIFIED_COLOUR: u32 = 0x00_26_A7_FF;
/// The strip's colour for a line changed and then saved, so it is as on
/// disk again: Material green 400 (`#66BB6A`).
pub const CHANGE_HISTORY_SAVED_COLOUR: u32 = 0x00_6A_BB_66;
/// The strip's colour for a line whose saved change was undone back to the
/// text the file was opened with, so it differs from disk: Material light
/// blue 400 (`#29B6F6`).
pub const CHANGE_HISTORY_REVERTED_TO_ORIGIN_COLOUR: u32 = 0x00_F6_B6_29;
/// The strip's colour for a line whose saved change was undone, but not
/// back to the text the file was opened with, so it differs from disk:
/// Material lime 600 (`#C0CA33`).
pub const CHANGE_HISTORY_REVERTED_TO_MODIFIED_COLOUR: u32 = 0x00_33_CA_C0;

/// The four markers Scintilla's change history gives a line, each with the
/// colour the strip draws it in
/// ([`EditorHandle::configure_change_history_margin`]). The hues follow
/// Scintilla's defaults for them, which Notepad++'s default style keeps:
/// orange, green, blue, yellow-green.
pub const CHANGE_HISTORY_MARKERS: [(u32, u32); 4] = [
    (
        SC_MARKNUM_HISTORY_REVERTED_TO_ORIGIN,
        CHANGE_HISTORY_REVERTED_TO_ORIGIN_COLOUR,
    ),
    (SC_MARKNUM_HISTORY_SAVED, CHANGE_HISTORY_SAVED_COLOUR),
    (SC_MARKNUM_HISTORY_MODIFIED, CHANGE_HISTORY_MODIFIED_COLOUR),
    (
        SC_MARKNUM_HISTORY_REVERTED_TO_MODIFIED,
        CHANGE_HISTORY_REVERTED_TO_MODIFIED_COLOUR,
    ),
];

/// What [`EditorHandle::save_view`] reads and [`EditorHandle::restore_view`]
/// puts back: where the view stood, and which folds were contracted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedView {
    /// The main selection and the scroll.
    pub position: ViewPosition,
    /// The contracted fold headers, as document lines.
    pub folds: Vec<u64>,
    /// The whole selection, each range, a rectangle and virtual space, as
    /// Scintilla writes it, NUL-terminated.
    selection: Vec<u8>,
    /// Where the document stood in its undo history. An edit moves it, and
    /// `selection` is then about another text.
    undo_step: sptr_t,
}

/// How many paints a top line waits for the view to wrap enough of the
/// document to show it, before it is given up. Notepad++ waits as many, as
/// read from its source (`ScintillaEditView::restoreCurrentPosPostStep`),
/// not measured.
const WRAPPED_TOP_PAINTS: u8 = 8;

/// A top line the view could not yet be put at, because the view has not
/// wrapped enough of the document yet. See
/// [`EditorHandle::settle_wrapped_top`].
#[derive(Clone, Copy, Debug)]
struct WrappedTop {
    /// The view it is for: its direct-call instance pointer.
    view: usize,
    /// The document the view showed: a top is for one document only.
    doc: sptr_t,
    /// The document line to be at the top.
    line: sptr_t,
    /// The display lines into it the view is to show at the top.
    subline: sptr_t,
    /// Where the view's top was left, as the document line and the display
    /// lines into it: short of `line` and `subline`.
    left: (sptr_t, sptr_t),
    /// The paints that have gone by since the top was put.
    paints: u8,
}

thread_local! {
    /// The top lines waiting for the view to wrap enough of the document, at
    /// most one per view. Kept here rather than on the handle, which is
    /// `Copy` and is copied into every backend's state; a view is driven from
    /// the UI thread only. An entry for a view that is never painted again
    /// stays, which costs nothing: a backend's views live as long as it does.
    static WRAPPED_TOPS: std::cell::RefCell<Vec<WrappedTop>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Where a view stands, for [`NumberMarginFit::after`]: the document line at
/// its top, the document's line count, and whether lines wrap.
///
/// Only what the margin's own width cannot change belongs here. The lines
/// that fit on screen do not: where the widest line is about as wide as the
/// text area, a wider margin brings the horizontal scroll bar up, which takes
/// a line off the screen, and a narrower one takes the bar away again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NumberMarginAt {
    top: sptr_t,
    lines: sptr_t,
    wraps: bool,
}

/// What a view's line-number margin was last sized for. See
/// [`EditorHandle::fit_line_number_width`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NumberMarginFit {
    /// The digits the margin has room for.
    digits: u32,
    /// The zoom its width was measured at.
    zoom: sptr_t,
    /// Where the view stood when the margin was last made narrower.
    narrowed_at: Option<NumberMarginAt>,
    /// Where a narrower margin was undone with the view still in the same
    /// place: the margin is not made narrower there again.
    bounced_at: Option<NumberMarginAt>,
}

impl NumberMarginFit {
    /// A margin just measured for `digits` at `zoom`.
    fn fresh(digits: u32, zoom: sptr_t) -> Self {
        Self {
            digits,
            zoom,
            narrowed_at: None,
            bounced_at: None,
        }
    }

    /// The fit to size the margin for now that the view, standing at `at`,
    /// shows numbers of `digits` digits at `zoom`; `None` to leave the
    /// margin as it is.
    ///
    /// A wider margin is always given. A narrower one is not given where one
    /// was just undone, because the margin's width can decide which numbers
    /// show, in two ways. While lines wrap, a narrower margin leaves the
    /// text more room, so fewer lines wrap and more of the document fits on
    /// screen. Without wrapping, it can leave the widest line just enough
    /// room for the horizontal scroll bar to go, which puts one more line
    /// on screen. Either way the last number shown can gain the digit back,
    /// the paint after would narrow the margin again, and the two would take
    /// turns for ever, a repaint each. So where a narrower margin was
    /// followed by a wider one with the view in the same place, the margin
    /// stays wide until the view moves, the line count changes or wrapping
    /// is switched. A window resized with the view otherwise in place does
    /// not count as a move, so the margin can stay a digit wide after one.
    fn after(self, digits: u32, zoom: sptr_t, at: NumberMarginAt) -> Option<Self> {
        if zoom != self.zoom {
            return Some(Self::fresh(digits, zoom));
        }
        match digits.cmp(&self.digits) {
            std::cmp::Ordering::Equal => None,
            std::cmp::Ordering::Greater => Some(Self {
                digits,
                bounced_at: if self.narrowed_at == Some(at) {
                    Some(at)
                } else {
                    self.bounced_at
                },
                ..self
            }),
            std::cmp::Ordering::Less if self.bounced_at == Some(at) => None,
            std::cmp::Ordering::Less => Some(Self {
                digits,
                narrowed_at: Some(at),
                ..self
            }),
        }
    }
}

thread_local! {
    /// What each view's line-number margin was last sized for, by the view's
    /// direct-call instance pointer. Kept here for the reason
    /// [`WRAPPED_TOPS`] is.
    static NUMBER_MARGIN_FITS: std::cell::RefCell<Vec<(usize, NumberMarginFit)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Opaque handle to a Scintilla editor control.
///
/// Holds three captured-at-construction values:
///   - `hwnd` — the Scintilla child window handle (for `SendMessage`-style
///     calls and window-management ops).
///   - `direct_fn` — the function pointer returned by
///     `SCI_GETDIRECTFUNCTION` for this control.
///   - `direct_ptr` — the matching instance pointer returned by
///     `SCI_GETDIRECTPOINTER` for this control.
///
/// `direct_fn(direct_ptr, msg, wparam, lparam)` is equivalent to
/// `SendMessage(hwnd, msg, wparam, lparam)` but skips the Win32 message
/// queue. Used for every per-keystroke operation; this is the speed path.
#[derive(Clone, Copy)]
pub struct EditorHandle {
    hwnd: *mut c_void,
    direct_fn: ScintillaDirectFunction,
    direct_ptr: *mut c_void,
}

// SAFETY: the handle is logically opaque and the pointers it carries are
// stable for the lifetime of the underlying Scintilla control. Cross-thread
// use must still go through the UI-thread marshaling channel (DESIGN.md
// §5.4); these traits exist so the handle can live in `Send`/`Sync` state
// containers without unsafe wrapping at every site.
unsafe impl Send for EditorHandle {}
unsafe impl Sync for EditorHandle {}

impl EditorHandle {
    /// Construct from raw parts captured by the caller.
    ///
    /// The caller — typically a `ui_*` crate — is responsible for:
    ///   - creating a real Scintilla control (window class
    ///     `SCINTILLA_CLASS_NAME` registered via
    ///     `Scintilla_RegisterClasses`),
    ///   - calling `SendMessage(hwnd, SCI_GETDIRECTFUNCTION, 0, 0)` to
    ///     obtain the function pointer, and
    ///   - calling `SendMessage(hwnd, SCI_GETDIRECTPOINTER, 0, 0)` to
    ///     obtain the instance pointer.
    ///
    /// GTK callers should prefer `Self::from_gtk_widget`, which does
    /// the equivalent capture through `scintilla_send_message`. Plain
    /// code span rather than an intra-doc link on purpose: that method
    /// is `#[cfg(target_os = "linux")]`, so a link here would be
    /// unresolvable — and a `rustdoc::broken_intra_doc_links` warning —
    /// on every `cargo doc` run targeting Windows or macOS.
    ///
    /// # Safety
    ///
    /// `direct_fn` and `direct_ptr` must be the matching pair returned by
    /// the two messages above for this exact `hwnd`. Calling `send` with
    /// mismatched values is undefined behaviour.
    #[inline]
    pub unsafe fn new(
        hwnd: *mut c_void,
        direct_fn: ScintillaDirectFunction,
        direct_ptr: *mut c_void,
    ) -> Self {
        Self {
            hwnd,
            direct_fn,
            direct_ptr,
        }
    }

    /// Capture the direct-call pair from a Scintilla `GtkWidget*` and
    /// build a handle around it.
    ///
    /// The GTK counterpart of the `SendMessage`-based capture documented
    /// on [`Self::new`]: `scintilla_send_message` is the GTK backend's
    /// message entry point, and `SCI_GETDIRECTFUNCTION` /
    /// `SCI_GETDIRECTPOINTER` are handled there exactly as they are on
    /// Win32 (`vendor/scintilla/gtk/ScintillaGTK.cxx`). Once captured,
    /// every hot-path call goes through [`Self::send`] and never touches
    /// GTK again — the §4.2 speed path is identical on both backends.
    ///
    /// Returns `None` if Scintilla hands back a null function or
    /// instance pointer, which would mean `widget` is not a Scintilla
    /// widget. Callers must treat that as a fatal setup error rather
    /// than continuing with a half-built editor.
    ///
    /// # Safety
    ///
    /// `widget` must be a live, non-null pointer returned by
    /// `scintilla_new()` and not yet destroyed. Passing any other
    /// pointer is undefined behaviour — `scintilla_send_message`
    /// casts it to a `ScintillaObject` without validation.
    ///
    /// **The obligation continues after this returns.** `EditorHandle`
    /// is `Copy` and has no `Drop`; it stores raw pointers into the
    /// widget without expressing a lifetime, so nothing stops a copy
    /// from outliving what it points at. The caller must keep the
    /// widget alive for as long as *any* copy of the returned handle
    /// might still be used. Destroying it leaves every copy's
    /// `direct_ptr` dangling, and the next [`Self::send`] calls
    /// through it.
    ///
    /// Both backends discharge that by never destroying the view at
    /// all: one Scintilla widget is created at startup and lives for
    /// the process, with tabs switched underneath it by
    /// `SCI_SETDOCPOINTER` (DESIGN.md §7.2). A backend that instead
    /// gave each tab its own widget would have to tie the handle's
    /// lifetime to the widget — closing a tab would otherwise finalise
    /// the widget while other code still held a copy. That is a real
    /// design constraint on any future backend, not a stylistic
    /// preference; a `ui_cocoa` that reaches for one `NSView` per tab
    /// inherits the problem the single-view model avoids.
    ///
    /// Non-null is necessary but **not sufficient**, and the gap is
    /// not checkable from Rust. `scintilla_init` wraps its
    /// `new ScintillaGTK(...)` in a `catch (...)`, so a throwing
    /// constructor — realistically an allocation failure during widget
    /// setup — leaves a fully-formed `GtkWidget` whose interior
    /// `pscin` is still null, and `scintilla_new` returns it anyway.
    /// `scintilla_send_message` then dereferences that null without a
    /// guard, so the first call below would fault inside vendored C++
    /// *before* the `raw_fn == 0` check further down could reject it.
    /// The `None` return therefore covers "not a Scintilla widget",
    /// not "a Scintilla widget that failed to construct".
    ///
    /// In practice this needs local memory exhaustion at window-
    /// construction time; it is not reachable from file contents or
    /// plugin input, and it faults rather than corrupting memory. It
    /// is called out because the obvious reading of "non-null implies
    /// usable" is wrong here, and because the fix would have to live
    /// in vendored source that DESIGN.md §4.1 keeps unforked.
    #[cfg(target_os = "linux")]
    #[must_use]
    pub unsafe fn from_gtk_widget(widget: *mut c_void) -> Option<Self> {
        use codepp_scintilla_sys::{
            scintilla_send_message, SCI_GETDIRECTFUNCTION, SCI_GETDIRECTPOINTER,
        };

        // SAFETY: the caller guarantees `widget` is a live Scintilla
        // widget; both messages are pure queries with no side effects.
        let (raw_fn, direct_ptr) = unsafe {
            (
                scintilla_send_message(widget, SCI_GETDIRECTFUNCTION, 0, 0),
                scintilla_send_message(widget, SCI_GETDIRECTPOINTER, 0, 0),
            )
        };
        if raw_fn == 0 || direct_ptr == 0 {
            return None;
        }

        // SAFETY: a non-zero `SCI_GETDIRECTFUNCTION` result is, by
        // Scintilla's contract, a pointer to `ScintillaGTK::DirectFunction`,
        // whose C++ signature is exactly `ScintillaDirectFunction`.
        let direct_fn: ScintillaDirectFunction =
            unsafe { core::mem::transmute::<usize, ScintillaDirectFunction>(raw_fn as usize) };

        // SAFETY: the pair was just captured together from this one widget,
        // which is precisely `new`'s requirement.
        Some(unsafe { Self::new(widget, direct_fn, direct_ptr as *mut c_void) })
    }

    /// Capture the direct-call pair from a Cocoa `ScintillaView`.
    ///
    /// The macOS sibling of `from_gtk_widget`, and identical in effect:
    /// `ScintillaCocoa::DirectFunction` answers `SCI_GETDIRECTFUNCTION`
    /// exactly as `ScintillaGTK` and `ScintillaWin` do, so once the pair
    /// is captured this crate is backend-agnostic — the §4.2 speed path
    /// is the same on all three.
    ///
    /// Returns `None` if Scintilla hands back a null function or
    /// instance pointer, which would mean `view` is not a Scintilla
    /// view. Callers must treat that as a fatal setup error rather than
    /// continuing with a half-built editor.
    ///
    /// # Safety
    ///
    /// `view` must be a live, non-null pointer returned by
    /// `scintilla_cocoa_new()` and not yet released. Passing any other
    /// pointer is undefined behaviour — the shim bridge-casts it to a
    /// `ScintillaView` without validation.
    ///
    /// **The obligation continues after this returns.** `EditorHandle`
    /// is `Copy` and has no `Drop`; it stores raw pointers into the view
    /// without expressing a lifetime, so nothing stops a copy from
    /// outliving what it points at. The caller must keep the view alive
    /// for as long as *any* copy of the returned handle might still be
    /// used. Releasing it leaves every copy's `direct_ptr` dangling, and
    /// the next [`Self::send`] calls through it.
    ///
    /// Every backend discharges that by never destroying the view at
    /// all: Scintilla views are created at startup and live for the
    /// process, with tabs switched underneath them by
    /// `SCI_SETDOCPOINTER` (DESIGN.md §7.2, §7.4). On this backend the
    /// constraint is enforced one level lower as well — the shim exposes
    /// no release entry point at all, so there is no supported way to
    /// finalise a view. An `NSView`-per-tab design would have to tie the
    /// handle's lifetime to the view instead, which is precisely the
    /// problem the single-view model avoids.
    ///
    /// Unlike the GTK constructor, non-null here **is** sufficient. GTK's
    /// `scintilla_init` swallows a throwing constructor in `catch (...)`
    /// and hands back a well-formed widget with a null interior, so its
    /// null check cannot distinguish "not Scintilla" from "Scintilla that
    /// failed to build". Cocoa's `-initWithFrame:` has no such handler,
    /// and `scintilla_cocoa_new` wraps it in `@try`/`@catch` — both
    /// because an exception crossing that `extern "C"` boundary would
    /// unwind into Rust, and because converting it to a null return makes
    /// this function's `None` mean what it appears to mean. A non-null
    /// `view` here is a fully constructed one.
    #[cfg(target_os = "macos")]
    #[must_use]
    pub unsafe fn from_cocoa_view(view: *mut c_void) -> Option<Self> {
        use codepp_scintilla_sys::{
            scintilla_cocoa_send_message, SCI_GETDIRECTFUNCTION, SCI_GETDIRECTPOINTER,
        };

        // SAFETY: the caller guarantees `view` is a live Scintilla view;
        // both messages are pure queries with no side effects.
        let (raw_fn, direct_ptr) = unsafe {
            (
                scintilla_cocoa_send_message(view, SCI_GETDIRECTFUNCTION, 0, 0),
                scintilla_cocoa_send_message(view, SCI_GETDIRECTPOINTER, 0, 0),
            )
        };
        if raw_fn == 0 || direct_ptr == 0 {
            return None;
        }

        // SAFETY: a non-zero `SCI_GETDIRECTFUNCTION` result is, by
        // Scintilla's contract, a pointer to
        // `ScintillaCocoa::DirectFunction`, whose C++ signature is
        // exactly `ScintillaDirectFunction`.
        let direct_fn: ScintillaDirectFunction =
            unsafe { core::mem::transmute::<usize, ScintillaDirectFunction>(raw_fn as usize) };

        // SAFETY: the pair was just captured together from this one view,
        // which is precisely `new`'s requirement.
        Some(unsafe { Self::new(view, direct_fn, direct_ptr as *mut c_void) })
    }

    /// Direct-call into Scintilla. The hot path — every keystroke, every
    /// selection update, every style query goes through this.
    ///
    /// `send` is intentionally NOT `#[must_use]` even though it
    /// returns `sptr_t`: Scintilla messages are dual-purpose — query
    /// messages (e.g. `SCI_GETLENGTH`) consume the return, but
    /// setter / action messages (`SCI_SETTEXT`, `SCI_INSERTTEXT`,
    /// `SCI_COLOURISE`, …) ignore it. Marking it must-use would
    /// force `let _ = self.send(...)` at every setter call site
    /// across the editor / `ui_win32` hot path — code-churn for no
    /// real reader-defence value.
    #[inline]
    #[allow(clippy::must_use_candidate)]
    pub fn send(&self, msg: u32, wparam: uptr_t, lparam: sptr_t) -> sptr_t {
        // SAFETY: `direct_fn` and `direct_ptr` were captured together from a
        // real Scintilla control via `SCI_GETDIRECTFUNCTION` /
        // `SCI_GETDIRECTPOINTER` (enforced by the `unsafe` constructor).
        unsafe { (self.direct_fn)(self.direct_ptr, msg, wparam, lparam) }
    }

    /// The underlying Scintilla `HWND` (as `*mut c_void` to keep this crate
    /// free of `windows`-crate types).
    #[inline]
    #[must_use]
    pub fn hwnd(&self) -> *mut c_void {
        self.hwnd
    }

    /// Attach the Lexilla lexer registered under `name` (e.g. `"cpp"`,
    /// `"rust"`) to this Scintilla view. Returns `false` if Lexilla
    /// has no lexer with that name (the static build in `build.rs`
    /// only links a small subset; `core::lang::LangType::lexer_name`
    /// is the source of truth for which names resolve).
    ///
    /// Calling with the same name twice is a no-op as far as the
    /// caller can observe — Scintilla releases the prior `ILexer5*`
    /// before adopting the new one. Calling with `name = ""` is
    /// **not** the way to detach a lexer; use [`Self::clear_lexer`]
    /// instead, which sends `SCI_SETILEXER(0, 0)` per the documented
    /// Scintilla contract.
    ///
    /// Available only where Lexilla is actually built — Windows, Linux
    /// and macOS, i.e. every target with a `build.rs` backend arm. On a
    /// target whose arm produces an empty archive this method does not
    /// exist, so a premature caller fails to compile instead of failing
    /// to link. [`Self::clear_lexer`] has no such gate: it is a plain
    /// `SCI_SETILEXER(0, 0)` and touches no Lexilla symbol.
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    #[must_use]
    pub fn set_lexer_by_name(&self, name: &str) -> bool {
        let Some(ilexer) = create_lexer(name) else {
            return false;
        };
        // wparam = 0 (unused), lparam = ILexer5*. Scintilla takes
        // ownership and will release the pointer when the lexer is
        // replaced or the document is destroyed.
        self.send(SCI_SETILEXER, 0, ilexer.as_ptr() as sptr_t);
        true
    }

    /// Detach any current lexer, leaving the view in plain-text
    /// rendering. Equivalent to `SCI_SETILEXER(0, 0)`.
    ///
    /// `SCI_SETILEXER(0, 0)` also enables Scintilla's container-
    /// lexer mode — with no lexer attached, styling is delegated
    /// to the host via `SCN_STYLENEEDED` notifications. Phase
    /// 4.6 m1c-3 uses this path for UDL buffers.
    pub fn clear_lexer(&self) {
        self.send(SCI_SETILEXER, 0, 0);
    }

    /// Position the styler at byte offset `start`. Subsequent
    /// [`Self::set_styling`] calls paint bytes from there
    /// onward, advancing the internal cursor as they go. Called
    /// from Phase 4.6 m1c-3b's `SCN_STYLENEEDED` handler to
    /// begin a container-lexer styling pass.
    pub fn start_styling(&self, start: usize) {
        self.send(SCI_STARTSTYLING, start, 0);
    }

    /// Paint the next `length` bytes with `style`. `style` must
    /// fit in a `u8` (Scintilla style indices are byte-sized);
    /// the host's UDL tokeniser passes `UdlStyleSlot as u8`
    /// values that map 1:1 to N++'s `SCE_USER_STYLE_*`
    /// constants.
    pub fn set_styling(&self, length: usize, style: u8) {
        self.send(SCI_SETSTYLING, length, sptr_t::from(style));
    }

    /// Byte offset up to which Scintilla considers styling
    /// applied. The container-lexer host walks BACKWARDS from
    /// this position to a line boundary before starting a
    /// restart-safe tokenisation pass in the `SCN_STYLENEEDED`
    /// handler.
    #[must_use]
    pub fn get_end_styled(&self) -> usize {
        let ret = self.send(SCI_GETENDSTYLED, 0, 0);
        ret.max(0) as usize
    }

    /// Line number (0-indexed) that contains byte offset
    /// `position`. Used to align the `SCN_STYLENEEDED`
    /// tokenisation range to line boundaries — restarting mid-
    /// line risks splitting a delimiter span the tokeniser
    /// wouldn't otherwise know it was inside.
    #[must_use]
    pub fn line_from_position(&self, position: usize) -> usize {
        let ret = self.send(SCI_LINEFROMPOSITION, position, 0);
        ret.max(0) as usize
    }

    /// First-character byte offset of `line`. Returns `None` when
    /// Scintilla signals "line out of range" — per
    /// `ScintillaDoc.html:796-801`, `SCI_POSITIONFROMLINE`
    /// returns `-1` for a line number strictly greater than the
    /// document's line count (NOT a clamp — an explicit
    /// out-of-range sentinel). Preserving `None` lets the
    /// caller distinguish that from a legitimate "position 0 =
    /// start of document" answer; m1c-3b's line-boundary
    /// alignment for `SCN_STYLENEEDED` uses this discipline so
    /// an off-by-one in the range math fails loudly rather than
    /// producing a plausible-looking "restyle from column 0"
    /// range.
    #[must_use]
    pub fn position_from_line(&self, line: usize) -> Option<usize> {
        let ret = self.send(SCI_POSITIONFROMLINE, line, 0);
        if ret < 0 {
            None
        } else {
            Some(ret as usize)
        }
    }

    /// Read a range of Scintilla's document as an owned
    /// `Vec<u8>`. Returns `None` on zero-length or invalid
    /// ranges.
    ///
    /// **Deliberate copy, not a zero-copy borrow.** Scintilla's
    /// `SCI_GETRANGEPOINTER` returns a raw pointer into the
    /// live document buffer that is invalidated by ANY
    /// subsequent Scintilla call (per
    /// `ScintillaDoc.html:7437-7440`), including read-only ones
    /// like `SCI_GETLENGTH`. A safe scoped-borrow API around
    /// that would require the closure to never call any
    /// `EditorHandle` method — but `EditorHandle` is `Copy`,
    /// so a closure can capture one from its environment and
    /// the type system can't prevent the reentrancy. Copying
    /// eliminates the hazard entirely at the cost of one
    /// bounded allocation per call.
    ///
    /// The typical caller is m1c-3b's `SCN_STYLENEEDED` handler
    /// reading a viewport-sized range (single-digit KB) — the
    /// copy cost is negligible against the tokenise + paint
    /// work that follows.
    ///
    /// Reads bytes via `SCI_GETRANGEPOINTER` under the hood,
    /// then immediately copies before returning. The unsafe
    /// slice construction is bounded to the copy line and
    /// cannot escape.
    #[must_use]
    pub fn get_range_bytes(&self, start: usize, length: usize) -> Option<Vec<u8>> {
        if length == 0 {
            return None;
        }
        let ptr = self.send(SCI_GETRANGEPOINTER, start, length as sptr_t);
        // Scintilla returns 0 (null) for zero-length or invalid
        // ranges. On 64-bit Windows, user-mode addresses never
        // set the sign bit, so `<= 0` also catches any negative
        // return that would indicate an internal error we don't
        // want to interpret as a pointer.
        if ptr <= 0 {
            return None;
        }
        // SAFETY: SCI_GETRANGEPOINTER returned a non-null
        // pointer into Scintilla's own buffer covering exactly
        // `length` bytes starting at `start`. The pointer is
        // valid at this instant (before any subsequent call);
        // we read it immediately into an owned Vec on the very
        // next line, then drop the raw view. No other
        // `EditorHandle::send` call runs between construction
        // of the slice and the copy, and the raw slice does
        // not escape this function.
        let slice = unsafe { std::slice::from_raw_parts(ptr as *const u8, length) };
        Some(slice.to_vec())
    }

    /// Install a space-separated keyword list under `set_index`.
    /// `LexCPP`'s class 0 is "primary keywords"; `LexRust` uses 0 for
    /// the language's reserved words.
    pub fn set_keywords(&self, set_index: u32, words: &str) {
        let mut buf = Vec::with_capacity(words.len() + 1);
        buf.extend_from_slice(words.as_bytes());
        buf.push(0);
        // SAFETY: SCI_SETKEYWORDS is documented to copy the string;
        // `buf`'s pointer must stay valid only for the duration of
        // the call, which is `send`'s duration. The Vec is dropped
        // on return.
        self.send(SCI_SETKEYWORDS, set_index as uptr_t, buf.as_ptr() as sptr_t);
    }

    /// Set a style's foreground colour. `colour` is a Scintilla
    /// `COLORREF` (`0x00BBGGRR`), so `0x0000FF` is red, `0x00FF00`
    /// green, `0xFF0000` blue.
    pub fn style_set_fore(&self, style: usize, colour: u32) {
        self.send(SCI_STYLESETFORE, style as uptr_t, colour as sptr_t);
    }

    /// Set a style's background colour. Same `COLORREF` encoding as
    /// [`Self::style_set_fore`].
    pub fn style_set_back(&self, style: usize, colour: u32) {
        self.send(SCI_STYLESETBACK, style as uptr_t, colour as sptr_t);
    }

    /// Toggle the bold attribute for a style.
    pub fn style_set_bold(&self, style: usize, bold: bool) {
        self.send(SCI_STYLESETBOLD, style as uptr_t, sptr_t::from(bold));
    }

    /// Toggle the italic attribute for a style.
    pub fn style_set_italic(&self, style: usize, italic: bool) {
        self.send(SCI_STYLESETITALIC, style as uptr_t, sptr_t::from(italic));
    }

    /// Toggle the underline attribute for a style.
    pub fn style_set_underline(&self, style: usize, underline: bool) {
        self.send(
            SCI_STYLESETUNDERLINE,
            style as uptr_t,
            sptr_t::from(underline),
        );
    }

    /// Set the font point size for a style. `points` is the integer
    /// point size — Scintilla also supports fractional point sizes
    /// via `SCI_STYLESETSIZEFRACTIONAL`, not exposed here yet.
    pub fn style_set_size(&self, style: usize, points: i32) {
        self.send(SCI_STYLESETSIZE, style as uptr_t, points as sptr_t);
    }

    /// Set the typeface name for a style. Scintilla expects a
    /// UTF-8 C-string and copies the bytes into its own state, so
    /// the caller's `&str` can be dropped immediately after.
    /// An interior NUL byte degrades to "no font name" (Scintilla
    /// falls back to its built-in default) with a trace so the
    /// failure is observable; XML-deserialised values can't carry
    /// NUL but a programmatic caller could.
    pub fn style_set_font(&self, style: usize, name: &str) {
        // SCI_STYLESETFONT requires a NUL-terminated UTF-8 string;
        // build a `CString` so the trailing NUL is guaranteed.
        let cname = if let Ok(c) = std::ffi::CString::new(name) {
            c
        } else {
            tracing::warn!(
                style = style,
                name = name,
                "style_set_font: font name contains interior NUL; using Scintilla default"
            );
            std::ffi::CString::default()
        };
        self.send(SCI_STYLESETFONT, style as uptr_t, cname.as_ptr() as sptr_t);
    }

    // --- Margins -----------------------------------------------------------

    /// Set margin `n`'s type — e.g. `SC_MARGIN_NUMBER` for the
    /// built-in line-number bar or `SC_MARGIN_SYMBOL` for a
    /// marker-only strip. The margin's width and per-style colours
    /// are configured separately via [`Self::set_margin_width`] and
    /// the `style_set_*` helpers.
    pub fn set_margin_type(&self, margin: u32, ty: u32) {
        self.send(SCI_SETMARGINTYPEN, margin as uptr_t, ty as sptr_t);
    }

    /// Set margin `n`'s pixel width. Width `0` hides the margin
    /// without resetting its type or other state — useful for the
    /// future "show line numbers" view toggle, which only needs to
    /// flip between a configured width and `0`.
    pub fn set_margin_width(&self, margin: u32, pixels: i32) {
        self.send(SCI_SETMARGINWIDTHN, margin as uptr_t, pixels as sptr_t);
    }

    /// Set the marker bitmask for margin `n`. Each margin only
    /// renders markers whose id appears in its mask. Used by the
    /// change-history strip to ensure that margin shows the
    /// `SC_MARKNUM_HISTORY_*` markers and *only* those — without
    /// this filter, a future plugin-installed bookmark in margin 1
    /// could leak into the edit-indicator strip.
    pub fn set_margin_mask(&self, margin: u32, mask: u32) {
        self.send(SCI_SETMARGINMASKN, margin as uptr_t, mask as sptr_t);
    }

    /// Configure the symbol drawn for marker number `marker_num`
    /// (one of `SC_MARKNUM_*`). `symbol` is one of the `SC_MARK_*`
    /// shape constants — `SC_MARK_FULLRECT` fills the margin
    /// column, the right shape for the change-history strip.
    pub fn marker_define(&self, marker_num: u32, symbol: u32) {
        self.send(SCI_MARKERDEFINE, marker_num as uptr_t, symbol as sptr_t);
    }

    /// Configure the background colour drawn for marker number
    /// `marker_num`. `colour` uses the same `0x00BBGGRR` encoding
    /// as [`Self::style_set_fore`]. Markers fill their bounding
    /// rectangle with this colour, which is what makes
    /// `SC_MARK_FULLRECT` paint as a solid bar in a narrow margin.
    pub fn marker_set_back(&self, marker_num: u32, colour: u32) {
        self.send(SCI_MARKERSETBACK, marker_num as uptr_t, colour as sptr_t);
    }

    /// Configure the foreground colour drawn for marker number
    /// `marker_num`. For outline-style markers (`SC_MARK_BOXPLUS` /
    /// `SC_MARK_BOXMINUS` / the fold `VLINE`/`LCORNER`/`TCORNER`
    /// family) the foreground is the outline / glyph colour, while
    /// [`Self::marker_set_back`] is the fill. `colour` is the same
    /// `0x00BBGGRR` COLORREF as [`Self::style_set_fore`].
    pub fn marker_set_fore(&self, marker_num: u32, colour: u32) {
        self.send(SCI_MARKERSETFORE, marker_num as uptr_t, colour as sptr_t);
    }

    /// Configure the highlight background colour for marker number
    /// `marker_num` — drawn instead of [`Self::marker_set_back`] when
    /// the marker's fold range contains the caret (only fires while
    /// [`Self::marker_enable_highlight`] is on). Powers the "hover
    /// the caret over a collapsed region and its `+`/`−` glows"
    /// visual feedback that Notepad++ uses.
    pub fn marker_set_back_selected(&self, marker_num: u32, colour: u32) {
        self.send(
            SCI_MARKERSETBACKSELECTED,
            marker_num as uptr_t,
            colour as sptr_t,
        );
    }

    /// Toggle the marker-highlight feature globally. When on,
    /// [`Self::marker_set_back_selected`] takes effect for every
    /// marker whose containing fold range brackets the caret.
    pub fn marker_enable_highlight(&self, on: bool) {
        self.send(SCI_MARKERENABLEHIGHLIGHT, sptr_t::from(on) as uptr_t, 0);
    }

    /// Make margin `n` respond to mouse clicks — required for
    /// click-to-toggle-fold behaviour, whether the host handles the
    /// clicks manually via `SCN_MARGINCLICK` or delegates to
    /// [`Self::set_automatic_fold`].
    pub fn set_margin_sensitive(&self, margin: u32, on: bool) {
        self.send(SCI_SETMARGINSENSITIVEN, margin as uptr_t, sptr_t::from(on));
    }

    /// Paint the fold-margin strip in `colour` (`0x00BBGGRR`
    /// COLORREF). `use_it = false` clears the override and lets
    /// Scintilla fall back to its theme default. Distinct from a
    /// marker background — this fills the strip between markers.
    pub fn set_fold_margin_colour(&self, use_it: bool, colour: u32) {
        self.send(
            SCI_SETFOLDMARGINCOLOUR,
            sptr_t::from(use_it) as uptr_t,
            colour as sptr_t,
        );
    }

    /// Fold-margin strip colour drawn when the mouse hovers over
    /// the margin. Same encoding as
    /// [`Self::set_fold_margin_colour`].
    pub fn set_fold_margin_hi_colour(&self, use_it: bool, colour: u32) {
        self.send(
            SCI_SETFOLDMARGINHICOLOUR,
            sptr_t::from(use_it) as uptr_t,
            colour as sptr_t,
        );
    }

    /// Enable Scintilla's built-in fold-margin behaviour — click
    /// dispatch, marker visibility, auto-expand-on-edit — driven by
    /// `flags` (`SC_AUTOMATICFOLD_SHOW | _CLICK | _CHANGE`). With
    /// all three set, the host does not need an `SCN_MARGINCLICK`
    /// handler.
    pub fn set_automatic_fold(&self, flags: u32) {
        self.send(SCI_SETAUTOMATICFOLD, flags as uptr_t, 0);
    }

    /// Configure visual decorations around contracted/expanded fold
    /// ranges. `flags` is an OR of `SC_FOLDFLAG_*`; N++ ships
    /// `SC_FOLDFLAG_LINEAFTER_CONTRACTED` (0x10) — the "draw a
    /// horizontal rule below a collapsed region" indicator.
    pub fn set_fold_flags(&self, flags: u32) {
        self.send(SCI_SETFOLDFLAGS, flags as uptr_t, 0);
    }

    /// Set a runtime property on the currently-attached Lexilla
    /// lexer — the standard way to toggle features like folding
    /// (`"fold"` → `"1"`), lexer sub-flags
    /// (`"fold.preprocessor"` / `"fold.quotes.python"`), or the
    /// language-specific case-fold / user-word flags that some
    /// lexers respect. Scintilla copies both strings on the call;
    /// caller buffers only need to live for the duration of `send`.
    ///
    /// **Requires a lexer attached** — `LexState::PropSet`
    /// (`ScintillaBase.cxx:687-694`) is `if (instance) { … }` and
    /// silently no-ops with no lexer. Callers must issue
    /// `SCI_SETILEXER` (via [`Self::set_lexer_by_name`]) first, and
    /// re-issue every property after every subsequent
    /// `SCI_SETILEXER` — Scintilla does NOT carry properties over
    /// to the new lexer instance.
    ///
    /// Names and values must be plain ASCII with no interior NUL —
    /// interior NUL falls back to an empty string and emits a
    /// `tracing::warn!` (same pattern as
    /// [`Self::style_set_font`]) so the failure is observable
    /// rather than silent.
    pub fn set_property(&self, name: &str, value: &str) {
        let cname = std::ffi::CString::new(name).unwrap_or_else(|_| {
            tracing::warn!(
                property = name,
                "set_property: name contains interior NUL; using empty string"
            );
            std::ffi::CString::default()
        });
        let cvalue = std::ffi::CString::new(value).unwrap_or_else(|_| {
            tracing::warn!(
                property = name,
                value = value,
                "set_property: value contains interior NUL; using empty string"
            );
            std::ffi::CString::default()
        });
        self.send(
            SCI_SETPROPERTY,
            cname.as_ptr() as uptr_t,
            cvalue.as_ptr() as sptr_t,
        );
    }

    /// Return the current caret position (0-based byte offset into
    /// the buffer). Used by the brace-match dispatch on every
    /// `SCN_UPDATEUI` with `SC_UPDATE_SELECTION`.
    #[must_use]
    pub fn current_pos(&self) -> u64 {
        self.send(SCI_GETCURRENTPOS, 0, 0) as u64
    }

    /// The caret's line and column, both counted from 0: the column with
    /// tabs expanded to the tab width (`SCI_GETCOLUMN`). Both follow the
    /// caret, not the anchor. What `NPPM_GETCURRENTLINE` and
    /// `NPPM_GETCURRENTCOLUMN` answer, as Notepad++ 8.9.8.1 does
    /// (measured).
    #[must_use]
    pub fn caret_line_column(&self) -> (isize, isize) {
        let caret = self.send(SCI_GETCURRENTPOS, 0, 0).max(0) as uptr_t;
        (
            self.send(SCI_LINEFROMPOSITION, caret, 0),
            self.send(SCI_GETCOLUMN, caret, 0),
        )
    }

    /// The text at the caret that one of Notepad++'s cursor messages
    /// answers, read as Notepad++ 8.9.8.1 reads it. Measured with probe
    /// plugins and explained by its source, except where this says
    /// otherwise:
    ///
    /// * [`CursorText::Word`]: the selection. With nothing selected, the
    ///   word around the caret, **which is then selected**, anchor at its
    ///   start and caret at its end, as Notepad++ selects it. Only word
    ///   characters count (letters, digits, `_`, and anything outside
    ///   ASCII), so on a space it is empty and nothing is selected. A
    ///   rectangular or multiple selection answers each range followed by
    ///   the document's line end (see `selection_bytes`); one whose main
    ///   range is empty gets the word at the main caret selected, and
    ///   answers every range, empty ones included, each with its line end.
    /// * [`CursorText::Line`]: the caret's line, its line end included.
    ///   Nothing is selected.
    /// * [`CursorText::FileName`]: the word as above, selected the same
    ///   way, if it holds a `\` or `/`. Otherwise [`file_name_around`]'s
    ///   scan of the caret's line, which starts where the caret is once the
    ///   word is selected: at the word's end. So with the caret anywhere in
    ///   `txt` of `foo.txt bar`, the scan starts on the space, finds
    ///   nothing, and the word `txt` is the answer, as in Notepad++.
    ///
    /// The answer is cut, between characters, to [`CURSOR_TEXT_MAX_UNITS`]
    /// UTF-16 units, as measured. It also stops at a NUL byte in the
    /// document; that is read from Notepad++'s source, which makes a C
    /// string of the text, and was not measured. A line longer than
    /// [`CURSOR_LINE_MAX_BYTES`] reads as empty, so it answers an empty
    /// line, and an empty file name unless the word holds a separator.
    ///
    /// Notepad++ indexes the line with the caret's byte offset where it
    /// means a character offset, so with text outside ASCII before the
    /// caret it reads its file name from the wrong place; this reads it
    /// from the caret.
    ///
    /// The document is read as UTF-8, the code page Code++ gives every
    /// document; bytes that are not UTF-8 read as U+FFFD.
    #[must_use]
    pub fn cursor_text(&self, which: CursorText) -> String {
        match which {
            CursorText::Word => self.selection_or_word(),
            CursorText::Line => self.caret_line().0,
            CursorText::FileName => {
                let word = self.selection_or_word();
                if word.contains(['\\', '/']) {
                    return word;
                }
                let (line, caret) = self.caret_line();
                file_name_around(&line, caret).map_or(word, str::to_owned)
            }
        }
    }

    /// The selection, or the word around the caret, which is then
    /// selected; see [`Self::cursor_text`]. The calls are Notepad++'s, so
    /// what Scintilla selects is what Notepad++ selects.
    fn selection_or_word(&self) -> String {
        let range = |editor: &Self| {
            (
                editor.send(SCI_GETSELECTIONSTART, 0, 0).max(0) as usize,
                editor.send(SCI_GETSELECTIONEND, 0, 0).max(0) as usize,
            )
        };
        let (mut start, mut end) = range(self);
        if start == end {
            let caret = self.send(SCI_GETCURRENTPOS, 0, 0).max(0) as uptr_t;
            let word_start = self.send(SCI_WORDSTARTPOSITION, caret, 1);
            let word_end = self.send(SCI_WORDENDPOSITION, caret, 1);
            if word_start != word_end {
                self.send(SCI_SETSELECTIONSTART, word_start.max(0) as uptr_t, 0);
                self.send(SCI_SETSELECTIONEND, word_end.max(0) as uptr_t, 0);
                (start, end) = range(self);
            }
        }
        if start >= end {
            return String::new();
        }
        cursor_answer(&self.selection_bytes(start, end))
    }

    /// The text of the selection whose main range, or a rectangle's
    /// extent, runs from `start` to `end`, as far as an answer needs it:
    /// the first [`SELECTION_READ_BYTES`], so a selection of the whole of a
    /// large file costs a few kilobytes, not the file.
    ///
    /// One range answers its own text. Several answer each range followed
    /// by the document's line end, in the order they were made, and a
    /// rectangle's from its top line down. That is what Notepad++ 8.9.8.1
    /// answers (measured), and not what the vendored Scintilla's
    /// `SCI_GETSELTEXT` does: that joins a multiple selection with nothing
    /// and ends a rectangle of one line with a line end. So the text is put
    /// together here.
    fn selection_bytes(&self, start: usize, end: usize) -> Vec<u8> {
        let count = self.send(SCI_GETSELECTIONS, 0, 0).max(1) as usize;
        if count == 1 {
            return self.range_bytes(start, end, SELECTION_READ_BYTES);
        }
        let range = |n: usize| {
            (
                self.send(SCI_GETSELECTIONNSTART, n, 0).max(0) as usize,
                self.send(SCI_GETSELECTIONNEND, n, 0).max(0) as usize,
            )
        };
        // A rectangle's ranges are made one line at a time from its
        // anchor's line to its caret's, so they are in order already, or
        // in reverse when it was drawn from the bottom up. Reading them
        // lazily, rather than collecting and sorting them as Scintilla
        // does, keeps a rectangle down a million lines to the few ranges
        // the answer needs.
        let reverse =
            self.send(SCI_SELECTIONISRECTANGLE, 0, 0) != 0 && range(0).0 > range(count - 1).0;
        let eol: &[u8] = match self.send(SCI_GETEOLMODE, 0, 0) as usize {
            SC_EOL_CR => b"\r",
            SC_EOL_LF => b"\n",
            _ => b"\r\n",
        };
        let mut bytes = Vec::new();
        for n in 0..count {
            let room = SELECTION_READ_BYTES.saturating_sub(bytes.len());
            if room == 0 {
                break;
            }
            let (from, to) = range(if reverse { count - 1 - n } else { n });
            bytes.extend(self.range_bytes(from, to, room));
            bytes.extend_from_slice(eol);
        }
        bytes
    }

    /// The document's bytes from `start` to `end`, or only the first
    /// `limit` of them, cut back to a character boundary.
    fn range_bytes(&self, start: usize, end: usize, limit: usize) -> Vec<u8> {
        let stop = if end.saturating_sub(start) > limit {
            self.char_boundary_at_or_before((start + limit) as u64) as usize
        } else {
            end
        };
        self.get_range_bytes(start, stop.saturating_sub(start))
            .unwrap_or_default()
    }

    /// The caret's line, its line end included and cut at a NUL byte, and
    /// the caret's offset into it: the start of the character the caret is
    /// in, when it is inside one. An empty line and 0 for a line longer
    /// than [`CURSOR_LINE_MAX_BYTES`].
    fn caret_line(&self) -> (String, usize) {
        let caret = self.send(SCI_GETCURRENTPOS, 0, 0).max(0) as usize;
        let line = self.send(SCI_LINEFROMPOSITION, caret, 0).max(0) as uptr_t;
        let start = self.send(SCI_POSITIONFROMLINE, line, 0).max(0) as usize;
        let len = self.send(SCI_LINELENGTH, line, 0).max(0) as usize;
        if len > CURSOR_LINE_MAX_BYTES {
            return (String::new(), 0);
        }
        let bytes = self.get_range_bytes(start, len).unwrap_or_default();
        // Back out of a character the caret is inside: decoded, a part of
        // one reads as a U+FFFD three bytes long, which would put the
        // offset past the character rather than at it.
        let mut cut = caret.saturating_sub(start).min(bytes.len());
        while cut > 0 && cut < bytes.len() && bytes[cut] & 0xC0 == 0x80 {
            cut -= 1;
        }
        let at = String::from_utf8_lossy(&bytes[..cut]).len();
        let text = cursor_answer(&bytes);
        let at = text.floor_char_boundary(at);
        (text, at)
    }

    /// Where the view stands in the document it shows: the selection and
    /// the scroll, the scroll as the document line at the top and the
    /// display lines into it when it wraps. The top line is left out while
    /// no whole line fits on screen (`SCI_LINESONSCREEN` answers 0), as in a
    /// view not yet laid out, or a window shorter than one line: its scroll
    /// says nothing about where the user was, and applying it later could
    /// put the caret just off screen.
    ///
    /// A top line still waiting for the view to wrap enough of the document
    /// ([`Self::settle_wrapped_top`]) is reported where it is to be, not
    /// where the view has got to so far.
    #[must_use]
    pub fn view_position(&self) -> ViewPosition {
        let read = |msg: u32| self.send(msg, 0, 0).max(0) as u64;
        let laid_out = self.send(SCI_LINESONSCREEN, 0, 0) > 0;
        let (top_line, top_subline) = if laid_out {
            let (line, subline) = match self.wrapped_top() {
                Some(top) if self.top_is_where_left(&top) => (top.line, top.subline),
                _ => self.top_now(),
            };
            (Some(line as u64), subline as u64)
        } else {
            (None, 0)
        };
        ViewPosition {
            anchor: read(SCI_GETANCHOR),
            caret: read(SCI_GETCURRENTPOS),
            top_line,
            top_subline,
            x_offset: read(SCI_GETXOFFSET),
        }
    }

    /// Put the view at `pos` in the document it shows. The selection goes
    /// first, which scrolls the caret into view (`SCI_SETSEL`); with a top
    /// line, the scroll then goes back to it exactly, the way the user left
    /// it, even if that leaves the caret off screen.
    ///
    /// Apply the folds first ([`Self::apply_folds`]): the top line is
    /// turned into a display line here, and contracting a fold above it
    /// moves that.
    ///
    /// Each end of the selection is clamped to the document and moved back
    /// to a character boundary first ([`Self::char_boundary_at_or_before`]),
    /// so a position from a hand-edited file, or one kept over text that has
    /// changed since, lands inside the document on a character. The top line
    /// is clamped to the document and the display lines into it to the ones
    /// it has. The horizontal scroll is applied only while lines do not
    /// wrap, and kept within the scroll width.
    ///
    /// While lines wrap, a top the view cannot show yet waits for the view
    /// to wrap enough of the document ([`Self::settle_wrapped_top`]).
    pub fn set_view_position(&self, pos: ViewPosition) {
        let to_ptr = |v: u64| sptr_t::try_from(v).unwrap_or(sptr_t::MAX);
        let anchor = to_ptr(self.char_boundary_at_or_before(pos.anchor));
        let caret = to_ptr(self.char_boundary_at_or_before(pos.caret));
        // Non-negative by construction, so the cast to the unsigned
        // parameter keeps the value.
        self.send(SCI_SETSEL, anchor as uptr_t, caret);
        self.take_wrapped_top();
        let Some(line) = pos.top_line else {
            return;
        };
        let last = self.send(SCI_GETLINECOUNT, 0, 0).max(1) - 1;
        let line = to_ptr(line).min(last);
        let sublines = self.send(SCI_WRAPCOUNT, line as uptr_t, 0).max(1);
        let wanted = to_ptr(pos.top_subline).min(sublines - 1);
        let left = self.put_top_at(line, wanted);
        let wraps = self.send(SCI_GETWRAPMODE, 0, 0) != SC_WRAP_NONE as sptr_t;
        // Without wrapping, the view has every line at its height already,
        // and a top it would not go to is past the last one it scrolls to.
        if wraps && left != (line, wanted) {
            Self::keep_wrapped_top(WrappedTop {
                view: self.view_key(),
                doc: self.send(SCI_GETDOCPOINTER, 0, 0),
                line,
                subline: wanted,
                left,
                paints: 0,
            });
        }
        // A horizontal scroll means nothing while lines wrap. Scintilla sets
        // it to 0 when wrapping starts (`Message::SetWrapMode`) and shows no
        // horizontal scroll bar then, so one read with wrapping off and put
        // back with it on would shift the text left out of reach.
        if !wraps {
            let width = self.send(SCI_GETSCROLLWIDTH, 0, 0).max(0) as u64;
            let x_offset = i32::try_from(pos.x_offset.min(width)).unwrap_or(i32::MAX);
            self.send(SCI_SETXOFFSET, x_offset as uptr_t, 0);
        }
    }

    /// Finish putting the view at a top it could not be put at yet, once the
    /// view has wrapped enough of the document. Call it from the view's
    /// `SCN_PAINTED`.
    ///
    /// Scintilla wraps lines when it paints them, and `SCI_SETDOCPOINTER`
    /// and `SCI_SETTEXT` drop the wrapping. Until the paint after either,
    /// every line is one display line high in the view, which leaves the
    /// view short of a top in two ways. A display line partway into a line
    /// would name a later document line, so only the document line can go to
    /// the top. And the view does not scroll past its last line
    /// (`Editor::MaxScrollPos`), or, as the user may have it, not past the
    /// end of the text, so in a document of fewer lines than fit on
    /// screen not even that can, until wrapping has made it longer.
    /// Scintilla's wrapping keeps the document line at the top where it is
    /// (`Editor::WrapLines`), and this puts the top again after each paint,
    /// as Notepad++ does as read from its source
    /// (`ScintillaEditView::restoreCurrentPosPostStep`), until it is where it
    /// is to be.
    ///
    /// Given up when the view is no longer where it was left, since wrapping
    /// alone never moves it: the user, or something else, has scrolled. Also
    /// when the document no longer has the line, once the line is wrapped
    /// and the view still stops short, which it then always will, and after
    /// [`WRAPPED_TOP_PAINTS`] paints.
    pub fn settle_wrapped_top(&self) {
        let Some(mut top) = self.take_wrapped_top() else {
            return;
        };
        if !self.top_is_where_left(&top) {
            return;
        }
        top.left = self.put_top_at(top.line, top.subline);
        top.paints += 1;
        let settled = top.left == (top.line, top.subline);
        let stuck = top.left.0 == top.line
            && self.shown_height(top.line) >= self.send(SCI_WRAPCOUNT, top.line as uptr_t, 0);
        if !settled && !stuck && top.paints < WRAPPED_TOP_PAINTS {
            Self::keep_wrapped_top(top);
        }
    }

    /// Put document `line` at the top of the view, `subline` display lines
    /// into it as far as the view has wrapped it, and return where the top
    /// went, which the view's scroll range can leave short
    /// ([`Self::top_now`]).
    fn put_top_at(&self, line: sptr_t, subline: sptr_t) -> (sptr_t, sptr_t) {
        let start = self.send(SCI_VISIBLEFROMDOCLINE, line as uptr_t, 0).max(0);
        let subline = self.shown_subline(line, subline);
        self.send(
            SCI_SETFIRSTVISIBLELINE,
            start.saturating_add(subline) as uptr_t,
            0,
        );
        self.top_now()
    }

    /// The view's top as it is: the document line at the top, and the
    /// display lines into it.
    fn top_now(&self) -> (sptr_t, sptr_t) {
        let first = self.send(SCI_GETFIRSTVISIBLELINE, 0, 0).max(0);
        let line = self.send(SCI_DOCLINEFROMVISIBLE, first as uptr_t, 0).max(0);
        let start = self.send(SCI_VISIBLEFROMDOCLINE, line as uptr_t, 0).max(0);
        (line, first.saturating_sub(start))
    }

    /// The display lines the view gives document `line` now: as many as it
    /// wraps to once the view has wrapped it, 1 before, and 0 while a
    /// contracted fold hides it.
    fn shown_height(&self, line: sptr_t) -> sptr_t {
        let start = self.send(SCI_VISIBLEFROMDOCLINE, line as uptr_t, 0);
        let next = self.send(SCI_VISIBLEFROMDOCLINE, line.saturating_add(1) as uptr_t, 0);
        next.saturating_sub(start).max(0)
    }

    /// `subline` display lines into document `line`, as far as the view
    /// shows the line now ([`Self::shown_height`]).
    fn shown_subline(&self, line: sptr_t, subline: sptr_t) -> sptr_t {
        subline.min(self.shown_height(line) - 1).max(0)
    }

    /// Whether the view still shows `top`'s document with its top where it
    /// was left, allowing for the view having wrapped lines since, which
    /// keeps the document line at the top and the display lines into it as
    /// far as the line now has; and whether the document still has the line
    /// the top is to be at. An undo can take that line away and leave the
    /// view's top where it was, and then there is no top to put.
    ///
    /// Two things read as "where left" that are not, both harmless: the view
    /// scrolled away and back to exactly that top between two paints, and
    /// the document freed and another allocated at its address with the
    /// view's top by chance at the same place. Either costs one more put of
    /// the top, which only scrolls, and the paint limit still applies.
    fn top_is_where_left(&self, top: &WrappedTop) -> bool {
        if self.send(SCI_GETDOCPOINTER, 0, 0) != top.doc
            || top.line >= self.send(SCI_GETLINECOUNT, 0, 0)
        {
            return false;
        }
        let (line, subline) = top.left;
        self.top_now() == (line, self.shown_subline(line, subline))
    }

    /// The key this view's waiting top is kept under.
    fn view_key(&self) -> usize {
        self.direct_ptr as usize
    }

    /// The top this view is waiting to settle, if any.
    fn wrapped_top(&self) -> Option<WrappedTop> {
        let key = self.view_key();
        WRAPPED_TOPS.with(|tops| tops.borrow().iter().find(|t| t.view == key).copied())
    }

    /// Remove and return the top this view is waiting to settle.
    fn take_wrapped_top(&self) -> Option<WrappedTop> {
        let key = self.view_key();
        WRAPPED_TOPS.with(|tops| {
            let mut tops = tops.borrow_mut();
            let idx = tops.iter().position(|t| t.view == key)?;
            Some(tops.swap_remove(idx))
        })
    }

    /// Wait to settle `top`, in place of any top its view was waiting on.
    fn keep_wrapped_top(top: WrappedTop) {
        WRAPPED_TOPS.with(|tops| {
            let mut tops = tops.borrow_mut();
            tops.retain(|t| t.view != top.view);
            tops.push(top);
        });
    }

    /// The fold headers whose folds are contracted in the view, as document
    /// lines in order, at most [`MAX_KEPT_FOLDS`] of them. Contraction
    /// belongs to the view, not to the document, and `SCI_SETDOCPOINTER`
    /// expands every fold, so this is what has to be kept across a swap.
    #[must_use]
    pub fn contracted_folds(&self) -> Vec<u64> {
        let mut folds = Vec::new();
        let mut from: sptr_t = 0;
        while folds.len() < MAX_KEPT_FOLDS {
            let line = self.send(SCI_CONTRACTEDFOLDNEXT, from as uptr_t, 0);
            if line < from {
                break;
            }
            folds.push(line as u64);
            from = line + 1;
        }
        folds
    }

    /// Contract the folds headed by `lines` in the view, leaving every other
    /// fold as it is. A line that is past the end of the document, or that
    /// the lexer does not mark as a fold header, is passed over: a file
    /// edited since the folds were recorded may have none there now, and
    /// `SCI_FOLDLINE` on a line followed by blank ones would hide them.
    ///
    /// Fold levels come from the lexer, so this goes after it has styled the
    /// document; `codepp_editor::theme::apply_lang_theme` styles all of it.
    /// Nothing here styles, which keeps a document lexed by the container (a
    /// User Defined Language, plain text) from being asked to style itself
    /// from inside whatever applies the folds. Nothing is contracted in a
    /// document whose lexer does not fold, which can have the levels of one
    /// it had before: nothing could be clicked or chosen to expand it.
    pub fn apply_folds(&self, lines: &[u64]) {
        if lines.is_empty() || !self.folds() {
            return;
        }
        let count = self.send(SCI_GETLINECOUNT, 0, 0).max(0) as u64;
        for &line in lines.iter().take(MAX_KEPT_FOLDS) {
            if line >= count {
                continue;
            }
            let line = line as uptr_t;
            if self.send(SCI_GETFOLDLEVEL, line, 0) & SC_FOLDLEVELHEADERFLAG != 0 {
                // A fold inside one contracted already, which comes first, has
                // nothing left to hide, and going through its lines again would
                // cost the depth times the lines in a deeply nested file.
                if self.send(SCI_GETLINEVISIBLE, line, 0) == 0 {
                    self.send(SCI_SETFOLDEXPANDED, line, 0);
                } else {
                    self.send(SCI_FOLDLINE, line, SC_FOLDACTION_CONTRACT as sptr_t);
                }
            }
        }
    }

    /// Everything a swap to another document and back clears in the view:
    /// the position and the contracted folds. For a backend's temporary
    /// swap, which reads or writes another tab's document and comes back.
    #[must_use]
    pub fn save_view(&self) -> SavedView {
        SavedView {
            position: self.view_position(),
            folds: self.contracted_folds(),
            selection: self.whole_selection(),
            undo_step: self.undo_step(),
        }
    }

    /// [`SavedView`]'s `selection`, as it is now.
    fn whole_selection(&self) -> Vec<u8> {
        use codepp_scintilla_sys::SCI_GETSELECTIONSERIALIZED;
        let len = self.send(SCI_GETSELECTIONSERIALIZED, 0, 0).max(0) as usize;
        // One more, zeroed: the NUL Scintilla does not write.
        let mut text = vec![0u8; len + 1];
        self.send(SCI_GETSELECTIONSERIALIZED, 0, text.as_mut_ptr() as sptr_t);
        text
    }

    /// Put back what [`Self::save_view`] read, once the view shows the same
    /// document again: the folds, then the position, then the selection
    /// where it is more than the position holds. Without that last step a
    /// save in the background turned a rectangle into the one range from
    /// its anchor to its caret, unselected text included. Not where the
    /// document was edited meanwhile: Scintilla takes the selection as it
    /// is, and an end could come to lie inside a character.
    pub fn restore_view(&self, saved: &SavedView) {
        self.apply_folds(&saved.folds);
        self.set_view_position(saved.position);
        if !saved.selection.is_empty()
            // Without a history an edit moves no step.
            && self.send(codepp_scintilla_sys::SCI_GETUNDOCOLLECTION, 0, 0) != 0
            && self.undo_step() == saved.undo_step
            && self.whole_selection() != saved.selection
        {
            self.send(
                codepp_scintilla_sys::SCI_SETSELECTIONSERIALIZED,
                0,
                saved.selection.as_ptr() as sptr_t,
            );
        }
    }

    /// `pos` moved back to the nearest character boundary in the document
    /// the view shows, and clamped to its end. A kept or saved position is a
    /// byte offset into text that may have changed since (a reload, a file
    /// edited between sessions), and neither `SCI_SETSEL` nor `SCI_GOTOPOS`
    /// moves a position out of a character: they clamp it into the document
    /// and no more (`Editor::SetSelection`, `Editor::SetEmptySelection`). A
    /// caret left inside a UTF-8 sequence, or between the CR and LF of a
    /// line end, would have the next keystroke split it.
    ///
    /// Only UTF-8 documents are walked, which every document Code++ creates
    /// is; in any other code page the position is only clamped.
    #[must_use]
    pub fn char_boundary_at_or_before(&self, pos: u64) -> u64 {
        let len = self.send(SCI_GETLENGTH, 0, 0).max(0) as u64;
        let mut pos = pos.min(len);
        if pos == 0 || pos == len || self.send(SCI_GETCODEPAGE, 0, 0) != SC_CP_UTF8 as sptr_t {
            return pos;
        }
        // At most three continuation bytes follow a UTF-8 lead byte.
        for _ in 0..3 {
            if pos == 0 || self.char_at(pos) & 0xC0 != 0x80 {
                break;
            }
            pos -= 1;
        }
        if pos > 0 && self.char_at(pos) == b'\n' && self.char_at(pos - 1) == b'\r' {
            pos -= 1;
        }
        pos
    }

    /// Return the byte at document position `pos`, or `0` if `pos`
    /// is past the end. Used by the brace-match dispatch to detect
    /// whether the caret sits at (or immediately after) a bracket.
    #[must_use]
    pub fn char_at(&self, pos: u64) -> u8 {
        (self.send(SCI_GETCHARAT, pos as uptr_t, 0) & 0xFF) as u8
    }

    /// Return the position of the bracket paired with the one at
    /// `pos`, or `-1` ([`codepp_scintilla_sys::INVALID_POSITION`]) if
    /// there is no match. Scintilla returns `Sci_Position` /
    /// `sptr_t` — signed — because `-1` is the "unmatched" sentinel.
    /// Caller supplies the position of a bracket byte; behaviour is
    /// undefined (returns `-1`) if `pos` is not on a bracket.
    #[must_use]
    pub fn brace_match(&self, pos: u64) -> i64 {
        self.send(SCI_BRACEMATCH, pos as uptr_t, 0) as i64
    }

    /// Highlight the two positions `pos_a` and `pos_b` in
    /// `STYLE_BRACELIGHT` — the matched-brace-pair visual. Passing
    /// `-1` for either clears the highlight; passing `-1` for both
    /// clears any previously-highlighted pair.
    pub fn brace_highlight(&self, pos_a: i64, pos_b: i64) {
        self.send(SCI_BRACEHIGHLIGHT, pos_a as uptr_t, pos_b as sptr_t);
    }

    /// Highlight `pos` in `STYLE_BRACEBAD` — the unmatched-bracket
    /// visual. Passing `-1` clears the highlight. Only one position
    /// at a time; the "bad" highlight is per-caret, not per-pair.
    pub fn brace_bad_light(&self, pos: i64) {
        self.send(SCI_BRACEBADLIGHT, pos as uptr_t, 0);
    }

    /// Set Scintilla's built-in change-history tracking on the
    /// **currently bound** document. `flags` is a bitmask of
    /// `SC_CHANGE_HISTORY_*` values (`ENABLED | MARKERS` is the
    /// pair Code++'s change-history strip uses; 0 turns tracking off
    /// and drops what the document had tracked). Per-document
    /// setting — must be re-applied after every
    /// `SCI_CREATEDOCUMENT`. Once enabled, Scintilla tracks each line's
    /// state against the save point, and the view draws it with the
    /// `SC_MARKNUM_HISTORY_*` markers ([`CHANGE_HISTORY_MARKERS`]).
    pub fn set_change_history(&self, flags: u32) {
        self.send(SCI_SETCHANGEHISTORY, flags as uptr_t, 0);
    }

    /// Enable Scintilla's change-history tracking on the **currently
    /// bound** document (`ENABLED | MARKERS`). Per-document setting: every
    /// fresh `SCI_CREATEDOCUMENT` starts with history off, so this must be
    /// called on each new document after binding it. Margin configuration
    /// lives on the view — see [`Self::configure_change_history_margin`].
    ///
    /// Scintilla starts tracking only on a document with nothing to undo
    /// (`CellBuffer::ChangeHistorySet`), and ignores the request otherwise.
    pub fn enable_change_history(&self) {
        self.set_change_history(SC_CHANGE_HISTORY_ENABLED | SC_CHANGE_HISTORY_MARKERS);
    }

    /// Forget every change the bound document has tracked, and track from
    /// its text as it is now: no line is marked afterwards. The document
    /// must have nothing to undo, or Scintilla does not start tracking
    /// again (see [`Self::enable_change_history`]).
    pub fn reset_change_history(&self) {
        self.set_change_history(0);
        self.enable_change_history();
    }

    /// Put a file's text into the bound document as its loaded state:
    /// nothing to undo, at the save point, and with no line marked in the
    /// change-history strip. Every backend's `set_buffer_text` is this plus
    /// its caret.
    ///
    /// The change history is reset because `SCI_SETTEXT` is an edit like
    /// any other to Scintilla: it marks every line modified, and the save
    /// point then turns them all saved, which the strip would draw green
    /// down a file nobody has touched. `SCI_EMPTYUNDOBUFFER` drops the undo
    /// steps and leaves the change history as it is, so a reload would also
    /// keep the marks of edits the reload has just discarded. The reset
    /// comes after it, since tracking starts only with nothing to undo.
    ///
    /// None of it is an edit anybody made, so it runs as the host's own
    /// bookkeeping ([`HostPlumbing`]): no plugin is told of the
    /// `SCN_MODIFIED` and `SCN_SAVEPOINTREACHED` it raises, as none is in
    /// Notepad++, which loads a file into a view of its own.
    pub fn set_loaded_text(&self, text: &str) {
        let _plumbing = HostPlumbing::enter();
        // `SCI_SETTEXT` reads a NUL-terminated string; the buffer outlives
        // the synchronous call.
        let mut bytes = Vec::with_capacity(text.len() + 1);
        bytes.extend_from_slice(text.as_bytes());
        bytes.push(0);
        self.send(SCI_SETTEXT, 0, bytes.as_ptr() as sptr_t);
        self.send(SCI_EMPTYUNDOBUFFER, 0, 0);
        self.reset_change_history();
        self.send(SCI_SETSAVEPOINT, 0, 0);
    }

    /// Take over what the View menu sets on `main` and Notepad++ sets on
    /// both of its views: word wrap, white space, line endings and indent
    /// guides. For the second view as it is made, and for the other view
    /// whenever one of them changes. The zoom is each view's own (measured: zooming the
    /// main view leaves Notepad++'s second one alone).
    pub fn mirror_view_settings(&self, main: &Self) {
        use codepp_scintilla_sys::{
            SCI_GETINDENTATIONGUIDES, SCI_GETVIEWEOL, SCI_GETVIEWWS, SCI_GETWRAPMODE,
            SCI_SETINDENTATIONGUIDES, SCI_SETVIEWEOL, SCI_SETVIEWWS, SCI_SETWRAPMODE,
        };
        for (get, set) in [
            (SCI_GETWRAPMODE, SCI_SETWRAPMODE),
            (SCI_GETVIEWWS, SCI_SETVIEWWS),
            (SCI_GETVIEWEOL, SCI_SETVIEWEOL),
            (SCI_GETINDENTATIONGUIDES, SCI_SETINDENTATIONGUIDES),
        ] {
            self.send(set, main.send(get, 0, 0).cast_unsigned(), 0);
        }
    }

    /// Let the user and plugins work at several carets at once, as in
    /// Notepad++: Ctrl+click adds one, and typing, a paste and a
    /// completion go to each. Scintilla keeps all of it off until asked,
    /// and folds the selections into one at the next key.
    pub fn enable_multiple_carets(&self) {
        self.send(codepp_scintilla_sys::SCI_SETMULTIPLESELECTION, 1, 0);
        self.send(codepp_scintilla_sys::SCI_SETADDITIONALSELECTIONTYPING, 1, 0);
        self.send(
            codepp_scintilla_sys::SCI_SETMULTIPASTE,
            codepp_scintilla_sys::SC_MULTIPASTE_EACH,
            0,
        );
        self.send(
            codepp_scintilla_sys::SCI_AUTOCSETMULTI,
            codepp_scintilla_sys::SC_MULTIAUTOC_EACH,
            0,
        );
    }

    /// Have an undo select again what was selected before the edit, and a
    /// redo put the caret where the edit left it, each at the scroll of
    /// then, as in Notepad++. The view keeps them for each undo step of
    /// each document it shows, so they outlast a tab switch, and only the
    /// view an undo is asked of puts them back (`CORE_PATCHES` in
    /// `scintilla-sys`' `build.rs`).
    pub fn keep_selections_with_undo(&self) {
        use codepp_scintilla_sys as sys;
        self.send(
            sys::SCI_SETUNDOSELECTIONHISTORY,
            sys::SC_UNDO_SELECTION_HISTORY_ENABLED | sys::SC_UNDO_SELECTION_HISTORY_SCROLL,
            0,
        );
    }

    /// Drop what [`Self::keep_selections_with_undo`] kept of the document
    /// the view shows, so that an undo there puts the caret at the change.
    /// For the host's own edit of a document it shows only to edit it: the
    /// view has no selection of the user's in it then, and would keep the
    /// start of the text for one.
    pub fn forget_kept_selections(&self) {
        use codepp_scintilla_sys as sys;
        let kept = self.send(sys::SCI_GETUNDOSELECTIONHISTORY, 0, 0);
        // Switching it off is what drops them, for this document alone.
        self.send(sys::SCI_SETUNDOSELECTIONHISTORY, 0, 0);
        self.send(sys::SCI_SETUNDOSELECTIONHISTORY, kept.cast_unsigned(), 0);
    }

    /// How many edits the document's undo history has done.
    fn undo_step(&self) -> sptr_t {
        self.send(codepp_scintilla_sys::SCI_GETUNDOCURRENT, 0, 0)
    }

    /// Run `edit` on a document the host shows only for that, and
    /// [`Self::forget_kept_selections`] if it changed the text.
    pub fn edit_unseen<R>(&self, edit: impl FnOnce() -> R) -> R {
        let before = self.undo_step();
        let out = edit();
        if self.undo_step() != before {
            self.forget_kept_selections();
        }
        out
    }

    /// Configure the change-history margin — the thin coloured strip that
    /// shows each line's state against the file on disk, as Notepad++'s
    /// does: changed and not saved, changed and saved, and the two states
    /// an undo past a save leaves ([`CHANGE_HISTORY_MARKERS`]). Sets the
    /// margin's type, mask and width, and each marker's symbol and colour.
    /// View-level state, so one call survives every `SCI_SETDOCPOINTER`
    /// cycle the tab strip drives; per-document *enablement* is
    /// [`Self::enable_change_history`].
    ///
    /// Shared by every backend, colours included, so the strip looks and
    /// behaves identically on all three.
    ///
    /// Two details the mask carries:
    ///
    /// * Scintilla's default mask for margin 1 is `~SC_MASK_FOLDERS`, which
    ///   *includes* the history-marker family (21-24). With
    ///   `SC_CHANGE_HISTORY_MARKERS` on, every margin whose mask matches
    ///   renders it — so without cleanup the strip would also paint in
    ///   margin 1 at margin 1's width. Margins 1-3 are therefore
    ///   defensively cleared.
    /// * A marker no margin's mask holds is drawn as the line's
    ///   *background* instead, so all four markers must be in this
    ///   margin's mask. One left out would tint whole lines of text.
    ///
    /// A line can be in several states at once, part of it saved and part
    /// changed since. Scintilla draws a line's markers in ascending number,
    /// and each fills the strip, so the highest wins: a line with any
    /// unsaved change shows as unsaved.
    pub fn configure_change_history_margin(&self, margin: u32, width_px: i32) {
        for unused in 1..=3u32 {
            self.set_margin_mask(unused, 0);
            self.set_margin_width(unused, 0);
        }
        self.set_margin_type(margin, SC_MARGIN_SYMBOL);
        let mut mask = 0;
        for (marker, colour) in CHANGE_HISTORY_MARKERS {
            self.marker_define(marker, SC_MARK_FULLRECT);
            self.marker_set_back(marker, colour);
            mask |= 1 << marker;
        }
        self.set_margin_mask(margin, mask);
        self.set_margin_width(margin, width_px);
    }

    /// Turn `margin` into Scintilla's built-in line-number margin
    /// (`SC_MARGIN_NUMBER`, which auto-renders `STYLE_LINENUMBER`-styled
    /// numbers with no per-line population) and size it for the numbers the
    /// view shows. Idempotent and cheap — `theme::apply_line_number_margin`
    /// re-runs it after every `SCI_STYLECLEARALL`, which is also every
    /// change of font.
    pub fn enable_line_number_margin(&self, margin: u32) {
        self.set_margin_type(margin, SC_MARGIN_NUMBER);
        self.update_line_number_width(margin);
    }

    /// Size the line-number margin for the largest line number the view
    /// shows now, measured with `SCI_TEXTWIDTH` in the line numbers' own
    /// style, so it follows the font, the zoom and the DPI.
    ///
    /// The margin is as wide as the numbers on screen need, whatever the
    /// document's length, and never narrower than
    /// [`LINE_NUMBER_MARGIN_MIN_DIGITS`] digits: three digits until line
    /// 1000 comes into view, four from there. It measures every time, so call
    /// it where the font may have changed, and
    /// [`Self::fit_line_number_width`] from the view's `SCN_PAINTED`, which
    /// measures only when the digits or the zoom have changed.
    pub fn update_line_number_width(&self, margin: u32) {
        let fit = NumberMarginFit::fresh(
            self.shown_line_number_digits(),
            self.send(SCI_GETZOOM, 0, 0),
        );
        self.size_line_number_margin(margin, fit);
    }

    /// Keep the line-number margin as wide as the numbers on screen need.
    /// Call it from the view's `SCN_PAINTED`: a paint follows everything
    /// that changes which numbers show, or how wide they are — a scroll, an
    /// edit, a fold, a resize of the view, a zoom — so this needs no hook of
    /// its own for any of them. A margin that changes is painted again.
    ///
    /// A paint where nothing changed costs five direct calls and no
    /// measurement. A narrower margin is not given where it would only be
    /// undone by the next paint, which wrapping and the horizontal scroll
    /// bar can each cause (`NumberMarginFit::after`).
    pub fn fit_line_number_width(&self, margin: u32) {
        let Some(sized) = self.number_margin_fit() else {
            self.update_line_number_width(margin);
            return;
        };
        let digits = self.shown_line_number_digits();
        let zoom = self.send(SCI_GETZOOM, 0, 0);
        if digits == sized.digits && zoom == sized.zoom {
            return;
        }
        if let Some(fit) = sized.after(digits, zoom, self.number_margin_at()) {
            self.size_line_number_margin(margin, fit);
        }
    }

    /// Give the line-number margin room for `fit.digits` digits, and
    /// remember what it was sized for.
    fn size_line_number_margin(&self, margin: u32, fit: NumberMarginFit) {
        // As many nines as the number has digits, and a NUL. Digits are as
        // wide as one another in nearly every font.
        let mut sample = vec![b'9'; fit.digits as usize];
        sample.push(0);
        let width = self
            .send(
                SCI_TEXTWIDTH,
                STYLE_LINENUMBER as uptr_t,
                sample.as_ptr() as sptr_t,
            )
            .saturating_add(LINE_NUMBER_MARGIN_PAD);
        // Remembered before the width is set, so that a paint the new width
        // causes finds what the margin is sized for now, however soon it
        // comes.
        let key = self.view_key();
        NUMBER_MARGIN_FITS.with(|fits| {
            let mut fits = fits.borrow_mut();
            fits.retain(|(view, _)| *view != key);
            fits.push((key, fit));
        });
        self.set_margin_width(margin, i32::try_from(width).unwrap_or(0));
    }

    /// What this view's line-number margin was last sized for, if it was.
    fn number_margin_fit(&self) -> Option<NumberMarginFit> {
        let key = self.view_key();
        NUMBER_MARGIN_FITS.with(|fits| {
            fits.borrow()
                .iter()
                .find(|(view, _)| *view == key)
                .map(|(_, fit)| *fit)
        })
    }

    /// The digits the line-number margin is to have room for: those of the
    /// largest line number the view shows, and at least
    /// [`LINE_NUMBER_MARGIN_MIN_DIGITS`]. The largest number is that of the
    /// line at the view's bottom edge, which may be cut off there, or of the
    /// document's last line where the document ends above it.
    fn shown_line_number_digits(&self) -> u32 {
        let first = self.send(SCI_GETFIRSTVISIBLELINE, 0, 0).max(0);
        let on_screen = self.send(SCI_LINESONSCREEN, 0, 0).max(0);
        // Past the last display line this answers a line the document does
        // not have, so the line count bounds it.
        let bottom = self.send(
            SCI_DOCLINEFROMVISIBLE,
            first.saturating_add(on_screen) as uptr_t,
            0,
        );
        let lines = self.send(SCI_GETLINECOUNT, 0, 0).max(1);
        let number = bottom.saturating_add(1).clamp(1, lines);
        line_number_digits(number as u64).max(LINE_NUMBER_MARGIN_MIN_DIGITS)
    }

    /// Where the view stands now, for [`NumberMarginFit::after`].
    fn number_margin_at(&self) -> NumberMarginAt {
        let first = self.send(SCI_GETFIRSTVISIBLELINE, 0, 0).max(0);
        NumberMarginAt {
            top: self.send(SCI_DOCLINEFROMVISIBLE, first as uptr_t, 0),
            lines: self.send(SCI_GETLINECOUNT, 0, 0),
            wraps: self.send(SCI_GETWRAPMODE, 0, 0) != SC_WRAP_NONE as sptr_t,
        }
    }

    /// Reset every style index to the current `STYLE_DEFAULT`. The
    /// idiomatic sequence after switching lexers is:
    ///
    /// 1. configure `STYLE_DEFAULT` (font, size, default colours),
    /// 2. call `style_clear_all` so every other style inherits it,
    /// 3. apply per-style overrides (comment colour, keyword colour, …).
    ///
    /// Without (2), the previous lexer's per-style colours bleed
    /// through into the new lexer's style indices.
    pub fn style_clear_all(&self) {
        self.send(SCI_STYLECLEARALL, 0, 0);
    }

    // --- Search / replace -------------------------------------------------

    /// Install the SCFIND_* flag bitset on the view's sticky
    /// search state. Used by `SCI_SEARCHINTARGET`, which (unlike
    /// `SCI_SEARCHNEXT/PREV`) reads flags from sticky state rather
    /// than from `wparam`. `search_next` / `search_prev` take
    /// flags directly so this is only needed before a Replace All
    /// loop.
    pub fn set_search_flags(&self, flags: u32) {
        self.send(SCI_SETSEARCHFLAGS, flags as uptr_t, 0);
    }

    /// Anchor the search position at the current selection start.
    /// Pair with `search_next`/`search_prev` so the search walks
    /// forward/backward from the user's caret rather than from
    /// document-start. Without an anchor, repeat-search would
    /// re-find the just-found match.
    pub fn search_anchor(&self) {
        self.send(SCI_SEARCHANCHOR, 0, 0);
    }

    /// Search forward from the anchor for `needle` under the
    /// supplied SCFIND_* `flags`. Scintilla reads flags from
    /// `wparam` for `SCI_SEARCHNEXT` (verified against
    /// `Editor.cxx::SearchText`), so passing them here keeps the
    /// helper self-contained — no hidden dependency on a previous
    /// `set_search_flags` call. Returns the byte offset of the
    /// match, or `-1` on miss. On a hit, Scintilla moves the
    /// selection to the match, which doubles as the new anchor for
    /// the next `search_next` so Find Next walks through the
    /// buffer.
    #[must_use]
    pub fn search_next(&self, needle: &str, flags: u32) -> isize {
        let mut buf = Vec::with_capacity(needle.len() + 1);
        buf.extend_from_slice(needle.as_bytes());
        buf.push(0);
        self.send(SCI_SEARCHNEXT, flags as uptr_t, buf.as_ptr() as sptr_t)
    }

    /// Search backward from the anchor for `needle`. Same flags
    /// + return shape as [`Self::search_next`].
    #[must_use]
    pub fn search_prev(&self, needle: &str, flags: u32) -> isize {
        let mut buf = Vec::with_capacity(needle.len() + 1);
        buf.extend_from_slice(needle.as_bytes());
        buf.push(0);
        self.send(SCI_SEARCHPREV, flags as uptr_t, buf.as_ptr() as sptr_t)
    }

    /// Set the byte range (`[start, end)`) Replace All iterates
    /// over and `search_in_target` searches within. Used for
    /// Replace-All-in-Selection (range = current selection) and
    /// for Replace-All-in-Document (range = `[0, length)`).
    pub fn set_target_range(&self, start: u64, end: u64) {
        self.send(SCI_SETTARGETRANGE, start as uptr_t, end as sptr_t);
    }

    /// Search for `needle` (NUL-terminated UTF-8) within the
    /// current target range. On a hit, Scintilla narrows the
    /// target to the match's byte range so a subsequent
    /// `replace_target` substitutes only the match. Returns the
    /// byte offset of the match, or `-1` on miss.
    #[must_use]
    pub fn search_in_target(&self, needle: &str) -> isize {
        // SCI_SEARCHINTARGET takes the length in wparam and a
        // *non-NUL-terminated* pointer in lparam — but a
        // NUL-terminator is harmless (Scintilla reads `wparam`
        // bytes only) and writing it keeps this helper symmetrical
        // with `search_next`. The buffer is dropped after `send`
        // returns, which is fine because Scintilla copies into its
        // internal state synchronously.
        let mut buf = Vec::with_capacity(needle.len() + 1);
        buf.extend_from_slice(needle.as_bytes());
        buf.push(0);
        self.send(
            SCI_SEARCHINTARGET,
            needle.len() as uptr_t,
            buf.as_ptr() as sptr_t,
        )
    }

    /// Replace the current target range with `replacement`, expanding
    /// regex group references (`$1`..`$9` under `SCFIND_CXX11REGEX`)
    /// against the last regex match when `regex` is set.
    ///
    /// `regex` must match the flag the preceding `search_in_target`
    /// used: `SCI_REPLACETARGETRE` only has a meaningful last-match to
    /// reference after a regex search, and running it after a literal
    /// search would expand `$1` against stale or absent group state.
    /// Callers therefore pass the same regex bit they searched with.
    ///
    /// After the replace, the target range is reset to point at the
    /// inserted text so the next `search_in_target` resumes just past
    /// the substitution. Returns the byte length of the replacement.
    #[must_use]
    pub fn replace_target_with(&self, replacement: &str, regex: bool) -> isize {
        debug_assert!(
            replacement.len() != usize::MAX,
            "replacement length must not equal usize::MAX",
        );
        let msg = if regex {
            SCI_REPLACETARGETRE
        } else {
            SCI_REPLACETARGET
        };
        self.send(
            msg,
            replacement.len() as uptr_t,
            replacement.as_ptr() as sptr_t,
        )
    }

    /// Literal replacement — [`Self::replace_target_with`] with
    /// `regex = false`. Kept for the callers that never search by
    /// regex.
    #[must_use]
    pub fn replace_target(&self, replacement: &str) -> isize {
        // Scintilla's `ViewFromParams(lParam, wParam)` treats
        // `wParam == usize::MAX` as a sentinel meaning "use strlen
        // on the buffer". `replacement.as_ptr()` is not
        // NUL-terminated (it's a `&str`), so the strlen branch
        // would read past the slice. A `&str` with `usize::MAX`
        // bytes is unallocatable on any 64-bit Rust process, so
        // this is a theoretical assert rather than a practical
        // guard — debug-only is enough.
        debug_assert!(
            replacement.len() != usize::MAX,
            "replacement length must not equal usize::MAX",
        );
        self.send(
            SCI_REPLACETARGET,
            replacement.len() as uptr_t,
            replacement.as_ptr() as sptr_t,
        )
    }

    /// Read the byte offset of the current target's start. After a
    /// `search_in_target` hit, this equals the match's start.
    #[must_use]
    pub fn target_start(&self) -> u64 {
        self.send(SCI_GETTARGETSTART, 0, 0).max(0) as u64
    }

    /// Read the byte offset of the current target's end. After a
    /// `search_in_target` hit, this equals the match's end.
    #[must_use]
    pub fn target_end(&self) -> u64 {
        self.send(SCI_GETTARGETEND, 0, 0).max(0) as u64
    }
}

/// A new lexer from Lexilla, as the `ILexer5*` `SCI_SETILEXER` takes, or
/// `None` for a name Lexilla does not know. The Scintilla it is set on
/// releases it; one that is set on none is never released.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[must_use]
pub fn create_lexer(name: &str) -> Option<core::ptr::NonNull<core::ffi::c_void>> {
    // `CreateLexer` takes a NUL-terminated `char*`. A buffer on the stack
    // does: every lexer name in Lexilla 5.x is shorter than 32 bytes.
    let mut buf = [0u8; 64];
    let bytes = name.as_bytes();
    if bytes.len() >= buf.len() {
        return None;
    }
    buf[..bytes.len()].copy_from_slice(bytes);
    // SAFETY: `buf` is NUL-terminated (zeroed, and at least the last byte
    // left so). `CreateLexer` only reads it, and returns a new `ILexer5*`
    // or NULL.
    let ilexer = unsafe { CreateLexer(buf.as_ptr().cast::<core::ffi::c_char>()) };
    core::ptr::NonNull::new(ilexer.cast())
}

/// What the line-number margin is wider than the numbers it shows, in
/// Scintilla's units: pixels on Windows and Linux, points on macOS. Scintilla
/// draws a number to end 3 short of the margin's right edge; the rest is the
/// gap on its left. The same at every font size, so a large font does not
/// widen the margin by more than its digits.
const LINE_NUMBER_MARGIN_PAD: sptr_t = 8;

/// The fewest digits the line-number margin has room for, as in Notepad++
/// (measured in 8.9.8.1). With it the text does not move sideways until line
/// 1000 comes into view, where without it the margin would widen at lines 10
/// and 100 as well.
const LINE_NUMBER_MARGIN_MIN_DIGITS: u32 = 3;

/// Decimal digit count of `n`, floored at 1. The line-number margin is
/// sized for this many digits of the largest line number on screen, or
/// [`LINE_NUMBER_MARGIN_MIN_DIGITS`] if that is more
/// ([`EditorHandle::fit_line_number_width`]).
#[must_use]
pub fn line_number_digits(n: u64) -> u32 {
    let mut digits: u32 = 1;
    let mut m = n.max(1);
    while m >= 10 {
        digits += 1;
        m /= 10;
    }
    digits
}

/// Scintilla's `SC_EOL_*` mode for a buffer's line ending: what
/// `SCI_SETEOLMODE` takes, so that Enter inserts it, and what
/// `SCI_CONVERTEOLS` converts to. A buffer whose file ends its lines in
/// more than one way takes the first of them, as Notepad++ does
/// ([`Eol::Mixed`]). Every backend maps through here, so the three
/// cannot disagree on it.
#[must_use]
pub const fn sc_eol_mode(eol: Eol) -> usize {
    match eol.ending() {
        Ending::CrLf => SC_EOL_CRLF,
        Ending::Cr => SC_EOL_CR,
        Ending::Lf => SC_EOL_LF,
    }
}

/// Which text at the caret [`EditorHandle::cursor_text`] reads: one for
/// each Notepad++ message that asks for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorText {
    /// The selection, or the word around the caret (`NPPM_GETCURRENTWORD`).
    Word,
    /// The caret's line (`NPPM_GETCURRENTLINESTR`).
    Line,
    /// The file name around the caret (`NPPM_GETFILENAMEATCURSOR`).
    FileName,
}

/// The most UTF-16 units [`EditorHandle::cursor_text`] answers: one less
/// than the 2048 units Notepad++ copies the text into (its
/// `CURRENTWORD_MAXLENGTH`, read from its source). Measured against
/// 8.9.8.1: a selection of 3000 letters answers 2047 of them.
pub const CURSOR_TEXT_MAX_UNITS: usize = 2047;

/// The longest line, in bytes with its line end, that
/// [`EditorHandle::cursor_text`] reads. Notepad++ reads a line into the
/// same 2048-unit buffer and answers a line of 2048 bytes or more as
/// empty (measured: 2047 bytes are read, 2046 and a CRLF are not).
pub const CURSOR_LINE_MAX_BYTES: usize = 2047;

/// How much of a selection's start is read to answer it: a UTF-16 unit
/// takes at most three bytes of UTF-8, so this holds
/// [`CURSOR_TEXT_MAX_UNITS`] units even after the read stops at a
/// character boundary up to three bytes short of it. The step back is
/// `char_boundary_at_or_before`'s, which also steps from between a CR and
/// its LF to before the CR; the two never add up, since a CR and an LF are
/// one byte each and neither is part of a longer character.
const SELECTION_READ_BYTES: usize = (CURSOR_TEXT_MAX_UNITS + 1) * 3;

/// Bytes of the document as a cursor-text answer: decoded as UTF-8, cut at
/// the first NUL, where the C string Notepad++ makes of them ends, and to
/// [`CURSOR_TEXT_MAX_UNITS`] UTF-16 units between characters.
fn cursor_answer(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let text = text.split('\0').next().unwrap_or_default();
    let mut units = 0;
    for (at, c) in text.char_indices() {
        units += c.len_utf16();
        if units > CURSOR_TEXT_MAX_UNITS {
            return text[..at].to_owned();
        }
    }
    text.to_owned()
}

/// The characters that end a file name on its left, as Notepad++ scans
/// for one around the caret.
const FILE_NAME_LEFT_ENDS: &[char] = &[' ', '\t', '[', '(', '"', '<', '>'];
/// The characters that end a file name on its right. A `:` is one, so with
/// the caret on a drive letter the scan stops at its colon; that is
/// Notepad++'s scan.
const FILE_NAME_RIGHT_ENDS: &[char] = &[
    ' ', '\t', ':', '(', ')', '[', ']', '<', '>', '"', '\r', '\n',
];

/// The file name `NPPM_GETFILENAMEATCURSOR` reads around byte offset
/// `caret` of `line`, by Notepad++'s scan (measured against 8.9.8.1): back
/// from the character at the caret to just after one of
/// `" \t[(\"<>"`, and forward from it to just before one of
/// `" \t:()[]<>\"\r\n"` or the end of the line. `None` when the
/// character at the caret ends a name on its left, which ends it on its
/// right too: Notepad++ then copies nothing and keeps the word it read
/// first. An empty line, which is how a line too long to read arrives,
/// gives `Some("")`. A caret past the end of `line` reads as at its end,
/// and one inside a character as at its start.
///
/// The scan starts at the character at the caret, and the caret it is
/// given is where the word's selection left it: at the word's end. So in
/// `foo.txt bar`, with the caret anywhere in `txt`, it starts on the space,
/// finds nothing, and the word `txt` is the answer, as it is in Notepad++.
#[must_use]
pub fn file_name_around(line: &str, caret: usize) -> Option<&str> {
    let caret = line.floor_char_boundary(caret);
    let at = |i: usize| line[i..].chars().next();
    let ends_left = |i: usize| at(i).is_some_and(|c| FILE_NAME_LEFT_ENDS.contains(&c));
    let mut start = caret;
    while start > 0 && !ends_left(start) {
        start = line.floor_char_boundary(start - 1);
    }
    if ends_left(start) {
        // Every left end is ASCII, one byte.
        start += 1;
    }
    let mut end = caret;
    while let Some(c) = at(end) {
        if FILE_NAME_RIGHT_ENDS.contains(&c) {
            break;
        }
        end += c.len_utf8();
    }
    (start <= end).then(|| &line[start..end])
}

#[cfg(test)]
mod tests {
    use super::{
        cursor_answer, file_name_around, line_number_digits, sc_eol_mode, NumberMarginAt,
        NumberMarginFit, CURSOR_TEXT_MAX_UNITS,
    };
    use codepp_core::{Ending, Eol};
    use codepp_scintilla_sys::{sptr_t, SC_EOL_CR, SC_EOL_CRLF, SC_EOL_LF};

    #[test]
    fn a_mixed_buffer_takes_the_scintilla_mode_of_its_first_ending() {
        assert_eq!(sc_eol_mode(Eol::Lf), SC_EOL_LF);
        assert_eq!(sc_eol_mode(Eol::CrLf), SC_EOL_CRLF);
        assert_eq!(sc_eol_mode(Eol::Cr), SC_EOL_CR);
        assert_eq!(sc_eol_mode(Eol::Mixed(Ending::Lf)), SC_EOL_LF);
        assert_eq!(sc_eol_mode(Eol::Mixed(Ending::CrLf)), SC_EOL_CRLF);
        assert_eq!(sc_eol_mode(Eol::Mixed(Ending::Cr)), SC_EOL_CR);
    }

    #[test]
    fn the_file_name_scan_reads_around_the_caret() {
        // What Notepad++ 8.9.8.1 answered through a probe plugin.
        let line = "open C:\\dir\\file.txt now";
        // In "file", and in "dir": a colon ends a name on its right only.
        assert_eq!(file_name_around(line, 13), Some("C:\\dir\\file.txt"));
        assert_eq!(file_name_around(line, 9), Some("C:\\dir\\file.txt"));
        // Before the space after "foo.txt": nothing, so the word stays.
        assert_eq!(file_name_around("foo.txt bar", 7), None);
        assert_eq!(file_name_around("x(foo.txt)y", 4), Some("foo.txt"));
        // In "ex" of a URL, the whole URL.
        assert_eq!(
            file_name_around("go https://ex.com/a?b=c#d end", 11),
            Some("https://ex.com/a?b=c#d")
        );
        // The rest follow from the scan and were not measured. On the
        // drive letter, the colon ends the name.
        assert_eq!(file_name_around(line, 5), Some("C"));
        // At the start and end of the line.
        assert_eq!(file_name_around("a.txt", 0), Some("a.txt"));
        assert_eq!(file_name_around("a.txt", 5), Some("a.txt"));
        assert_eq!(file_name_around("a.txt\r\n", 5), Some("a.txt"));
        assert_eq!(file_name_around("", 0), Some(""));
        // A caret past the end reads as at the end.
        assert_eq!(file_name_around("a.txt", 99), Some("a.txt"));
    }

    #[test]
    fn the_file_name_scan_stops_where_notepad_plus_plus_does() {
        // The sweep the probe made: each delimiter between "a" and "b",
        // the caret on "b". Space, tab, quote, '(', '<', '>' and '[' end
        // the name on both sides; ')', ':' and ']' only on its right.
        for d in [' ', '\t', '"', '(', '<', '>', '['] {
            let line = format!("a{d}b");
            assert_eq!(file_name_around(&line, 2), Some("b"), "{d:?}");
            assert_eq!(file_name_around(&line, 0), Some("a"), "{d:?}");
        }
        for d in [')', ':', ']'] {
            let line = format!("a{d}b");
            assert_eq!(file_name_around(&line, 2), Some(&line[..]), "{d:?}");
            assert_eq!(file_name_around(&line, 0), Some("a"), "{d:?}");
        }
        // A caret on a right-only end with a left end before it: an empty
        // name, which follows from the scan and was not measured.
        assert_eq!(file_name_around("a :b", 2), Some(""));
    }

    #[test]
    fn the_file_name_scan_reads_from_the_caret_past_wide_text() {
        // Notepad++ indexes the line with the caret's byte offset, and
        // here answers "b"; the caret is before "a".
        let line = "éééééé a.txt b";
        assert_eq!(file_name_around(line, 13), Some("a.txt"));
        // A caret inside a character reads from that character.
        assert_eq!(file_name_around("éa", 1), Some("éa"));
    }

    #[test]
    fn a_cursor_answer_stops_at_a_nul_and_at_2047_units() {
        // The NUL cut is read from Notepad++'s source, not measured.
        assert_eq!(cursor_answer(b"ab\0cd"), "ab");
        assert_eq!(cursor_answer(b""), "");
        // Bytes that are not UTF-8 read as U+FFFD.
        assert_eq!(cursor_answer(b"a\xFFb"), "a\u{FFFD}b");
        // Measured: 3000 letters answer 2047.
        let long = "a".repeat(3000);
        assert_eq!(cursor_answer(long.as_bytes()).len(), CURSOR_TEXT_MAX_UNITS);
        // Cut between characters: 2046 letters, then "é" is the 2047th
        // unit and fits, and "b" does not (measured). A character outside
        // the BMP there needs two units, so the whole character is dropped
        // (Code++'s cut; not measured).
        let fits = format!("{}éb", "a".repeat(2046));
        assert_eq!(
            cursor_answer(fits.as_bytes()),
            format!("{}é", "a".repeat(2046))
        );
        let pair = format!("{}\u{1F600}", "a".repeat(2046));
        assert_eq!(cursor_answer(pair.as_bytes()), "a".repeat(2046));
        // 1400 CJK characters, 4200 bytes, are 1400 units and come whole.
        let wide = "中".repeat(1400);
        assert_eq!(cursor_answer(wide.as_bytes()), wide);
    }

    #[test]
    fn digit_count_boundaries() {
        assert_eq!(line_number_digits(0), 1, "empty doc still floors at 1");
        assert_eq!(line_number_digits(1), 1);
        assert_eq!(line_number_digits(9), 1);
        assert_eq!(line_number_digits(10), 2);
        assert_eq!(line_number_digits(99), 2);
        assert_eq!(line_number_digits(100), 3);
        assert_eq!(line_number_digits(999), 3);
        assert_eq!(line_number_digits(1000), 4);
        assert_eq!(line_number_digits(u64::from(u32::MAX)), 10);
    }

    /// A view standing with document line `top` at its top, in a document
    /// of 5000 lines that do not wrap.
    fn at(top: sptr_t) -> NumberMarginAt {
        NumberMarginAt {
            top,
            lines: 5000,
            wraps: false,
        }
    }

    #[test]
    fn a_margin_follows_the_digits_on_screen_both_ways() {
        let sized = NumberMarginFit::fresh(3, 0);
        // Nothing changed: the margin is left alone.
        assert_eq!(sized.after(3, 0, at(0)), None);
        // Line 1000 scrolls into view, and out again.
        let wider = sized.after(4, 0, at(970)).expect("a wider margin");
        assert_eq!(wider.digits, 4);
        let narrower = wider.after(3, 0, at(10)).expect("a narrower margin");
        assert_eq!(narrower.digits, 3);
        // And in again, further down. The view moved between the narrower
        // margin and this wider one, so nothing was undone in place, and
        // the margin is free to narrow here later, as when a fold above
        // line 1000 is contracted with the view where it is.
        let wider = narrower.after(4, 0, at(990)).expect("a wider margin");
        assert_eq!(wider.bounced_at, None);
        assert_eq!(wider.after(3, 0, at(990)).map(|fit| fit.digits), Some(3));
    }

    #[test]
    fn a_zoom_measures_the_margin_again_for_the_same_digits() {
        let sized = NumberMarginFit::fresh(2, 0);
        assert_eq!(
            sized.after(2, 3, at(0)),
            Some(NumberMarginFit::fresh(2, 3)),
            "the same digits are wider at another zoom"
        );
        // A zoom forgets where the margin bounced: the widths are new.
        let bounced = NumberMarginFit {
            bounced_at: Some(at(0)),
            ..sized
        };
        assert_eq!(
            bounced.after(1, 3, at(0)),
            Some(NumberMarginFit::fresh(1, 3))
        );
    }

    #[test]
    fn a_narrower_margin_undone_in_place_is_not_tried_there_again() {
        // The last number on screen can depend on the margin's own width:
        // 999 with the wide margin, 1000 with the narrow.
        let wide = NumberMarginFit::fresh(4, 0);
        let narrow = wide.after(3, 0, at(960)).expect("narrowed once");
        assert_eq!(narrow.narrowed_at, Some(at(960)));
        let wide = narrow.after(4, 0, at(960)).expect("widened back");
        assert_eq!(wide.bounced_at, Some(at(960)));
        assert_eq!(
            wide.after(3, 0, at(960)),
            None,
            "narrowing here again would repaint for ever"
        );
        // Once the view has moved, the margin narrows again.
        assert_eq!(wide.after(3, 0, at(961)).map(|fit| fit.digits), Some(3));
        // So it does once the line count has changed, or wrapping was
        // switched: either can take away what made the margin bounce.
        let edited = NumberMarginAt {
            lines: 4999,
            ..at(960)
        };
        assert_eq!(wide.after(3, 0, edited).map(|fit| fit.digits), Some(3));
        let wrapping = NumberMarginAt {
            wraps: true,
            ..at(960)
        };
        assert_eq!(wide.after(3, 0, wrapping).map(|fit| fit.digits), Some(3));
        // A wider margin is given wherever the view stands.
        assert_eq!(wide.after(5, 0, at(960)).map(|fit| fit.digits), Some(5));
    }

    #[test]
    fn a_bounce_is_remembered_across_a_visit_elsewhere() {
        // Narrowed at line 960, widened somewhere else, back at 960 and
        // widened there: only the last is a narrower margin undone in
        // place, and it is still found.
        let narrow = NumberMarginFit::fresh(4, 0)
            .after(3, 0, at(960))
            .expect("narrowed at 960");
        let elsewhere = narrow.after(4, 0, at(2000)).expect("widened elsewhere");
        assert_eq!(elsewhere.bounced_at, None);
        let back = elsewhere.after(3, 0, at(960)).expect("narrowed at 960");
        let bounced = back.after(4, 0, at(960)).expect("widened in place");
        assert_eq!(bounced.bounced_at, Some(at(960)));
        assert_eq!(bounced.after(3, 0, at(960)), None);
    }
}
