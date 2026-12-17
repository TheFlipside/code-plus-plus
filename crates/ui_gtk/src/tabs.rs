//! The tab strip.
//!
//! # Why a `GtkNotebook` with empty pages
//!
//! One Scintilla widget serves every tab of a view and
//! `SCI_SETDOCPOINTER` swaps the document underneath it (DESIGN.md
//! §7.2, Phase 3). What this backend needs is therefore a tab *strip* —
//! a selector — not a container that owns per-tab content. Each of the
//! two views has a strip of its own (`crate::panes`), holding the tabs
//! that are in it.
//!
//! `GtkNotebook` is still the right widget, because everything a tab
//! strip has to do beyond selection is already in it: drag reorder,
//! scroll arrows once the tabs overflow, and the desktop theme's own
//! tab rendering. The trick is to give every page a zero-size
//! `gtk::Box` and pack the Scintilla widget as a *sibling* below the
//! notebook rather than inside it. Measured on GTK 3.24: with three
//! tabs in an 800×600 window the notebook allocates 27 px of height and
//! the sibling gets the remaining 573 — the page area collapses to
//! nothing, as needed. That is the same relationship `ui_win32` has
//! between its `SysTabControl32` and its Scintilla child window.
//!
//! The page widgets are therefore interchangeable placeholders. Nothing
//! reads them, and every piece of visible information lives in the tab
//! *labels* — which is what lets [`TabStrip::sync`] repair any
//! divergence just by rewriting labels by index.
//!
//! # Why signals must be suppressed during sync
//!
//! Measured against GTK 3.24, not assumed: `gtk_notebook_append_page`
//! emits `switch-page` for the first page added, and
//! `set_current_page` emits it always. Both run inside
//! [`TabStrip::sync`], which is itself reached from that signal's own
//! handler — so without a guard the strip would re-enter `Shell` and
//! move `active_tab` behind the user's back. [`suppressed`] holds the
//! guard; the handler checks [`is_suppressed`] first.
//!
//! `page-reordered` is guarded the same way but for a different
//! reason: `sync` never calls `reorder_child`, so it cannot provoke
//! that signal. Drag-reorder is `GtkNotebook`'s own drag-and-drop, enabled by
//! `set_tab_reorderable`, and `sync` responds to the result by
//! relabelling rather than by moving pages itself. The check on that
//! handler is therefore defence against a future `sync` that *does*
//! reorder, not a live hazard — worth keeping, worth not mistaking for
//! one.
//!
//! Note also what is *not* emitted: removing a page never fires
//! `switch-page`, even when the selected index shifts, because the
//! selected *widget* did not change. Selection is therefore always
//! driven explicitly from the shell at the end of `sync` and
//! never inferred from a signal.
//!
//! # Why the per-tab buttons key on buffer id
//!
//! A tab's close button and its middle-click gesture both capture the
//! tab's `id` — the stable buffer id — and re-find the tab by id when
//! they fire, rather than capturing a vector index. Indices go stale:
//! a plugin `NPPM_*` call, a `Ctrl+W`, or a drag can reorder or shrink
//! `Shell.tabs` between the label being built and the button being
//! clicked, and an index captured beforehand would then address a
//! different buffer — "clicked X, closed Y". DESIGN.md §7.4 tracks
//! exactly this bug on the Win32 strip, which arms on index; this
//! backend does not inherit it.

use std::cell::{Cell, RefCell};
use std::io::Cursor;
use std::rc::Rc;

use gtk::gdk_pixbuf::Pixbuf;
use gtk::glib;
use gtk::prelude::*;

use codepp_shell::{tab_bar_rgb, tab_display_name, Pane, Tab, TabColor, OTHER_VIEW_TAB_BAR_RGB};

/// Tab icons, embedded rather than read from disk at runtime. The same
/// PNGs the Win32 owner-draw strip blits (`ui_win32`'s `PNG_TAB_SAVE_*`),
/// so both backends show the identical glyph for the identical state,
/// and the binary stays self-contained per DESIGN.md §9.1. `@2x` is the
/// `HiDPI` variant, picked by the widget's scale factor exactly as the
/// Win32 side picks between its `_LO` and `_HIDPI` constants.
const PNG_TAB_SAVE: &[u8] = include_bytes!("../../../assets/icons/tab-save.png");
const PNG_TAB_SAVE_2X: &[u8] = include_bytes!("../../../assets/icons/tab-save@2x.png");
const PNG_TAB_SAVE_DIRTY: &[u8] = include_bytes!("../../../assets/icons/tab-save-dirty.png");
const PNG_TAB_SAVE_DIRTY_2X: &[u8] = include_bytes!("../../../assets/icons/tab-save-dirty@2x.png");

/// Width bounds for a tab label, in characters.
///
/// Both are load-bearing — see the comment at the call site. The
/// minimum is what stops an ellipsized label from collapsing to a bare
/// "…"; the maximum stops a long filename from pushing the strip wider
/// than the window. The full name stays reachable as a tooltip.
const LABEL_MIN_CHARS: i32 = 10;
/// See [`LABEL_MIN_CHARS`].
const LABEL_MAX_CHARS: i32 = 24;

/// X11/Wayland button number for the middle button.
const MIDDLE_BUTTON: u32 = 2;
/// Likewise for the left button.
const LEFT_BUTTON: u32 = 1;

/// X11/Wayland button number for the right button.
const RIGHT_BUTTON: u32 = 3;

/// The notebook's widget name, which [`TAB_STRIP_CSS`] selects it by.
const NOTEBOOK_NAME: &str = "codepp-tab-strip";

/// Height of the bar along the top of the active tab, in pixels.
const TAB_BAR_PX: f64 = 3.0;

/// The tab's padding, moved from the theme's `tab` node onto the label's
/// own row ([`build_tab_label`]), so that the label's event box spans the
/// whole tab and its draw handler can paint the tab's color edge to edge.
const TAB_PAD_X: i32 = 12;
/// The vertical half of the same padding.
const TAB_PAD_Y: i32 = 3;

/// Stylesheet for the strip's notebook: no padding on a tab, which the
/// label carries instead, and no theme underline on the checked tab, whose
/// bar the label paints along its top instead, as Win32 does.
///
/// The colors themselves are painted by the labels, not by CSS: GTK 3
/// refused `:nth-of-type` there, and `:nth-child` counts the scroll arrows
/// once they are shown, so no selector names a tab by its place for sure.
pub(crate) const TAB_STRIP_CSS: &str = "\
notebook#codepp-tab-strip > header > tabs > tab { padding: 0; }
notebook#codepp-tab-strip > header > tabs > tab:checked { box-shadow: none; }
";

/// How a tab is shown.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum TabFace {
    /// The tab in front: the one its view shows, in the view in front.
    Front,
    /// The tab the other view shows.
    Shown,
    /// Behind the tab its view shows.
    Behind,
}

/// What a tab's label paints under its contents: the bar along the top of
/// the tab a view shows, in the tab's color or
/// `codepp_shell::DEFAULT_TAB_BAR_RGB` for the one in front and grey for the
/// other view's, and the light tint of any other tab's color as its
/// background. As `0xRRGGBB` values: `(bar, tint)`.
///
/// `tint_base` is the background the tint is laid over: `None` in the
/// light scheme, where it is white (`TabColor::tint_rgb`), and the theme's
/// window background in the dark one (`crate::scheme::tint_base`), so a
/// tinted tab stays dark there.
pub(crate) fn tab_paint(
    face: TabFace,
    color: Option<TabColor>,
    tint_base: Option<u32>,
) -> (Option<u32>, Option<u32>) {
    match face {
        TabFace::Front => (Some(tab_bar_rgb(color)), None),
        TabFace::Shown => (Some(OTHER_VIEW_TAB_BAR_RGB), None),
        TabFace::Behind => {
            let tint =
                |c: TabColor| tint_base.map_or_else(|| c.tint_rgb(), |base| c.tint_over(base));
            (None, color.map(tint))
        }
    }
}

/// Logical size reserved for the per-tab pin glyph, mirroring Win32's
/// `TAB_PIN_SIZE_PX`; drawn centred in a slightly larger relief-less button.
const PIN_GLYPH_PX: i32 = 16;
/// Pinned-state thumbtack (upright), a 12×12 design canvas — verbatim from
/// Win32's `TAB_PIN_POLYGON_PINNED` so the two backends draw the same shape.
const PIN_POLY_PINNED: &[(f64, f64)] = &[
    (3.0, 2.0),
    (9.0, 2.0),
    (9.0, 4.0),
    (7.0, 4.0),
    (7.0, 8.0),
    (6.0, 11.0),
    (5.0, 8.0),
    (5.0, 4.0),
    (3.0, 4.0),
];
/// Unpinned-state thumbtack (the same shape rotated 45° CCW) — from Win32's
/// `TAB_PIN_POLYGON_UNPINNED`. The tilt distinguishes it from the pinned tack.
const PIN_POLY_UNPINNED: &[(f64, f64)] = &[
    (1.0, 5.0),
    (5.0, 1.0),
    (7.0, 2.0),
    (5.0, 4.0),
    (8.0, 7.0),
    (10.0, 10.0),
    (7.0, 8.0),
    (4.0, 5.0),
    (2.0, 7.0),
];
/// Pinned fill — Material Blue 500 (#2196F3), matching Win32's
/// `TAB_PIN_FILL_PINNED`.
const PIN_RGB_PINNED: (f64, f64, f64) = (33.0 / 255.0, 150.0 / 255.0, 243.0 / 255.0);
/// Unpinned outline — grey (#808080), Win32's `TAB_PIN_OUTLINE_UNPINNED`.
const PIN_RGB_UNPINNED: (f64, f64, f64) = (0.5, 0.5, 0.5);
/// The unpinned glyph is drawn at this fraction of the pinned glyph's size, so
/// the "not pinned" hint reads as a subtle affordance rather than competing
/// with the filled pinned tack. It also thins the outline stroke by the same
/// factor (the stroke width scales with the glyph, floored at 1 px), which is
/// part of making it quieter. Purely cosmetic.
const PIN_UNPINNED_SHRINK: f64 = 0.7;

/// Draw the pin thumbtack centred in the allocation: an upright filled-blue
/// tack when pinned, a 45°-tilted grey outline when not — the GTK mirror of
/// Win32's two-state pin glyph. The 12×12 design canvas is scaled to fit and
/// centred; cairo already carries the display scale, so this works on `HiDPI`.
fn draw_pin_glyph(cr: &gtk::cairo::Context, pinned: bool, width: f64, height: f64) {
    // Shrink the unpinned outline so it is a quieter affordance; recompute the
    // centring offsets from the (possibly smaller) canvas so it stays centred.
    let mut scale = width.min(height) / 12.0;
    if !pinned {
        scale *= PIN_UNPINNED_SHRINK;
    }
    if scale <= 0.0 {
        return;
    }
    let off_x = (width - 12.0 * scale) / 2.0;
    let off_y = (height - 12.0 * scale) / 2.0;
    let verts = if pinned {
        PIN_POLY_PINNED
    } else {
        PIN_POLY_UNPINNED
    };
    cr.new_path();
    for (i, &(x, y)) in verts.iter().enumerate() {
        let point = (off_x + x * scale, off_y + y * scale);
        if i == 0 {
            cr.move_to(point.0, point.1);
        } else {
            cr.line_to(point.0, point.1);
        }
    }
    cr.close_path();
    let rgb = if pinned {
        PIN_RGB_PINNED
    } else {
        PIN_RGB_UNPINNED
    };
    cr.set_source_rgb(rgb.0, rgb.1, rgb.2);
    let res = if pinned {
        cr.fill()
    } else {
        cr.set_line_width(scale.max(1.0));
        cr.stroke()
    };
    if let Err(err) = res {
        tracing::warn!(?err, "tab pin glyph paint failed");
    }
}

thread_local! {
    /// True while [`TabStrip::sync`] is rewriting the notebook. See the
    /// module docs for why every handler has to honour it.
    static SUPPRESS: Cell<bool> = const { Cell::new(false) };
}

/// Clears [`SUPPRESS`] on drop, so an early return or a panic inside a
/// suppressed block cannot leave the strip's handlers permanently
/// disarmed — which would silently stop every tab click from working,
/// with no other symptom.
struct SuppressGuard;

impl Drop for SuppressGuard {
    fn drop(&mut self) {
        SUPPRESS.with(|s| s.set(false));
    }
}

/// Run `f` with the notebook's signal handlers disarmed.
///
/// Not re-entrant by design: a nested call's guard would clear the flag
/// on the inner exit and leave the outer body unguarded. Nothing nests
/// today; the assertion pins that so a future call site cannot
/// introduce it unnoticed.
fn suppressed<R>(f: impl FnOnce() -> R) -> R {
    debug_assert!(
        !is_suppressed(),
        "nested suppressed() would disarm the outer guard on inner exit"
    );
    SUPPRESS.with(|s| s.set(true));
    let _guard = SuppressGuard;
    f()
}

/// True if a notebook signal should be ignored as self-inflicted.
pub fn is_suppressed() -> bool {
    SUPPRESS.with(Cell::get)
}

/// Handle to the tab strip.
///
/// `Clone` is a refcount bump on the notebook plus an `Rc` clone — this
/// is handed out by `GtkUiState::split` on every drain, so it has to
/// stay cheap.
#[derive(Clone)]
pub struct TabStrip {
    /// The notebook, used as a bare strip. See the module docs.
    pub notebook: gtk::Notebook,
    /// Page widgets in the order [`TabStrip::sync`] last wrote them.
    ///
    /// Needed because `page-reordered` reports the *new* index and the
    /// moved child but not where it came from, and `Shell::move_tab`
    /// needs both. Since `sync` is the only writer and a drag is the
    /// only thing that can invalidate it, its contents are exactly the
    /// pre-drag order at the moment the signal fires.
    order: Rc<RefCell<Vec<gtk::Widget>>>,
}

/// Install [`TAB_STRIP_CSS`] for the screen, once for every strip.
fn install_css() {
    thread_local! {
        static INSTALLED: Cell<bool> = const { Cell::new(false) };
    }
    if INSTALLED.replace(true) {
        return;
    }
    let provider = gtk::CssProvider::new();
    if let Err(err) = provider.load_from_data(TAB_STRIP_CSS.as_bytes()) {
        tracing::warn!(?err, "tab strip: the stylesheet was refused");
    }
    if let Some(screen) = gtk::gdk::Screen::default() {
        gtk::StyleContext::add_provider_for_screen(
            &screen,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

impl TabStrip {
    /// Build an empty strip.
    pub fn new() -> Self {
        let notebook = gtk::Notebook::new();
        // No page content, so the frame around it would render as a
        // stray line under the tabs.
        notebook.set_show_border(false);
        // Arrows once the tabs overflow, rather than squeezing them to
        // illegibility. Notepad++ scrolls too.
        notebook.set_scrollable(true);
        notebook.set_widget_name(NOTEBOOK_NAME);
        install_css();
        Self {
            notebook,
            order: Rc::new(RefCell::new(Vec::new())),
        }
    }

    /// Reconcile the strip with its view's tabs and the place of the one
    /// that view shows. `in_front` says the view is the one in front.
    ///
    /// Takes what it needs rather than a `&Shell`, so the strip has no
    /// dependency on how it is stored and can be exercised from a test
    /// without standing up a `Shell` (and its file watcher and worker
    /// threads).
    ///
    /// Idempotent and total: it does not track *what* changed, it makes
    /// the strip match the model. That is deliberate — the incremental
    /// alternative is the shape where one missed call site leaves the
    /// strip showing a tab that no longer exists. Cheap enough to be
    /// unconditional: sessions run well under 100 tabs, and the work is
    /// one label rebuild each.
    ///
    /// Callers should still avoid calling it on every Scintilla
    /// notification: the `sci-notify` handler gates its call on
    /// `crate::refresh_shown_dirty` saying `Changed`, so the strip is
    /// only rebuilt on a transition that actually changes a label.
    pub fn sync(&self, of: Pane, tabs: &[&Tab], active: Option<usize>, in_front: bool) {
        let shown = if in_front {
            TabFace::Front
        } else {
            TabFace::Shown
        };
        suppressed(|| {
            let wanted = tabs.len();
            // Grow first, then shrink, so the two loops never both run.
            while (self.notebook.n_pages() as usize) < wanted {
                let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
                // A page must be visible for its tab to be, even though
                // this one has no content and requests 0×0.
                page.show();
                self.notebook.append_page(&page, gtk::Widget::NONE);
                self.notebook.set_tab_reorderable(&page, true);
            }
            while (self.notebook.n_pages() as usize) > wanted {
                self.notebook.remove_page(Some(self.notebook.n_pages() - 1));
            }

            // Relabel every tab by index. This is also what repairs a
            // drag that `Shell::move_tab` rejected: the page widgets
            // are interchangeable, so rewriting labels in model order
            // puts the visible strip back into model order regardless
            // of how GTK permuted the pages.
            let scale = self.notebook.scale_factor();
            for (idx, tab) in tabs.iter().enumerate() {
                let Ok(idx_u32) = u32::try_from(idx) else {
                    break;
                };
                let Some(page) = self.notebook.nth_page(Some(idx_u32)) else {
                    break;
                };
                let face = if active == Some(idx) {
                    shown
                } else {
                    TabFace::Behind
                };
                let label = build_tab_label(of, tab, scale, face);
                self.notebook.set_tab_label(&page, Some(&label));
                // Pinned tabs are fixed in place — disable their drag-reorder,
                // mirroring Win32's "skip drag arming on pinned tabs". The
                // shell would reject a `move_tab` into/out of the pinned
                // cluster anyway; this stops the drag from starting at all.
                self.notebook.set_tab_reorderable(&page, !tab.pinned);
            }

            // Selection is set explicitly, never inferred: removing a
            // page shifts the selected index without emitting
            // `switch-page`, so there is no signal to rely on.
            if let Some(active) = active {
                if let Ok(active) = u32::try_from(active) {
                    if (active as usize) < wanted {
                        self.notebook.set_current_page(Some(active));
                    }
                }
            }

            // Record the post-sync page order for the reorder handler.
            let mut order = self.order.borrow_mut();
            order.clear();
            order.extend(
                (0..self.notebook.n_pages()).filter_map(|i| self.notebook.nth_page(Some(i))),
            );
        });
    }

    /// The index `child` occupied *before* the drag that just moved it.
    ///
    /// `None` if the child is not one this strip knows about, which
    /// should not happen but is not worth panicking across a GTK signal
    /// frame for.
    pub fn index_before_reorder(&self, child: &gtk::Widget) -> Option<usize> {
        self.order.borrow().iter().position(|w| w == child)
    }
}

/// Decode one of the embedded PNGs at `scale`.
///
/// Returns `None` rather than panicking if decoding fails: a tab
/// without its icon is a cosmetic loss, and taking the process down
/// because a bundled asset would not parse is not proportionate. The
/// Win32 side degrades the same way — "tab-save … icon decode failed;
/// tab strip will paint without it".
fn tab_icon(dirty: bool, scale: i32) -> Option<Pixbuf> {
    let bytes = match (dirty, scale >= 2) {
        (false, false) => PNG_TAB_SAVE,
        (false, true) => PNG_TAB_SAVE_2X,
        (true, false) => PNG_TAB_SAVE_DIRTY,
        (true, true) => PNG_TAB_SAVE_DIRTY_2X,
    };
    match Pixbuf::from_read(Cursor::new(bytes)) {
        Ok(pixbuf) => Some(pixbuf),
        Err(err) => {
            tracing::warn!(
                ?err,
                dirty,
                "tab icon decode failed; tab renders without it"
            );
            None
        }
    }
}

/// The tab's glyph as an image: the 16 px asset at scale 1 and the 32 px
/// one at scale 2, drawn at that scale ([`crate::image_at_scale`]) so both
/// fill the same 16-pixel square.
fn tab_icon_image(dirty: bool, scale: i32) -> Option<gtk::Image> {
    let asset_scale = if scale >= 2 { 2 } else { 1 };
    crate::image_at_scale(&tab_icon(dirty, scale)?, asset_scale)
}

/// Build the widget shown on one tab of `pane`'s strip.
///
/// Wrapped in a `gtk::EventBox` because a plain `gtk::Label` has no
/// `GdkWindow` and so receives no button events — without it there is
/// nowhere for middle-click-to-close to land. `set_visible_window(false)`
/// keeps the box input-only, so it does not paint over the theme's own
/// tab background.
fn build_tab_label(pane: Pane, tab: &Tab, scale: i32, face: TabFace) -> gtk::Widget {
    let ebox = gtk::EventBox::new();
    ebox.set_visible_window(false);
    ebox.add_events(gtk::gdk::EventMask::BUTTON_PRESS_MASK);

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    // The tab's padding, which [`TAB_STRIP_CSS`] takes off the tab itself.
    row.set_margin_start(TAB_PAD_X);
    row.set_margin_end(TAB_PAD_X);
    row.set_margin_top(TAB_PAD_Y);
    row.set_margin_bottom(TAB_PAD_Y);

    if let Some(image) = tab_icon_image(tab.dirty, scale) {
        row.pack_start(&image, false, false, 0);
    }

    // `tab_display_name`, not `tab.path` directly: it is the shared
    // resolver both backends render from, it honours `custom_name` and
    // `untitled_seq`, and it sanitizes. Filenames are attacker-
    // influenced — a plugin picks one via `NPPM_DOOPEN` — and an
    // unsanitized one here could break the label across lines or use a
    // bidi override to make the tab name a different file than the one
    // it opens.
    let name = tab_display_name(tab);
    let label = gtk::Label::new(Some(&name));
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    // Both bounds are required, and only setting the max is a bug that
    // renders every tab as a bare "…". Turning ellipsization on drops a
    // `GtkLabel`'s *minimum* width request to about one ellipsis, so
    // inside a `GtkNotebook` tab — which sizes itself from what its
    // child asks for — the label asks for nothing, gets nothing, and
    // has nothing left to draw but the ellipsis. `set_width_chars`
    // restores a floor; `set_max_width_chars` keeps a long name from
    // pushing the strip wider than the window.
    label.set_width_chars(LABEL_MIN_CHARS);
    label.set_max_width_chars(LABEL_MAX_CHARS);
    label.set_tooltip_text(Some(&name));
    // No `expand`: the label should occupy what it requests between
    // those two bounds, not absorb slack from the notebook.
    row.pack_start(&label, false, false, 0);

    // Both gestures below capture `id`, never an index — see the
    // module docs for why.
    let id = tab.id;

    // Pin toggle — between the label and the close-X, mirroring Win32. A
    // relief-less button drawing the state-dependent thumbtack; clicking it
    // pins/unpins via `Shell::set_pinned`, which relocates the tab into or out
    // of the pinned cluster. The button consumes its own click, so pinning a
    // background tab does not also switch to it (same as the close button).
    let pinned = tab.pinned;
    let pin_area = gtk::DrawingArea::new();
    pin_area.set_size_request(PIN_GLYPH_PX, PIN_GLYPH_PX);
    pin_area.connect_draw(move |area, cr| {
        crate::at_callback_boundary("tabs:pin_area:draw", glib::Propagation::Proceed, || {
            draw_pin_glyph(
                cr,
                pinned,
                f64::from(area.allocated_width()),
                f64::from(area.allocated_height()),
            );
            glib::Propagation::Proceed
        })
    });
    let pin = gtk::Button::new();
    pin.set_relief(gtk::ReliefStyle::None);
    pin.set_focus_on_click(false);
    pin.set_tooltip_text(Some(if pinned { "Unpin" } else { "Pin" }));
    pin.add(&pin_area);
    pin.connect_clicked(move |_| {
        crate::at_callback_boundary("tabs:pin:clicked", (), || crate::toggle_pin_by_id(id));
    });
    row.pack_start(&pin, false, false, 0);

    let close = gtk::Button::new();
    close.set_relief(gtk::ReliefStyle::None);
    close.set_focus_on_click(false);
    close.set_tooltip_text(Some("Close"));
    close.add(&gtk::Image::from_icon_name(
        Some("window-close-symbolic"),
        gtk::IconSize::Menu,
    ));
    close.connect_clicked(move |_| {
        crate::at_callback_boundary("tabs:close:clicked", (), || {
            crate::close_tab_in(pane, id);
        });
    });
    row.pack_start(&close, false, false, 0);

    ebox.connect_button_press_event(move |_, ev| {
        crate::at_callback_boundary(
            "tabs:ebox:button_press_event",
            glib::Propagation::Proceed,
            || {
                if ev.button() == MIDDLE_BUTTON {
                    crate::close_tab_in(pane, id);
                    return glib::Propagation::Stop;
                }
                // The tab's context menu, shown from an idle once GTK is
                // done with this press (`crate::tab_menu`). Stopped here,
                // so the notebook does not see it. A double or triple click
                // also delivers a `2BUTTON_PRESS` / `3BUTTON_PRESS` after its
                // presses; only the single press opens the menu, or the
                // second click of a double would open it a second time.
                if ev.button() == RIGHT_BUTTON {
                    if ev.event_type() == gtk::gdk::EventType::ButtonPress {
                        crate::tab_menu::request(pane, id, ev.clone());
                    }
                    return glib::Propagation::Stop;
                }
                // A left click on the tab the other view shows changes no
                // page, so the notebook tells nobody; it goes to that view.
                if ev.button() == LEFT_BUTTON && face == TabFace::Shown {
                    crate::panes::tab_pressed(pane, id);
                }
                // Anything else falls through to the notebook, which turns a
                // left-click into the `switch-page` that selects this tab.
                glib::Propagation::Proceed
            },
        )
    });

    connect_tab_paint(&ebox, face, tab.color);
    ebox.add(&row);
    ebox.show_all();
    ebox.upcast()
}

/// Paint a tab's bar or tint ([`tab_paint`]) before its contents: the
/// signal's own handler draws the children after this one returns.
fn connect_tab_paint(ebox: &gtk::EventBox, face: TabFace, color: Option<TabColor>) {
    let (bar, tint) = tab_paint(face, color, crate::scheme::tint_base());
    if bar.is_some() || tint.is_some() {
        ebox.connect_draw(move |area, cr| {
            crate::at_callback_boundary("tabs:ebox:draw", glib::Propagation::Proceed, || {
                let width = f64::from(area.allocated_width());
                let height = f64::from(area.allocated_height());
                if let Some(tint) = tint {
                    let (red, green, blue) = crate::tab_menu::rgb_f64(tint);
                    cr.set_source_rgb(red, green, blue);
                    cr.rectangle(0.0, 0.0, width, height);
                    let _ = cr.fill();
                }
                if let Some(bar) = bar {
                    let (red, green, blue) = crate::tab_menu::rgb_f64(bar);
                    cr.set_source_rgb(red, green, blue);
                    cr.rectangle(0.0, 0.0, width, TAB_BAR_PX);
                    let _ = cr.fill();
                }
                glib::Propagation::Proceed
            })
        });
    }
}

/// The tab glyph drawn for real, at both scales. Display-gated, driven
/// by `crate::display_tests`.
#[cfg(test)]
pub(crate) mod icon_display_tests {
    use gtk::prelude::*;

    use super::tab_icon_image;

    /// The glyph fills its 16-pixel square at either scale, with twice the
    /// pixels at scale 2.
    pub(crate) fn tab_icons_keep_their_square() {
        gtk::init().expect("gtk::init failed — no display?");
        for (scale, pixels) in [(1, 16), (2, 32)] {
            let image = tab_icon_image(false, scale).expect("the glyph decodes");
            // GTK 3 sizes a shown widget only.
            image.show();
            assert_eq!(
                image.preferred_width().1,
                16,
                "the tab glyph left its square at scale {scale}"
            );
            let surface = image
                .property::<Option<gtk::cairo::Surface>>("surface")
                .expect("drawn as a surface");
            let surface = gtk::cairo::ImageSurface::try_from(surface).expect("an image surface");
            assert_eq!(
                surface.width(),
                pixels,
                "the tab glyph is not drawn at the screen's pixels at scale {scale}"
            );
        }
    }
}

#[cfg(test)]
mod css_tests {
    use super::{tab_paint, TabFace, TAB_STRIP_CSS};
    use codepp_shell::{TabColor, DEFAULT_TAB_BAR_RGB, OTHER_VIEW_TAB_BAR_RGB};

    /// The tab in front always has a bar, orange by default and the tab's
    /// own color when it has one; the one the other view shows a grey bar;
    /// any other tab a tint when it has a color, and never a bar.
    #[test]
    fn a_tab_paints_a_bar_when_shown_and_a_tint_when_not() {
        assert_eq!(
            tab_paint(TabFace::Front, None, None),
            (Some(DEFAULT_TAB_BAR_RGB), None)
        );
        let blue = TabColor::Blue;
        for color in [None, Some(blue)] {
            assert_eq!(
                tab_paint(TabFace::Shown, color, None),
                (Some(OTHER_VIEW_TAB_BAR_RGB), None)
            );
        }
        assert_eq!(
            tab_paint(TabFace::Front, Some(blue), None),
            (Some(blue.bar_rgb()), None)
        );
        assert_eq!(
            tab_paint(TabFace::Behind, Some(blue), None),
            (None, Some(blue.tint_rgb()))
        );
        assert_eq!(tab_paint(TabFace::Behind, None, None), (None, None));
        // In the dark scheme the tint is laid over the theme's background,
        // and the active tab's bar is its color as before.
        let base = 0x35_35_35;
        assert_eq!(
            tab_paint(TabFace::Behind, Some(blue), Some(base)),
            (None, Some(blue.tint_over(base)))
        );
        assert_eq!(
            tab_paint(TabFace::Front, Some(blue), Some(base)),
            (Some(blue.bar_rgb()), None)
        );
    }

    /// The stylesheet names no tab by its place, which GTK cannot do
    /// reliably here (see `TAB_STRIP_CSS`).
    #[test]
    fn the_stylesheet_names_no_tab_by_place() {
        assert!(!TAB_STRIP_CSS.contains("nth-"));
        assert!(TAB_STRIP_CSS.contains("tab { padding: 0; }"));
    }

    /// The tab colors are painted by each label's own draw handler, which
    /// `build_tab_label` installs from the tab and how it is shown.
    /// So `TabStrip::sync` must build every label afresh, every time: a
    /// sync that kept an unchanged label would leave the old tab's paint
    /// on it after a switch or an Apply Color.
    #[test]
    fn every_sync_builds_every_label_afresh() {
        use crate::source_scan::{block_after, code_only, fn_body, occurs_at_depth_one};
        let src = code_only(include_str!("tabs.rs"));
        let sync = fn_body(&src, "sync");
        let labels = block_after(&sync, "for (idx, tab) in tabs.iter().enumerate() {");
        assert!(
            occurs_at_depth_one(
                &labels,
                "let label = build_tab_label(of, tab, scale, face);"
            ) && occurs_at_depth_one(&labels, "self.notebook.set_tab_label(&page, Some(&label));")
                && !labels.contains("continue"),
            "TabStrip::sync no longer rebuilds every label, so a tab's color can go stale"
        );
    }
}
