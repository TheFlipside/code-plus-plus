//! Window state and the `(&mut Shell, GtkUi)` split.
//!
//! # Why the split exists
//!
//! [`Shell::drain`] takes `&mut self` *and* `&mut impl UiPlatform`.
//! Since one struct owns both the `Shell` and the widgets the trait
//! methods touch, handing both out at once would alias `&mut self`.
//! [`GtkUiState::split`] resolves that the same way `ui_win32`'s
//! `WindowState::split` does: it hands back a `&mut Shell` borrow plus
//! a freshly-built, cheap `GtkUi` value. Building a new one per call is
//! deliberate and costs almost nothing — `EditorHandle` is `Copy` and
//! gtk-rs widgets are refcounted handles, so a clone is a refcount
//! bump, not a widget copy.
//!
//! # Why a thread-local
//!
//! Worker threads wake the UI through a closure that carries no data
//! (DESIGN.md §5.4), so the wake handler needs some way to find the
//! state once it is back on the main thread. Win32 stashes a pointer in
//! `GWLP_USERDATA` and recovers it in the window procedure; GTK has no
//! equivalent per-window slot that survives into a plain idle callback,
//! so the state lives in a main-thread `thread_local` instead. The
//! `Rc<RefCell<…>>` is never sent anywhere: [`install`] is called on
//! the main thread during startup, and [`with_state`] refuses to do
//! anything if called from any other thread.

use std::cell::RefCell;
use std::rc::Rc;

use codepp_editor::EditorHandle;
use codepp_shell::Shell;

use crate::menu::SelectMarkMode;
use crate::status::StatusBar;
use crate::tabs::TabStrip;

/// Everything the GTK backend owns for the lifetime of the window.
pub struct GtkUiState {
    /// The toplevel. Kept so `Shell`-driven operations can retitle it,
    /// and as the parent of the dialogs this backend shows.
    pub window: gtk::Window,
    /// The Scintilla widget, as adopted into gtk-rs.
    ///
    /// Its load-bearing job is to hold a `GObject` reference for the
    /// whole session. [`Self::editor`] carries raw pointers into the same
    /// widget, and nothing else in the program owns it once `run`'s local
    /// goes out of scope — so dropping this field would finalise the
    /// widget and leave `EditorHandle`'s `direct_ptr` dangling on the
    /// next keystroke. See the safety note on
    /// `EditorHandle::from_gtk_widget`. (It is also read for its
    /// allocated width in `clamp_horizontal_overscroll`, but that is
    /// incidental — the keep-alive is the reason it is a field.)
    ///
    /// **The keep-alive is the whole of how the backend satisfies that
    /// note.** `EditorHandle` is `Copy` with no lifetime, so the compiler
    /// will not catch a copy outliving the widget; the guarantee is
    /// instead structural — the widget is created once in `run`, never
    /// destroyed, removed from its container, or reassigned, and tabs
    /// get their own buffers through `SCI_SETDOCPOINTER` rather than
    /// through their own views. Anything that closes over a tab by
    /// destroying a Scintilla widget breaks it. DESIGN.md §7.4 tracked
    /// this as an open ownership question until the tab strip landed
    /// and settled it this way. (The editor cell holding this widget is
    /// *moved* within the dock area by `crate::dock` as bands come and
    /// go — a position change, never a reparent.)
    pub sci_widget: gtk::Widget,
    /// Raw `ScintillaObject*` (the `scintilla_new()` return). Handed to
    /// plugins as `NppData._scintillaMainHandle` and used as the sink for
    /// `scintilla_send_message` when a plugin routes an `SCI_*` message —
    /// the GTK analogue of the real Scintilla `HWND` a Win32 plugin holds.
    pub sci_ptr: *mut std::ffi::c_void,
    /// Direct-call handle for the main view. Its tabs switch documents
    /// under it via `SCI_SETDOCPOINTER`, exactly as Win32 does.
    pub main_editor: EditorHandle,
    /// The second view, once a plugin has been loaded or a tab has been
    /// moved to it (`crate::plugin::ensure_second_view`). Plugins are handed
    /// it as `NppData._scintillaSecondHandle`. [`Self::editor`] is the one
    /// of the two in front.
    pub second_view: Option<SecondView>,
    /// The two views' places in the window (`crate::panes`).
    pub columns: crate::panes::Columns,
    /// The Document Map's miniature Scintilla widget, held for the same
    /// reason as [`Self::sci_widget`]: a `GObject` reference for the whole
    /// session so [`Self::docmap_editor`]'s raw pointers never dangle.
    /// Created once, never destroyed or reassigned — the same discipline
    /// that lets [`Self::sci_widget`] be safe. Its *container* is
    /// reparented by `crate::dock` as the panel docks, tabs, floats or
    /// parks (an unrealize/realize cycle Scintilla's GTK backend
    /// supports), which is why this reference — not a container's — is
    /// what keeps it alive. See [`crate::docmap`].
    #[allow(dead_code)]
    pub docmap_sci: gtk::Widget,
    /// Direct-call handle for the Document Map's miniature view. Shares
    /// each tab's document via `SCI_SETDOCPOINTER`; see [`crate::docmap`].
    pub docmap_editor: EditorHandle,
    /// The 7-part status bar.
    pub status: StatusBar,
    /// Menu bar, held so [`connect`](crate::menu::connect) can address its
    /// top-level menus by position.
    pub menu_bar: gtk::MenuBar,
    /// The horizontal strip that holds the menu bar plus the right-shortcut
    /// group (`＋ ▼ X`). The menu-hide toggle flips *this* so both hide
    /// together, matching Win32 where the shortcuts live on the one bar.
    pub menu_row: gtk::Box,
    /// The toolbar, held so its visibility toggle (`NPPM_HIDETOOLBAR`) and
    /// the split's `is_/set_toolbar_hidden` can reach the live widget.
    pub toolbar: gtk::Toolbar,
    /// The main view's tab strip. Purely a selector — the Scintilla view
    /// is its sibling, not its child. See `crate::tabs`.
    pub tabs: TabStrip,
    /// Headless session/file/watcher logic. Owns the tab list.
    pub shell: Shell,
    /// The modeless Find/Replace dialog, once opened.
    ///
    /// Modeless per Notepad++: it stays up while the user reads results
    /// and edits between clicks, so it must outlive the handler that
    /// opened it — hence a field rather than a local. Reopening reuses
    /// this rather than stacking a second dialog. `None` until the
    /// user first invokes Find or Replace.
    pub find_replace: Option<crate::search::FindReplaceDialog>,
    /// The Find-in-Files results dock. Built once at startup and hidden
    /// until a search produces results; lives in the lower pane of the
    /// editor/dock splitter. See [`crate::fif`].
    pub fif_dock: crate::fif::FifDock,
    /// The "Folder as Workspace" panel: a lazily-populated directory
    /// tree. Where it is shown — docked, tabbed, floating, or hidden —
    /// is the dock model's business (`crate::dock`); this holds the
    /// tree and its root. See [`crate::workspace`].
    ///
    /// Not part of [`GtkUi`]: no `UiPlatform` method touches it, so it is
    /// reached only through [`with_state`] and stays out of the split.
    pub workspace: crate::workspace::WorkspacePanel,
    /// The "Document Map" panel: a zoomed-out miniature of the active
    /// buffer with a translucent orange viewport box. Hosted by the dock
    /// like the workspace. Reached only through [`with_state`]; see
    /// [`crate::docmap`].
    pub docmap: crate::docmap::DocMapPanel,
    /// Notepad++'s Begin/End Select mode. Set by the two Edit-menu items,
    /// applied and cleared on the second press, reset to `None` on every
    /// tab switch (via [`crate::rebind_active_view`]). The stored anchor
    /// is a byte position into the buffer that was active at "Begin"
    /// time and is meaningless in any other buffer — hence the reset.
    pub select_mark: SelectMarkMode,
}

/// The second editor view, hidden while it has no tab. Made once, then held
/// for the process like the main one, and for the same reason
/// ([`GtkUiState::sci_widget`]).
pub struct SecondView {
    /// The reference that keeps it alive, whatever becomes of the
    /// container it is in.
    pub second_widget: gtk::Widget,
    /// Its direct-call handle.
    pub editor: EditorHandle,
    /// Its tab strip.
    pub tabs: TabStrip,
}

impl SecondView {
    /// Its `ScintillaObject*`, the handle plugins know it by.
    pub fn ptr(&self) -> *mut std::ffi::c_void {
        use gtk::glib::translate::ToGlibPtr;
        let widget: *mut gtk::ffi::GtkWidget = self.second_widget.to_glib_none().0;
        widget.cast()
    }
}

/// The `UiPlatform` implementor. Cheap to build; see the module docs.
///
/// Deliberately a value rather than a borrow of [`GtkUiState`]: that is
/// the whole point of [`GtkUiState::split`].
pub struct GtkUi {
    pub window: gtk::Window,
    /// The view the methods that act on "the editor" act on: the one in
    /// front, until [`codepp_shell::UiPlatform::use_pane`] says otherwise.
    pub editor: EditorHandle,
    /// Which of the two [`Self::editor`] is.
    pub pane: codepp_shell::Pane,
    pub main_editor: EditorHandle,
    /// The second view's handle, once it is made
    /// ([`GtkUiState::second_view`]).
    pub second_view: Option<EditorHandle>,
    pub status: StatusBar,
    /// The menu strip (menu bar + right-shortcut group), for the menu-hide
    /// toggle — hiding it hides both, matching Win32. See
    /// [`GtkUiState::menu_row`].
    pub menu_row: gtk::Box,
    pub toolbar: gtk::Toolbar,
    /// The main view's tab strip.
    pub tabs: TabStrip,
    /// The second view's.
    pub second_tabs: Option<TabStrip>,
    /// Read-only pointer to `Shell.udl_registry` for the UDL
    /// container-lexer path. `apply_lang` runs inside a `drain` (the split
    /// `&mut Shell` borrow is live), so it can't reach the registry through
    /// `with_state`; this raw pointer is the same escape hatch
    /// `Win32Ui.udl_registry` uses.
    ///
    /// **Aliasing discipline** (mirrors `Win32Ui::udl_registry`). Today the
    /// registry is populated once at `Shell::new` and never mutated on GTK
    /// (the UDL editor modal — Phase 4.6 m3 — is not yet ported here), so
    /// every read through this pointer is shared and never races the
    /// `&mut Shell` the split hands out. When the GTK UDL editor *does*
    /// land, its "save UDL → rescan" must install the new registry with
    /// `Shell::replace_udl_registry`, which carries the open tabs over to
    /// the new ids, through `with_state` **only** (no `GtkUi` on the
    /// stack), so this pointer never observes a `&mut UdlRegistry`. Only
    /// then may it split, in a later step, to show the tab in front again
    /// with `Shell::reapply_shown_langs`, and it must deliver the
    /// `NPPN_LANGCHANGED` notices the replacement queued once no borrow is
    /// held, as Win32's `refresh_udl_registry` does. Win32 relies on the
    /// same hand-maintained discipline — see its field doc.
    pub udl_registry: *const codepp_udl::UdlRegistry,
    /// The shell's colour scheme when this view was split off, and the
    /// new one from [`codepp_shell::UiPlatform::set_colour_scheme`] on: the
    /// palette `apply_default_style` and `apply_lang` style with.
    pub colour_scheme: codepp_shell::ColourScheme,
    /// The Document Map's miniature view, given the scheme's default
    /// colours with the main view's ([`GtkUiState::docmap_editor`]).
    pub docmap_editor: EditorHandle,
}

impl GtkUiState {
    /// Split into a `(shell, ui-platform)` pair so `shell.drain(ui)`
    /// can be called without aliasing `&mut self`.
    pub fn split(&mut self) -> (&mut Shell, GtkUi) {
        // SAFETY of `&raw const`: the pointer is created without forming a
        // reference, so it doesn't conflict with the `&mut self.shell`
        // returned below. It is only dereferenced (read-only) later while a
        // `GtkUi` is in scope, and the registry is never mutated after
        // `Shell::new`. Same pattern as `Win32Ui`'s `udl_registry` capture.
        let udl_registry = &raw const self.shell.udl_registry;
        let ui = GtkUi {
            window: self.window.clone(),
            editor: self.editor(),
            pane: self.shell.front_pane(),
            main_editor: self.main_editor,
            second_view: self.second_view.as_ref().map(|view| view.editor),
            status: self.status.clone(),
            menu_row: self.menu_row.clone(),
            toolbar: self.toolbar.clone(),
            tabs: self.tabs.clone(),
            second_tabs: self.second_view.as_ref().map(|view| view.tabs.clone()),
            udl_registry,
            colour_scheme: self.shell.colour_scheme(),
            docmap_editor: self.docmap_editor,
        };
        (&mut self.shell, ui)
    }
}

thread_local! {
    /// Set once on the main thread at startup by [`install`].
    static STATE: RefCell<Option<Rc<RefCell<GtkUiState>>>> = const { RefCell::new(None) };
}

/// Publish `state` so [`with_state`] can find it. Main thread only.
pub fn install(state: &Rc<RefCell<GtkUiState>>) {
    STATE.with(|s| *s.borrow_mut() = Some(Rc::clone(state)));
}

/// Run `f` against the window state, if it is installed and reachable.
///
/// Returns `None` — rather than panicking — in three cases, because
/// every one of them is reachable during normal shutdown and none is a
/// bug:
///
/// * called from a thread with no state installed (a worker's wake
///   already hopped to the main thread, but a stray direct call must
///   not take the process down);
/// * called after the window is gone, when startup failed partway;
/// * called re-entrantly, while an outer `with_state` still holds the
///   `RefCell`. That last one is the real hazard: a GTK signal handler
///   can fire *inside* a Scintilla call made from another handler, and
///   `borrow_mut` would panic. Skipping the inner call is correct here
///   because the outer one is already mid-update.
pub fn with_state<R>(f: impl FnOnce(&mut GtkUiState) -> R) -> Option<R> {
    let state = STATE.with(|s| s.borrow().clone())?;
    // Distinguish the three `None` cases in the log. A re-entrant skip
    // is the one that could hide a dropped user action if a future call
    // site stops being self-settling, so it must leave a trail rather
    // than vanishing silently.
    let Ok(mut guard) = state.try_borrow_mut() else {
        tracing::debug!("with_state skipped: re-entrant call while an outer borrow was live");
        return None;
    };
    Some(f(&mut guard))
}

/// Whether [`with_state`] would run its closure right now: the state is
/// installed and nothing on this thread's stack has it borrowed. So a
/// plugin called at this moment has its `NPPM_*` messages answered, not
/// declined. Unlike a `with_state` that is declined, asking logs nothing.
#[must_use]
pub fn state_is_free() -> bool {
    STATE
        .with(|s| s.borrow().clone())
        .is_some_and(|state| state.try_borrow_mut().is_ok())
}

/// Drop the installed state. Called as the main loop exits so the
/// `Shell` — and the worker threads its channels keep alive — are torn
/// down deterministically rather than at process teardown.
pub fn uninstall() {
    STATE.with(|s| *s.borrow_mut() = None);
}
