//! GTK mechanism for the plugin-panel docking subsystem.
//!
//! All policy lives in `codepp_core::dock` (`DockLayout`,
//! `compute_frame`, `resolve_drop`) — this module only supplies what
//! a toolkit must: the group containers (caption bar + panel content +
//! bottom tab bar), the four side splitters, the grey drop-hint
//! popup, the caption/tab drag gestures, and the reconciler that makes
//! the widget tree match the model after every mutation. It is the
//! GTK counterpart of `ui_win32::dock_panels`, and the two are kept
//! the same shape on purpose so the one runner each has can stand in
//! for the other when reading.
//!
//! # Layout: a `GtkLayout`, not a tree of `GtkPaned`s
//!
//! The dock area — everything between the toolbar and the status bar —
//! is one [`gtk::Layout`] whose children are positioned by hand from
//! the rects [`compute_frame`] carves: the editor cell, each docked
//! group's frame, and the four splitters. Two properties of that
//! container make it the right one, and both were checked against
//! the GTK 3.24 source rather than assumed:
//!
//!   * `gtk_layout_allocate_child` allocates every child at its
//!     **minimum** requisition, and `gtk_widget_set_size_request`
//!     raises a widget's minimum to the requested size — so
//!     `move_` + `set_size_request` places a child at exactly the
//!     rect the model computed, which is precisely the `MoveWindow`
//!     Win32 has and `GtkFixed`-style containers otherwise lack.
//!   * `gtk_layout_get_preferred_width/height` report a minimum of
//!     **zero** regardless of the children (it is a scrollable), so
//!     sizing the editor cell to fill the area does not turn that
//!     size into the window's minimum. A `GtkFixed` would: its
//!     minimum is `max(child.x + child.min_width)`, and the window
//!     could never be shrunk below whatever it was last laid out at.
//!
//! A tree of `GtkPaned`s rebuilt per layout was the alternative, and
//! it is worse for the reason that matters most here: every rebuild
//! would reparent — and so unrealize and re-realize — the main
//! Scintilla view. With a `GtkLayout` the editor cell is placed once
//! and only ever *moved*; the one Scintilla widget this module does
//! reparent is the Document Map miniature, riding inside its panel
//! container, which Scintilla's GTK backend is written to survive
//! (`ScintillaGTK::UnRealizeThis` / `RealizeThis` recreate its
//! `GdkWindow`s and IM context).
//!
//! # Groups are rehosted, never rebuilt
//!
//! A group's outermost widget (`GroupWidget::frame`) is reparented
//! between the dock area and a floating toplevel on dock ↔ float
//! transitions; the same frame, caption and slot survive. Win32
//! recreates its group *window* on that transition because toggling
//! `WS_CHILD` on a live HWND is fragile; GTK reparenting is an ordinary
//! `remove` + `add`, so there is nothing to gain from a rebuild.
//!
//! # Nothing here is ever destroyed
//!
//! `gtk_widget_destroy` on a container disposes every descendant, and
//! `ScintillaGTK::Dispose` unparents the view's scrollbars — a
//! disposed miniature is a zombie even while `GtkUiState.docmap_sci`
//! still holds a reference to it. So this module holds **no
//! `.destroy()` call at all**, pinned by a source scan in `lib.rs`:
//! group frames leave the tree through `remove` after their panels
//! have been evacuated to the hidden parking box, and floating
//! toplevels are hidden and pooled for reuse rather than destroyed
//! (GTK keeps a toplevel alive in its own list, so dropping the last
//! Rust reference would not free it anyway). The panel *content*
//! widgets are created once in their own modules and only ever move.
//!
//! # Coordinate space
//!
//! Every drag computation runs in **root (screen) coordinates**, the
//! same choice Win32 makes and for the same reason: floating groups
//! are screen-positioned toplevels, and `resolve_drop` has to compare
//! their rects with the dock area's in one space. [`root_rect`] is the
//! single conversion, and `compute_frame` runs in the dock area's own
//! space (origin `(0, 0)`), which is what its children are placed in.
//!
//! # Borrow discipline
//!
//! The model and every widget it drives live in a module thread-local
//! ([`Ui`]) rather than on `GtkUiState`, reached through [`with_dock`].
//! The reason is the `size-allocate` handler: GTK delivers it during
//! its layout phase, and a relayout declined re-entrantly there would
//! leave the bands wherever the previous pass put them — the exact
//! blank-panel failure the Cocoa results dock documents for
//! `with_state`. Keeping the dock state separate means a live
//! `with_state` borrow never blocks a layout pass. The rule that keeps
//! the two `RefCell`s from deadlocking on each other: code holding the
//! dock borrow **never** calls `with_state` (every shell read happens
//! before the dock borrow is taken, every shell write after it is
//! dropped), while a `with_state` closure may take a brief dock borrow:
//! a read such as [`is_visible`] or [`legacy_band_width`], or one of the
//! model-only writes the `NPPM_DMM*` handlers make from inside the NPPM
//! dispatch's borrow (see the plugin-panel section).
//!
//! The second half of that rule reaches further than it looks: a GTK
//! call made under the dock borrow can run a *signal handler*
//! synchronously, and if that handler reads the dock it is declined.
//! The one such path found by driving the app — a child's
//! `size_allocate` firing the Document Map overlay's own
//! `size-allocate`, whose refresh asks [`is_visible`] — is why
//! [`on_area_allocated`] snapshots the carve under the borrow and
//! applies it after. A decline degrades (a skipped refresh, a retried
//! layout pass), never corrupts, but "declined" is logged at `debug`
//! so a new instance is findable.
//!
//! The `DMN_*` a plugin is told about its panels therefore go out only
//! from outside every borrow: at the end of [`apply_layout`], and from
//! the idle [`schedule_placement_check`] queues for the relayouts that
//! bypass it. A layout pass, which runs under the dock borrow, only ever
//! queues.

use std::cell::{Cell, RefCell};
use std::io::Cursor;

use codepp_core::dock::{
    compute_frame, resolve_drop, DockFrame, DockGroup, DockLayout, DockLocation, DockPanel,
    DockRect, DockSide, DragSubject, DropTarget, DropZones, MIN_FLOAT_H, MIN_FLOAT_W,
};
use codepp_plugin_host::docking::PanelTold;
use gtk::gdk;
use gtk::gdk_pixbuf::Pixbuf;
use gtk::glib;
use gtk::prelude::*;

use crate::state::with_state;

/// Height of a group's caption bar (the drag bar). Same value as
/// Win32's `DOCK_CAPTION_H`, so the two backends carve identically.
pub(crate) const DOCK_CAPTION_H: i32 = 22;
/// Height of the bottom tab bar, shown only when a group holds two
/// or more panels. Same value as Win32's `DOCK_TAB_BAR_H`.
pub(crate) const DOCK_TAB_BAR_H: i32 = 26;
/// Icon display size on a tab (logical pixels; the `@2x` art is used
/// on high-DPI screens so the glyph stays sharp).
const DOCK_TAB_ICON_PX: i32 = 16;
/// Horizontal padding inside a tab, either side of its content.
const DOCK_TAB_PAD: i32 = 8;
/// Gap between a tab's icon and its label (active tabs only).
const DOCK_TAB_ICON_GAP: i32 = 5;
/// Pixels of pointer travel before a pressed caption/tab becomes a
/// drag rather than a click. Same 4-px convention as the tab strip.
const DOCK_DRAG_THRESHOLD: i32 = 4;
/// Alpha of the drop-hint popup on a compositing screen (`110/255`,
/// the same value Win32's layered hint uses). Opaque grey without a
/// compositor.
const DOCK_HINT_ALPHA: f64 = 110.0 / 255.0;
/// Width of the resize border around a floating group. Floating
/// toplevels are undecorated (the caption is ours, so a drag on it can
/// re-dock), which means no window-manager frame to resize by; a
/// press inside this margin starts a WM resize drag instead.
const FLOAT_RESIZE_BORDER: i32 = 6;
/// Editor-cell minimums handed to [`compute_frame`] — the same floors
/// `ui_win32` reserves (`MIN_SCINTILLA_WIDTH_PX` / `_HEIGHT_PX`).
const MIN_EDITOR_W: i32 = 200;
const MIN_EDITOR_H: i32 = 60;

/// CSS classes for the dock chrome. Class selectors rather than
/// element selectors so nothing else in the window picks them up.
const CSS_CAPTION: &str = "codepp-dock-caption";
const CSS_TAB_BAR: &str = "codepp-dock-tab-bar";
const CSS_TAB: &str = "codepp-dock-tab";
const CSS_TAB_ACTIVE: &str = "codepp-dock-tab-active";
const CSS_SPLITTER: &str = "codepp-dock-splitter";
const CSS_FLOAT_FRAME: &str = "codepp-dock-float-frame";

/// The chrome's stylesheet. Theme colour names (`@theme_bg_color`,
/// `@borders`, …) are the ones Adwaita and every major GTK 3 theme
/// define; a theme without them fails the parse, which is logged and
/// leaves the chrome unstyled rather than the app unusable.
const DOCK_CSS: &str = "\
.codepp-dock-caption, .codepp-dock-tab-bar, .codepp-dock-float-frame {
    background-color: shade(@theme_bg_color, 0.92);
}
.codepp-dock-tab-active { background-color: @theme_base_color; }
.codepp-dock-splitter { background-color: @borders; }
";

// --- state ---------------------------------------------------------------------

/// One live group container: the model group's id and its widgets.
/// The id is the identity (§7.4's key-on-ids rule); the widgets are
/// rehosted, never remade, on dock ↔ float transitions.
struct GroupWidget {
    id: u32,
    /// The outermost widget — the one reparented between the dock
    /// area and a floating toplevel. An `EventBox` so a press on its
    /// resize border (floating only) can start a WM resize drag.
    frame: gtk::EventBox,
    /// The caption's title label (the active panel's title).
    title: gtk::Label,
    /// Holds every panel of the group; only the active one is shown.
    slot: gtk::Box,
    /// The bottom tab bar, shown only for two or more panels.
    tab_bar: gtk::Box,
    /// The floating toplevel hosting `frame`, when floating.
    float: Option<gtk::Window>,
}

/// In-flight caption/tab gesture. Cleared on release or cancel.
struct Drag {
    /// What a completed drag will move.
    subject: DragSubject,
    /// The group the gesture started on.
    group_id: u32,
    /// Root point of the button-down.
    start: (i32, i32),
    /// Pointer offset into the float preview, so the grab point stays
    /// under the pointer while floating.
    grab: (i32, i32),
    /// Size of the float preview (the group's current outer size, so
    /// "tear off" keeps the panel the size the user knows).
    float_size: (i32, i32),
    /// Armed tab index — a press on a tab that ends without crossing
    /// the drag threshold is a tab *switch*.
    armed_tab: Option<usize>,
    /// Crossed the drag threshold: the hint is up and release commits
    /// a move.
    started: bool,
    /// Esc was pressed mid-drag: release does nothing.
    cancelled: bool,
}

/// In-flight side-splitter drag.
#[derive(Copy, Clone)]
struct SplitterDrag {
    side: DockSide,
    start: (i32, i32),
    size_at_start: i32,
}

/// One plugin's docking dialog, adopted as a dock panel's content: the
/// GTK counterpart of `ui_win32`'s `DockEntry`.
///
/// What gets here has already been checked by
/// `crate::plugin::register_dock_dialog` — a live, free-standing,
/// non-toplevel `GtkWidget` the plugin made. From then on it is an
/// ordinary panel: it docks, floats, tabs with the host's own panels and
/// persists in `session.xml`, all through the model and the reconciler
/// the built-in panels use — for as long as the widget stays inside the
/// host's container ([`Self::live`]).
struct PluginPanel {
    /// The panel this registration owns — interned from the sanitized
    /// module and title (`codepp_shell::intern_plugin_dock_panel`), so
    /// stable across runs and what `session.xml` keys its position on.
    /// The panel is the identity; everything else here is the plugin's
    /// current view of it.
    panel: DockPanel,
    /// The host's own reference to the plugin's widget, held until the
    /// registration is retired and never used to destroy it. It is what
    /// keeps [`Self::handle`] naming this object: registrations are found
    /// by the widget's address, and an object finalized while its
    /// registration stood would free that address for a new widget to
    /// reuse and be mistaken for. It is also what [`Self::live`] asks.
    /// Released at retirement, so a plugin that takes the widget out and
    /// means to keep it holds a reference of its own — as GTK requires of
    /// any widget removed from a container.
    widget: gtk::Widget,
    /// What the dock shows and moves for this panel: the host's scrolled
    /// container around [`Self::widget`] — see [`scrolled_content`]. The
    /// registration stands only while the widget is inside it.
    content: gtk::Widget,
    /// `tTbData.hClient` as the plugin sent it: the handle it addresses
    /// the panel by in `NPPM_DMMSHOW` / `NPPM_DMMHIDE` /
    /// `NPPM_DMMUPDATEDISPINFO`, gets back from
    /// `NPPM_DMMGETPLUGINHWNDBYNAME`, and finds in the `wParam` of every
    /// `DMN_*` about the panel. Compared, never dereferenced.
    handle: *mut std::ffi::c_void,
    /// The plugin's `tTbData`, retained so `NPPM_DMMUPDATEDISPINFO` has
    /// something to re-read. Stored here, read only by
    /// `crate::plugin::update_dock_disp_info`; see
    /// `codepp_plugin_host::DockDialogParams::tb_data` for the lifetime
    /// contract the plugin owes it.
    tb_data: *const codepp_plugin_host::TbData,
    /// `pszName`, raw — what `NPPM_DMMVIEWOTHERTAB` matches and
    /// `NPPM_DMMGETPLUGINHWNDBYNAME` compares a window name with, because
    /// a plugin knows only what it registered. The caption shows the
    /// sanitized form the panel identity carries.
    name: String,
    /// `pszModuleName`, raw — the module `NPPM_DMMGETPLUGINHWNDBYNAME`
    /// names.
    module_name: String,
    /// Registry index of the plugin that registered the panel — the one
    /// whose route the registration came in by, or that the host was
    /// calling — if the host can name it: where its `DMN_*` go first
    /// (`Shell::plugin_panel_message_target`).
    caller: Option<usize>,
    /// The plugin's own tab icon (`tTbData.hIconTab`, a `GdkPixbuf`
    /// here, with `DWS_ICONTAB`), or `None` for the generic plugin
    /// glyph.
    icon: Option<Pixbuf>,
    /// What this plugin has been told about its panel: the container,
    /// through `DMN_DOCK` / `DMN_FLOAT`; whether it is the tab its group
    /// shows, through `DMN_SWITCHIN` / `DMN_SWITCHOFF`; and where it was
    /// laid out, through `DMN_FLOATDROPPED`. Starts at nothing, which is
    /// what makes the first reconcile after registration send the
    /// registration-time notification. Written before any notification
    /// goes out — see [`panel_notices`].
    told: PanelTold,
    /// This registration's own number, never reused — what a notice
    /// queued about it is matched against when its turn to be sent comes
    /// ([`notice_still_applies`]). Neither the panel nor the handle can
    /// do that alone: a registration retired while a notice about it
    /// waits — the retirement idle runs inside any main loop a plugin's
    /// handler spins — can be followed by a new one for the same panel
    /// whose widget is allocated at the old one's address.
    serial: u64,
}

impl PluginPanel {
    /// Whether this registration still stands: the plugin's widget is
    /// still somewhere inside the host's container.
    ///
    /// Read from GTK rather than recorded, so it is right the moment
    /// anything changes, however it changed. A plugin that moves its
    /// widget elsewhere — into a window of its own, say — has taken it
    /// out, and so has one that destroys it: GTK removes a widget from
    /// its parent at the start of its dispose, before `destroy` is even
    /// emitted. A plugin that wraps the widget in a container of its own
    /// *inside* the host's has taken it nowhere, and "inside" rather than
    /// "a child of" is what keeps that case standing. That matters more
    /// than it looks: retirement lets go of the host's container, and
    /// dropping the last reference to a container that still holds the
    /// widget destroys the widget (measured on GTK 3.24).
    ///
    /// A registration that does not stand is invisible to every lookup
    /// and waits for [`retire_departed_plugin_panels`] to drop it.
    fn live(&self) -> bool {
        self.widget.is_ancestor(&self.content)
    }
}

/// What `crate::plugin::register_dock_dialog` hands the dock once a
/// plugin's widget has passed its checks. See [`PluginPanel`] for the
/// fields.
pub(crate) struct PluginPanelSpec {
    pub panel: DockPanel,
    pub handle: *mut std::ffi::c_void,
    pub tb_data: *const codepp_plugin_host::TbData,
    pub name: String,
    pub module_name: String,
    pub caller: Option<usize>,
    pub icon: Option<Pixbuf>,
    /// `tTbData.uMask`'s `DWS_DF_CONT_*` preference, decoded — where the
    /// panel first opens.
    pub initial_side: Option<DockSide>,
}

/// One `DMN_*` a reconcile owes a plugin about its panel — a
/// `DMN_DOCK` / `DMN_FLOAT`, `DMN_SWITCHIN` / `DMN_SWITCHOFF` or
/// `DMN_FLOATDROPPED` — and whom to tell. Built by [`panel_notices`],
/// sent by `crate::plugin::deliver_dock_notices`.
#[derive(Clone, Copy)]
pub(crate) struct DockNotice {
    pub panel: DockPanel,
    pub handle: *mut std::ffi::c_void,
    pub caller: Option<usize>,
    pub code: u32,
    /// The registration the notice is about ([`PluginPanel::serial`]).
    pub serial: u64,
}

/// Everything the dock mechanism owns for the window's lifetime.
struct Ui {
    /// The model. Synced to the shell's session cache by
    /// [`sync_to_shell`] after every mutation.
    layout: DockLayout,
    main_window: gtk::Window,
    /// The dock area; see the module docs for why a `GtkLayout`.
    area: gtk::Layout,
    /// Tab strip + editor + FIF dock, placed at `DockFrame::editor`.
    editor_cell: gtk::Widget,
    /// Hidden home for panel content that is not currently shown, so
    /// a hidden panel's widgets stay under the main window's toplevel
    /// and a dismantled group can never take them with it.
    parking: gtk::Box,
    /// The two panels' content widgets, created once in their own
    /// modules. Never destroyed; only moved between `parking` and a
    /// group's slot.
    workspace_content: gtk::Widget,
    docmap_content: gtk::Widget,
    groups: Vec<GroupWidget>,
    /// Side splitters, indexed by [`side_index`].
    splitters: [gtk::EventBox; 4],
    /// The translucent grey drop preview.
    hint: gtk::Window,
    /// Hidden floating toplevels awaiting reuse. See the module docs
    /// for why they are pooled rather than destroyed.
    float_pool: Vec<gtk::Window>,
    drag: Option<Drag>,
    splitter_drag: Option<SplitterDrag>,
    /// The dock area's last allocation — the `mid` rect every layout
    /// pass carves.
    area_size: (i32, i32),
    /// Every plugin docking dialog registered this session, in
    /// registration order. See [`PluginPanel`].
    plugin_panels: Vec<PluginPanel>,
    /// The model has changed under a `NPPM_DMM*` handler and the widget
    /// tree has not caught up. Those handlers run inside the dispatch's
    /// state borrow, where [`apply_layout`] cannot run — it syncs the
    /// session through `with_state` — so they only mark, and the NPPM
    /// dispatch reconciles once its borrow has ended ([`take_dirty`]).
    /// The same shape as Win32's `dock_dirty`.
    dirty: bool,
}

impl Ui {
    /// The content widget for `panel`. A field per built-in panel rather
    /// than a map, so adding a `DockPanel` variant is a compile error
    /// here — which is what makes "every panel is hosted" hold by
    /// construction rather than by a test remembering to check.
    ///
    /// A plugin panel's content is its registered widget, and is `None`
    /// until the plugin registers it — the normal case for a panel a
    /// restored layout names before its plugin has loaded — and once the
    /// plugin has taken the widget out of the host's container, moving
    /// it elsewhere or destroying it. Every caller skips a `None` rather than
    /// substituting a placeholder the user could neither use nor close;
    /// a panel no plugin will supply this session is parked instead
    /// (`crate::plugin`'s load pass).
    fn panel_content(&self, panel: DockPanel) -> Option<gtk::Widget> {
        match panel {
            DockPanel::Workspace => Some(self.workspace_content.clone()),
            DockPanel::DocMap => Some(self.docmap_content.clone()),
            DockPanel::Plugin(_) => self
                .plugin_panels
                .iter()
                .find(|p| p.panel == panel && p.live())
                .map(|p| p.content.clone()),
        }
    }

    /// The icon a plugin panel's tab shows: its plugin's own, if it gave
    /// one.
    fn plugin_icon(&self, panel: DockPanel) -> Option<Pixbuf> {
        self.plugin_panels
            .iter()
            .find(|p| p.panel == panel && p.live())
            .and_then(|p| p.icon.clone())
    }

    /// The live registration for the widget a plugin addresses by
    /// `handle`.
    fn plugin_panel_by_handle(&self, handle: *mut std::ffi::c_void) -> Option<&PluginPanel> {
        if handle.is_null() {
            return None;
        }
        self.plugin_panels
            .iter()
            .find(|p| std::ptr::eq(p.handle, handle) && p.live())
    }

    fn group_index(&self, id: u32) -> Option<usize> {
        self.groups.iter().position(|g| g.id == id)
    }
}

thread_local! {
    /// Installed once on the main thread by [`install`].
    static DOCK: RefCell<Option<Ui>> = const { RefCell::new(None) };
    /// A retirement pass is queued and has not started. See
    /// [`schedule_retirement`].
    static RETIRE_PENDING: Cell<bool> = const { Cell::new(false) };
    /// A retirement pass found a drag live and stood down; the drag's end
    /// asks for another. See [`retire_departed_plugin_panels`].
    static RETIRE_AFTER_DRAG: Cell<bool> = const { Cell::new(false) };
    /// A placement check is queued and has not started. See
    /// [`schedule_placement_check`].
    static PLACEMENT_CHECK_QUEUED: Cell<bool> = const { Cell::new(false) };
    /// The [`PluginPanel::serial`] the next registration takes.
    static NEXT_REGISTRATION: Cell<u64> = const { Cell::new(0) };
}

/// Run `f` against the dock state if it is installed and not already
/// borrowed. `None` in either case — a re-entrant call is logged, and
/// the one caller for which a missed call matters (the area's
/// `size-allocate`) retries from an idle.
fn with_dock<R>(f: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    DOCK.with(|d| {
        let Ok(mut guard) = d.try_borrow_mut() else {
            tracing::debug!("with_dock skipped: re-entrant call while an outer borrow was live");
            return None;
        };
        guard.as_mut().map(f)
    })
}

/// Index into the per-side arrays, in [`DockSide::ALL`] order.
pub(crate) fn side_index(side: DockSide) -> usize {
    match side {
        DockSide::Left => 0,
        DockSide::Right => 1,
        DockSide::Top => 2,
        DockSide::Bottom => 3,
    }
}

// --- pure geometry (unit-tested at the bottom) ---------------------------------

/// New band size for a splitter drag: the delta's sign depends on
/// which side the band hangs off (dragging a Right band's splitter
/// left *grows* the band). Same arithmetic as Win32's.
#[must_use]
fn side_drag_size(side: DockSide, size_at_start: i32, delta: (i32, i32)) -> i32 {
    match side {
        DockSide::Left => size_at_start + delta.0,
        DockSide::Right => size_at_start - delta.0,
        DockSide::Top => size_at_start + delta.1,
        DockSide::Bottom => size_at_start - delta.1,
    }
}

/// The size a panel or group opens at when it is torn off into a
/// float: a third of the main window's current width and height,
/// floored at the model's minimum. The docked size is *not* used —
/// a full-height side band makes an awkward window nobody wants and
/// has to resize anyway (a user's report); a third of the window is a
/// working size on any display, and it scales with the window rather
/// than being a fixed constant.
#[must_use]
fn tear_off_size(main: (i32, i32)) -> (i32, i32) {
    ((main.0 / 3).max(MIN_FLOAT_W), (main.1 / 3).max(MIN_FLOAT_H))
}

/// Where the pointer sits inside a torn-off float's caption: the same
/// *fraction* along the caption as it had along the source (so a grab
/// near the right end stays near the right end), clamped inside the
/// new width, and vertically mid-caption.
#[must_use]
fn tear_off_grab(cursor_dx: i32, source_w: i32, new_w: i32) -> (i32, i32) {
    let fraction = f64::from(cursor_dx.clamp(0, source_w.max(1))) / f64::from(source_w.max(1));
    let x = (fraction * f64::from(new_w)).round() as i32;
    (x.clamp(0, new_w.max(0)), DOCK_CAPTION_H / 2)
}

/// Which window edge a press at `(x, y)` inside a `w`×`h` floating
/// frame should resize from, given a `border`-wide margin; `None` for
/// a press inside the body. Corners take priority so a press near
/// one resizes on both axes.
#[must_use]
fn resize_edge(x: i32, y: i32, w: i32, h: i32, border: i32) -> Option<gdk::WindowEdge> {
    let left = x < border;
    let right = x >= w - border;
    let top = y < border;
    let bottom = y >= h - border;
    match (left, right, top, bottom) {
        (true, _, true, _) => Some(gdk::WindowEdge::NorthWest),
        (_, true, true, _) => Some(gdk::WindowEdge::NorthEast),
        (true, _, _, true) => Some(gdk::WindowEdge::SouthWest),
        (_, true, _, true) => Some(gdk::WindowEdge::SouthEast),
        (true, _, _, _) => Some(gdk::WindowEdge::West),
        (_, true, _, _) => Some(gdk::WindowEdge::East),
        (_, _, true, _) => Some(gdk::WindowEdge::North),
        (_, _, _, true) => Some(gdk::WindowEdge::South),
        _ => None,
    }
}

/// A `WindowGeometry` as a rect, when every field is present.
#[must_use]
fn geometry_rect(geometry: Option<codepp_core::WindowGeometry>) -> Option<DockRect> {
    let g = geometry?;
    Some(DockRect::new(g.x?, g.y?, g.width?, g.height?))
}

// --- root-coordinate helpers -----------------------------------------------------

/// `widget`'s on-screen rect in root coordinates, or `None` while it
/// is not inside a realized toplevel. `translate_coordinates` handles
/// the windowed/non-windowed ancestor distinction, so this is correct
/// for a child of the dock area and for a floating frame alike.
fn root_rect(widget: &impl IsA<gtk::Widget>) -> Option<DockRect> {
    let top = widget.toplevel()?;
    let (x, y) = widget.translate_coordinates(&top, 0, 0)?;
    let (_, ox, oy) = top.window()?.origin();
    let a = widget.allocation();
    Some(DockRect::new(ox + x, oy + y, a.width(), a.height()))
}

/// A GDK root position as integers.
fn root_i32(root: (f64, f64)) -> (i32, i32) {
    (root.0 as i32, root.1 as i32)
}

/// True iff `w`'s parent is `container`.
fn is_child_of(w: &gtk::Widget, container: &impl IsA<gtk::Widget>) -> bool {
    w.parent()
        .is_some_and(|p| p == *container.upcast_ref::<gtk::Widget>())
}

/// Take `w` out of whatever container holds it (a no-op when it has no
/// parent). **`remove`, never `destroy`** — see the module docs.
fn unparent(w: &gtk::Widget) {
    if let Some(parent) = w.parent() {
        if let Some(container) = parent.downcast_ref::<gtk::Container>() {
            container.remove(w);
        }
    }
}

// --- installation ------------------------------------------------------------------

/// Build the dock chrome around `area` and publish the state. Called
/// once from `run()`, after the two panel content widgets exist and
/// before the main window is shown. `editor_cell` must already be a
/// child of `area`.
pub(crate) fn install(
    main_window: &gtk::Window,
    area: &gtk::Layout,
    editor_cell: &gtk::Widget,
    workspace_content: &gtk::Widget,
    docmap_content: &gtk::Widget,
) {
    install_css(main_window);

    let parking = gtk::Box::new(gtk::Orientation::Vertical, 0);
    parking.set_no_show_all(true);
    parking.hide();
    area.put(&parking, 0, 0);
    parking.add(workspace_content);
    parking.add(docmap_content);

    let splitters = DockSide::ALL.map(|side| build_splitter(area, side));
    let hint = build_hint();

    area.connect_size_allocate(|_, alloc| {
        crate::at_callback_boundary("dock:area:size_allocate", (), || {
            on_area_allocated(alloc.width(), alloc.height());
        });
    });
    // Esc cancels a live caption/tab drag. Key events go to the
    // focused toplevel, which during a drag from the main window is
    // the main window; floating toplevels get the same handler.
    main_window.connect_key_press_event(|_, ev| {
        crate::at_callback_boundary(
            "dock:main:key_press_event",
            glib::Propagation::Proceed,
            || on_key_press(ev),
        )
    });

    let ui = Ui {
        layout: DockLayout::new(),
        main_window: main_window.clone(),
        area: area.clone(),
        editor_cell: editor_cell.clone(),
        parking,
        workspace_content: workspace_content.clone(),
        docmap_content: docmap_content.clone(),
        groups: Vec::new(),
        splitters,
        hint,
        float_pool: Vec::new(),
        drag: None,
        splitter_drag: None,
        area_size: (0, 0),
        plugin_panels: Vec::new(),
        dirty: false,
    };
    DOCK.with(|d| *d.borrow_mut() = Some(ui));
}

/// Attach [`DOCK_CSS`] to the screen. A parse failure is cosmetic and
/// logged, never fatal.
fn install_css(main_window: &gtk::Window) {
    let provider = gtk::CssProvider::new();
    if let Err(err) = provider.load_from_data(DOCK_CSS.as_bytes()) {
        tracing::warn!(?err, "dock: chrome CSS failed to parse");
        return;
    }
    if let Some(screen) = gtk::prelude::GtkWindowExt::screen(main_window) {
        gtk::StyleContext::add_provider_for_screen(
            &screen,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

/// One hidden side splitter, placed in the area and shown only while
/// its side carries a band.
fn build_splitter(area: &gtk::Layout, side: DockSide) -> gtk::EventBox {
    let splitter = gtk::EventBox::new();
    splitter.style_context().add_class(CSS_SPLITTER);
    splitter.add_events(
        gdk::EventMask::BUTTON_PRESS_MASK
            | gdk::EventMask::BUTTON_RELEASE_MASK
            | gdk::EventMask::BUTTON1_MOTION_MASK,
    );
    splitter.connect_realize(move |w| {
        crate::at_callback_boundary("dock:splitter:realize", (), || set_resize_cursor(w, side));
    });
    splitter.connect_button_press_event(move |_, ev| {
        crate::at_callback_boundary(
            "dock:splitter:button_press_event",
            glib::Propagation::Proceed,
            || on_splitter_press(side, ev),
        )
    });
    splitter.connect_motion_notify_event(|_, ev| {
        crate::at_callback_boundary(
            "dock:splitter:motion_notify_event",
            glib::Propagation::Proceed,
            || on_splitter_motion(ev),
        )
    });
    splitter.connect_button_release_event(|_, ev| {
        crate::at_callback_boundary(
            "dock:splitter:button_release_event",
            glib::Propagation::Proceed,
            || on_splitter_release(ev),
        )
    });
    splitter.connect_grab_broken_event(|_, _| {
        crate::at_callback_boundary(
            "dock:splitter:grab_broken_event",
            glib::Propagation::Proceed,
            on_grab_broken,
        )
    });
    splitter.set_no_show_all(true);
    splitter.hide();
    area.put(&splitter, 0, 0);
    splitter
}

/// Give a realized splitter the resize cursor for its axis.
fn set_resize_cursor(w: &gtk::EventBox, side: DockSide) {
    let name = match side {
        DockSide::Left | DockSide::Right => "col-resize",
        DockSide::Top | DockSide::Bottom => "row-resize",
    };
    if let (Some(window), Some(display)) = (w.window(), gdk::Display::default()) {
        window.set_cursor(gdk::Cursor::from_name(&display, name).as_ref());
    }
}

/// The drop-hint popup: an override-redirect window painted flat grey,
/// translucent where the screen composites. Shown/moved by
/// [`show_hint`] while a drag is live; never focused.
fn build_hint() -> gtk::Window {
    let hint = gtk::Window::new(gtk::WindowType::Popup);
    hint.set_app_paintable(true);
    hint.set_accept_focus(false);
    let translucent = gtk::prelude::GtkWindowExt::screen(&hint).is_some_and(|screen| match screen
        .rgba_visual()
    {
        Some(visual) if screen.is_composited() => {
            hint.set_visual(Some(&visual));
            true
        }
        _ => false,
    });
    hint.connect_draw(move |_, cr| {
        crate::at_callback_boundary("dock:hint:draw", glib::Propagation::Proceed, || {
            paint_hint(cr, translucent)
        })
    });
    hint
}

fn paint_hint(cr: &gtk::cairo::Context, translucent: bool) -> glib::Propagation {
    let alpha = if translucent { DOCK_HINT_ALPHA } else { 1.0 };
    cr.set_source_rgba(0.5, 0.5, 0.5, alpha);
    cr.set_operator(gtk::cairo::Operator::Source);
    if let Err(err) = cr.paint() {
        tracing::warn!(?err, "dock: hint paint failed");
    }
    glib::Propagation::Stop
}

fn show_hint(hint: &gtk::Window, rect: DockRect) {
    hint.move_(rect.x, rect.y);
    hint.resize(rect.w.max(1), rect.h.max(1));
    if !hint.is_visible() {
        hint.show();
    }
    hint.queue_draw();
}

// --- group chrome ----------------------------------------------------------------------

/// Build a group container. Its slot and tab bar carry
/// `no_show_all`, because their children's visibility is this
/// module's to manage — a `show_all` on the main window must not
/// reveal an inactive tab's content.
fn build_group(id: u32) -> GroupWidget {
    let frame = gtk::EventBox::new();
    frame.add_events(gdk::EventMask::BUTTON_PRESS_MASK);
    frame.connect_button_press_event(move |f, ev| {
        crate::at_callback_boundary(
            "dock:group:frame:button_press_event",
            glib::Propagation::Proceed,
            || on_frame_press(id, f, ev),
        )
    });

    let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let (caption, title) = build_caption(id);
    outer.pack_start(&caption, false, false, 0);

    let slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
    slot.set_no_show_all(true);
    outer.pack_start(&slot, true, true, 0);

    let tab_bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    tab_bar.set_size_request(-1, DOCK_TAB_BAR_H);
    tab_bar.style_context().add_class(CSS_TAB_BAR);
    tab_bar.set_no_show_all(true);
    outer.pack_start(&tab_bar, false, false, 0);

    frame.add(&outer);
    frame.show_all();
    slot.show();

    GroupWidget {
        id,
        frame,
        title,
        slot,
        tab_bar,
        float: None,
    }
}

/// The caption bar: title label, close ✕, and the drag gesture.
fn build_caption(id: u32) -> (gtk::EventBox, gtk::Label) {
    let caption = gtk::EventBox::new();
    caption.set_size_request(-1, DOCK_CAPTION_H);
    caption.style_context().add_class(CSS_CAPTION);
    caption.add_events(
        gdk::EventMask::BUTTON_PRESS_MASK
            | gdk::EventMask::BUTTON_RELEASE_MASK
            | gdk::EventMask::BUTTON1_MOTION_MASK,
    );
    caption.connect_button_press_event(move |_, ev| {
        crate::at_callback_boundary(
            "dock:caption:button_press_event",
            glib::Propagation::Proceed,
            || on_caption_press(id, ev),
        )
    });
    caption.connect_motion_notify_event(|_, ev| {
        crate::at_callback_boundary(
            "dock:caption:motion_notify_event",
            glib::Propagation::Proceed,
            || on_drag_motion(ev),
        )
    });
    caption.connect_button_release_event(|_, ev| {
        crate::at_callback_boundary(
            "dock:caption:button_release_event",
            glib::Propagation::Proceed,
            || on_drag_release(ev),
        )
    });
    caption.connect_grab_broken_event(|_, _| {
        crate::at_callback_boundary(
            "dock:caption:grab_broken_event",
            glib::Propagation::Proceed,
            on_grab_broken,
        )
    });

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    row.set_margin_start(6);
    row.set_margin_end(2);
    let title = gtk::Label::new(None);
    title.set_xalign(0.0);
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    row.pack_start(&title, true, true, 0);
    // The ✕ is a real button with its own event window, so a press on
    // it never reaches the caption's drag handler.
    let close = gtk::Button::with_label("\u{2715}");
    close.set_relief(gtk::ReliefStyle::None);
    close.set_can_focus(false);
    WidgetExt::set_tooltip_text(&close, Some("Close panel"));
    crate::workspace::apply_compact_button_css(&close);
    close.connect_clicked(move |_| {
        crate::at_callback_boundary("dock:caption:close:clicked", (), || close_active_panel(id));
    });
    row.pack_end(&close, false, false, 0);
    caption.add(&row);
    (caption, title)
}

/// One tab of a multi-panel group: icon, plus the label when active.
fn build_tab(
    id: u32,
    index: usize,
    panel: DockPanel,
    own_icon: Option<&Pixbuf>,
    active: bool,
    scale: i32,
) -> gtk::EventBox {
    let tab = gtk::EventBox::new();
    tab.add_events(
        gdk::EventMask::BUTTON_PRESS_MASK
            | gdk::EventMask::BUTTON_RELEASE_MASK
            | gdk::EventMask::BUTTON1_MOTION_MASK,
    );
    tab.style_context().add_class(CSS_TAB);
    if active {
        tab.style_context().add_class(CSS_TAB_ACTIVE);
    }
    WidgetExt::set_tooltip_text(&tab, Some(panel.title()));

    let row = gtk::Box::new(gtk::Orientation::Horizontal, DOCK_TAB_ICON_GAP);
    row.set_margin_start(DOCK_TAB_PAD);
    row.set_margin_end(DOCK_TAB_PAD);
    if let Some(icon) = panel_icon(panel, own_icon, scale) {
        row.pack_start(&icon, false, false, 0);
    }
    if active {
        // Ellipsized so a narrow band shows "Folder as W…" beside the
        // other tabs' icons rather than pushing them off the bar; the
        // Box hands the label its natural width whenever there is room.
        let label = gtk::Label::new(Some(panel.title()));
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        row.pack_start(&label, false, false, 0);
    }
    tab.add(&row);

    tab.connect_button_press_event(move |_, ev| {
        crate::at_callback_boundary(
            "dock:tab:button_press_event",
            glib::Propagation::Proceed,
            || on_tab_press(id, index, panel, ev),
        )
    });
    tab.connect_motion_notify_event(|_, ev| {
        crate::at_callback_boundary(
            "dock:tab:motion_notify_event",
            glib::Propagation::Proceed,
            || on_drag_motion(ev),
        )
    });
    tab.connect_button_release_event(|_, ev| {
        crate::at_callback_boundary(
            "dock:tab:button_release_event",
            glib::Propagation::Proceed,
            || on_drag_release(ev),
        )
    });
    tab.connect_grab_broken_event(|_, _| {
        crate::at_callback_boundary(
            "dock:tab:grab_broken_event",
            glib::Propagation::Proceed,
            on_grab_broken,
        )
    });
    tab.show_all();
    tab
}

/// The tab-bar icon for `panel` — the same quick-action-bar art the
/// Win32 tabs blit, decoded at the window's scale so it stays sharp on
/// high-DPI screens. A plugin panel shows its plugin's own icon when it
/// gave one (`own`), else a generic plugin glyph — never the Document
/// Map's, which left two plugin panels in one group indistinguishable
/// from each other and from the map. `None` on a decode failure
/// (cosmetic; the tab keeps its label and tooltip).
fn panel_icon(panel: DockPanel, own: Option<&Pixbuf>, scale: i32) -> Option<gtk::Image> {
    let px = DOCK_TAB_ICON_PX * scale.max(1);
    let source = if let Some(own) = own {
        own.clone()
    } else {
        let (at_1x, at_2x): (&[u8], &[u8]) = match panel {
            DockPanel::Workspace => (
                include_bytes!("../../../assets/icons/folder-workspace.png"),
                include_bytes!("../../../assets/icons/folder-workspace@2x.png"),
            ),
            DockPanel::DocMap => (
                include_bytes!("../../../assets/icons/document-map.png"),
                include_bytes!("../../../assets/icons/document-map@2x.png"),
            ),
            DockPanel::Plugin(_) => (
                include_bytes!("../../../assets/icons/plugin-panel.png"),
                include_bytes!("../../../assets/icons/plugin-panel@2x.png"),
            ),
        };
        let bytes = if scale >= 2 { at_2x } else { at_1x };
        match Pixbuf::from_read(Cursor::new(bytes)) {
            Ok(pixbuf) => pixbuf,
            Err(err) => {
                tracing::warn!(?err, ?panel, "dock: tab icon decode failed");
                return None;
            }
        }
    };
    let scaled = source.scale_simple(px, px, gtk::gdk_pixbuf::InterpType::Bilinear)?;
    crate::image_at_scale(&scaled, scale)
}

/// A floating toplevel for a group. Undecorated — the caption is the
/// group's own, so a drag on it can re-dock — transient for the main
/// window so it stays above it, and never focused on map so a session
/// restore does not steal the editor's focus. Pooled after use.
fn build_float_window(main: &gtk::Window) -> gtk::Window {
    let win = gtk::Window::new(gtk::WindowType::Toplevel);
    win.set_transient_for(Some(main));
    win.set_type_hint(gdk::WindowTypeHint::Utility);
    win.set_decorated(false);
    win.set_skip_taskbar_hint(true);
    win.set_skip_pager_hint(true);
    win.set_focus_on_map(false);
    win.set_title("Code++");
    win.connect_configure_event(|w, _| {
        crate::at_callback_boundary("dock:float:configure_event", false, || {
            on_float_configured(w)
        })
    });
    // A WM close request (Alt+F4 on the float) hides the active panel,
    // exactly like the caption ✕; the toplevel itself is kept (pooled).
    win.connect_delete_event(|w, _| {
        crate::at_callback_boundary("dock:float:delete_event", glib::Propagation::Stop, || {
            on_float_delete(w)
        })
    });
    win.connect_key_press_event(|_, ev| {
        crate::at_callback_boundary(
            "dock:float:key_press_event",
            glib::Propagation::Proceed,
            || on_key_press(ev),
        )
    });
    win
}

// --- reconciler ----------------------------------------------------------------------

/// Make the widget tree match the model, relayout, and refresh every
/// indicator. The single funnel every mutation goes through —
/// show/hide, drops, tab switches, restore.
///
/// Two phases: the first holds the dock borrow and touches only
/// widgets; the second, with that borrow dropped, does the shell-side
/// work (`with_state`) — see the module docs for why the two never
/// nest in that direction.
pub(crate) fn apply_layout() {
    let (docmap_visible, departed) = with_dock(|d| {
        d.dirty = false;
        reconcile(d);
        relayout(d);
        (
            d.layout.is_visible(DockPanel::DocMap),
            d.plugin_panels.iter().any(|p| !p.live()),
        )
    })
    .unwrap_or_default();
    // The backstop for a departure no signal reports — the plugin took
    // its widget out of a wrapper of its own that stays inside the host's
    // container — so no registration waits longer than the next
    // reconcile to be retired.
    if departed {
        schedule_retirement();
    }
    // A freshly shown Document Map needs its doc binding + the
    // viewport box caught up (it skips both while hidden).
    if docmap_visible {
        crate::docmap::sync_to_active_tab();
    }
    sync_indicators();
    sync_to_shell();
    // Last, so a plugin reacting to where its panel is finds the tree and
    // the session already settled — and with no borrow held, so its
    // handler's `NPPM_*` is answered rather than declined. Not the
    // allocations, though: `relayout` only asked GTK for a layout pass,
    // which runs later, so a widget still has its old size here.
    // `Docking.h` tells plugin authors to follow `size-allocate` for that.
    notify_plugin_panels();
}

/// Tell every plugin what the layout's latest change means for its
/// panels: record under the dock borrow, then send with none held.
///
/// Called at the end of every [`apply_layout`], and from the idle
/// [`schedule_placement_check`] queues for the changes that bypass it —
/// a resize or a move that changes where a group is laid out but not the
/// model's arrangement.
///
/// Nothing once the quit has begun. Every plugin has then heard
/// `NPPN_SHUTDOWN`, or is about to, and may have let go of what its
/// handlers need — while a plugin's own shutdown handler that closes its
/// panel would otherwise tell the plugins beside it that their tabs came
/// in front.
fn notify_plugin_panels() {
    if crate::quitting() {
        return;
    }
    let notices = with_dock(panel_notices).unwrap_or_default();
    crate::plugin::deliver_dock_notices(notices);
}

/// Bring each registered plugin panel's record up to date and return,
/// in the order they go out, the `DMN_*` its plugin is owed for the
/// change: `DMN_DOCK` / `DMN_FLOAT` for a new container — every panel
/// whose plugin has been told nothing yet included, which is how a
/// freshly registered panel gets upstream's registration-time
/// notification — `DMN_SWITCHIN` / `DMN_SWITCHOFF` for a tab that came on
/// screen or went behind another, and `DMN_FLOATDROPPED` for a panel laid
/// out somewhere new. When each is owed, and the order, are
/// `codepp_plugin_host::docking`'s to decide — see `PanelTold::update`
/// and `delivery_order` — so this backend sends what Cocoa's sends for
/// the same change.
///
/// Recording happens here, under the borrow, before
/// `crate::plugin::deliver_dock_notices` sends anything, and that order
/// is what stops a change being told twice: a plugin's handler may show
/// or hide a panel, which reconciles again from inside the delivery, and
/// the nested pass must find the change already recorded. What bounds
/// the round trip when a handler registers a *new* panel — which the
/// nested pass has genuinely not told — is the delivery's queue, not this
/// order. Win32's `panel_notices` and Cocoa's `panel_notices` keep
/// the same order, and a source scan pins it on all three.
///
/// Placements are read off [`carve`] — the carve [`on_area_allocated`]
/// lays the dock area out with — at the area's last allocated size;
/// before the area has one, no docked panel has a placement to be told
/// of.
fn panel_notices(d: &mut Ui) -> Vec<DockNotice> {
    let frame = carve(d);
    // Keyed by whom to tell, copied out of the registration, so turning
    // the ordered codes into notices needs nothing looked up again.
    let owed: Vec<(NoticeTarget, codepp_plugin_host::docking::Owed)> = d
        .plugin_panels
        .iter_mut()
        .filter(|entry| entry.live())
        .map(|entry| {
            let owed = entry.told.update(&d.layout, frame.as_ref(), entry.panel);
            (
                (entry.panel, entry.handle, entry.caller, entry.serial),
                owed,
            )
        })
        .collect();
    codepp_plugin_host::docking::delivery_order(&owed)
        .into_iter()
        .map(|((panel, handle, caller, serial), code)| DockNotice {
            panel,
            handle,
            caller,
            code,
            serial,
        })
        .collect()
}

/// Whom a [`DockNotice`] goes to: the panel, the widget its plugin
/// registered it under, the plugin that registered it, and which
/// registration it is.
type NoticeTarget = (DockPanel, *mut std::ffi::c_void, Option<usize>, u64);

/// Queue a check of where the plugin panels are laid out, from an idle,
/// so a panel whose group has moved or changed size hears
/// `DMN_FLOATDROPPED`.
///
/// For the changes that do not go through [`apply_layout`], which
/// notifies for itself: the main window or a chrome band resized, a
/// band's splitter dragged, a floating window moved or resized by the
/// window manager. The two places that learn of them cannot notify there
/// and then — [`on_area_allocated`] runs inside GTK's layout pass, under
/// the dock borrow — and both run at every step of a live resize; so they
/// queue this, and calls made before the idle runs are absorbed by it.
/// Safe to call from anywhere, the dock borrow included, since it only
/// sets a flag and adds an idle; and nothing is lost if the idle runs
/// late, since the check reads the layout as it is when it runs.
///
/// GTK has no event-tracking mode for this to wait out, the way the
/// Cocoa backend's check waits for a drag to end, and a window manager
/// reports no end to a resize it drives. So a resize is reported as it
/// goes, at most once a pass of the main loop — nearer Notepad++, which
/// relays its containers out on every `WM_SIZE` (read from its source),
/// than to macOS's once.
///
/// A plugin that answers `DMN_FLOATDROPPED` by moving or resizing the
/// window its panel floats in keeps this re-arming for as long as it does
/// so. Each round is a pass of the main loop apart, so the application
/// stays responsive in between; the loop is the plugin's to fix, as it is
/// in Notepad++, where the same handler recurses inside the container's
/// relayout.
fn schedule_placement_check() {
    if PLACEMENT_CHECK_QUEUED.with(Cell::get) {
        return;
    }
    glib::idle_add_local_once(|| {
        crate::at_callback_boundary("dock:plugin_panel:placements", (), check_placements);
    });
    // Set only once the idle is in: had adding it failed, a flag set
    // first would have silenced the check for the rest of the session.
    PLACEMENT_CHECK_QUEUED.with(|queued| queued.set(true));
}

/// The idle [`schedule_placement_check`] queues.
fn check_placements() {
    // Cleared first, so a change made while plugins are being told is
    // checked by an idle of its own — and so a panic in the telling
    // cannot leave the flag set, which would silence the check for the
    // rest of the session.
    PLACEMENT_CHECK_QUEUED.with(|queued| queued.set(false));
    notify_plugin_panels();
}

/// Phase one of [`apply_layout`]: widgets only.
fn reconcile(d: &mut Ui) {
    let layout = d.layout.clone();

    // 1. Groups gone from the model lose their widgets — panels are
    //    evacuated to parking first, so nothing of ours is ever
    //    inside a container on its way out.
    let mut i = 0;
    while i < d.groups.len() {
        if layout.group(d.groups[i].id).is_some() {
            i += 1;
        } else {
            let gone = d.groups.remove(i);
            dismantle_group(d, gone);
        }
    }

    // 2. New model groups get widgets.
    for group in layout.groups() {
        if d.group_index(group.id).is_none() {
            d.groups.push(build_group(group.id));
        }
    }

    // 3. Host each group where the model says, then fill it.
    for group in layout.groups() {
        let Some(gi) = d.group_index(group.id) else {
            continue;
        };
        rehost_group(d, gi, group.location);
        fill_group(d, gi, group);
    }

    // 4. Hidden panels go to parking: the two built-in ones and every
    //    registered plugin panel — a model-parked one included, since
    //    `DockLayout::park` takes it out of every group.
    let hosted: Vec<DockPanel> = DockPanel::BUILT_IN
        .into_iter()
        .chain(d.plugin_panels.iter().filter(|p| p.live()).map(|p| p.panel))
        .collect();
    for panel in hosted {
        if !layout.is_visible(panel) {
            park(d, panel);
        }
    }

    // 4b. A registration whose widget has left its container waits for
    //     the retirement idle. Until then its container is parked: not
    //     left in a slot, where it would share the group with a
    //     replacement the plugin registered in the same main-loop turn,
    //     and not dropped, since the plugin may yet put the widget back.
    //     `park` cannot do this — it goes through `panel_content`, which
    //     answers only for a registration that stands.
    let parking = d.parking.clone();
    for p in d.plugin_panels.iter().filter(|p| !p.live()) {
        if !is_child_of(&p.content, &parking) {
            unparent(&p.content);
            parking.add(&p.content);
        }
    }

    // 5. Splitters follow their side's occupancy.
    for side in DockSide::ALL {
        let occupied = layout.groups_on(side).next().is_some();
        d.splitters[side_index(side)].set_visible(occupied);
    }
}

/// Retire a group's widgets: panels back to parking, the frame out of
/// wherever it is hosted, a floating toplevel back to the pool. The
/// `GroupWidget` drops at the end holding nothing of ours.
fn dismantle_group(d: &mut Ui, mut g: GroupWidget) {
    for child in g.slot.children() {
        g.slot.remove(&child);
        d.parking.add(&child);
    }
    if let Some(win) = g.float.take() {
        win.remove(&g.frame);
        win.hide();
        d.float_pool.push(win);
    } else if g.frame.parent().is_some() {
        d.area.remove(&g.frame);
    }
}

/// Put group `gi`'s frame in the dock area or a floating toplevel to
/// match `location`, and position a float.
fn rehost_group(d: &mut Ui, gi: usize, location: DockLocation) {
    let area = d.area.clone();
    let main = d.main_window.clone();
    match location {
        DockLocation::Side(_) => {
            let g = &mut d.groups[gi];
            if let Some(win) = g.float.take() {
                win.remove(&g.frame);
                win.hide();
                d.float_pool.push(win);
                set_float_margin(&g.frame, 0);
                g.frame.style_context().remove_class(CSS_FLOAT_FRAME);
            }
            if g.frame.parent().is_none() {
                area.put(&g.frame, 0, 0);
            }
        }
        DockLocation::Floating(rect) => {
            let pooled = d.float_pool.pop();
            let g = &mut d.groups[gi];
            if g.float.is_none() {
                if g.frame.parent().is_some() {
                    area.remove(&g.frame);
                }
                let win = pooled.unwrap_or_else(|| build_float_window(&main));
                // Replace the size request the docked layout gave the
                // frame: inside a toplevel that request becomes the
                // window's *minimum*, so a float could be grown by its
                // border but never shrunk below its last band size
                // (reported by a user). The model's floor goes in its
                // place rather than `-1` so the live window can never be
                // dragged smaller than the rect `set_floating_rect` will
                // persist — otherwise the two disagree until the next
                // reconcile happens to resize it back.
                g.frame.set_size_request(MIN_FLOAT_W, MIN_FLOAT_H);
                set_float_margin(&g.frame, FLOAT_RESIZE_BORDER);
                g.frame.style_context().add_class(CSS_FLOAT_FRAME);
                win.add(&g.frame);
                g.float = Some(win);
            } else if let Some(unused) = pooled {
                d.float_pool.push(unused);
            }
            if let Some(win) = &d.groups[gi].float {
                win.move_(rect.x, rect.y);
                win.resize(rect.w.max(1), rect.h.max(1));
                if !win.is_visible() {
                    win.show();
                }
            }
        }
    }
}

/// Inset a group's inner box by `px` on every side, leaving that much
/// bare frame around it for the floating resize border.
///
/// Deliberately **not** `GtkContainer::set_border_width` on the frame:
/// a `GtkEventBox` creates its event window *inside* its border, so a
/// press on the border would go to the toplevel behind it and never
/// reach [`on_frame_press`] — measured: the first version used the
/// border width and a drag on the edge did nothing. Margins on the
/// child keep the whole frame under the event box's own window.
fn set_float_margin(frame: &gtk::EventBox, px: i32) {
    if let Some(inner) = frame.child() {
        inner.set_margin_start(px);
        inner.set_margin_end(px);
        inner.set_margin_top(px);
        inner.set_margin_bottom(px);
    }
}

/// Move `group`'s panels into its slot, show the active one, set the
/// caption, rebuild the tab bar.
fn fill_group(d: &mut Ui, gi: usize, group: &DockGroup) {
    let contents: Vec<Option<gtk::Widget>> =
        group.panels.iter().map(|p| d.panel_content(*p)).collect();
    let icons: Vec<Option<Pixbuf>> = group.panels.iter().map(|p| d.plugin_icon(*p)).collect();
    // Read live rather than cached at install: a float dragged to a
    // monitor with another scale factor gets its tab icons re-decoded
    // at the next reconcile.
    let scale = d.main_window.scale_factor();
    let g = &mut d.groups[gi];
    for (i, content) in contents.iter().enumerate() {
        let Some(content) = content else {
            continue;
        };
        if !is_child_of(content, &g.slot) {
            unparent(content);
            g.slot.pack_start(content, true, true, 0);
        }
        content.set_visible(i == group.active);
    }
    let title = group.active_panel().title();
    g.title.set_text(title);
    if let Some(win) = &g.float {
        win.set_title(title);
    }
    rebuild_tab_bar(g, group, &icons, scale);
}

/// Rebuild a group's tab bar from scratch — a handful of small widgets,
/// far cheaper than diffing, and it runs only on a dock mutation.
/// `icons` holds each tab's plugin-supplied icon, aligned with
/// `group.panels`.
fn rebuild_tab_bar(g: &mut GroupWidget, group: &DockGroup, icons: &[Option<Pixbuf>], scale: i32) {
    for child in g.tab_bar.children() {
        g.tab_bar.remove(&child);
    }
    if group.panels.len() < 2 {
        g.tab_bar.hide();
        return;
    }
    for (i, panel) in group.panels.iter().enumerate() {
        let own = icons.get(i).and_then(Option::as_ref);
        let tab = build_tab(g.id, i, *panel, own, i == group.active, scale);
        g.tab_bar.pack_start(&tab, false, false, 0);
    }
    g.tab_bar.show();
}

/// Send a hidden panel's content to parking.
fn park(d: &mut Ui, panel: DockPanel) {
    let Some(content) = d.panel_content(panel) else {
        return;
    };
    if !is_child_of(&content, &d.parking) {
        unparent(&content);
        d.parking.add(&content);
    }
}

/// The model carved into the dock area at its last allocated size, or
/// `None` while it has none. The one carve: [`placements`] lays the area
/// out by it and [`panel_notices`] tells plugins where their panels are
/// by it, so the two cannot disagree.
fn carve(d: &Ui) -> Option<DockFrame> {
    let (w, h) = d.area_size;
    (w > 0 && h > 0).then(|| {
        compute_frame(
            DockRect::new(0, 0, w, h),
            &d.layout,
            MIN_EDITOR_W,
            MIN_EDITOR_H,
        )
    })
}

/// The rects every child of the dock area should occupy, from a fresh
/// carve of its current allocation: the editor cell, each docked
/// group's frame, and the splitter of every occupied side. Computed
/// under the dock borrow and *applied* outside it — see
/// [`on_area_allocated`].
fn placements(d: &Ui) -> Vec<(gtk::Widget, DockRect)> {
    let Some(frame) = carve(d) else {
        return Vec::new();
    };
    let mut out = vec![(d.editor_cell.clone(), frame.editor)];
    for band in &frame.bands {
        out.push((
            d.splitters[side_index(band.side)].clone().upcast(),
            band.splitter,
        ));
        for (gid, rect) in &band.groups {
            if let Some(g) = d.groups.iter().find(|g| g.id == *gid && g.float.is_none()) {
                out.push((g.frame.clone().upcast(), *rect));
            }
        }
    }
    out
}

/// Place one child of the dock area at `r`. Child allocations in a
/// `GtkLayout` are relative to its own `GdkWindow`, so the rect is
/// used as computed.
fn allocate(area: &gtk::Layout, w: &impl IsA<gtk::Widget>, r: DockRect) {
    let (width, height) = (r.w.max(1), r.h.max(1));
    area.move_(w, r.x, r.y);
    w.set_size_request(width, height);
    w.size_allocate(&gtk::Allocation::new(r.x, r.y, width, height));
}

/// Ask for a fresh layout pass over the dock area; the carve happens
/// in [`on_area_allocated`] when GTK gets there.
fn relayout(d: &Ui) {
    d.area.queue_resize();
}

/// `size-allocate` on the dock area: carve and place the children,
/// from inside the pass GTK is already running.
///
/// **Why it allocates directly rather than only requesting.** A first
/// version did `move_` + `set_size_request` here and relied on GTK to
/// run another pass; measured on GTK 3.24, a resize queued from
/// inside `size-allocate` re-allocates only the *children* that
/// queued it, at the size they already had, and never re-runs
/// `gtk_layout_size_allocate` — so nothing moved and every child sat
/// at its minimum size in the corner. Allocating the children here,
/// with `WidgetExt::size_allocate`, is what `gtk_layout_size_allocate`
/// itself does and needs no second pass. The request is still set so
/// the class handler's own allocation agrees with ours in steady
/// state, which keeps each child at one real allocation per pass.
///
/// **Why the allocation happens outside the dock borrow.** A child's
/// `size_allocate` runs its own handlers synchronously — the Document
/// Map overlay's, which reads the dock through [`is_visible`] — so
/// allocating under the borrow made that read decline and the
/// viewport box skip a re-centre (measured: the declined call's
/// backtrace ran through `allocate` → `size_allocate_trampoline` →
/// `docmap::refresh` → `is_visible`). The carve is snapshotted under
/// the borrow and applied after it drops.
///
/// A declined (re-entrant) carve asks for another pass from an idle
/// rather than being dropped, since a missed pass leaves the bands
/// laid out for the previous size until something else moves.
///
/// A plugin panel whose group a pass moves or resizes is owed a
/// `DMN_FLOATDROPPED`, and this is where every relayout lands — a window
/// or band resized, a splitter dragged, and each reconcile's own
/// `queue_resize` — but it cannot be sent from here: the borrow is live,
/// and this runs at every step of a live resize. The pass queues
/// [`schedule_placement_check`], which tells the plugins from an idle.
fn on_area_allocated(w: i32, h: i32) {
    let plan = with_dock(|d| {
        d.area_size = (w, h);
        if !d.plugin_panels.is_empty() {
            schedule_placement_check();
        }
        (d.area.clone(), placements(d))
    });
    match plan {
        Some((area, plan)) => {
            for (widget, rect) in &plan {
                allocate(&area, widget, *rect);
            }
        }
        None => {
            glib::idle_add_local_once(|| {
                crate::at_callback_boundary("dock:area:relayout_retry", (), || {
                    with_dock(|d| relayout(d));
                });
            });
        }
    }
}

// --- public entry points -------------------------------------------------------------

/// Cold-start restore of the whole arrangement: the model from
/// `Shell::restored_dock_layout` (persisted `<dock>`, else the legacy
/// migration — the precedence lives on the shell, shared by all three
/// backends), gated on the workspace panel actually having a root,
/// floats clamped back into reach of the main window, then one
/// reconcile. Runs from `run()` after the session is loaded and before
/// the window is shown, so the first paint carries the arrangement.
pub(crate) fn apply_saved() {
    let Some((mut layout, saved_root, geometry)) = with_state(|st| {
        (
            st.shell.restored_dock_layout(),
            st.shell.saved_workspace_session().and_then(|w| w.root),
            st.shell.saved_window_geometry(),
        )
    }) else {
        return;
    };
    // Only reopen a root that still exists; and a layout claiming the
    // workspace visible with no root degrades to "hidden, remembered
    // where it was" rather than presenting an empty husk.
    let root = saved_root.filter(|r| r.is_dir());
    if root.is_none() && layout.is_visible(DockPanel::Workspace) {
        layout.hide(DockPanel::Workspace);
    }
    // Plugin panels are kept: their groups wait for the widgets their
    // plugins register, and the startup load pass
    // (`crate::plugin::restore_panel_plugins`) loads the plugins that
    // supply them, runs each panel's own command, and parks whatever no
    // loaded plugin can supply — one a Windows-written session names for
    // a Windows-only plugin included — so nothing is left on screen
    // empty.
    // A float rect persisted on a bigger display (or hand-edited to
    // the moon) must stay retrievable. The main window is not realized
    // yet at this point, so the area is its saved geometry, falling
    // back to the primary monitor.
    let area = with_dock(|d| root_rect(&d.main_window))
        .flatten()
        .or_else(|| geometry_rect(geometry))
        .or_else(primary_monitor_rect);
    if let Some(area) = area {
        layout.clamp_floating_to_area(area);
    }
    let workspace_visible = layout.is_visible(DockPanel::Workspace);
    with_dock(|d| d.layout = layout);
    if let Some(root) = root {
        crate::workspace::restore_root(&root, workspace_visible);
    }
    apply_layout();
}

fn primary_monitor_rect() -> Option<DockRect> {
    let display = gdk::Display::default()?;
    let monitor = display.primary_monitor().or_else(|| display.monitor(0))?;
    let r = monitor.geometry();
    Some(DockRect::new(r.x(), r.y(), r.width(), r.height()))
}

/// Show or hide `panel` through the model and reconcile. A show on an
/// already-open panel makes it the active tab of its group. The
/// per-panel modules call this after their own preparation (the
/// workspace populates its tree first; a hide cancels its walk).
pub(crate) fn set_panel_visible(panel: DockPanel, visible: bool) {
    let changed = with_dock(|d| {
        if visible {
            d.layout.show(panel);
            true
        } else {
            let was = d.layout.is_visible(panel);
            if was {
                d.layout.hide(panel);
            }
            was
        }
    });
    if changed == Some(true) {
        apply_layout();
    }
}

/// Whether `panel` is open (docked, tabbed or floating).
pub(crate) fn is_visible(panel: DockPanel) -> bool {
    with_dock(|d| d.layout.is_visible(panel)).unwrap_or(false)
}

/// The band width to mirror into the legacy `<workspace>` /
/// `<docmap>` session fields: the size of the side the panel is
/// docked on, else its default side's stored size. Downgrade
/// tolerance only — a dock-aware build restores from `<dock>`.
pub(crate) fn legacy_band_width(panel: DockPanel) -> i32 {
    with_dock(|d| {
        let side = match d.layout.group_of(panel).map(|g| g.location) {
            Some(DockLocation::Side(s)) => s,
            _ => panel.default_side(),
        };
        d.layout.side_size(side)
    })
    .unwrap_or(0)
}

thread_local! {
    /// Set by [`freeze_session`] once the quit has captured the layout.
    static SESSION_FROZEN: Cell<bool> = const { Cell::new(false) };
}

/// Push the model into the shell's session cache so the next
/// `save_session` persists it. Called after every mutation and from
/// the autosave / shutdown path. A no-op once [`freeze_session`] has
/// run.
pub(crate) fn sync_to_shell() {
    if SESSION_FROZEN.with(Cell::get) {
        return;
    }
    if let Some(session) = with_dock(|d| d.layout.to_session()) {
        with_state(|st| st.shell.set_dock_session(Some(session)));
    }
}

/// Stop the layout reaching the session from here on. Called by
/// `crate::quit` straight after it captures the layout and before the
/// plugins hear they are shutting down, so the arrangement saved is the
/// one the user left: a plugin that hides or shows its panel from
/// `NPPN_SHUTDOWN` changes the model — and so, without this, the session
/// the next start restores. Win32 gets the same result by declining its
/// plugins' messages during shutdown.
pub(crate) fn freeze_session() {
    SESSION_FROZEN.with(|f| f.set(true));
}

/// Drive the View-menu checks and toolbar toggles from the model.
fn sync_indicators() {
    if let Some((workspace, docmap)) = with_dock(|d| {
        (
            d.layout.is_visible(DockPanel::Workspace),
            d.layout.is_visible(DockPanel::DocMap),
        )
    }) {
        crate::workspace::sync_indicators(workspace);
        crate::docmap::sync_indicators(docmap);
    }
}

/// Close a panel from its group's caption ✕ (or a float's WM close).
/// Routes to the per-panel hide path rather than mutating the model
/// directly — the ✕ must behave exactly like the View toggle's hide
/// half (the workspace one cancels an in-flight Unfold All).
fn close_panel(panel: DockPanel) {
    match panel {
        DockPanel::Workspace => crate::workspace::set_visible(false),
        DockPanel::DocMap => crate::docmap::set_visible(false),
        // Closing a plugin's panel owes the plugin a `DMN_CLOSE`, sent
        // before the panel hides — how a plugin keeps a "Show Console"
        // style menu check in step with what the user can see.
        DockPanel::Plugin(_) => crate::plugin::close_plugin_panel(panel),
    }
}

fn close_active_panel(id: u32) {
    let panel = with_dock(|d| d.layout.group(id).map(DockGroup::active_panel)).flatten();
    if let Some(panel) = panel {
        close_panel(panel);
    }
}

// --- plugin panels -------------------------------------------------------------------
//
// The `NPPM_DMM*` handlers reach these from inside the NPPM dispatch's
// state borrow, so the ones that change the model change *only* the
// model and mark `Ui::dirty`; the dispatch reconciles once its borrow
// has ended ([`take_dirty`]). None of them calls `with_state`. Their
// only widget work is on widgets not yet in the window's tree:
// registration builds the panel's scrolled container and watches it.
// The one thing here that takes a container out of the tree is
// [`retire_departed_plugin_panels`], and it runs from an idle, not from
// a handler.

/// The container a plugin panel's widget lives in, which is what the dock
/// then shows, hides and moves: a scrolled window, so a panel smaller
/// than the widget's minimum size scrolls instead of painting over its
/// neighbour.
///
/// A plugin's widget may ask for any minimum — a label that does not
/// wrap, a row of buttons — and `GtkLayout` allocates a child no smaller
/// than its minimum. Measured with `example-hello`'s panel in an 80 px
/// left band: its label drew across the splitter into the editor. The
/// built-in panels never met this, because their content already
/// scrolls; a plugin's need not. Scrollbars appear only when the panel
/// is smaller than the widget asks for.
///
/// A widget that scrolls by itself (a text view, a tree view) goes in
/// directly; anything else through a viewport with no frame, so the
/// panel looks as it would without the wrapper. The host shows the
/// widget itself once, here, as Notepad++ shows `hClient` — the one
/// property of the plugin's widget it sets. After that, showing and
/// hiding the panel shows and hides this container.
fn scrolled_content(widget: &gtk::Widget) -> gtk::ScrolledWindow {
    let scrolled = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    scrolled.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
    scrolled.set_shadow_type(gtk::ShadowType::None);
    if widget.is::<gtk::Scrollable>() {
        scrolled.add(widget);
    } else {
        let viewport = gtk::Viewport::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        viewport.set_shadow_type(gtk::ShadowType::None);
        viewport.add(widget);
        viewport.show();
        scrolled.add(&viewport);
    }
    widget.show();
    scrolled
}

/// Register a plugin's docking dialog as a dock panel — the commit half
/// of `crate::plugin::register_dock_dialog`, which has checked the widget.
///
/// `adopt` takes the host's own reference to the widget and is called
/// only once every refusal below has been ruled out, under the same
/// borrow as the commit. That order is load-bearing: adopting sinks a
/// floating reference, so a registration refused *after* adopting would
/// drop the only reference and finalize the plugin's widget out from
/// under it. Refused, the widget is never touched.
///
/// The widget goes into its [`scrolled_content`] here, which is watched
/// ([`watch_holder`]) and joins the tree at the reconcile the dispatch
/// runs afterwards.
///
/// Registrations whose widgets have left wait for the retirement idle
/// and count against no cap of their own, so they are bounded here: a
/// plugin that registers, takes the widget out and registers again in a
/// loop would otherwise grow the list, and hold a container per turn of
/// it, until control returned to the main loop.
pub(crate) fn register_plugin_panel(
    spec: PluginPanelSpec,
    adopt: impl FnOnce() -> gtk::Widget,
) -> Result<(), &'static str> {
    with_dock(|d| {
        let live = || d.plugin_panels.iter().filter(|p| p.live());
        if live().any(|p| std::ptr::eq(p.handle, spec.handle)) {
            return Err("that widget is already registered");
        }
        if live().any(|p| p.panel == spec.panel) {
            return Err("that panel is already registered");
        }
        if live().count() >= codepp_core::dock::MAX_PLUGIN_PANELS {
            return Err("the plugin panel cap is reached");
        }
        if d.plugin_panels.iter().filter(|p| !p.live()).count()
            >= codepp_core::dock::MAX_PLUGIN_PANELS
        {
            return Err("too many earlier registrations are still waiting to be retired");
        }
        let widget = adopt();
        let content = scrolled_content(&widget).upcast();
        watch_holder(&widget);
        let serial = NEXT_REGISTRATION.with(|next| next.replace(next.get() + 1));
        d.plugin_panels.push(PluginPanel {
            panel: spec.panel,
            widget,
            content,
            handle: spec.handle,
            tb_data: spec.tb_data,
            name: spec.name,
            module_name: spec.module_name,
            caller: spec.caller,
            icon: spec.icon,
            told: PanelTold::default(),
            serial,
        });
        // Where the panel opens the first time it is shown, from the
        // plugin's own `DWS_DF_CONT_*` preference — never over a
        // position the user or a restored session has since given it.
        if let Some(side) = spec.initial_side {
            d.layout.set_initial_side(spec.panel, side);
        }
        // A panel parked because no loaded plugin could supply it comes
        // back where it was the moment its widget arrives — the way
        // Notepad++ shows a panel it saved open when its plugin registers
        // it.
        d.layout.unpark(&[spec.panel]);
        // A restored layout can already name this panel, its group
        // waiting since startup for the widget only registration
        // supplies. So the tree needs a reconcile even when the model did
        // not change.
        d.dirty = true;
        Ok(())
    })
    .unwrap_or(Err("the dock is busy (a re-entrant registration)"))
}

/// Ask for a retirement pass whenever anything is taken out of the
/// container [`scrolled_content`] put `widget` in.
///
/// That is every way a plugin can take its widget out of the panel: it
/// removes the widget to put it somewhere else, it removes a wrapper it
/// had put the widget in, or it destroys the widget — GTK takes a
/// widget out of its parent as its dispose begins. The container is the
/// host's own, so the handler lives exactly as long as the registration
/// it serves; watching the plugin's widget instead would leave a handler
/// on the plugin's object for the host to track and disconnect. The one
/// departure this does not see — the widget taken out of the plugin's
/// own wrapper while the wrapper stays — is caught by the next
/// [`apply_layout`].
fn watch_holder(widget: &gtk::Widget) {
    let Some(holder) = widget
        .parent()
        .and_then(|p| p.downcast::<gtk::Container>().ok())
    else {
        return;
    };
    holder.connect_remove(|_, _| {
        crate::at_callback_boundary("dock:plugin_panel:holder_remove", (), schedule_retirement);
    });
}

/// Queue one retirement pass ([`retire_departed_plugin_panels`]) from an
/// idle; further calls before it starts are absorbed by it.
///
/// Never retires on the spot, for two reasons. A plugin may take its
/// widget out and put it somewhere else — or straight back — in one
/// call, and one that holds no reference of its own is kept alive in
/// between only by the host's, which retirement releases; waiting until
/// control is back in the main loop keeps that working. And the call
/// that matters most comes from inside the holder's `remove` signal,
/// where retiring would drop the container still emitting it: a build
/// that did so crashed with a segmentation fault. Safe to call from
/// anywhere, the dock borrow included — a plugin's signal handler can
/// take its widget out during a reconcile — since it only sets a flag
/// and adds an idle.
fn schedule_retirement() {
    if RETIRE_PENDING.with(|p| p.replace(true)) {
        return;
    }
    glib::idle_add_local_once(|| {
        crate::at_callback_boundary(
            "dock:plugin_panel:retire",
            (),
            retire_departed_plugin_panels,
        );
    });
}

/// Record the command that reopens `panel` at the next start, with the
/// seal the shell made for it — see
/// `UiPlatform::record_panel_open_command`. Model only; persisted by the
/// reconcile that follows the registration.
pub(crate) fn set_open_command(
    panel: DockPanel,
    command: i32,
    seal: Option<codepp_core::dock::CommandSeal>,
) {
    with_dock(|d| d.layout.set_open_command(panel, command, seal));
}

/// `NPPM_DMMSHOW`: show the panel registered for `handle` and bring it to
/// the front of its group. `false` for a handle nothing is registered
/// under. Model only — see [`take_dirty`].
pub(crate) fn show_plugin_panel(handle: *mut std::ffi::c_void) -> bool {
    with_dock(|d| {
        let Some(panel) = d.plugin_panel_by_handle(handle).map(|p| p.panel) else {
            return false;
        };
        d.layout.show(panel);
        d.layout.activate(panel);
        d.dirty = true;
        request_panel_focus(panel);
        true
    })
    .unwrap_or(false)
}

/// `NPPM_DMMHIDE`: hide the panel registered for `handle`. The
/// registration survives, and so does the panel's position — a later
/// `NPPM_DMMSHOW` reopens it where it was. No `DMN_CLOSE`: the plugin
/// asked. Model only — see [`take_dirty`].
pub(crate) fn hide_plugin_panel(handle: *mut std::ffi::c_void) -> bool {
    with_dock(|d| {
        let Some(panel) = d.plugin_panel_by_handle(handle).map(|p| p.panel) else {
            return false;
        };
        d.layout.hide(panel);
        d.dirty = true;
        true
    })
    .unwrap_or(false)
}

/// `NPPM_DMMVIEWOTHERTAB`: show the panel registered under `name` — its
/// plugin's raw `pszName`, which is what the plugin knows — and make it
/// the front tab of its group. A hidden panel is shown first, since
/// "view" can only mean "put it in front of the user". Model only.
pub(crate) fn view_plugin_panel(name: &str) -> bool {
    with_dock(|d| {
        let Some(panel) = d
            .plugin_panels
            .iter()
            .find(|p| p.live() && p.name == name)
            .map(|p| p.panel)
        else {
            return false;
        };
        d.layout.show(panel);
        d.layout.activate(panel);
        d.dirty = true;
        request_panel_focus(panel);
        true
    })
    .unwrap_or(false)
}

thread_local! {
    /// The plugin panel a `NPPM_DMMSHOW` or `NPPM_DMMVIEWOTHERTAB` asked
    /// to give keyboard focus — see [`request_panel_focus`].
    static PANEL_FOCUS: Cell<Option<DockPanel>> = const { Cell::new(None) };
    /// Set while [`apply_requested_panel_focus`] is moving focus.
    static PANEL_FOCUSING: Cell<bool> = const { Cell::new(false) };
}

/// Ask for `panel`'s widget to take keyboard focus once the dispatch's
/// reconcile has put it on screen.
///
/// Notepad++ moves focus to a panel's `hClient` whenever a plugin shows
/// it with `NPPM_DMMSHOW` or brings it forward with
/// `NPPM_DMMVIEWOTHERTAB` (measured on Windows, DESIGN.md §7.4); Win32
/// and Cocoa do the same. The handlers run inside the dispatch, before
/// the tree has caught up, so they only record the request; the last
/// one wins.
fn request_panel_focus(panel: DockPanel) {
    PANEL_FOCUS.with(|f| f.set(Some(panel)));
}

/// Give keyboard focus to the panel [`request_panel_focus`] named, if
/// it is still registered and shown, and forget the request either way.
/// Runs after the NPPM dispatch's reconcile with no borrow held: a focus
/// change emits `focus-out-event` / `focus-in-event` on the plugin's own
/// widgets, whose handlers may send `NPPM_*`. A request made while a move
/// is under way is dropped, so a plugin answering `focus-in-event` with
/// `NPPM_DMMSHOW` cannot recurse — the latch Win32 and Cocoa keep.
pub(crate) fn apply_requested_panel_focus() {
    let Some(panel) = PANEL_FOCUS.with(Cell::take) else {
        return;
    };
    if PANEL_FOCUSING.with(Cell::get) {
        tracing::debug!(
            panel = panel.persist_key(),
            "panel focus requested during a focus move; dropped"
        );
        return;
    }
    let widget = with_dock(|d| {
        d.plugin_panels
            .iter()
            .find(|p| p.live() && p.panel == panel)
            .map(|p| p.widget.clone())
    })
    .flatten();
    let Some(widget) = widget else {
        tracing::debug!(
            panel = panel.persist_key(),
            "panel focus requested for a panel no longer registered; dropped"
        );
        return;
    };
    let window = widget
        .toplevel()
        .and_then(|t| t.downcast::<gtk::Window>().ok())
        .filter(|_| widget.is_visible());
    let Some(window) = window else {
        tracing::debug!(
            panel = panel.persist_key(),
            "panel focus requested for a panel not on screen; dropped"
        );
        return;
    };
    PANEL_FOCUSING.with(|f| f.set(true));
    let _clear = PanelFocusing;
    // A floating group's window is never focused on map; this is the ask
    // that focuses it. Only while Code++ is the active application: a
    // plugin's timer must not pull it in front of another one. Otherwise
    // the widget below is focused within its window, for when the user
    // comes back, as Win32's `SetFocus` does.
    if !window.is_active() && focus_now().is_some() {
        window.present();
    }
    // Focus already inside the panel stays where it is.
    if window
        .focused_widget()
        .is_some_and(|f| f == widget || f.is_ancestor(&widget))
    {
        return;
    }
    // The plugin's widget is often a container that takes no keys:
    // `child_focus` focuses it, or the first descendant that can be.
    if !widget.child_focus(gtk::DirectionType::TabForward) {
        tracing::debug!(
            panel = panel.persist_key(),
            "panel has no widget that takes keyboard focus"
        );
    }
}

/// Clears [`PANEL_FOCUSING`] on drop, the unwinding path included.
struct PanelFocusing;

impl Drop for PanelFocusing {
    fn drop(&mut self) {
        PANEL_FOCUSING.with(|f| f.set(false));
    }
}

/// Where keyboard focus was before a plugin load pass, for
/// [`return_focus`]: the active window and its focus widget, or `None`
/// when no window of Code++ was active.
pub(crate) fn focus_now() -> Option<(gtk::Window, Option<gtk::Widget>)> {
    gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|t| t.downcast::<gtk::Window>().ok())
        .find(GtkWindowExt::is_active)
        .map(|w| {
            let focus = w.focused_widget();
            (w, focus)
        })
}

/// Put keyboard focus back where [`focus_now`] found it, if a plugin
/// load pass moved it — Win32's and Cocoa's `return_focus`, for the same
/// reason: Notepad++ has focus back on the editor by `NPPN_READY`
/// (measured on Windows), and a lazy load mid-session would otherwise
/// leave what the user types next going into a panel a restored command
/// or `NPPN_TBMODIFICATION` showed. A window hidden since, or a widget
/// that has left it or been hidden, is left alone. Runs with no borrow
/// held, for the reason [`apply_requested_panel_focus`] gives.
pub(crate) fn return_focus(before: Option<&(gtk::Window, Option<gtk::Widget>)>) {
    let Some((window, focus)) = before else {
        // Code++ was in the background: the editor gets focus for when
        // the user comes back.
        if let Some(editor) = with_state(|st| st.editor_widget()) {
            editor.grab_focus();
        }
        return;
    };
    if !window.is_visible() {
        return;
    }
    // Not while the user has moved to another application meanwhile.
    if !window.is_active() && focus_now().is_some() {
        window.present();
    }
    let Some(focus) = focus else {
        return;
    };
    if window.focused_widget().as_ref() == Some(focus) {
        return;
    }
    if focus.is_visible() && focus.is_ancestor(window) {
        focus.grab_focus();
    }
}

/// `NPPM_DMMGETPLUGINHWNDBYNAME`: the handle of the first standing
/// registration, in the order they were made, that `module` registered
/// — under the window name `window` when one is given. See
/// [`codepp_plugin_host::docking::answers_hwnd_lookup`] for the match.
pub(crate) fn plugin_panel_handle_by_module(
    module: &str,
    window: Option<&str>,
) -> Option<*mut std::ffi::c_void> {
    with_dock(|d| {
        d.plugin_panels
            .iter()
            .find(|p| {
                p.live()
                    && codepp_plugin_host::docking::answers_hwnd_lookup(
                        &p.module_name,
                        &p.name,
                        module,
                        window,
                    )
            })
            .map(|p| p.handle)
    })
    .flatten()
}

/// The `tTbData` the panel registered for `handle` was registered with,
/// for `NPPM_DMMUPDATEDISPINFO` to re-read.
pub(crate) fn plugin_panel_tb_data(
    handle: *mut std::ffi::c_void,
) -> Option<*const codepp_plugin_host::TbData> {
    with_dock(|d| d.plugin_panel_by_handle(handle).map(|p| p.tb_data)).flatten()
}

/// Take a re-read `pszName` / `pszModuleName` for the panel registered
/// for `handle`: what `NPPM_DMMVIEWOTHERTAB` and
/// `NPPM_DMMGETPLUGINHWNDBYNAME` match, which a plugin addresses by its
/// *current* name.
///
/// The caption does not move, and that is deliberate rather than an
/// omission — the same call Win32 makes. A panel's title is its interned
/// identity, and `session.xml` keys the panel's remembered position on
/// it, so a caption that followed the plugin would either lose the
/// user's layout on every rename or need a second, divergent name to
/// persist under.
pub(crate) fn rename_plugin_panel(
    handle: *mut std::ffi::c_void,
    name: String,
    module_name: String,
) {
    with_dock(|d| {
        if let Some(entry) = d
            .plugin_panels
            .iter_mut()
            .find(|p| p.live() && std::ptr::eq(p.handle, handle))
        {
            entry.name = name;
            entry.module_name = module_name;
        }
    });
}

/// Whether a `NPPM_DMM*` handler changed the model since the last
/// reconcile, clearing the mark. The NPPM dispatch asks once its state
/// borrow has ended and runs [`apply_layout`] if so. A reconcile for any
/// other reason clears it too, since it catches the tree up with
/// everything.
pub(crate) fn take_dirty() -> bool {
    with_dock(|d| std::mem::take(&mut d.dirty)).unwrap_or(false)
}

/// Whom to tell about `panel`: its registered handle and its registrant,
/// or `None` if no live widget is registered for it.
pub(crate) fn plugin_panel_notify_target(
    panel: DockPanel,
) -> Option<(*mut std::ffi::c_void, Option<usize>)> {
    with_dock(|d| {
        d.plugin_panels
            .iter()
            .find(|p| p.live() && p.panel == panel)
            .map(|p| (p.handle, p.caller))
    })
    .flatten()
}

/// Whether a queued notice still says something true about its panel
/// when its turn to be sent comes — checked by
/// `crate::plugin::deliver_dock_notices`, since a plugin's handler for an
/// earlier notice may have changed the layout since this one was queued.
///
/// The registration the notice is about must still stand — a handler may
/// have taken its widget out, moving or destroying it. It is found by its
/// serial, not by the widget's address: a registration retired since, its
/// widget released, can be followed by a new one for the same panel at
/// the same address, which is owed notices of its own and not this one.
/// And what the notice says must still hold of the model, by the shared
/// rule in `codepp_plugin_host::docking::still_applies`: a `DMN_SWITCHIN`
/// only for a panel still in front, a `DMN_FLOATDROPPED` only for one
/// still in a group, anything else as queued.
pub(crate) fn notice_still_applies(notice: &DockNotice) -> bool {
    with_dock(|d| {
        let live = d
            .plugin_panels
            .iter()
            .any(|p| p.live() && p.serial == notice.serial);
        live && codepp_plugin_host::docking::still_applies(&d.layout, notice.panel, notice.code)
    })
    .unwrap_or(false)
}

/// Whether a live widget is registered for plugin `panel`.
pub(crate) fn is_plugin_panel_registered(panel: DockPanel) -> bool {
    with_dock(|d| d.plugin_panels.iter().any(|p| p.live() && p.panel == panel)).unwrap_or(false)
}

/// Whether `widget` is the host's, for a plugin naming it as the parent
/// of a Scintilla widget it asks the host to make
/// (`crate::plugin::create_plugin_scintilla`): in the main window or one
/// of the dock's windows, and not inside a plugin panel's container while
/// that panel's own widget is there. `None` when the dock cannot be asked:
/// not installed, or asked from inside its own borrow.
///
/// A plugin panel's widget and anything inside it are the plugin's,
/// wherever the panel is docked or parked. So, by this test, is the
/// viewport the host may have put around the panel's widget, which is
/// inside the host's container too — the caller refuses that one as a
/// `GtkBin` holding a widget. Once the plugin has taken its widget out,
/// what is left in the container is the host's.
///
/// Reads the widget tree without taking a reference to anything in it —
/// equality and `is_ancestor` only — because a container a plugin made
/// and has not sunk is floating, and a wrapper adopting that reference
/// would finalize it when dropped. Called from inside the NPPM dispatch's
/// state borrow; asks nothing of the state.
pub(crate) fn is_host_widget(widget: &gtk::Widget) -> Option<bool> {
    with_dock(|d| {
        // `is_ancestor` is false for the widget itself, so "inside the
        // host's container" is what covers the panel's own widget too.
        let in_a_panel = d
            .plugin_panels
            .iter()
            .any(|p| p.live() && widget.is_ancestor(&p.content));
        !in_a_panel
            && host_windows(d)
                .iter()
                .any(|w| widget == w.upcast_ref::<gtk::Widget>() || widget.is_ancestor(w))
    })
}

/// Whether `widget` is one of the windows the dock owns — the main
/// window, a floating group's window, a pooled one, or the drop hint —
/// for `NPPM_MODELESSDIALOG`, which must not take one of them for a
/// plugin's dialog. `None` when the dock cannot be asked.
pub(crate) fn is_host_window(widget: &gtk::Widget) -> Option<bool> {
    with_dock(|d| {
        host_windows(d)
            .iter()
            .any(|w| widget == w.upcast_ref::<gtk::Widget>())
    })
}

/// Every toplevel the dock owns.
fn host_windows(d: &Ui) -> Vec<gtk::Window> {
    let mut windows = vec![d.main_window.clone(), d.hint.clone()];
    windows.extend(d.groups.iter().filter_map(|g| g.float.clone()));
    windows.extend(d.float_pool.iter().cloned());
    windows
}

/// Drop the registrations whose widgets have left the host's container —
/// the plugin moved the widget elsewhere or destroyed it — and close
/// their panels. Runs only from the idle [`schedule_retirement`] adds;
/// see there for why never on the spot.
///
/// Closing is the honest outcome: nothing is left to show, and the plugin
/// registers the widget again, or a fresh one, if it wants the panel back
/// — the dropped registration no longer stands in its way, and the layout
/// still remembers where the panel was. No `DMN_CLOSE`: the plugin took
/// the widget away itself, as with `NPPM_DMMHIDE`.
///
/// Stands down while a caption or tab drag is live, and the drag's end
/// asks again ([`resume_deferred_retirement`]). A reconcile rebuilds the
/// tab bar and can dismantle the group whose widget holds the drag's
/// pointer grab, and closing a panel mid-drag leaves the drop to put it
/// back.
fn retire_departed_plugin_panels() {
    // First, so a panic below cannot leave every later departure
    // waiting on a pass that never comes.
    RETIRE_PENDING.with(|p| p.set(false));
    // The registrations leave the model under one borrow and are owned
    // out here from then on, so however the rest ends — a panic included
    // — the host's references are released with no borrow held.
    let Some(departed) = with_dock(|d| {
        if d.drag.is_some() {
            RETIRE_AFTER_DRAG.with(|f| f.set(true));
            return None;
        }
        let (live, departed): (Vec<PluginPanel>, Vec<PluginPanel>) =
            std::mem::take(&mut d.plugin_panels)
                .into_iter()
                .partition(PluginPanel::live);
        d.plugin_panels = live;
        Some(departed)
    })
    .flatten() else {
        return;
    };
    // Each host container stays wherever the dock last put it — a slot,
    // or parking — and is taken out, or it would keep its share of a
    // group that goes on showing other panels. A GTK call, so outside the
    // borrow: moving a widget can run signal handlers synchronously.
    for p in &departed {
        unparent(&p.content);
    }
    let closed = with_dock(|d| {
        let mut closed: Vec<DockPanel> = Vec::new();
        for p in &departed {
            // A plugin that took its widget away and registered a
            // replacement under the same name before this idle ran — a
            // natural way to rebuild a panel — holds the panel again.
            // Closing it now would take away the replacement. Once each:
            // a plugin can take two widgets registered in turn under one
            // name away before this runs.
            if closed.contains(&p.panel) || d.plugin_panels.iter().any(|q| q.panel == p.panel) {
                continue;
            }
            // Parked too: the startup load pass parks a panel it finds
            // unregistered, and one that departed during that pass would
            // otherwise be saved as open.
            if d.layout.is_visible(p.panel) || d.layout.is_parked(p.panel) {
                d.layout.hide(p.panel);
                closed.push(p.panel);
            }
        }
        closed
    })
    .unwrap_or_else(|| {
        // Nothing between the two borrows can hold the dock, so this is
        // not expected — but if it happens the panels stay open with
        // nothing in them, and a warning is the only record of why.
        tracing::warn!(
            retired = departed.len(),
            "retired plugin panel registrations but could not close their panels: the dock was busy"
        );
        Vec::new()
    });
    for panel in closed {
        tracing::info!(
            panel = panel.persist_key(),
            "a plugin took its dock panel's widget out of the host's container, moving or \
             destroying it; closing the panel"
        );
    }
    // Dropping the host's reference finalizes a widget its plugin took
    // out without keeping a reference of its own, and the plugin's
    // `destroy` handlers — which may call `NPPM_*` — must not find the
    // dock borrowed. None of these containers holds the plugin's widget
    // any more, so dropping them destroys nothing of it.
    drop(departed);
    // Always, not only when something was retired: a reconcile between
    // the plugin taking its widget out and putting it back parked the
    // container (reconcile step 4b), and this puts it back in its slot.
    apply_layout();
}

/// Ask again for the retirement pass a drag made stand down. Called
/// wherever a caption or tab drag ends.
fn resume_deferred_retirement() {
    if RETIRE_AFTER_DRAG.with(|f| f.replace(false)) {
        schedule_retirement();
    }
}

/// A copy of the model, for decisions that also need the shell — which
/// cannot be asked while the dock is borrowed.
pub(crate) fn layout_snapshot() -> Option<DockLayout> {
    with_dock(|d| d.layout.clone())
}

/// Apply a model-only change `f` and report whether it changed anything,
/// without reconciling — the load pass batches its changes and reconciles
/// once. `false` when the dock is busy.
pub(crate) fn update_layout(f: impl FnOnce(&mut DockLayout) -> bool) -> bool {
    with_dock(|d| f(&mut d.layout)).unwrap_or(false)
}

// --- gesture handlers ------------------------------------------------------------------

/// Caption press: arm a whole-group drag. On an already-floating group
/// the grab offset keeps the pointer where the user pressed, relative to
/// the frame's own origin, so the window moves "in hand"; on a docked
/// group the float opens at [`tear_off_size`] with the pointer at the
/// same fraction along the caption ([`tear_off_grab`]). A press on a
/// floating group also raises it above its floating siblings, without
/// taking focus.
fn on_caption_press(id: u32, ev: &gdk::EventButton) -> glib::Propagation {
    if ev.button() != 1 {
        return glib::Propagation::Proceed;
    }
    let (rx, ry) = root_i32(ev.root());
    with_dock(|d| {
        let Some(gi) = d.group_index(id) else {
            return;
        };
        let g = &d.groups[gi];
        if let Some(window) = g.float.as_ref().and_then(gtk::prelude::WidgetExt::window) {
            window.raise();
        }
        let outer = root_rect(&g.frame).unwrap_or_default();
        // An already-floating group is being *moved*: it keeps its size
        // and the pointer stays where the user pressed. A docked group
        // is being torn off: it opens at the tear-off size.
        let (grab, float_size) = if g.float.is_some() {
            (
                (rx - outer.x, ry - outer.y),
                (outer.w.max(MIN_FLOAT_W), outer.h.max(MIN_FLOAT_H)),
            )
        } else {
            let size = tear_off_size(d.main_window.size());
            (tear_off_grab(rx - outer.x, outer.w, size.0), size)
        };
        d.drag = Some(Drag {
            subject: DragSubject::Group(id),
            group_id: id,
            start: (rx, ry),
            grab,
            float_size,
            armed_tab: None,
            started: false,
            cancelled: false,
        });
    });
    glib::Propagation::Stop
}

/// Tab press: arm a tab switch that becomes a single-panel drag if the
/// pointer travels. A torn-off tab floats at the tear-off size with
/// the grab point mid-caption.
fn on_tab_press(
    id: u32,
    index: usize,
    panel: DockPanel,
    ev: &gdk::EventButton,
) -> glib::Propagation {
    if ev.button() != 1 {
        return glib::Propagation::Proceed;
    }
    let (rx, ry) = root_i32(ev.root());
    with_dock(|d| {
        let size = tear_off_size(d.main_window.size());
        d.drag = Some(Drag {
            subject: DragSubject::Panel(panel),
            group_id: id,
            start: (rx, ry),
            grab: (size.0 / 2, DOCK_CAPTION_H / 2),
            float_size: size,
            armed_tab: Some(index),
            started: false,
            cancelled: false,
        });
    });
    glib::Propagation::Stop
}

/// Pointer motion with the button held on a caption or tab: cross the
/// threshold, then track the drop preview.
fn on_drag_motion(ev: &gdk::EventMotion) -> glib::Propagation {
    let cursor = root_i32(ev.root());
    with_dock(|d| {
        let Some(drag) = d.drag.as_mut() else {
            return;
        };
        if drag.cancelled {
            return;
        }
        if !drag.started {
            let dx = (cursor.0 - drag.start.0).abs();
            let dy = (cursor.1 - drag.start.1).abs();
            if dx < DOCK_DRAG_THRESHOLD && dy < DOCK_DRAG_THRESHOLD {
                return;
            }
            drag.started = true;
            // Once it is a drag, it is no longer a click.
            drag.armed_tab = None;
        }
        let preview = DockRect::new(
            cursor.0 - drag.grab.0,
            cursor.1 - drag.grab.1,
            drag.float_size.0,
            drag.float_size.1,
        );
        let subject = drag.subject;
        if let Some((_, rect)) = resolve_current_drop(d, subject, cursor, preview) {
            show_hint(&d.hint, rect);
        }
    });
    glib::Propagation::Stop
}

/// What a completed gesture asks for, decided under the dock borrow
/// and acted on after it drops.
enum Release {
    /// The model changed; reconcile.
    Apply,
}

/// Button release: commit a drag at the release point, or resolve a
/// click gesture (tab switch) if the pointer is still on what was
/// pressed.
fn on_drag_release(ev: &gdk::EventButton) -> glib::Propagation {
    // Only the button that started the gesture ends it — see
    // `on_splitter_release`. A secondary-button release mid-drag would
    // otherwise commit the move at wherever the pointer happened to be.
    if ev.button() != 1 {
        return glib::Propagation::Proceed;
    }
    release_at(root_i32(ev.root()));
    glib::Propagation::Stop
}

/// What a primary-button release at root point `cursor` does to the
/// model — the body of [`on_drag_release`], apart so it can be driven
/// without synthesizing a GDK event.
fn release_at(cursor: (i32, i32)) {
    let outcome = with_dock(|d| {
        let drag = d.drag.take()?;
        d.hint.hide();
        if drag.cancelled {
            return None;
        }
        // What went while the button was held is neither dropped nor
        // brought forward: a panel its plugin closed (`NPPM_DMMHIDE` from
        // a timer, say), a plugin panel whose widget left the host's
        // container, or a group left with nothing else. `move_panel` puts
        // a closed panel back into the layout, so a drop would reopen it;
        // and a panel whose widget has gone would come back, or come to
        // the front, as an empty group until the retirement pass — held
        // back by this very drag — closed it.
        if subject_has_gone(d, drag.subject) {
            return None;
        }
        if drag.started {
            // Recompute at the release point — the hint followed the
            // pointer, but the model mutation must key on where the
            // button actually went up.
            let preview = DockRect::new(
                cursor.0 - drag.grab.0,
                cursor.1 - drag.grab.1,
                drag.float_size.0,
                drag.float_size.1,
            );
            let (target, _) = resolve_current_drop(d, drag.subject, cursor, preview)?;
            match drag.subject {
                DragSubject::Panel(panel) => d.layout.move_panel(panel, target),
                DragSubject::Group(id) => d.layout.move_group(id, target),
            }
            return Some(Release::Apply);
        }
        let tab = drag.armed_tab?;
        if tab_contains(d, drag.group_id, tab, cursor) {
            d.layout.set_active_index(drag.group_id, tab);
            return Some(Release::Apply);
        }
        None
    })
    .flatten();
    resume_deferred_retirement();
    if let Some(Release::Apply) = outcome {
        apply_layout();
    }
}

/// Whether a gesture's subject stopped standing while the button was
/// held. A panel has gone if it was closed, or if it is a plugin panel
/// whose registrations have all left the host's container — one that
/// never had a registration, a restored panel still waiting for its
/// plugin, has not. A group has gone if every panel in it has, or if
/// the group itself has.
fn subject_has_gone(d: &Ui, subject: DragSubject) -> bool {
    let panel_gone = |panel: DockPanel| {
        let registrations = || d.plugin_panels.iter().filter(move |p| p.panel == panel);
        !d.layout.is_visible(panel)
            || (registrations().next().is_some() && !registrations().any(PluginPanel::live))
    };
    match subject {
        DragSubject::Panel(panel) => panel_gone(panel),
        DragSubject::Group(id) => d
            .layout
            .group(id)
            .is_none_or(|g| g.panels.iter().all(|p| panel_gone(*p))),
    }
}

/// Whether the root point is over tab `index` of group `id` — the
/// "release still on what was pressed" check for a tab switch.
fn tab_contains(d: &Ui, id: u32, index: usize, cursor: (i32, i32)) -> bool {
    d.group_index(id)
        .and_then(|gi| d.groups[gi].tab_bar.children().get(index).cloned())
        .and_then(|tab| root_rect(&tab))
        .is_some_and(|r| r.contains(cursor.0, cursor.1))
}

/// Resolve the drop target + hint rect for the current pointer
/// position. Builds the `DropZones` from live widget rects (floating
/// groups first — they sit above the docked ones) and delegates the
/// decision to the pure core resolver.
fn resolve_current_drop(
    d: &Ui,
    subject: DragSubject,
    cursor: (i32, i32),
    preview: DockRect,
) -> Option<(DropTarget, DockRect)> {
    let mid = root_rect(&d.area)?;
    let mut groups: Vec<(u32, DockRect)> = Vec::new();
    for g in d.groups.iter().filter(|g| g.float.is_some()) {
        if let Some(r) = root_rect(&g.frame) {
            groups.push((g.id, r));
        }
    }
    for g in d.groups.iter().filter(|g| g.float.is_none()) {
        if let Some(r) = root_rect(&g.frame) {
            groups.push((g.id, r));
        }
    }
    let zones = DropZones { mid, groups };
    Some(resolve_drop(&zones, &d.layout, subject, cursor, preview))
}

/// The implicit pointer grab was taken away mid-gesture — a modal
/// appearing, an Alt+Tab, the window iconified. Abandon whatever was in
/// flight without committing, the GTK analogue of Win32's
/// `WM_CAPTURECHANGED` arm: the hint comes down, and a splitter drag's
/// last applied size is written through so the session cache matches
/// what is on screen (the release that would have done it never
/// arrives). Always proceeds.
fn on_grab_broken() -> glib::Propagation {
    let splitter_was_live = with_dock(|d| {
        d.drag = None;
        d.hint.hide();
        d.splitter_drag.take().is_some()
    });
    if splitter_was_live == Some(true) {
        sync_to_shell();
    }
    resume_deferred_retirement();
    glib::Propagation::Proceed
}

/// Esc during a live drag cancels it without committing. Always
/// proceeds so the key still reaches whoever else wants it.
fn on_key_press(ev: &gdk::EventKey) -> glib::Propagation {
    if ev.keyval() == gdk::keys::constants::Escape {
        with_dock(|d| {
            if let Some(drag) = d.drag.as_mut() {
                drag.cancelled = true;
                d.hint.hide();
            }
            // A splitter drag has already applied its intermediate sizes
            // to the model (that is what makes it live), so cancelling
            // means putting the size back where the press found it.
            if let Some(drag) = d.splitter_drag.take() {
                d.layout.set_side_size(drag.side, drag.size_at_start);
                relayout(d);
                // No `sync_to_shell` here: `size_at_start` is what the
                // press found, and every path that changes a side size
                // outside a live drag writes through before another
                // press can happen — so the restored value is already
                // the persisted one.
            }
        });
    }
    glib::Propagation::Proceed
}

/// A press on a floating frame's resize border starts a WM resize
/// drag; the WM then owns the gesture and reports the result through
/// `configure-event`.
fn on_frame_press(id: u32, frame: &gtk::EventBox, ev: &gdk::EventButton) -> glib::Propagation {
    if ev.button() != 1 {
        return glib::Propagation::Proceed;
    }
    let float =
        with_dock(|d| d.group_index(id).and_then(|gi| d.groups[gi].float.clone())).flatten();
    let Some(win) = float else {
        return glib::Propagation::Proceed;
    };
    let (x, y) = ev.position();
    let a = frame.allocation();
    let Some(edge) = resize_edge(
        x as i32,
        y as i32,
        a.width(),
        a.height(),
        FLOAT_RESIZE_BORDER,
    ) else {
        return glib::Propagation::Proceed;
    };
    let (rx, ry) = root_i32(ev.root());
    win.begin_resize_drag(
        edge,
        i32::try_from(ev.button()).unwrap_or(1),
        rx,
        ry,
        ev.time(),
    );
    glib::Propagation::Stop
}

/// A floating toplevel moved or resized (by us, by a WM resize drag,
/// or by the WM clamping it): mirror the live rect into the model.
/// Returns `false` (not handled) so GTK's own configure handling runs;
/// `configure-event` is one of the `bool`-returning signals.
///
/// A move or resize that changed the rect owes the group's plugin panels
/// a `DMN_FLOATDROPPED`, which [`schedule_placement_check`] sends from an
/// idle — never from here, which runs at every step of a drag.
fn on_float_configured(win: &gtk::Window) -> bool {
    let (x, y) = win.position();
    let (w, h) = win.size();
    let plugin_panels = with_dock(|d| {
        let hosted = d
            .groups
            .iter()
            .find(|g| g.float.as_ref() == Some(win))
            .map(|g| g.id);
        if let Some(id) = hosted {
            d.layout.set_floating_rect(id, DockRect::new(x, y, w, h));
        }
        hosted.is_some() && !d.plugin_panels.is_empty()
    });
    if plugin_panels == Some(true) {
        schedule_placement_check();
    }
    false
}

/// WM close on a floating toplevel: hide its active panel, keep the
/// window (never destroyed — pooled by the reconcile that follows).
fn on_float_delete(win: &gtk::Window) -> glib::Propagation {
    let panel = with_dock(|d| {
        d.groups
            .iter()
            .find(|g| g.float.as_ref() == Some(win))
            .and_then(|g| d.layout.group(g.id))
            .map(DockGroup::active_panel)
    })
    .flatten();
    if let Some(panel) = panel {
        close_panel(panel);
    }
    glib::Propagation::Stop
}

// --- side splitters ------------------------------------------------------------------

fn on_splitter_press(side: DockSide, ev: &gdk::EventButton) -> glib::Propagation {
    if ev.button() != 1 {
        return glib::Propagation::Proceed;
    }
    let start = root_i32(ev.root());
    with_dock(|d| {
        d.splitter_drag = Some(SplitterDrag {
            side,
            start,
            size_at_start: d.layout.side_size(side),
        });
    });
    glib::Propagation::Stop
}

/// Splitter drag: compute the *visually clamped* result via the same
/// authority the layout uses, then store that — so the model's size
/// always matches what renders and a drag past the limit has no dead
/// zone on the way back.
fn on_splitter_motion(ev: &gdk::EventMotion) -> glib::Propagation {
    let cursor = root_i32(ev.root());
    with_dock(|d| {
        let Some(drag) = d.splitter_drag else {
            return;
        };
        let proposed = side_drag_size(
            drag.side,
            drag.size_at_start,
            (cursor.0 - drag.start.0, cursor.1 - drag.start.1),
        );
        let (w, h) = d.area_size;
        let mut probe = d.layout.clone();
        probe.set_side_size(drag.side, proposed);
        let frame = compute_frame(
            DockRect::new(0, 0, w, h),
            &probe,
            MIN_EDITOR_W,
            MIN_EDITOR_H,
        );
        let rendered = frame
            .bands
            .iter()
            .find(|b| b.side == drag.side)
            .map(|b| match drag.side {
                DockSide::Left | DockSide::Right => b.rect.w,
                DockSide::Top | DockSide::Bottom => b.rect.h,
            });
        if let Some(rendered) = rendered {
            if rendered != d.layout.side_size(drag.side) {
                d.layout.set_side_size(drag.side, rendered);
                relayout(d);
            }
        }
    });
    glib::Propagation::Stop
}

/// Only the button that started the drag ends it: GDK holds an
/// implicit grab per button, so a stray secondary-button release
/// mid-drag arrives here too and must not end the gesture early.
fn on_splitter_release(ev: &gdk::EventButton) -> glib::Propagation {
    if ev.button() != 1 {
        return glib::Propagation::Proceed;
    }
    // Release is a good moment to write the new size through — when the
    // gesture is still live, i.e. Escape or a broken grab has not
    // already consumed it (each of those settles the model itself). A
    // plain click still arrives here and re-writes the unchanged size,
    // which is idempotent.
    if with_dock(|d| d.splitter_drag.take().is_some()) == Some(true) {
        sync_to_shell();
    }
    glib::Propagation::Stop
}

/// The plugin panel's scrolled container. Display-gated, because it
/// builds real widgets: driven by `crate::display_tests`, which owns the
/// invocation and explains why these cannot be `#[test]`s of their own.
#[cfg(test)]
pub(crate) mod content_tests {
    use super::scrolled_content;
    use codepp_core::dock::MIN_DOCK_BAND_PX;
    use gtk::prelude::*;

    /// Whatever a plugin's widget asks for, the container the dock
    /// allocates asks for less than the narrowest band — across and down,
    /// since a band on the left or right constrains the width and one on
    /// the top or bottom the height. The dock's `GtkLayout` allocates a
    /// child no smaller than its minimum, so this is what stops a panel
    /// painting over its neighbour.
    pub(crate) fn a_plugin_panel_asks_for_less_than_the_narrowest_band() {
        gtk::init().expect("gtk::init failed — no display?");
        // Wide: a label that cannot wrap, like the one that overflowed an
        // 80 px band. Tall: a column of them.
        let wide: gtk::Widget = gtk::Label::new(Some(
            "one line of text, far wider than the narrowest band a panel can be given",
        ))
        .upcast();
        let tall = gtk::Box::new(gtk::Orientation::Vertical, 0);
        for i in 0..12 {
            tall.pack_start(&gtk::Label::new(Some(&format!("row {i}"))), false, false, 0);
        }
        let tall: gtk::Widget = tall.upcast();
        // Shown as a plugin shows its own: GTK 3 gives a hidden widget no
        // size at all, which would make every assertion below vacuous.
        wide.show();
        tall.show_all();
        assert!(
            wide.preferred_width().0 > MIN_DOCK_BAND_PX,
            "the wide fixture must ask for more than the narrowest band"
        );
        assert!(
            tall.preferred_height().0 > MIN_DOCK_BAND_PX,
            "the tall fixture must ask for more than the narrowest band"
        );

        let across = scrolled_content(&wide);
        let down = scrolled_content(&tall);
        // Shown as the dock shows the active panel's container, for the
        // same reason.
        across.show();
        down.show();
        let (across_min, _) = across.preferred_width();
        let (down_min, _) = down.preferred_height();
        assert!(
            across_min < MIN_DOCK_BAND_PX,
            "a wide widget's container asks for {across_min} px across"
        );
        assert!(
            down_min < MIN_DOCK_BAND_PX,
            "a tall widget's container asks for {down_min} px down"
        );

        // The widget is shown, inside a viewport with no frame, inside
        // the container.
        assert!(wide.is_visible(), "the host shows the plugin's widget");
        let viewport = wide
            .parent()
            .and_then(|p| p.downcast::<gtk::Viewport>().ok())
            .expect("a widget that does not scroll goes in through a viewport");
        assert_eq!(viewport.shadow_type(), gtk::ShadowType::None);
        assert_eq!(
            viewport.parent().as_ref(),
            Some(across.upcast_ref::<gtk::Widget>())
        );

        // One that scrolls by itself goes in directly.
        let text: gtk::Widget = gtk::TextView::new().upcast();
        let direct = scrolled_content(&text);
        assert_eq!(
            text.parent().as_ref(),
            Some(direct.upcast_ref::<gtk::Widget>())
        );
    }
}

/// A plugin taking its panel's widget out of the host's container: the
/// moves, wraps, destructions and races the retirement pass exists for.
/// Display-gated, and run from `crate::display_tests`, which owns the one
/// thread GTK was initialised on. Each scenario uses a module name of its
/// own, so none spends another's allowance of panel identities, and ends
/// with nothing of it registered.
#[cfg(test)]
pub(crate) mod departure_tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use codepp_core::dock::{
        DockGroup, DockLocation, DockPanel, DockRect, DockSide, DragSubject, DropTarget,
    };
    use gtk::prelude::*;

    use super::{
        apply_layout, hide_plugin_panel, install, is_child_of, is_plugin_panel_registered,
        is_visible, layout_snapshot, on_grab_broken, release_at, root_rect, set_panel_visible,
        show_plugin_panel, take_dirty, update_layout, with_dock, Drag, DOCK,
    };

    /// A dock with no application around it, installed once on this
    /// thread. Nothing more is needed: the shell-side steps of
    /// `apply_layout` find no state and do nothing.
    pub(crate) fn install_bare_dock() {
        gtk::init().expect("gtk::init failed — no display?");
        if DOCK.with(|d| d.borrow().is_some()) {
            return;
        }
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_default_size(900, 600);
        let area = gtk::Layout::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        let editor_cell: gtk::Widget = gtk::Box::new(gtk::Orientation::Vertical, 0).upcast();
        area.put(&editor_cell, 0, 0);
        window.add(&area);
        let workspace: gtk::Widget = gtk::Box::new(gtk::Orientation::Vertical, 0).upcast();
        let docmap: gtk::Widget = gtk::Box::new(gtk::Orientation::Vertical, 0).upcast();
        install(&window, &area, &editor_cell, &workspace, &docmap);
    }

    /// The rig's window, standing in for the main window.
    pub(crate) fn rig_window() -> gtk::Window {
        with_dock(|d| d.main_window.clone()).expect("the rig is installed")
    }

    /// The rig's editor cell: a widget of the host's own, in the main
    /// window.
    pub(crate) fn rig_editor_cell() -> gtk::Widget {
        with_dock(|d| d.editor_cell.clone()).expect("the rig is installed")
    }

    /// The dock's drop-hint window: a toplevel of the host's own other
    /// than the main window, as a floating group's window is.
    pub(crate) fn rig_hint_window() -> gtk::Window {
        with_dock(|d| d.hint.clone()).expect("the rig is installed")
    }

    /// Run the main loop until nothing is pending — the retirement idle
    /// included.
    pub(crate) fn pump() {
        for _ in 0..10_000 {
            if !gtk::events_pending() {
                return;
            }
            gtk::main_iteration_do(false);
        }
        panic!("the main loop never went idle");
    }

    /// A panel widget as a plugin builds one: a box with a label, shown.
    pub(crate) fn plugin_widget() -> gtk::Widget {
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 0);
        widget.add(&gtk::Label::new(Some("probe")));
        widget.show_all();
        widget.upcast()
    }

    /// The `hClient` a plugin registers `widget` under.
    pub(crate) fn handle(widget: &gtk::Widget) -> *mut std::ffi::c_void {
        widget.as_ptr().cast()
    }

    /// `NPPM_DMMREGASDCKDLG` for `widget`, then the reconcile the NPPM
    /// dispatch runs once its borrow has ended.
    pub(crate) fn register(widget: &gtk::Widget, module: &str, name: &str) -> Option<DockPanel> {
        // A plugin keeps its `tTbData` alive for as long as the panel is
        // registered; a test simply never frees it.
        let tb_data: &'static codepp_plugin_host::TbData =
            Box::leak(Box::new(codepp_plugin_host::TbData {
                h_client: handle(widget),
                psz_name: std::ptr::null(),
                dlg_id: -1,
                u_mask: codepp_plugin_host::DWS_DF_CONT_BOTTOM,
                h_icon_tab: std::ptr::null_mut(),
                psz_add_info: std::ptr::null(),
                rc_float: codepp_plugin_host::TbRect::default(),
                i_prev_cont: -1,
                psz_module_name: std::ptr::null(),
            }));
        let panel = crate::plugin::register_dock_dialog(codepp_plugin_host::DockDialogParams {
            h_client: handle(widget),
            name: name.to_owned(),
            module_name: module.to_owned(),
            add_info: None,
            h_icon_tab: std::ptr::null_mut(),
            rc_float: codepp_plugin_host::TbRect::default(),
            u_mask: codepp_plugin_host::DWS_DF_CONT_BOTTOM,
            dlg_id: -1,
            i_prev_cont: -1,
            tb_data: std::ptr::from_ref(tb_data),
            caller: None,
        });
        settle_dispatch();
        panel
    }

    /// Run `f` while the dock is borrowed, as a plugin's handler for a
    /// signal the dock's own layout pass emits would run.
    pub(crate) fn with_the_dock_busy<R>(f: impl FnOnce() -> R) -> R {
        with_dock(|_| f()).expect("the dock is installed and free")
    }

    /// Float `panel` in a window of its own, and return that window.
    pub(crate) fn float_panel(panel: DockPanel) -> gtk::Window {
        update_layout(|l| {
            l.move_panel(
                panel,
                DropTarget::Floating(DockRect {
                    x: 40,
                    y: 40,
                    w: 240,
                    h: 160,
                }),
            );
            true
        });
        apply_layout();
        let id = group_of(panel);
        with_dock(|d| {
            d.groups
                .iter()
                .find(|g| g.id == id)
                .and_then(|g| g.float.clone())
        })
        .flatten()
        .expect("a floating group has a window")
    }

    /// Dock `panel` again, which puts the window it floated in into the
    /// pool; returns the pooled windows.
    pub(crate) fn dock_panel_back(panel: DockPanel) -> Vec<gtk::Window> {
        update_layout(|l| {
            l.move_panel(panel, DropTarget::Side(DockSide::Bottom));
            true
        });
        apply_layout();
        with_dock(|d| d.float_pool.clone()).expect("the rig is installed")
    }

    /// What the NPPM dispatch does once its borrow has ended.
    pub(crate) fn settle_dispatch() {
        if take_dirty() {
            apply_layout();
        }
    }

    /// The container `widget` sits in now.
    fn holder_of(widget: &gtk::Widget) -> gtk::Container {
        widget
            .parent()
            .and_then(|p| p.downcast().ok())
            .expect("the widget is in no container")
    }

    /// Register `widget` as `name` and open its panel.
    pub(crate) fn open(widget: &gtk::Widget, module: &str, name: &str) -> DockPanel {
        let panel = register(widget, module, name).expect("the registration was refused");
        set_panel_visible(panel, true);
        pump();
        assert!(is_plugin_panel_registered(panel) && is_visible(panel));
        panel
    }

    /// End a scenario with nothing of it registered: the plugin takes its
    /// widget out for good, and the host retires the registration.
    pub(crate) fn finish(widget: &gtk::Widget) {
        if let Some(holder) = widget
            .parent()
            .and_then(|p| p.downcast::<gtk::Container>().ok())
        {
            holder.remove(widget);
        }
        pump();
    }

    /// Registrations for `panel`, standing or not.
    fn registrations_of(panel: DockPanel) -> usize {
        with_dock(|d| d.plugin_panels.iter().filter(|p| p.panel == panel).count()).unwrap_or(0)
    }

    fn location_of(panel: DockPanel) -> Option<DockLocation> {
        layout_snapshot()?.group_of(panel).map(|g| g.location)
    }

    /// Whether `panel`'s container sits in a group's slot.
    fn hosted(panel: DockPanel) -> bool {
        with_dock(|d| {
            d.panel_content(panel)
                .is_some_and(|c| d.groups.iter().any(|g| is_child_of(&c, &g.slot)))
        })
        .unwrap_or(false)
    }

    /// Whether a container whose widget has left still sits in a slot.
    fn departed_in_a_slot() -> bool {
        with_dock(|d| {
            d.plugin_panels
                .iter()
                .filter(|p| !p.live())
                .any(|p| d.groups.iter().any(|g| is_child_of(&p.content, &g.slot)))
        })
        .unwrap_or(false)
    }

    /// Set once the widget is destroyed.
    fn watch_destroy(widget: &gtk::Widget) -> Rc<Cell<bool>> {
        let destroyed = Rc::new(Cell::new(false));
        let flag = Rc::clone(&destroyed);
        widget.connect_destroy(move |_| flag.set(true));
        destroyed
    }

    /// A plugin moves its widget into a window of its own: the
    /// registration ends at once, the panel closes once control is back in
    /// the main loop, and the host lets go of its container and its
    /// reference — destroying nothing of the plugin's. Registered again,
    /// the widget reopens where the panel was.
    pub(crate) fn a_widget_moved_elsewhere_ends_its_registration() {
        const MODULE: &str = "departure_moved.so";
        install_bare_dock();
        let widget = plugin_widget();
        let panel = open(&widget, MODULE, "Departure");
        // Away from where it first opens, so reopening there is the
        // layout remembering it rather than the plugin's preference.
        update_layout(|l| {
            l.move_panel(panel, DropTarget::Side(DockSide::Left));
            true
        });
        apply_layout();
        let before = location_of(panel);
        assert_eq!(before, Some(DockLocation::Side(DockSide::Left)));

        let holder = holder_of(&widget);
        let container = holder
            .parent()
            .expect("the holder is in no container")
            .downgrade();
        let destroyed = watch_destroy(&widget);
        let refs = widget.ref_count();
        let own = gtk::Window::new(gtk::WindowType::Toplevel);
        holder.remove(&widget);
        own.add(&widget);
        drop(holder);
        assert!(
            !is_plugin_panel_registered(panel),
            "the registration outlived the widget's move"
        );
        assert!(
            !show_plugin_panel(handle(&widget)),
            "NPPM_DMMSHOW still answers for a widget that has left"
        );
        pump();
        assert!(
            !is_visible(panel),
            "the panel stayed open with nothing in it"
        );
        assert!(container.upgrade().is_none(), "the host kept its container");
        assert!(!destroyed.get(), "the host destroyed the plugin's widget");
        assert_eq!(
            widget.parent().as_ref(),
            Some(own.upcast_ref::<gtk::Widget>())
        );
        assert_eq!(
            widget.ref_count(),
            refs - 1,
            "the host kept its reference to the widget"
        );

        own.remove(&widget);
        assert_eq!(register(&widget, MODULE, "Departure"), Some(panel));
        assert!(show_plugin_panel(handle(&widget)));
        settle_dispatch();
        pump();
        assert!(is_visible(panel) && hosted(panel));
        assert_eq!(
            location_of(panel),
            before,
            "the panel came back somewhere else"
        );
        finish(&widget);
        // SAFETY: a toplevel this test made, holding nothing any more.
        unsafe { own.destroy() };
    }

    /// Out and straight back in changes nothing — and so does out, a
    /// reconcile, and back: the reconcile parks the container while the
    /// widget is away, and the retirement pass puts it back in its slot.
    pub(crate) fn a_widget_put_back_keeps_its_registration() {
        install_bare_dock();
        let widget = plugin_widget();
        let panel = open(&widget, "departure_back.so", "Departure");
        let holder = holder_of(&widget);

        holder.remove(&widget);
        holder.add(&widget);
        pump();
        assert!(is_plugin_panel_registered(panel) && is_visible(panel) && hosted(panel));

        holder.remove(&widget);
        apply_layout();
        assert!(
            !departed_in_a_slot(),
            "a container whose widget had left stayed in its slot"
        );
        holder.add(&widget);
        pump();
        assert!(is_plugin_panel_registered(panel) && is_visible(panel));
        assert!(
            hosted(panel),
            "the container a reconcile parked was never put back"
        );
        finish(&widget);
    }

    /// A widget the plugin wraps in a container of its own inside the
    /// host's has gone nowhere; the wrapper leaving takes it along.
    pub(crate) fn a_wrapped_widget_stays_until_its_wrapper_leaves() {
        install_bare_dock();
        let widget = plugin_widget();
        let panel = open(&widget, "departure_wrapped.so", "Departure");
        let destroyed = watch_destroy(&widget);
        let holder = holder_of(&widget);
        let wrapper = gtk::Box::new(gtk::Orientation::Vertical, 0);
        holder.remove(&widget);
        wrapper.add(&widget);
        wrapper.show();
        holder.add(&wrapper);
        pump();
        assert!(
            is_plugin_panel_registered(panel),
            "a widget wrapped inside the host's container lost its registration"
        );
        assert!(is_visible(panel) && hosted(panel));
        assert!(!destroyed.get(), "the host destroyed the wrapped widget");

        holder.remove(&wrapper);
        pump();
        assert!(!is_plugin_panel_registered(panel) && !is_visible(panel));
        assert!(!destroyed.get(), "the host destroyed the plugin's widget");
        assert_eq!(
            widget.parent().as_ref(),
            Some(wrapper.upcast_ref::<gtk::Widget>())
        );
    }

    /// A widget taken out of the plugin's own wrapper, the wrapper staying
    /// in the host's container, raises no signal the host watches: the
    /// next reconcile, whatever caused it, asks for the retirement pass.
    pub(crate) fn a_widget_taken_out_of_its_wrapper_is_caught_at_the_next_reconcile() {
        install_bare_dock();
        let widget = plugin_widget();
        let panel = open(&widget, "departure_unwrapped.so", "Departure");
        let holder = holder_of(&widget);
        let wrapper = gtk::Box::new(gtk::Orientation::Vertical, 0);
        holder.remove(&widget);
        wrapper.add(&widget);
        wrapper.show();
        holder.add(&wrapper);
        pump();
        assert!(is_plugin_panel_registered(panel) && is_visible(panel));

        wrapper.remove(&widget);
        assert!(!is_plugin_panel_registered(panel));
        apply_layout();
        pump();
        assert!(
            !is_visible(panel) && registrations_of(panel) == 0,
            "a registration whose widget left unseen survived a reconcile"
        );
    }

    /// A panel the startup load pass parks after its widget left — the
    /// pass reads it as unregistered — is closed by the retirement, not
    /// left parked and saved as open.
    pub(crate) fn a_panel_parked_after_its_widget_left_is_closed() {
        install_bare_dock();
        let widget = plugin_widget();
        let panel = open(&widget, "departure_parked.so", "Departure");
        let own = gtk::Box::new(gtk::Orientation::Vertical, 0);
        holder_of(&widget).remove(&widget);
        own.add(&widget);
        assert!(update_layout(|l| l.park(&[panel])));
        pump();
        let layout = layout_snapshot().expect("no dock installed");
        assert!(
            !layout.is_parked(panel) && !layout.is_visible(panel),
            "a panel whose widget left stays parked, and would be saved as open"
        );
        assert_eq!(registrations_of(panel), 0);
    }

    /// Destroying the widget still closes the panel — and a replacement
    /// registered under the same name before the host has caught up keeps
    /// it.
    pub(crate) fn a_destroyed_widget_still_closes_its_panel() {
        const MODULE: &str = "departure_destroyed.so";
        install_bare_dock();
        let widget = plugin_widget();
        let panel = open(&widget, MODULE, "Departure");
        // SAFETY: the plugin destroying its own widget, which the host
        // holds a reference to and never uses once it has left.
        unsafe { widget.destroy() };
        assert!(!is_plugin_panel_registered(panel));
        pump();
        assert!(!is_visible(panel) && registrations_of(panel) == 0);

        let first = plugin_widget();
        assert_eq!(register(&first, MODULE, "Departure"), Some(panel));
        set_panel_visible(panel, true);
        pump();
        // SAFETY: as above.
        unsafe { first.destroy() };
        let second = plugin_widget();
        assert_eq!(
            register(&second, MODULE, "Departure"),
            Some(panel),
            "a replacement for a destroyed widget was refused"
        );
        pump();
        assert!(is_plugin_panel_registered(panel) && is_visible(panel) && hosted(panel));
        assert_eq!(registrations_of(panel), 1);
        finish(&second);
    }

    /// A plugin that takes its widget out keeping no reference of its
    /// own, and goes on to register another panel in the same call, finds
    /// the widget still alive: the host lets go only once control is back
    /// in the main loop, and the widget's `destroy` handlers then run with
    /// the dock free.
    pub(crate) fn the_host_lets_go_only_back_in_the_main_loop() {
        const MODULE: &str = "departure_unowned.so";
        install_bare_dock();
        let widget = plugin_widget();
        let panel = open(&widget, MODULE, "Departure");
        let alive = widget.downgrade();
        let dock_free = Rc::new(Cell::new(None));
        let seen = Rc::clone(&dock_free);
        widget.connect_destroy(move |_| seen.set(Some(layout_snapshot().is_some())));
        holder_of(&widget).remove(&widget);
        drop(widget);

        let other = plugin_widget();
        assert!(register(&other, MODULE, "Departure (other)").is_some());
        assert!(
            alive.upgrade().is_some(),
            "the host let go of the widget before control was back in the main loop"
        );
        pump();
        assert!(
            alive.upgrade().is_none(),
            "the host kept its reference after the registration ended"
        );
        assert_eq!(
            dock_free.get(),
            Some(true),
            "the widget's destroy handlers ran with the dock borrowed"
        );
        assert!(!is_visible(panel));
        finish(&other);
    }

    /// A plugin that swaps its panel's widget for a new one in one call:
    /// after the reconcile that registration runs, the slot holds only the
    /// new container, and the panel stays open.
    pub(crate) fn a_replacement_in_the_same_turn_has_the_slot_to_itself() {
        const MODULE: &str = "departure_replaced.so";
        install_bare_dock();
        let old = plugin_widget();
        let panel = open(&old, MODULE, "Departure");
        holder_of(&old).remove(&old);
        let new = plugin_widget();
        assert_eq!(register(&new, MODULE, "Departure"), Some(panel));
        assert!(hosted(panel), "the replacement is not in its slot");
        assert!(
            !departed_in_a_slot(),
            "the old, empty container still shares the slot"
        );
        pump();
        assert!(is_plugin_panel_registered(panel) && is_visible(panel) && hosted(panel));
        assert_eq!(registrations_of(panel), 1);
        finish(&new);
    }

    /// While a caption or tab drag is live nothing is retired — a
    /// reconcile would rebuild the tab bar holding the pointer grab — and
    /// the drag's end lets the pass run.
    pub(crate) fn a_live_drag_holds_retirement_until_it_ends() {
        install_bare_dock();
        let widget = plugin_widget();
        let panel = open(&widget, "departure_dragged.so", "Departure");
        let group_id = layout_snapshot()
            .and_then(|l| l.group_of(panel).map(|g| g.id))
            .expect("the open panel is in no group");
        with_dock(|d| {
            d.drag = Some(Drag {
                subject: DragSubject::Panel(panel),
                group_id,
                start: (0, 0),
                grab: (0, 0),
                float_size: (200, 150),
                armed_tab: Some(0),
                started: false,
                cancelled: false,
            });
        });
        let own = gtk::Box::new(gtk::Orientation::Vertical, 0);
        holder_of(&widget).remove(&widget);
        own.add(&widget);
        pump();
        assert!(
            is_visible(panel),
            "a panel was retired in the middle of a drag"
        );
        assert_eq!(registrations_of(panel), 1);

        let _ = on_grab_broken();
        pump();
        assert!(!is_visible(panel) && registrations_of(panel) == 0);
    }

    /// Arm a caption or tab gesture as its press would.
    fn arm(subject: DragSubject, group_id: u32, started: bool, armed_tab: Option<usize>) {
        with_dock(|d| {
            d.drag = Some(Drag {
                subject,
                group_id,
                start: (0, 0),
                grab: (0, 0),
                float_size: (200, 150),
                armed_tab,
                started,
                cancelled: false,
            });
        });
    }

    fn group_of(panel: DockPanel) -> u32 {
        layout_snapshot()
            .and_then(|l| l.group_of(panel).map(|g| g.id))
            .expect("the open panel is in no group")
    }

    /// The group's front panel.
    fn front_of(group_id: u32) -> Option<DockPanel> {
        layout_snapshot()?
            .group(group_id)
            .map(DockGroup::active_panel)
    }

    /// The centre of tab `index` of group `group_id`, on screen.
    fn tab_centre(group_id: u32, index: usize) -> (i32, i32) {
        let r = with_dock(|d| {
            let gi = d.group_index(group_id)?;
            let tab = d.groups[gi].tab_bar.children().get(index)?.clone();
            root_rect(&tab)
        })
        .flatten()
        .expect("the tab is not on screen");
        assert!(r.w > 0 && r.h > 0, "the tab has no size");
        (r.x + r.w / 2, r.y + r.h / 2)
    }

    /// A gesture on something that went while the button was held does
    /// nothing: a panel its plugin closed is not dropped back open, a
    /// panel or a whole group whose widget left is not moved, and the tab
    /// of a panel whose widget left is not brought to the front — while a
    /// group that still has a panel standing moves as ever. Needs the
    /// window on screen, where a drop resolves to a target and a tab has
    /// a place to be clicked.
    pub(crate) fn a_gesture_on_what_went_mid_drag_does_nothing() {
        const MODULE: &str = "departure_dragged_away.so";
        install_bare_dock();
        let window = with_dock(|d| d.main_window.clone()).expect("no dock installed");
        window.show_all();
        pump();
        let area = with_dock(|d| root_rect(&d.area))
            .flatten()
            .expect("the dock area is not on screen");
        let centre = (area.x + area.w / 2, area.y + area.h / 2);

        let closed = plugin_widget();
        let panel = open(&closed, MODULE, "Closed");
        arm(DragSubject::Panel(panel), group_of(panel), true, None);
        assert!(hide_plugin_panel(handle(&closed)));
        settle_dispatch();
        release_at(centre);
        assert!(
            !is_visible(panel),
            "the drop opened a panel its plugin had closed"
        );
        finish(&closed);

        let own = gtk::Box::new(gtk::Orientation::Vertical, 0);
        for (name, as_group) in [("Left", false), ("Group", true)] {
            let widget = plugin_widget();
            let panel = open(&widget, MODULE, name);
            let group_id = group_of(panel);
            let before = location_of(panel);
            let subject = if as_group {
                DragSubject::Group(group_id)
            } else {
                DragSubject::Panel(panel)
            };
            arm(subject, group_id, true, None);
            holder_of(&widget).remove(&widget);
            own.add(&widget);
            release_at(centre);
            assert_eq!(
                location_of(panel),
                before,
                "a drop moved {name}, whose widget had left while it was held"
            );
            pump();
            assert!(!is_visible(panel) && registrations_of(panel) == 0);
            own.remove(&widget);
        }

        let (a, b) = (plugin_widget(), plugin_widget());
        let panel_a = open(&a, MODULE, "Tab A");
        let panel_b = open(&b, MODULE, "Tab B");
        let group_id = group_of(panel_a);
        assert_eq!(group_of(panel_b), group_id, "the two panels share no group");
        let index_b = layout_snapshot()
            .and_then(|l| l.group(group_id).map(|g| g.panels.clone()))
            .and_then(|panels| panels.iter().position(|p| *p == panel_b))
            .expect("Tab B is not in the group");
        // The control: a click on the tab of a panel that stands brings it
        // forward, so the refusal below is the guard, not a missed click.
        assert!(show_plugin_panel(handle(&a)));
        settle_dispatch();
        pump();
        arm(DragSubject::Panel(panel_b), group_id, false, Some(index_b));
        release_at(tab_centre(group_id, index_b));
        assert_eq!(front_of(group_id), Some(panel_b), "the tab click missed");
        assert!(show_plugin_panel(handle(&a)));
        settle_dispatch();
        pump();
        let click = tab_centre(group_id, index_b);
        arm(DragSubject::Panel(panel_b), group_id, false, Some(index_b));
        holder_of(&b).remove(&b);
        own.add(&b);
        release_at(click);
        assert_eq!(
            front_of(group_id),
            Some(panel_a),
            "a click brought forward a panel whose widget had left"
        );
        // A group with a panel that still stands has not gone: dragged by
        // its caption, it moves, the departed panel's tab with it.
        let before = location_of(panel_a);
        arm(DragSubject::Group(group_id), group_id, true, None);
        release_at(centre);
        assert_ne!(
            location_of(panel_a),
            before,
            "a drop refused a group that still had a panel standing"
        );
        pump();
        assert!(!is_visible(panel_b) && is_visible(panel_a));
        own.remove(&b);
        finish(&a);
    }

    /// Registrations waiting to be retired are bounded: a plugin that
    /// registers, takes its widget out and registers again in one call is
    /// refused once `MAX_PLUGIN_PANELS` are waiting, and registers again
    /// once control is back in the main loop.
    pub(crate) fn registrations_awaiting_retirement_are_bounded() {
        const MODULE: &str = "departure_looped.so";
        install_bare_dock();
        let widget = plugin_widget();
        let panel = register(&widget, MODULE, "Departure").expect("the registration was refused");
        let mut accepted = 0;
        loop {
            holder_of(&widget).remove(&widget);
            if register(&widget, MODULE, "Departure").is_none() {
                break;
            }
            accepted += 1;
            assert!(
                accepted <= 2 * codepp_core::dock::MAX_PLUGIN_PANELS,
                "registrations waiting to be retired are not bounded"
            );
        }
        assert_eq!(accepted, codepp_core::dock::MAX_PLUGIN_PANELS - 1);
        pump();
        assert_eq!(registrations_of(panel), 0);
        assert_eq!(register(&widget, MODULE, "Departure"), Some(panel));
        finish(&widget);
    }
}

/// `NPPM_DMMSHOW` and `NPPM_DMMVIEWOTHERTAB` move keyboard focus into
/// the panel, as on Win32 and Cocoa, and a load pass's `return_focus`
/// puts it back. Display-gated: driven by `crate::display_tests`.
#[cfg(test)]
pub(crate) mod focus_tests {
    use gtk::prelude::*;

    use super::departure_tests::{
        finish, float_panel, handle, install_bare_dock, pump, register, rig_editor_cell,
        rig_window, settle_dispatch,
    };
    use super::{
        apply_requested_panel_focus, request_panel_focus, return_focus, show_plugin_panel,
        view_plugin_panel, PANEL_FOCUS,
    };

    /// A panel as a plugin builds one: a box holding a text entry, so the
    /// box itself takes no focus and the entry is what should get it.
    fn panel_with_entry() -> (gtk::Widget, gtk::Entry) {
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let entry = gtk::Entry::new();
        widget.add(&entry);
        widget.show_all();
        (widget.upcast(), entry)
    }

    fn focused(window: &gtk::Window) -> Option<gtk::Widget> {
        window.focused_widget()
    }

    pub(crate) fn a_shown_panel_takes_keyboard_focus() {
        const MODULE: &str = "focus_probe.so";
        install_bare_dock();
        let window = rig_window();
        window.show_all();
        pump();
        // Earlier scenarios show panels without the dispatch's tail.
        PANEL_FOCUS.with(std::cell::Cell::take);
        let (first, first_entry) = panel_with_entry();
        let (second, second_entry) = panel_with_entry();
        register(&first, MODULE, "Focus A").expect("adopted");
        register(&second, MODULE, "Focus B").expect("adopted");
        // A registration alone asks for nothing.
        assert!(PANEL_FOCUS.with(std::cell::Cell::get).is_none());

        // `NPPM_DMMSHOW`, then what the dispatch does once its borrow ends.
        assert!(show_plugin_panel(handle(&first)));
        settle_dispatch();
        apply_requested_panel_focus();
        assert_eq!(
            focused(&window),
            Some(first_entry.clone().upcast()),
            "NPPM_DMMSHOW did not focus its panel"
        );

        // `NPPM_DMMVIEWOTHERTAB` onto the other tab of the same group.
        assert!(show_plugin_panel(handle(&second)));
        settle_dispatch();
        apply_requested_panel_focus();
        assert_eq!(
            focused(&window),
            Some(second_entry.clone().upcast()),
            "NPPM_DMMSHOW did not focus the second panel"
        );
        assert!(
            !WidgetExt::is_visible(&first_entry),
            "the two panels are not tabs of one group, so the view below tests nothing"
        );
        assert!(view_plugin_panel("Focus A"));
        settle_dispatch();
        apply_requested_panel_focus();
        assert_eq!(
            focused(&window),
            Some(first_entry.clone().upcast()),
            "NPPM_DMMVIEWOTHERTAB did not focus its panel"
        );

        // A load pass gives focus back where it found it, unless that
        // widget is no longer on screen (B is behind A now).
        let hidden = (window.clone(), Some(second_entry.clone().upcast()));
        return_focus(Some(&hidden));
        assert_eq!(
            focused(&window),
            Some(first_entry.clone().upcast()),
            "focus was returned to a widget no longer on screen"
        );
        let cell = rig_editor_cell()
            .downcast::<gtk::Box>()
            .expect("the rig's editor cell is a box");
        let editor = gtk::Entry::new();
        cell.add(&editor);
        editor.show();
        editor.grab_focus();
        let before = (window.clone(), focused(&window));
        assert!(view_plugin_panel("Focus A"));
        settle_dispatch();
        apply_requested_panel_focus();
        assert_eq!(focused(&window), Some(first_entry.clone().upcast()));
        return_focus(Some(&before));
        assert_eq!(
            focused(&window),
            Some(editor.clone().upcast()),
            "the load pass did not give focus back"
        );
        cell.remove(&editor);

        a_request_during_a_focus_move_is_dropped(&window, &first_entry);

        // A request for a panel that has gone is dropped.
        assert!(show_plugin_panel(handle(&second)));
        settle_dispatch();
        finish(&second);
        apply_requested_panel_focus();
        assert!(PANEL_FOCUS.with(std::cell::Cell::get).is_none());
        finish(&first);
    }

    /// A request made while focus is moving is dropped — the latch that
    /// bounds a plugin answering a focus move with another show.
    fn a_request_during_a_focus_move_is_dropped(window: &gtk::Window, first_entry: &gtk::Entry) {
        const MODULE: &str = "focus_probe.so";
        // A request made while focus is moving is dropped: a plugin
        // answering the move with `NPPM_DMMSHOW` of another panel would
        // otherwise move focus again from inside the first move. The other
        // panel floats, so it is on screen whichever tab is in front, and
        // nothing has focused anything in its window yet.
        let (third, third_entry) = panel_with_entry();
        let c = register(&third, MODULE, "Focus C").expect("adopted");
        assert!(show_plugin_panel(handle(&third)));
        settle_dispatch();
        PANEL_FOCUS.with(std::cell::Cell::take);
        let float = float_panel(c);
        pump();
        assert!(
            WidgetExt::is_visible(&third_entry) && float.focused_widget().is_none(),
            "the floating panel is not on screen, or already has focus"
        );
        let fired = std::rc::Rc::new(std::cell::Cell::new(0));
        let entry = first_entry.clone();
        let count = fired.clone();
        let hook = window.connect_local("set-focus", true, move |_| {
            if entry.is_focus() {
                count.set(count.get() + 1);
                if count.get() == 1 {
                    request_panel_focus(c);
                    apply_requested_panel_focus();
                }
            }
            None
        });
        assert!(view_plugin_panel("Focus B"));
        settle_dispatch();
        apply_requested_panel_focus();
        assert!(view_plugin_panel("Focus A"));
        settle_dispatch();
        apply_requested_panel_focus();
        window.disconnect(hook);
        assert_eq!(fired.get(), 1, "the focus move was not observed");
        assert_eq!(
            float.focused_widget(),
            None,
            "a request made during a focus move was applied"
        );
        assert!(PANEL_FOCUS.with(std::cell::Cell::get).is_none());
        finish(&third);
    }
}

/// What a plugin is told about how its panels are shown: `DMN_SWITCHIN` /
/// `DMN_SWITCHOFF` as tabs come and go, `DMN_FLOATDROPPED` as groups are
/// laid out anew. The GTK twin of `ui_cocoa`'s
/// `plugin_panels_hear_how_they_are_shown`, on the departure tests' rig.
/// Display-gated, because it builds real widgets: driven by
/// `crate::display_tests`, which owns the invocation and explains why
/// these cannot be `#[test]`s of their own.
#[cfg(test)]
pub(crate) mod notice_tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use codepp_core::dock::{DockLocation, DockPanel, DockRect, DockSide, DropTarget};
    use codepp_plugin_host::{
        CONT_BOTTOM, DMN_DOCK, DMN_FLOAT, DMN_FLOATDROPPED as RELAID, DMN_SWITCHIN as IN,
        DMN_SWITCHOFF as OFF, DOCKCONT_MAX,
    };
    use gtk::prelude::*;

    use super::departure_tests::{
        finish, handle, install_bare_dock, open, plugin_widget, pump, register, rig_window,
        settle_dispatch,
    };
    use super::{
        apply_layout, hide_plugin_panel, is_visible, layout_snapshot, notice_still_applies,
        on_area_allocated, show_plugin_panel, update_layout, with_dock, DockNotice,
        PLACEMENT_CHECK_QUEUED,
    };
    use crate::plugin::sent_dock_notices;

    /// The module the scenario's panels register under: one of its own,
    /// so they take none of another scenario's per-module allowance.
    const MODULE: &str = "notices.so";

    /// What a plugin is told about how its panels are shown, driven
    /// against real widgets in a real dock. The rig has no plugin to
    /// deliver to, so the notices are recorded as they are sent. Panics
    /// on the first failed check.
    ///
    /// What it pins is what `codepp_plugin_host::docking`'s unit tests
    /// cannot see: every reconcile records each live registration and
    /// sends in the policy's order; a relayout outside the model is never
    /// reported from inside the layout pass, only by the idle that pass
    /// queues — once, however many passes ran before the main loop did,
    /// and not at all while no plugin panel is registered; a floating
    /// window the window manager moves is reported through its
    /// `configure-event`; one delivery stops at its cap, a handler that
    /// keeps raising notices included, and the queue never holds more than
    /// that; a notice that stopped being true while it waited is not sent;
    /// a notice raised for a registration that has gone does not reach the
    /// one that replaced it; and once the quit has begun nothing is sent.
    pub(crate) fn plugin_panels_hear_how_they_are_shown() {
        install_bare_dock();
        let window = rig_window();
        let was_visible = window.is_visible();
        // Hidden for the steps that size the dock area by hand: GTK lays a
        // hidden window out not at all, while a shown one is laid out at
        // the size its window manager gives it, which would put the area
        // back at that size between the steps.
        window.hide();
        // Whatever an earlier scenario left queued runs now, before
        // anything is recorded.
        pump();
        // With no plugin panel registered a layout pass queues no check —
        // the pass runs on every relayout of every session, plugins or not.
        assert!(
            with_dock(|d| d.plugin_panels.is_empty()).expect("the rig is installed"),
            "an earlier scenario left a registration behind"
        );
        on_area_allocated(1000, 700);
        assert!(
            !PLACEMENT_CHECK_QUEUED.with(std::cell::Cell::get),
            "a layout pass with no plugin panel queued a placement check"
        );
        pump();
        sent_dock_notices::record();

        let (first, second) = (plugin_widget(), plugin_widget());
        let a = register(&first, MODULE, "Notice A").expect("a free-standing widget is adopted");
        let b = register(&second, MODULE, "Notice B").expect("a free-standing widget is adopted");
        let watched = [a, b];

        // Registered: told the container, and nothing else — neither is
        // on screen.
        let docked_bottom = (CONT_BOTTOM << 16) | DMN_DOCK;
        expect_sent_now(
            &watched,
            &[(a, docked_bottom), (b, docked_bottom)],
            "registration",
        );
        expect_nothing_more(&watched, "a reconcile that moved nothing");

        assert!(show_plugin_panel(handle(&first)));
        settle_dispatch();
        expect_sent_now(&watched, &[(a, IN), (a, RELAID)], "the first panel shown");

        // The panel coming in before the one going out, then both relaid
        // out: the tab bar the second tab brings takes height from both.
        assert!(show_plugin_panel(handle(&second)));
        settle_dispatch();
        expect_sent_now(
            &watched,
            &[(b, IN), (a, OFF), (a, RELAID), (b, RELAID)],
            "a second tab",
        );

        assert!(show_plugin_panel(handle(&first)));
        settle_dispatch();
        expect_sent_now(
            &watched,
            &[(a, IN), (b, OFF)],
            "a tab switch, which lays nothing out",
        );

        // The closed panel hears nothing; the other comes in, relaid out
        // without the tab bar.
        assert!(hide_plugin_panel(handle(&first)));
        settle_dispatch();
        expect_sent_now(&watched, &[(b, IN), (b, RELAID)], "the front tab closed");

        // Reopened, it gets a group of its own in the same band, which
        // halves the other's.
        assert!(show_plugin_panel(handle(&first)));
        settle_dispatch();
        expect_sent_now(
            &watched,
            &[(a, IN), (a, RELAID), (b, RELAID)],
            "a second group in the band",
        );
        expect_nothing_more(&watched, "settled");
        layout_passes_are_told_from_the_idle(&watched);

        // Shown for the rest, so the window manager maps the floating
        // window and reports its moves; whatever the first layout of the
        // shown window owes, settled before anything is measured.
        window.show();
        run_for(Duration::from_millis(300));
        let _ = take(&watched);

        // Floated: a new container and a new placement, and no switch — it
        // never left the screen. The one left in the band is relaid out.
        assert!(update_layout(|l| {
            l.move_panel(b, DropTarget::Floating(DockRect::new(240, 200, 320, 240)));
            true
        }));
        apply_layout();
        let floating = (DOCKCONT_MAX << 16) | DMN_FLOAT;
        expect_sent_now(
            &watched,
            &[(b, floating), (a, RELAID), (b, RELAID)],
            "floated",
        );
        // Whatever the window manager made of the rect, settled before the
        // next step measures anything.
        run_for(Duration::from_millis(300));
        let _ = take(&watched);

        a_float_the_window_manager_moves_is_relaid_out(b);
        a_burst_past_the_cap_is_cut_to_it(&watched, a);
        a_handler_that_keeps_raising_notices_is_cut_off(&watched, a);
        the_queue_holds_no_more_than_one_delivery_sends(&watched, a);
        stale_notices_are_not_sent(&watched, a, (&second, b));
        a_replacement_hears_none_of_its_predecessors_notices();
        no_dock_notice_reaches_a_plugin_once_the_quit_has_begun(&watched, a);

        sent_dock_notices::stop();
        finish(&first);
        finish(&second);
        if !was_visible {
            window.hide();
        }
        pump();
    }

    /// The dock area laid out anew by GTK rather than by the model, three
    /// passes in a row: nothing from inside them, then one
    /// `DMN_FLOATDROPPED` a panel once the main loop has run; the same
    /// size again, nothing; the size restored, one each again. The
    /// `watched` panels must be docked in the 1000 × 700 area's bottom
    /// band, with the rig's window hidden.
    fn layout_passes_are_told_from_the_idle(watched: &[DockPanel]) {
        let relaid: Vec<(DockPanel, u32)> = watched.iter().map(|&p| (p, RELAID)).collect();
        on_area_allocated(1000, 650);
        on_area_allocated(1000, 600);
        on_area_allocated(1000, 550);
        expect_sent_now(
            watched,
            &[],
            "a layout pass tells the plugins nothing itself",
        );
        expect_sent(watched, &relaid, "a resize, once the main loop has run");
        on_area_allocated(1000, 550);
        expect_nothing_more(watched, "the same size again");
        on_area_allocated(1000, 700);
        expect_sent(watched, &relaid, "the size restored");
    }

    /// A notice about `panel` as the dock would raise it now, for the
    /// registration that stands for it.
    fn notice(panel: DockPanel, code: u32) -> DockNotice {
        with_dock(|d| {
            d.plugin_panels
                .iter()
                .find(|p| p.panel == panel && p.live())
                .map(|p| DockNotice {
                    panel,
                    handle: p.handle,
                    caller: p.caller,
                    code,
                    serial: p.serial,
                })
        })
        .flatten()
        .expect("the panel has a registration that stands")
    }

    /// A floating window the window manager moves — not the dock — is
    /// relaid out: its `configure-event` queues the check, and the check
    /// tells the plugin, never the event itself. The window manager may
    /// report a move in more than one step, and each step the main loop
    /// sees on its own is a relayout of its own, so what is pinned is that
    /// the moved panel hears `DMN_FLOATDROPPED` and nothing else.
    fn a_float_the_window_manager_moves_is_relaid_out(panel: DockPanel) {
        let id = layout_snapshot()
            .and_then(|l| l.group_of(panel).map(|g| g.id))
            .expect("the floated panel is in a group");
        let win = with_dock(|d| {
            d.groups
                .iter()
                .find(|g| g.id == id)
                .and_then(|g| g.float.clone())
        })
        .flatten()
        .expect("a floating group has a window");
        spin_until("the floating window was never mapped", || win.is_mapped());
        let before = floating_rect(panel);
        win.move_(before.x + 40, before.y + 30);
        expect_sent_now(
            &[panel],
            &[],
            "a configure-event tells the plugins nothing itself",
        );
        spin_until("the window manager never reported the move", || {
            floating_rect(panel) != before
        });
        run_for(Duration::from_millis(100));
        let sent = take(&[panel]);
        assert!(
            !sent.is_empty() && sent.iter().all(|notice| *notice == (panel, RELAID)),
            "a float moved by the window manager: sent {:?}, expected DMN_FLOATDROPPED",
            readable(&sent)
        );
    }

    /// A delivery handed more notices than one delivery may send takes
    /// that many — the queue refuses the rest — and sends them, and the
    /// next delivery starts from nothing. `panel` must be in a group, so
    /// each notice is still true when its turn comes.
    fn a_burst_past_the_cap_is_cut_to_it(watched: &[DockPanel], panel: DockPanel) {
        let cap = codepp_plugin_host::docking::MAX_NOTICES_PER_DELIVERY;
        let relaid = notice(panel, RELAID);
        let _ = take(watched);
        crate::plugin::deliver_dock_notices(vec![relaid; cap + 50]);
        assert_eq!(
            take(watched).len(),
            cap,
            "one delivery sent more, or fewer, than its cap"
        );
        crate::plugin::deliver_dock_notices(Vec::new());
        assert!(
            take(watched).is_empty(),
            "notices past the cap were left queued for the next delivery"
        );
    }

    /// A plugin whose handler answers every notice by raising another —
    /// two plugins reversing each other's layout changes look the same —
    /// is cut off once one delivery has worked through its cap, and its
    /// own deliveries only queue: a stand-in handler, run where the
    /// plugin's would be, feeds one notice back per notice sent. It stops
    /// feeding past the cap on its own, so a delivery that never stops
    /// fails here rather than hanging. `panel` must be in a group.
    fn a_handler_that_keeps_raising_notices_is_cut_off(watched: &[DockPanel], panel: DockPanel) {
        let cap = codepp_plugin_host::docking::MAX_NOTICES_PER_DELIVERY;
        let relaid = notice(panel, RELAID);
        let fed = Rc::new(Cell::new(0usize));
        let feeding = Rc::clone(&fed);
        let _ = take(watched);
        sent_dock_notices::stand_in(move |_, _| {
            if feeding.get() <= cap + 100 {
                feeding.set(feeding.get() + 1);
                crate::plugin::deliver_dock_notices(vec![relaid]);
            }
        });
        crate::plugin::deliver_dock_notices(vec![relaid]);
        sent_dock_notices::stand_down();
        assert_eq!(
            take(watched).len(),
            cap,
            "a handler that keeps raising notices was not cut off at the cap"
        );
        assert_eq!(fed.get(), cap, "the handler ran once per notice sent");
        assert_eq!(
            sent_dock_notices::queued(),
            0,
            "the notices past the cap were left queued"
        );
    }

    /// The queue never holds more than one delivery may send: what a
    /// plugin's handler raises past that from inside a delivery is refused
    /// at once, not kept for the cap to throw away — however long the
    /// handler goes on. `panel` must be in a group.
    fn the_queue_holds_no_more_than_one_delivery_sends(watched: &[DockPanel], panel: DockPanel) {
        let cap = codepp_plugin_host::docking::MAX_NOTICES_PER_DELIVERY;
        let relaid = notice(panel, RELAID);
        let _ = take(watched);
        sent_dock_notices::inside_a_delivery(|| {
            for _ in 0..3 {
                crate::plugin::deliver_dock_notices(vec![relaid; cap / 2]);
            }
        });
        assert!(
            take(watched).is_empty(),
            "a delivery asked for inside a delivery sent something"
        );
        assert_eq!(
            sent_dock_notices::queued(),
            cap,
            "the queue grew past what one delivery may send"
        );
        crate::plugin::deliver_dock_notices(Vec::new());
        assert_eq!(take(watched).len(), cap);
        assert_eq!(sent_dock_notices::queued(), 0);
    }

    /// A notice queued behind a handler that changed the layout is checked
    /// again when its turn comes, and one that no longer says something
    /// true is not sent — a switch-in or a relayout for a panel closed
    /// since — through the delivery itself, which is where the check has
    /// to be made. A switch-off goes out as queued. `front` must be its
    /// group's front tab, and `other` must be open.
    fn stale_notices_are_not_sent(
        watched: &[DockPanel],
        front: DockPanel,
        other: (&gtk::Widget, DockPanel),
    ) {
        assert!(
            notice_still_applies(&notice(front, IN)),
            "a panel in front, as queued"
        );
        // Raised while the panel was open, and still queued when it closed.
        let stale = [
            notice(other.1, IN),
            notice(other.1, RELAID),
            notice(other.1, OFF),
        ];
        assert!(hide_plugin_panel(handle(other.0)));
        settle_dispatch();
        let _ = take(watched);
        assert!(!notice_still_applies(&stale[0]), "switched in, then closed");
        assert!(!notice_still_applies(&stale[1]), "laid out, then closed");
        assert!(
            notice_still_applies(&stale[2]),
            "a switch-off goes out as queued"
        );
        crate::plugin::deliver_dock_notices(stale.to_vec());
        expect_sent_now(
            watched,
            &[(other.1, OFF)],
            "stale notices through the delivery",
        );
    }

    /// A notice raised for a registration that has gone does not reach the
    /// one that replaced it — not even one for the same panel whose widget
    /// sits at the old one's address, which is what a widget allocated
    /// where its predecessor was freed looks like. The address is forged
    /// here; reaching it for real takes a plugin's handler spinning a main
    /// loop, in which the retirement idle runs, while the notice waits.
    fn a_replacement_hears_none_of_its_predecessors_notices() {
        let gone = plugin_widget();
        let panel = open(&gone, MODULE, "Notice C");
        let predecessors = notice(panel, IN);
        finish(&gone);
        let replacement = plugin_widget();
        assert_eq!(open(&replacement, MODULE, "Notice C"), panel);
        let at_the_same_address = DockNotice {
            handle: handle(&replacement),
            ..predecessors
        };
        assert!(
            !notice_still_applies(&at_the_same_address),
            "a notice for a registration that has gone reached the one that replaced it"
        );
        assert!(
            notice_still_applies(&notice(panel, IN)),
            "the replacement's own notice"
        );
        finish(&replacement);
    }

    /// Once the quit has begun no plugin is told anything more: not the
    /// rest of a delivery whose handler began it — by closing the main
    /// window, say — not what a later change to the layout owes, and not
    /// the `DMN_CLOSE` of a panel closed meanwhile, which still closes.
    /// Leaves `panel` closed.
    fn no_dock_notice_reaches_a_plugin_once_the_quit_has_begun(
        watched: &[DockPanel],
        panel: DockPanel,
    ) {
        let quit: Rc<RefCell<Option<crate::PretendQuitting>>> = Rc::default();
        let begin = Rc::clone(&quit);
        let _ = take(watched);
        sent_dock_notices::stand_in(move |_, _| {
            begin
                .borrow_mut()
                .get_or_insert_with(crate::pretend_quitting);
        });
        crate::plugin::deliver_dock_notices(vec![notice(panel, RELAID); 3]);
        sent_dock_notices::stand_down();
        expect_sent_now(
            watched,
            &[(panel, RELAID)],
            "a delivery whose handler began the quit",
        );
        assert_eq!(
            sent_dock_notices::queued(),
            0,
            "the rest of the delivery was left queued"
        );
        assert!(update_layout(|l| {
            l.set_side_size(DockSide::Bottom, l.side_size(DockSide::Bottom) + 30);
            true
        }));
        apply_layout();
        expect_sent_now(watched, &[], "a layout change once the quit had begun");
        crate::plugin::close_plugin_panel(panel);
        expect_sent_now(watched, &[], "a close once the quit had begun");
        assert!(!is_visible(panel), "the panel no longer closes");
        drop(quit);
    }

    /// Where the floating `panel`'s group is, as the model has it.
    fn floating_rect(panel: DockPanel) -> DockRect {
        match layout_snapshot().and_then(|l| l.group_of(panel).map(|g| g.location)) {
            Some(DockLocation::Floating(rect)) => rect,
            other => panic!("the panel is not floating: {other:?}"),
        }
    }

    /// The notices sent since the last call about the scenario's own
    /// panels. A registration an earlier scenario left standing would
    /// rightly hear of a resize too; it is not this scenario's business.
    fn take(watched: &[DockPanel]) -> Vec<(DockPanel, u32)> {
        sent_dock_notices::take()
            .into_iter()
            .filter(|(panel, _)| watched.contains(panel))
            .collect()
    }

    /// Notices as a reader would name them, for a failed check.
    fn readable(notices: &[(DockPanel, u32)]) -> Vec<String> {
        notices
            .iter()
            .map(|(panel, code)| {
                format!(
                    "{} {} ({})",
                    panel.title(),
                    codepp_plugin_host::docking::dmn_name(*code),
                    code >> 16
                )
            })
            .collect()
    }

    /// Exactly `expected` has been sent — already, without the main loop
    /// having run since.
    fn expect_sent_now(watched: &[DockPanel], expected: &[(DockPanel, u32)], what: &str) {
        let sent = take(watched);
        assert!(
            sent == expected,
            "{what}: sent {:?}, expected {:?}",
            readable(&sent),
            readable(expected)
        );
    }

    /// Exactly `expected` is sent once the main loop has run — where the
    /// placement check is queued — and nothing after it.
    fn expect_sent(watched: &[DockPanel], expected: &[(DockPanel, u32)], what: &str) {
        pump();
        expect_sent_now(watched, expected, what);
    }

    /// Nothing is sent, even once the main loop has run.
    fn expect_nothing_more(watched: &[DockPanel], what: &str) {
        pump();
        expect_sent_now(watched, &[], what);
    }

    /// Run the main loop for `span`, whatever arrives in it: the window
    /// manager answers over the X connection, so "nothing pending" can
    /// come before its answer does.
    fn run_for(span: Duration) {
        let deadline = Instant::now() + span;
        while Instant::now() < deadline {
            while gtk::events_pending() {
                gtk::main_iteration_do(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Run the main loop until `done`, for at most three seconds.
    pub(crate) fn spin_until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !done() {
            assert!(Instant::now() < deadline, "{what}");
            while gtk::events_pending() {
                gtk::main_iteration_do(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{geometry_rect, resize_edge, side_drag_size, tear_off_grab, tear_off_size};
    use codepp_core::dock::{DockRect, DockSide, MIN_FLOAT_H, MIN_FLOAT_W};
    use gtk::gdk::WindowEdge;

    #[test]
    fn side_drag_sign_conventions() {
        // Dragging right grows a Left band and shrinks a Right one.
        assert_eq!(side_drag_size(DockSide::Left, 200, (30, 0)), 230);
        assert_eq!(side_drag_size(DockSide::Right, 200, (30, 0)), 170);
        // Dragging down grows a Top band and shrinks a Bottom one.
        assert_eq!(side_drag_size(DockSide::Top, 200, (0, 30)), 230);
        assert_eq!(side_drag_size(DockSide::Bottom, 200, (0, 30)), 170);
        // The off-axis component is ignored.
        assert_eq!(side_drag_size(DockSide::Left, 200, (0, 99)), 200);
    }

    #[test]
    fn tear_off_size_is_a_third_of_the_window_floored_at_the_minimum() {
        assert_eq!(tear_off_size((1200, 900)), (400, 300));
        // A small window floors at the model minimum rather than a sliver.
        assert_eq!(tear_off_size((300, 240)), (MIN_FLOAT_W, MIN_FLOAT_H));
        assert_eq!(tear_off_size((0, 0)), (MIN_FLOAT_W, MIN_FLOAT_H));
    }

    #[test]
    fn tear_off_grab_keeps_the_pointer_fraction_along_the_caption() {
        // Pressed a quarter of the way along a 400-wide band → a quarter
        // of the way along the 200-wide float.
        assert_eq!(
            tear_off_grab(100, 400, 200),
            (50, super::DOCK_CAPTION_H / 2)
        );
        // Beyond either end clamps rather than leaving the float behind.
        assert_eq!(tear_off_grab(-30, 400, 200).0, 0);
        assert_eq!(tear_off_grab(900, 400, 200).0, 200);
        // A degenerate source width does not divide by zero.
        assert_eq!(tear_off_grab(10, 0, 200).0, 200);
    }

    #[test]
    fn resize_edge_corners_beat_sides_and_the_body_is_none() {
        let (w, h, b) = (300, 200, 6);
        assert_eq!(resize_edge(0, 0, w, h, b), Some(WindowEdge::NorthWest));
        assert_eq!(resize_edge(299, 0, w, h, b), Some(WindowEdge::NorthEast));
        assert_eq!(resize_edge(0, 199, w, h, b), Some(WindowEdge::SouthWest));
        assert_eq!(resize_edge(299, 199, w, h, b), Some(WindowEdge::SouthEast));
        assert_eq!(resize_edge(2, 100, w, h, b), Some(WindowEdge::West));
        assert_eq!(resize_edge(297, 100, w, h, b), Some(WindowEdge::East));
        assert_eq!(resize_edge(150, 3, w, h, b), Some(WindowEdge::North));
        assert_eq!(resize_edge(150, 196, w, h, b), Some(WindowEdge::South));
        // Just inside the border on both axes: the body.
        assert_eq!(resize_edge(6, 6, w, h, b), None);
        assert_eq!(resize_edge(150, 100, w, h, b), None);
    }

    #[test]
    fn geometry_rect_needs_every_field() {
        let full = codepp_core::WindowGeometry {
            width: Some(800),
            height: Some(600),
            x: Some(10),
            y: Some(20),
            maximized: false,
        };
        assert_eq!(
            geometry_rect(Some(full)),
            Some(DockRect::new(10, 20, 800, 600))
        );
        let no_pos = codepp_core::WindowGeometry { x: None, ..full };
        assert_eq!(geometry_rect(Some(no_pos)), None);
        assert_eq!(geometry_rect(None), None);
    }
}

/// Source guards for orderings no unit test can see: the one that bounds
/// the `DMN_*` round trip, the ones that keep geometry changes from
/// telling plugins from inside a layout pass, and the one that keeps the
/// dock borrow and `with_state` from deadlocking on each other.
#[cfg(test)]
mod source_guards {
    use crate::source_scan::{code_only, skip_char_literal, strip_test_modules};

    /// The text of the top-level function whose definition starts with
    /// `signature`, up to its closing brace at the start of a line.
    fn body_of(src: &str, signature: &str) -> String {
        let start = src
            .find(signature)
            .unwrap_or_else(|| panic!("`{signature}` not found"));
        let rest = &src[start..];
        rest[..rest.find("\n}").unwrap_or(rest.len())].to_string()
    }

    /// The twin of `ui_win32`'s and `ui_cocoa`'s tests of the same name,
    /// whose comments give the reason. Here what a plugin is owed is
    /// recorded by `panel_notices` under the dock borrow, and
    /// `notify_plugin_panels` hands the notices to
    /// `crate::plugin::deliver_dock_notices` only after that borrow has
    /// ended — at the end of every `apply_layout`.
    #[test]
    fn the_container_is_recorded_before_the_notification_is_sent() {
        let dock = strip_test_modules(&code_only(include_str!("dock.rs")));
        let apply = body_of(&dock, "pub(crate) fn apply_layout()");
        assert!(
            apply.contains("notify_plugin_panels();"),
            "the reconcile no longer tells the plugins"
        );
        let notify = body_of(&dock, "fn notify_plugin_panels(");
        let record = notify
            .find("with_dock(panel_notices)")
            .expect("the plugins' records are no longer written under the dock borrow");
        let send = notify
            .find("deliver_dock_notices(notices)")
            .expect("the notices are no longer sent");
        assert!(record < send, "the send now precedes the record");

        let notices = body_of(&dock, "fn panel_notices(");
        let squashed: String = notices.split_whitespace().collect();
        assert!(
            squashed.contains("entry.told.update("),
            "panel_notices no longer writes the record"
        );
        assert!(
            !notices.contains("deliver_dock_notices") && !notices.contains(".send("),
            "panel_notices sends while the dock borrow is live"
        );

        let plugin = strip_test_modules(&code_only(include_str!("plugin.rs")));
        let deliver = body_of(&plugin, "pub(crate) fn deliver_dock_notices(");
        assert!(
            !deliver.contains(".told"),
            "the record moved into the send loop, after the send it must precede"
        );
    }

    /// `body_of` with every run of whitespace removed, so a pattern
    /// survives rustfmt reflowing the code it matches.
    fn squashed(src: &str, signature: &str) -> String {
        body_of(src, signature).split_whitespace().collect()
    }

    /// A group moved or resized outside the model's arrangement — the
    /// window, a chrome band or a splitter resized, a float moved by the
    /// window manager — owes its plugin panels a `DMN_FLOATDROPPED`, and
    /// the two places that learn of it must not send it: the area's
    /// `size-allocate` runs inside GTK's layout pass under the dock
    /// borrow, and both run at every step of a live resize. They queue
    /// the check, which runs from an idle and clears its flag before it
    /// tells anyone, so a panic in a handler cannot silence it for the
    /// session; and the flag goes up only once the idle is in. The
    /// notices read the carve the area is laid out with, not a copy of
    /// it. The twin of `ui_cocoa`'s test of the same name.
    #[test]
    fn geometry_changes_queue_the_placement_check_and_never_notify() {
        let dock = strip_test_modules(&code_only(include_str!("dock.rs")));
        for hook in ["fn on_area_allocated(", "fn on_float_configured("] {
            let body = body_of(&dock, hook);
            assert!(
                body.contains("schedule_placement_check();"),
                "`{hook}` no longer queues the placement check"
            );
            for sends in [
                "notify_plugin_panels",
                "deliver_dock_notices",
                "panel_notices",
                "check_placements",
            ] {
                assert!(
                    !body.contains(sends),
                    "`{hook}` tells the plugins itself (`{sends}`)"
                );
            }
        }
        let schedule = squashed(&dock, "fn schedule_placement_check(");
        let idle = schedule
            .find("glib::idle_add_local_once(||{crate::at_callback_boundary(")
            .expect("the placement check no longer runs from an idle");
        let raised = schedule
            .find("PLACEMENT_CHECK_QUEUED.with(|queued|queued.set(true));")
            .expect("the placement check no longer marks itself queued");
        assert!(
            schedule.contains("check_placements);") && idle < raised,
            "the flag goes up before the idle that clears it is in"
        );
        let check = squashed(&dock, "fn check_placements(");
        let cleared = check
            .find("PLACEMENT_CHECK_QUEUED.with(|queued|queued.set(false));")
            .expect("the check no longer clears its flag");
        let told = check
            .find("notify_plugin_panels();")
            .expect("the check no longer tells the plugins");
        assert!(
            cleared < told,
            "the check tells the plugins before clearing its flag"
        );
        for reader in ["fn panel_notices(", "fn placements("] {
            let body = squashed(&dock, reader);
            assert!(
                body.contains("carve(d)") && !body.contains("compute_frame("),
                "`{reader}` no longer reads the one carve"
            );
        }
    }

    /// One delivery applies both shared rules for a notice queue:
    /// `codepp_plugin_host::docking::MAX_NOTICES_PER_DELIVERY` stops
    /// plugins whose handlers keep changing the layout from holding the
    /// UI thread or growing the queue, and a notice that waited behind a
    /// handler is checked again before it goes out — against the
    /// registration it was raised for, and by the shared `still_applies`.
    /// The latch that keeps a handler's re-entry one level deep is pinned
    /// with them, its check and its raising both. The rules are
    /// unit-tested where they live, and the display scenario drives them
    /// with a stand-in for a plugin that keeps raising notices; but it
    /// does not run on CI, and this does. Matched as squashed whole
    /// statements, the latch through the cap as one run, so a copy of the
    /// rule or of the number, a condition weakened around the call, the
    /// latch not raised, the count not advanced or advanced outside the
    /// loop, or the check moved after the send all fail; the rule's call
    /// is matched without its closing parenthesis, so a rustfmt reflow
    /// that adds a trailing comma does not. The twin of `ui_cocoa`'s test
    /// of the same name.
    #[test]
    fn the_delivery_applies_the_shared_cap_and_staleness_rule() {
        let plugin = strip_test_modules(&code_only(include_str!("plugin.rs")));
        let deliver = squashed(&plugin, "pub(crate) fn deliver_dock_notices(");
        let queued = deliver
            .find("queue_dock_notices(notices);")
            .expect("the notices no longer go through the bounded queue");
        let capped = deliver
            .find(concat!(
                "ifDOCK_NOTICES_DELIVERING.with(Cell::get){return;}",
                "let_delivering=crate::FlagGuard::set(&DOCK_NOTICES_DELIVERING);",
                "letmuttaken=0usize;",
                "whileletSome(notice)=DOCK_NOTICES.with(|q|q.borrow_mut().pop_front()){",
                "taken+=1;",
                "iftaken>codepp_plugin_host::docking::MAX_NOTICES_PER_DELIVERY{",
            ))
            .expect(
                "the latch, its raising, the count or the shared cap is gone from the delivery, \
                 or out of order",
            );
        let checked = deliver
            .find("if!crate::dock::notice_still_applies(&notice){continue;}")
            .expect("a notice that waited behind a handler is no longer checked before it is sent");
        let sent = deliver
            .find("send_dock_notification(")
            .expect("the delivery no longer sends the notices");
        assert!(queued < capped, "the notices are queued after the latch");
        assert!(
            capped < checked && checked < sent,
            "a notice is sent before it is checked"
        );
        let queue = squashed(&plugin, "fn queue_dock_notices(");
        assert!(
            queue.contains(
                "letroom=codepp_plugin_host::docking::MAX_NOTICES_PER_DELIVERY.saturating_sub(q.len());"
            ) && queue.contains("q.extend(notices.into_iter().take(room));"),
            "the queue is no longer bounded by what one delivery may send"
        );
        let dock = strip_test_modules(&code_only(include_str!("dock.rs")));
        let applies = squashed(&dock, "pub(crate) fn notice_still_applies(");
        assert!(
            applies.contains(".any(|p|p.live()&&p.serial==notice.serial);"),
            "a notice is no longer matched to the registration it was raised for"
        );
        assert!(
            applies.contains(
                "live&&codepp_plugin_host::docking::still_applies(&d.layout,notice.panel,notice.code"
            ),
            "the staleness check no longer applies the shared rule to a registration that stands"
        );
        // The bound holds only while the queue has one way in: no code
        // but the delivery and the bounded queue touches it, whatever the
        // call — `with`, `with_borrow_mut`, `take`, a reference taken to
        // it. So every mention of the queue's own name counts, as a whole
        // word: not `SENT_DOCK_NOTICES` or `DOCK_NOTICES_DELIVERING`.
        // Counted in unsquashed text, where a keyword cannot run into it.
        let mentions = |text: &str| {
            let word = |c: char| c == '_' || c.is_alphanumeric();
            text.match_indices("DOCK_NOTICES")
                .filter(|&(at, _)| {
                    !text[..at].chars().next_back().is_some_and(word)
                        && !text[at + "DOCK_NOTICES".len()..]
                            .chars()
                            .next()
                            .is_some_and(word)
                })
                .count()
        };
        // Its declaration, and the two functions allowed to touch it.
        assert_eq!(
            mentions(&plugin),
            1 + mentions(&body_of(&plugin, "pub(crate) fn deliver_dock_notices("))
                + mentions(&body_of(&plugin, "fn queue_dock_notices(")),
            "something other than the delivery and the bounded queue touches the queue"
        );
    }

    /// A queued notice is matched to the registration it was raised for
    /// by serial (`notice_still_applies`), which holds only while no two
    /// registrations share one: each registration takes the next value
    /// and keeps it, nothing else touches the counter, and the notices
    /// carry their registration's own. The display scenario forges a
    /// predecessor's notice and sees it refused; this pins the serials
    /// for CI. The twin of `ui_cocoa`'s test of the same name.
    #[test]
    fn a_notice_names_the_registration_it_was_raised_for() {
        // Whether the struct literal `literal` opens in `text` sets its
        // `serial` field from a binding of that name.
        let keeps_serial = |text: &str, literal: &str| {
            text.split(literal)
                .nth(1)
                .and_then(|rest| rest.split('}').next())
                .is_some_and(|fields| {
                    fields
                        .split(',')
                        .any(|field| field == "serial" || field == "serial:serial")
                })
        };
        let dock = strip_test_modules(&code_only(include_str!("dock.rs")));
        let register = squashed(&dock, "pub(crate) fn register_plugin_panel(");
        assert!(
            register
                .contains("letserial=NEXT_REGISTRATION.with(|next|next.replace(next.get()+1));"),
            "a registration no longer takes the next serial"
        );
        assert!(
            keeps_serial(&register, "PluginPanel{"),
            "a registration no longer keeps the serial it took"
        );
        // Its declaration and that one allocation.
        assert_eq!(
            dock.matches("NEXT_REGISTRATION").count(),
            2,
            "something other than a registration touches the serial counter"
        );
        let notices = squashed(&dock, "fn panel_notices(");
        assert!(
            notices.contains("(entry.panel,entry.handle,entry.caller,entry.serial)")
                && keeps_serial(&notices, "DockNotice{"),
            "the notices no longer carry their registration's serial"
        );
    }

    /// Once the quit has begun no plugin is told anything more about its
    /// panels, whichever way a notification would have gone. The sender
    /// itself refuses — every `DMN_*` goes out through it — and its
    /// callers stop sooner: nothing new is raised, the rest of a delivery
    /// already under way is dropped unsent (a handler may have begun the
    /// quit itself, by closing the main window), and a panel closed
    /// meanwhile sends no `DMN_CLOSE`. The display scenario drives the
    /// behaviour, and with the sender's backstop in place it cannot see
    /// any one of the others go; this pins each, and runs on CI. The twin
    /// of `ui_cocoa`'s test of the same name.
    #[test]
    fn no_dock_notice_reaches_a_plugin_once_the_quit_has_begun() {
        let dock = strip_test_modules(&code_only(include_str!("dock.rs")));
        let notify = squashed(&dock, "fn notify_plugin_panels(");
        let gate = notify
            .find("ifcrate::quitting(){return;}")
            .expect("plugins are told about their panels after the quit has begun");
        let record = notify
            .find("with_dock(panel_notices)")
            .expect("the plugins' records are no longer written");
        assert!(gate < record, "the quit gate comes after the telling");

        let plugin = strip_test_modules(&code_only(include_str!("plugin.rs")));
        let deliver = squashed(&plugin, "pub(crate) fn deliver_dock_notices(");
        let popped = deliver
            .find("whileletSome(notice)=DOCK_NOTICES.with(|q|q.borrow_mut().pop_front()){")
            .expect("the delivery no longer drains the queue");
        let stopped = deliver
            .find("ifcrate::quitting(){DOCK_NOTICES.with(|q|q.borrow_mut().clear());break;}")
            .expect("a delivery under way no longer stops once the quit has begun");
        let sent = deliver
            .find("send_dock_notification(")
            .expect("the delivery no longer sends the notices");
        assert!(
            popped < stopped && stopped < sent,
            "the quit is checked outside the loop, or after the send"
        );

        let close = squashed(&plugin, "pub(crate) fn close_plugin_panel(");
        assert!(
            close.contains("if!DMN_CLOSE_ACTIVE.with(Cell::get)&&!crate::quitting(){"),
            "a panel closed once the quit has begun still sends DMN_CLOSE"
        );

        let sender = squashed(&plugin, "fn send_dock_notification(");
        let body = &sender[sender.find('{').expect("the sender has no body")..];
        assert!(
            body.starts_with("{ifcrate::quitting(){return;}"),
            "the sender no longer refuses, first thing, once the quit has begun"
        );
        for after in ["sent_dock_notices::sent(", "target.send("] {
            assert!(
                body.contains(after),
                "the sender no longer reaches `{after}`"
            );
        }

        let lib = strip_test_modules(&code_only(include_str!("lib.rs")));
        assert!(
            squashed(&lib, "pub(crate) fn quitting(").contains("QUITTING.with(Cell::get)"),
            "`quitting` no longer reads the flag `quit` raises"
        );
    }

    /// The retirement pass takes containers out of the tree with no dock
    /// borrow held and then drops them, on the premise that nothing can
    /// put a plugin's widget back into one in between. That holds because
    /// the only `remove` handler the dock hangs on a container is the
    /// holder watch, on the plugin widget's own former parent — never on
    /// a slot, the parking box or the area, whose `remove` fires as those
    /// containers are taken out. Pinned, so a second one is a decision
    /// rather than an accident.
    #[test]
    fn the_holder_watch_is_the_docks_only_remove_handler() {
        let dock = strip_test_modules(&code_only(include_str!("dock.rs")));
        assert_eq!(
            dock.matches(".connect_remove(").count(),
            1,
            "the dock hangs a `remove` handler somewhere other than the holder watch"
        );
        assert!(
            body_of(&dock, "fn watch_holder(").contains("holder.connect_remove("),
            "the holder watch no longer connects the holder's `remove`"
        );
    }

    /// Code holding the dock borrow never calls `with_state` — the rule
    /// the module docs give for keeping the two `RefCell`s from
    /// deadlocking on each other. Checks every argument handed to
    /// `with_dock`, closure or function name; the body of a function
    /// passed by name is not followed, so it keeps the same rule by hand.
    #[test]
    fn nothing_under_the_dock_borrow_asks_for_the_state() {
        let dock = strip_test_modules(&code_only(include_str!("dock.rs")));
        let bytes = dock.as_bytes();
        let mut checked = 0;
        for (at, _) in dock.match_indices("with_dock(") {
            let open = at + "with_dock".len();
            let mut depth = 0usize;
            let mut i = open;
            while i < bytes.len() {
                match bytes[i] {
                    b'\'' => {
                        i = skip_char_literal(bytes, i).max(i + 1);
                        continue;
                    }
                    b'(' => depth += 1,
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            let argument = &dock[open..i.min(dock.len())];
            assert!(
                !argument.contains("with_state"),
                "a `with_dock` call asks for the state under the dock borrow: {argument}"
            );
            checked += 1;
        }
        assert!(
            checked > 10,
            "found only {checked} `with_dock` calls: the scan is not reading the module"
        );
    }
}
