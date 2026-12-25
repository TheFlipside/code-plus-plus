//! The two editor views on screen, on macOS.
//!
//! The shell knows which tab is in which view and which view is in front
//! (`codepp_shell::panes`). This module is the AppKit side: each view is a
//! column of its own, a tab strip over a Scintilla, and the two columns
//! stand side by side in the editor cell with a splitter between them. A
//! view with no tab is hidden with its column, and the other has the cell
//! to itself. The second column is made with its view
//! (`crate::plugin::ensure_second_view`), so a session that never uses it
//! makes none of it.

use std::cell::Cell;

use block2::RcBlock;
use codepp_core::session::WHOLE_SPLIT;
use codepp_editor::EditorHandle;
use codepp_shell::{Pane, Shell};
use objc2::rc::Retained;
use objc2::{define_class, msg_send, MainThreadOnly};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSColor, NSCursor, NSEvent, NSRectFill, NSResponder, NSView,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSDefaultRunLoopMode, NSObjectProtocol, NSPoint, NSRect, NSRunLoop,
    NSSize, NSString,
};

use crate::state::{state_is_free, with_state, CocoaUi, CocoaUiState};
use crate::tabs::{TabStrip, TAB_STRIP_HEIGHT};

/// The narrowest the splitter makes a view, while the cell has room for
/// two that wide.
const MIN_VIEW_WIDTH: f64 = 60.0;
/// The gap between the two views, which is the splitter.
const SPLITTER_WIDTH: f64 = 6.0;

thread_local! {
    /// The main view's share of the width while both views are shown. Half,
    /// as in Notepad++, until the user drags the splitter. A thread-local
    /// rather than a field of [`Columns`], which is cloned at every split.
    static SHARE: Cell<f64> = const { Cell::new(0.5) };
}

/// Share the width out as `main_share` says, out of [`WHOLE_SPLIT`]: what
/// the session had it as, if the user had moved the splitter.
pub(crate) fn split_as(main_share: Option<u32>) {
    if let Some(share) = main_share {
        SHARE.with(|c| c.set(f64::from(share) / f64::from(WHOLE_SPLIT)));
    }
}

/// `share` as the session keeps it.
fn kept_share(share: f64) -> u32 {
    // In 0..=WHOLE_SPLIT, so neither cast loses anything.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let share = (share.clamp(0.0, 1.0) * f64::from(WHOLE_SPLIT)).round() as u32;
    share
}

/// One view's place in the cell: its tab strip over its Scintilla, in a
/// view of their own.
#[derive(Clone)]
pub struct Column {
    /// Holds the other two. Hidden while its view has no tab.
    pub view: Retained<NSView>,
    /// The view's tabs. Purely a selector: the Scintilla is its sibling,
    /// not its child. See [`crate::tabs`].
    pub strip: TabStrip,
    /// The `ScintillaView`.
    sci: Retained<NSView>,
}

impl Column {
    /// `strip` over `sci`, in `frame`.
    pub fn new(
        strip: TabStrip,
        sci: &Retained<NSView>,
        frame: NSRect,
        mtm: MainThreadMarker,
    ) -> Self {
        let view = NSView::initWithFrame(NSView::alloc(mtm), frame);
        view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        sci.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        // The strip stays at the top as the column grows, with the flexible
        // gap below it.
        strip.container.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMinYMargin,
        );
        let column = Self {
            view,
            strip,
            sci: sci.clone(),
        };
        column.place(frame);
        column.view.addSubview(&column.sci);
        column.view.addSubview(&column.strip.container);
        column
    }

    /// Give the column `frame`, and its two views their parts of it.
    fn place(&self, frame: NSRect) {
        self.view.setFrame(frame);
        let size = frame.size;
        let tabs_h = self.tabs_height();
        let editor_h = (size.height - tabs_h).max(0.0);
        self.sci.setFrame(NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(size.width, editor_h),
        ));
        self.strip.container.setFrame(NSRect::new(
            NSPoint::new(0.0, editor_h),
            NSSize::new(size.width, tabs_h),
        ));
    }

    /// The height the tab strip takes: none while the tab bars are hidden.
    fn tabs_height(&self) -> f64 {
        if self.strip.is_hidden() {
            0.0
        } else {
            TAB_STRIP_HEIGHT
        }
    }
}

/// The editor cell's two columns. Cloned at every split, like the rest of
/// the chrome: a refcount bump per view.
#[derive(Clone)]
pub struct Columns {
    /// The main view's.
    pub main: Column,
    /// The second view's and the splitter before it, once they are made.
    second: Option<(Column, Retained<ViewSplitter>)>,
}

impl Columns {
    /// The main view's column alone.
    pub fn new(main: Column) -> Self {
        Self { main, second: None }
    }

    /// `pane`'s column, or `None` for a second view not made yet.
    pub fn of(&self, pane: Pane) -> Option<&Column> {
        match pane {
            Pane::Main => Some(&self.main),
            Pane::Second => self.second.as_ref().map(|(column, _)| column),
        }
    }

    /// Put the second view's column into `cell`, hidden until it has a tab.
    /// Returns its tab strip, whose bar is hidden if the main one's is.
    pub fn add_second(&mut self, cell: &NSView, sci: &Retained<NSView>, mtm: MainThreadMarker) {
        let strip = TabStrip::new(Pane::Second, self.main.view.frame().size.width, mtm);
        strip.set_hidden(self.main.strip.is_hidden());
        // Any size but none: subviews cannot be laid out again from a view
        // once squeezed to nothing.
        let column = Column::new(strip, sci, self.main.view.frame(), mtm);
        column.view.setHidden(true);
        let splitter = ViewSplitter::new(mtm);
        splitter.setHidden(true);
        cell.addSubview(&column.view);
        cell.addSubview(&splitter);
        self.second = Some((column, splitter));
    }

    /// Whether the tab bars are hidden (`NPPM_HIDETABBAR`), which they are
    /// together. A view without a tab is hidden with its column instead.
    pub fn tabbar_hidden(&self) -> bool {
        self.main.strip.is_hidden()
    }

    /// Hide or show both tab bars.
    pub fn set_tabbar_hidden(&self, hidden: bool) {
        for column in Pane::BOTH.into_iter().filter_map(|pane| self.of(pane)) {
            column.strip.set_hidden(hidden);
        }
    }

    /// The height a tab strip takes in the cell.
    pub fn tabs_height(&self) -> f64 {
        self.main.tabs_height()
    }

    /// Lay the shown columns out in `area`. A hidden one keeps its frame,
    /// which nobody sees.
    pub fn layout(&self, area: NSRect) {
        let Some((second, splitter)) = &self.second else {
            self.main.place(area);
            return;
        };
        let NSRect { origin, size } = area;
        match (self.main.view.isHidden(), second.view.isHidden()) {
            (_, true) => self.main.place(area),
            (true, false) => second.place(area),
            (false, false) => {
                let (left, right) = split_widths(size.width, SHARE.with(Cell::get));
                let part = |x: f64, width: f64| {
                    NSRect::new(
                        NSPoint::new(origin.x + x, origin.y),
                        NSSize::new(width, size.height),
                    )
                };
                self.main.place(part(0.0, left));
                splitter.setFrame(part(left, SPLITTER_WIDTH));
                second.place(part(left + SPLITTER_WIDTH, right));
            }
        }
    }

    /// Show the columns of the views `shown` says have tabs, the one to
    /// show first, so the cell is never without an editor. Returns whether
    /// anything changed.
    fn show(&self, shown: [bool; 2]) -> bool {
        let mut changed = false;
        for showing in [true, false] {
            for (pane, show) in Pane::BOTH.into_iter().zip(shown) {
                let Some(column) = self.of(pane).filter(|_| show == showing) else {
                    continue;
                };
                if column.view.isHidden() == show {
                    column.view.setHidden(!show);
                    changed = true;
                }
            }
        }
        if let Some((_, splitter)) = &self.second {
            splitter.setHidden(shown != [true; 2]);
        }
        changed
    }

    /// Whether `responder` is in the editor cell's columns: an editor, or a
    /// tab strip's control.
    fn hold(&self, responder: &NSResponder) -> bool {
        Pane::BOTH.into_iter().any(|pane| {
            self.of(pane).is_some_and(|column| {
                responder
                    .downcast_ref::<NSView>()
                    .is_some_and(|view| view.isDescendantOf(&column.view))
            })
        })
    }
}

/// The widths of the two views in `width`, the main one's a `share` of it:
/// whole points, and neither under [`MIN_VIEW_WIDTH`] while there is room.
fn split_widths(width: f64, share: f64) -> (f64, f64) {
    let room = (width - SPLITTER_WIDTH).max(0.0);
    let least = MIN_VIEW_WIDTH.min((room / 2.0).floor());
    let left = (room * share).round().clamp(least, room - least);
    (left, room - left)
}

/// The share of the width that puts the splitter's middle at `x` in a cell
/// `width` wide.
fn share_at(x: f64, width: f64) -> f64 {
    let room = (width - SPLITTER_WIDTH).max(1.0);
    let (left, _) = split_widths(width, (x - SPLITTER_WIDTH / 2.0) / room);
    left / room
}

define_class!(
    // SAFETY: an `NSView` subclass that overrides only drawing, cursor
    // rects and mouse tracking. Main-thread-only because every callback
    // arrives there.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "CodeppViewSplitter"]
    /// The splitter between the two views. Made once and never rebuilt, so
    /// the mouse tracking needs no loop of its own: AppKit sends the drag
    /// to the view that took the press, as for the results dock's divider.
    pub struct ViewSplitter;

    unsafe impl NSObjectProtocol for ViewSplitter {}

    impl ViewSplitter {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            crate::at_callback_boundary("panes:splitter:drawRect", (), || {
                NSColor::separatorColor().setFill();
                NSRectFill(self.bounds());
            });
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            crate::at_callback_boundary("panes:splitter:resetCursorRects", (), || {
                // Deprecated in favour of a macOS 15 one; Code++ has no such
                // deployment floor. As the dock's splitters.
                #[allow(deprecated)]
                let cursor = NSCursor::resizeLeftRightCursor();
                self.addCursorRect_cursor(self.bounds(), &cursor);
            });
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _event: &NSEvent) {
            crate::at_callback_boundary("panes:splitter:mouseDown", (), || {});
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            crate::at_callback_boundary("panes:splitter:mouseDragged", (), || {
                drag_splitter_to(event.locationInWindow());
            });
        }
    }
);

impl ViewSplitter {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm);
        // SAFETY: `initWithFrame:` is `NSView`'s designated initialiser and
        // this subclass adds no ivars.
        unsafe { msg_send![this, initWithFrame: NSRect::ZERO] }
    }
}

/// Put the splitter under the mouse at `at`, in window coordinates.
fn drag_splitter_to(at: NSPoint) {
    let share = with_state(|st| {
        let x = st.editor_cell.convertPoint_fromView(at, None).x;
        share_at(x, st.editor_cell.bounds().size.width)
    });
    if let Some(share) = share {
        SHARE.with(|c| c.set(share));
        with_state(|st| st.shell.set_view_split(kept_share(share)));
        // The strips lay their tabs out by their own width.
        crate::relayout_chrome_bands();
        crate::refresh_tab_chrome();
    }
}

impl CocoaUiState {
    /// The editor of the view in front, the one every command acts on.
    pub fn editor(&self) -> EditorHandle {
        self.view(self.shell.front_pane())
            .unwrap_or(self.main_editor)
    }

    /// The other view than `pane`'s, if both are shown.
    pub(crate) fn shown_beside(&self, pane: Pane) -> Option<EditorHandle> {
        self.shell
            .both_panes_shown()
            .then(|| self.view(pane.other()))
            .flatten()
    }

    /// `pane`'s editor, or `None` for a second view not made yet.
    pub fn view(&self, pane: Pane) -> Option<EditorHandle> {
        match pane {
            Pane::Main => Some(self.main_editor),
            Pane::Second => self.second_view.as_ref().map(|view| view.editor),
        }
    }

    /// `pane`'s `ScintillaView` with its editor and its horizontal floor's
    /// memory, or `None` for a second view not made yet.
    pub fn sci_view_of(&self, pane: Pane) -> Option<(&NSView, EditorHandle, &crate::ScrollFloor)> {
        match pane {
            Pane::Main => Some((&self.sci_view, self.main_editor, &self.scroll_floor)),
            Pane::Second => self
                .second_view
                .as_ref()
                .map(|view| (&*view.second_sci_view, view.editor, &view.scroll_floor)),
        }
    }
}

/// Show the views the shell has tabs in, each in its place. Returns the
/// editor to give the keyboard to ([`give_keyboard`]): the one in front, if
/// the front has moved and the other view or a tab strip has it. Cheap
/// while neither changed, so it is called after anything that may have
/// moved a tab or the front.
///
/// Called with no borrow of the state held: hiding a view that has the
/// keyboard takes it away on the spot, and that notifies.
pub(crate) fn sync_views() -> Option<EditorHandle> {
    let (columns, shown, editor, refocus) = with_state(|st| {
        let shown = Pane::BOTH.map(|pane| st.shell.pane_is_shown(pane));
        let front = st.shell.front_pane();
        let moved = std::mem::replace(&mut st.keyboard_pane, front) != front;
        // Not out of a plugin's docked panel in this window.
        let was_here = st.window.firstResponder().is_none_or(|responder| {
            responder.downcast_ref::<NSView>().is_none() || st.columns.hold(&responder)
        });
        (st.columns.clone(), shown, st.editor(), moved && was_here)
    })?;
    if columns.show(shown) {
        crate::relayout_chrome_bands();
    }
    refocus.then_some(editor)
}

/// Give the keyboard to the editor [`sync_views`] named. Through Scintilla,
/// for the reason [`crate::focus_editor`] gives, and with no borrow held.
pub(crate) fn give_keyboard(editor: Option<EditorHandle>) {
    if let Some(editor) = editor {
        editor.send(codepp_scintilla_sys::SCI_GRABFOCUS, 0, 0);
    }
}

/// `pane`'s editor has taken the keyboard (`SCN_FOCUSIN`). If its tab is not
/// the one in front, that view comes to the front, as in Notepad++: at once
/// where the host may act, and otherwise once the run loop is back in its
/// default mode.
pub(crate) fn view_focused(pane: Pane) {
    if state_is_free() && !crate::drains_are_held() {
        go_to_focused(pane);
        return;
    }
    // Either may hold it up: the state is borrowed by what moved the focus,
    // or a nested loop runs.
    later("panes:view_focused", move || {
        if !crate::drains_are_held() && has_keyboard(pane) {
            go_to_focused(pane);
        }
    });
}

/// Whether the main window gives its keys to `pane`'s editor.
fn has_keyboard(pane: Pane) -> bool {
    with_state(|st| {
        let (Some(responder), Some((sci, _, _))) =
            (st.window.firstResponder(), st.sci_view_of(pane))
        else {
            return false;
        };
        responder
            .downcast_ref::<NSView>()
            .is_some_and(|view| view.isDescendantOf(sci))
    })
    .unwrap_or(false)
}

/// Whether the keyboard is in the editor view in front.
pub(crate) fn editor_has_keyboard() -> bool {
    let key = with_state(|st| st.window.isKeyWindow().then(|| st.shell.front_pane()));
    key.flatten().is_some_and(has_keyboard)
}

/// Go to `pane`, which the user has clicked into. Delivered once AppKit is
/// done with the click.
fn go_to_focused(pane: Pane) {
    // It has the keyboard already, so `sync_views` is not to grab it again
    // from inside AppKit's own change of it.
    let before = with_state(|st| std::mem::replace(&mut st.keyboard_pane, pane));
    if go_to_pane(pane) {
        later("panes:deliver", crate::deliver_queued);
    } else if let Some(before) = before {
        with_state(|st| st.keyboard_pane = before);
    }
}

/// Run `f` once the main run loop is back in its default mode: not inside a
/// modal, a menu's tracking or a drag.
fn later(entry: &'static str, f: impl Fn() + 'static) {
    let block = RcBlock::new(move || crate::at_callback_boundary(entry, (), &f));
    // SAFETY: an extern static AppKit initialises before any code of ours
    // runs, read on the main thread.
    let default_mode: &NSString = unsafe { NSDefaultRunLoopMode };
    let modes = NSArray::from_slice(&[default_mode]);
    // SAFETY: queued on the main run loop from the main thread, so the block
    // runs there.
    unsafe { NSRunLoop::mainRunLoop().performInModes_block(&modes, &block) };
}

/// Bring `pane` to the front, with the tab it shows. Returns whether the
/// front moved. Delivers nothing: the caller does, once it is done.
pub(crate) fn go_to_pane(pane: Pane) -> bool {
    crate::capture_active_dirty();
    let moved = with_state(|st| {
        let (shell, mut ui) = st.split();
        shell.go_to_pane(&mut ui, pane)
    })
    .unwrap_or(false);
    if moved {
        crate::refresh_tab_chrome();
    }
    moved
}

/// Whether View → Focus on Another View has a view to go to.
pub(crate) fn can_focus_other_view() -> bool {
    with_state(|st| st.shell.other_pane_to_focus().is_some()).unwrap_or(false)
}

/// View → Focus on Another View.
pub(crate) fn focus_other_view() {
    let other = with_state(|st| st.shell.other_pane_to_focus()).flatten();
    if other.is_some_and(go_to_pane) {
        crate::drain_shell();
    }
}

/// Move the tab in front to the other view (`Shell::move_to_other_pane`),
/// making that view first if need be, and tell the plugins.
pub(crate) fn move_to_other_view() {
    put_in_other_view(Shell::can_move_to_other_pane, |shell, ui| {
        shell.move_to_other_pane(ui)
    });
}

/// Show the tab in front in the other view too
/// (`Shell::clone_to_other_pane`), making that view first if need be, and
/// tell the plugins.
pub(crate) fn clone_to_other_view() {
    put_in_other_view(Shell::can_clone_to_other_pane, |shell, ui| {
        shell.clone_to_other_pane(ui)
    });
}

/// Leave the tab in front in this view alone, before it is closed for good.
pub(crate) fn leave_one_view() {
    let _plumbing = codepp_editor::HostPlumbing::enter();
    with_state(|st| {
        let (shell, mut ui) = st.split();
        if let Some(idx) = shell.active_tab {
            shell.leave_one_view(&mut ui, idx);
        }
    });
    // The close that follows may not happen: the strips show what is.
    crate::refresh_tab_chrome();
}

/// `put` the tab in front in the other view, if it `can` go there.
fn put_in_other_view(can: fn(&Shell) -> bool, put: fn(&mut Shell, &mut CocoaUi) -> bool) {
    // Not from inside a notification of a document's own: this takes
    // documents on and off the views.
    if codepp_plugin_host::sci_relay::document_is_notifying() {
        return;
    }
    crate::capture_active_dirty();
    let can = with_state(|st| can(&st.shell)).unwrap_or(false);
    if !can || crate::plugin::ensure_second_view().is_null() {
        return;
    }
    // The host's own work: no plugin hears of what the documents going on
    // and off the views notify.
    let plumbing = codepp_editor::HostPlumbing::enter();
    let moved = with_state(|st| {
        let (shell, mut ui) = st.split();
        put(shell, &mut ui)
    })
    .unwrap_or(false);
    drop(plumbing);
    if moved {
        crate::refresh_tab_chrome();
        crate::drain_shell();
    }
}

#[cfg(test)]
mod tests {
    use super::{kept_share, share_at, split_as, split_widths};
    use super::{MIN_VIEW_WIDTH, SHARE, SPLITTER_WIDTH};

    fn points(have: (f64, f64), want: (f64, f64)) {
        assert!(
            (have.0 - want.0).abs() < 0.01 && (have.1 - want.1).abs() < 0.01,
            "{have:?} is not {want:?}"
        );
    }

    #[test]
    fn the_views_share_the_width_beside_the_splitter() {
        points(split_widths(1006.0, 0.5), (500.0, 500.0));
        points(split_widths(1006.0, 0.25), (250.0, 750.0));
        // Whole points, with nothing left over.
        let (left, right) = split_widths(1001.0, 0.5);
        points((left.fract(), left + right), (0.0, 1001.0 - SPLITTER_WIDTH));
    }

    #[test]
    fn neither_view_is_squeezed_below_the_least_while_there_is_room() {
        points(split_widths(1006.0, 0.0), (MIN_VIEW_WIDTH, 940.0));
        points(split_widths(1006.0, 1.0), (940.0, MIN_VIEW_WIDTH));
        // No room for two of the least: half each, and never below nothing.
        points(split_widths(86.0, 0.9), (40.0, 40.0));
        points(split_widths(3.0, 0.5), (0.0, 0.0));
    }

    /// What the session keeps of the splitter's place puts it back there.
    #[test]
    fn the_session_keeps_the_splitter() {
        split_as(None);
        points((SHARE.get(), 0.0), (0.5, 0.0));
        for x in [200.0, 503.0, 800.0] {
            let share = share_at(x, 1006.0);
            split_as(Some(kept_share(share)));
            let (was, is) = (
                split_widths(1006.0, share),
                split_widths(1006.0, SHARE.get()),
            );
            assert!((was.0 - is.0).abs() < 1.01, "{x}: {was:?}, {is:?}");
        }
    }

    #[test]
    fn the_splitter_follows_the_mouse() {
        for x in [200.0, 503.0, 800.0] {
            let (left, _) = split_widths(1006.0, share_at(x, 1006.0));
            assert!((left + SPLITTER_WIDTH / 2.0 - x).abs() < 0.51, "{x}");
        }
        // Dragged past an edge, it stops where the view is its narrowest, and
        // the share says so, for a window made wider afterwards.
        points(split_widths(1006.0, share_at(-50.0, 1006.0)), (60.0, 940.0));
        assert!((share_at(-50.0, 1006.0) - 0.06).abs() < 0.001);
    }
}
