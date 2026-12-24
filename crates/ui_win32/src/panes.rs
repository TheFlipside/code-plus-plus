//! The two editor views on screen, on Win32.
//!
//! The shell knows which tab is in which view and which view is in front
//! (`codepp_shell::panes`). This module is the windows: a tab strip over
//! each view, the splitter between the two, where each goes in the editor
//! cell, and which has the keyboard. The second view's windows are made
//! with the view itself ([`ensure_second_view`]),
//! so a session that never uses it makes none of them.

use std::sync::atomic::Ordering;

use codepp_editor::EditorHandle;
use codepp_shell::{Pane, Shell};
use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::InvalidateRect;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{TCM_SETPADDING, TCS_OWNERDRAWFIXED, WC_TABCONTROL};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, ReleaseCapture, SetCapture, SetFocus};
use windows::Win32::UI::Shell::SetWindowSubclass;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetParent, GetWindowRect,
    KillTimer, LoadCursorW, MoveWindow, PostMessageW, RegisterClassExW, SendMessageW, SetCursor,
    SetTimer, ShowWindow, CS_HREDRAW, CS_VREDRAW, IDC_SIZEWE, SW_HIDE, SW_SHOWNA, WINDOW_EX_STYLE,
    WM_APP, WM_CAPTURECHANGED, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_SETCURSOR, WNDCLASSEXW, WS_CHILD,
};

use crate::{
    dark_chrome, dialog_bg_brush, document_is_notifying, ensure_second_view,
    fire_queued_notifications, invalidate_cell, makelong, refresh_tab_chrome, relayout_now,
    sci_relay, state_from_hwnd, style_bits, sync_docmap_to_active_tab, tab_subclass_proc, toolbar,
    NppmDispatchUnderWay, PluginCallGuard, SelectMarkMode, Win32Ui, WindowState, EDITOR_BORDER_PX,
    PLUGIN_CALL_ACTIVE, TAB_SUBCLASS_ID, TAB_TEXT_PADDING_X_PX, TAB_TEXT_PADDING_Y_PX,
};

/// The window between the two views.
const VIEW_SPLITTER_CLASS: PCWSTR = w!("CodePlusPlusViewSplitter");
/// Its width.
const VIEW_SPLITTER_PX: i32 = 6;
/// The narrowest the splitter makes a view.
const MIN_VIEW_PX: i32 = 60;
/// The share of the editor cell the main view has, in ten-thousandths, until
/// the user drags the splitter: half, as in Notepad++.
pub(crate) const DEFAULT_VIEW_SPLIT: i32 = 5000;

/// The keyboard came to a view whose tab is not in front, at a moment the
/// host could not act on it. `wParam` is the view, as plugins number it.
pub(crate) const WM_APP_VIEW_FOCUSED: u32 = WM_APP + 7;

/// The timer that asks again after [`WM_APP_VIEW_FOCUSED`] came at a time
/// the host may not act: the letters "CPVF", so that a plugin's own timer on
/// the same window is unlikely to share it.
pub(crate) const VIEW_FOCUS_TIMER_ID: usize = 0x4350_5646;

/// How long until then.
const VIEW_FOCUS_RETRY_MS: u32 = 100;

/// One view's tab strip.
#[derive(Debug, Default)]
pub(crate) struct TabStrip {
    /// The tab control; null for the second view until it is made.
    pub(crate) hwnd: HWND,
    /// How many tab items the control holds. Compared with how many tabs
    /// the view has, so a new tab gets an item without the strip being
    /// rebuilt.
    pub(crate) synced_tab_count: usize,
    /// The place in this strip of the tab the cursor is over, or `None`.
    /// Decides whether [`paint_tab_item`](crate::paint_tab_item) draws an
    /// inactive tab's close X.
    pub(crate) hover_idx: Option<usize>,
    /// The cursor is over that tab's close X.
    pub(crate) hover_close_x: bool,
    /// The cursor is over that tab's pin.
    pub(crate) hover_pin: bool,
    /// `TrackMouseEvent(TME_LEAVE)` is armed for the strip, which Win32
    /// wants once per hover.
    pub(crate) mouse_tracking: bool,
}

impl TabStrip {
    /// Forget what the cursor was over, and return the tab it was on.
    pub(crate) fn clear_hover(&mut self) -> Option<usize> {
        self.hover_close_x = false;
        self.hover_pin = false;
        self.mouse_tracking = false;
        self.hover_idx.take()
    }
}

fn index(pane: Pane) -> usize {
    match pane {
        Pane::Main => 0,
        Pane::Second => 1,
    }
}

impl WindowState {
    /// The editor of the view in front, the one every command acts on.
    pub(crate) fn editor(&self) -> EditorHandle {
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
    pub(crate) fn view(&self, pane: Pane) -> Option<EditorHandle> {
        match pane {
            Pane::Main => Some(self.main_editor),
            Pane::Second => self.second_view,
        }
    }

    /// The window of the view in front.
    pub(crate) fn editor_hwnd(&self) -> HWND {
        HWND(self.editor().hwnd())
    }

    /// The view whose editor window `hwnd` is. Not for null, and not for a
    /// Scintilla control a plugin made in this window.
    pub(crate) fn pane_of_view(&self, hwnd: HWND) -> Option<Pane> {
        Pane::BOTH.into_iter().find(|&pane| {
            !hwnd.is_invalid() && self.view(pane).is_some_and(|view| view.hwnd() == hwnd.0)
        })
    }

    pub(crate) fn strip(&self, pane: Pane) -> &TabStrip {
        &self.strips[index(pane)]
    }

    pub(crate) fn strip_mut(&mut self, pane: Pane) -> &mut TabStrip {
        &mut self.strips[index(pane)]
    }

    /// The view whose tab strip `hwnd` is.
    pub(crate) fn pane_of_strip(&self, hwnd: HWND) -> Option<Pane> {
        Pane::BOTH
            .into_iter()
            .find(|&pane| !hwnd.is_invalid() && self.strip(pane).hwnd == hwnd)
    }

    /// The tab at `place` in the strip `hwnd`, as an index of
    /// `Shell::tabs`.
    pub(crate) fn tab_at(&self, hwnd: HWND, place: usize) -> Option<usize> {
        let strip = self.shell.strip(self.pane_of_strip(hwnd)?);
        strip.get(place).copied()
    }

    /// The id of the tab at `place` in the strip `hwnd`.
    pub(crate) fn tab_id_at(&self, hwnd: HWND, place: usize) -> Option<i32> {
        self.tab_at(hwnd, place).map(|i| self.shell.tabs[i].id)
    }

    /// Draw the tab at `idx` again, in each strip it is in.
    pub(crate) fn invalidate_tab(&self, idx: usize) {
        for pane in Pane::BOTH {
            if let Some(place) = self.shell.place_in(pane, idx) {
                // SAFETY: the window's own tab control, on the UI thread.
                unsafe { invalidate_cell(self.strip(pane).hwnd, place) };
            }
        }
    }

    /// Draw both strips again.
    pub(crate) fn invalidate_strips(&self) {
        for strip in &self.strips {
            if !strip.hwnd.is_invalid() {
                // SAFETY: as above.
                let _ = unsafe { InvalidateRect(Some(strip.hwnd), None, false) };
            }
        }
    }

    /// Whether each view is shown.
    pub(crate) fn shown_panes(&self) -> [bool; 2] {
        Pane::BOTH.map(|pane| self.shell.pane_is_shown(pane))
    }
}

/// Make a tab strip, a child of the main window: the main view's at
/// startup, the second view's as it is made.
///
/// `TCS_OWNERDRAWFIXED` has the parent asked to draw each tab
/// (`WM_DRAWITEM`), which is the one way Windows 10 and 11 reliably show an
/// icon and a hover state of our own in a themed tab control: the theme
/// takes `NM_CUSTOMDRAW` for itself.
///
/// # Safety
///
/// `main_hwnd` is the main window, on the UI thread.
pub(crate) unsafe fn create_tab_strip(main_hwnd: HWND) -> Result<HWND> {
    // SAFETY: the caller's contract; every pointer is a constant.
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let strip = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            WC_TABCONTROL,
            PCWSTR::null(),
            WS_CHILD | style_bits(TCS_OWNERDRAWFIXED as i32),
            0,
            0,
            0,
            0,
            Some(main_hwnd),
            None,
            Some(instance.into()),
            None,
        )?;
        // Room on either side of the text for the save icon and the close
        // X, and a little height so the icon does not touch the borders.
        SendMessageW(
            strip,
            TCM_SETPADDING,
            Some(WPARAM(0)),
            Some(LPARAM(
                makelong(TAB_TEXT_PADDING_X_PX, TAB_TEXT_PADDING_Y_PX) as isize,
            )),
        );
        // Dragging, hovering, closing and pinning. It removes itself on
        // `WM_NCDESTROY`. If it cannot be installed, which takes running
        // out of memory, those do not work and the strip still does.
        let _ = SetWindowSubclass(strip, Some(tab_subclass_proc), TAB_SUBCLASS_ID, 0);
        Ok(strip)
    }
}

/// Make the second view's tab strip and the splitter, both hidden.
///
/// # Safety
///
/// As for [`create_tab_strip`].
pub(crate) unsafe fn create_second_chrome(main_hwnd: HWND) -> Result<(HWND, HWND)> {
    // SAFETY: the caller's contract; the class is registered first, once,
    // and the strings are constants.
    unsafe {
        register_splitter_class()?;
        let instance = GetModuleHandleW(None)?;
        let strip = create_tab_strip(main_hwnd)?;
        let made = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            VIEW_SPLITTER_CLASS,
            PCWSTR::null(),
            WS_CHILD,
            0,
            0,
            0,
            0,
            Some(main_hwnd),
            None,
            Some(instance.into()),
            None,
        );
        if made.is_err() {
            let _ = DestroyWindow(strip);
        }
        Ok((strip, made?))
    }
}

unsafe fn register_splitter_class() -> Result<()> {
    // SAFETY: the class holds this module's procedure and constants.
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(view_splitter_wnd_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_SIZEWE).unwrap_or_default(),
            hbrBackground: dialog_bg_brush(),
            lpszClassName: VIEW_SPLITTER_CLASS,
            ..Default::default()
        };
        // Zero for a class registered before, by a first attempt that
        // failed later on: the window creation tells.
        let _ = RegisterClassExW(&raw const class);
    }
    Ok(())
}

/// Where a view's column of the editor cell starts and how wide it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Column {
    pub(crate) x: i32,
    pub(crate) w: i32,
}

/// The two views' columns in an editor cell `w` wide, and the splitter's
/// place when both are shown. A view alone has the whole cell; a hidden one
/// has none.
pub(crate) fn columns(w: i32, shown: [bool; 2], split: i32) -> ([Column; 2], Option<i32>) {
    let w = w.max(0);
    let whole = Column { x: 0, w };
    match shown {
        [true, true] => {
            let room = (w - VIEW_SPLITTER_PX).max(0);
            let left = split_at(room, i64::from(room) * i64::from(split) / 10_000);
            let right = Column {
                x: left + VIEW_SPLITTER_PX,
                w: room - left,
            };
            ([Column { x: 0, w: left }, right], Some(left))
        }
        [false, true] => ([Column::default(), whole], None),
        _ => ([whole, Column::default()], None),
    }
}

/// The main view's width in `room`, as near `wanted` as leaves both views
/// [`MIN_VIEW_PX`], or half of a room too narrow for that.
fn split_at(room: i32, wanted: i64) -> i32 {
    let wanted = i32::try_from(wanted).unwrap_or(0);
    if room < 2 * MIN_VIEW_PX {
        return room / 2;
    }
    wanted.clamp(MIN_VIEW_PX, room - MIN_VIEW_PX)
}

/// The windows [`Self::place`] lays out.
#[derive(Clone, Copy)]
pub(crate) struct ViewWindows {
    strips: [HWND; 2],
    views: [HWND; 2],
    splitter: HWND,
    shown: [bool; 2],
    split: i32,
    /// `NPPM_HIDETABBAR`: no strip for either view.
    strips_hidden: bool,
}

impl ViewWindows {
    /// The windows as `state` has them.
    pub(crate) fn of(state: &WindowState) -> Self {
        Self {
            strips: Pane::BOTH.map(|pane| state.strip(pane).hwnd),
            views: Pane::BOTH
                .map(|pane| HWND(state.view(pane).map_or(std::ptr::null_mut(), |v| v.hwnd()))),
            splitter: state.view_splitter_hwnd,
            shown: state.shown_panes(),
            split: view_split(&state.shell),
            strips_hidden: state.tabbar_hidden,
        }
    }

    /// How high a tab strip is, given `height` for a shown one.
    pub(crate) fn strip_height(&self, height: i32) -> i32 {
        if self.strips_hidden {
            0
        } else {
            height
        }
    }

    /// Show the windows that are to be seen and hide the rest.
    ///
    /// # Safety
    ///
    /// On the UI thread, with no borrow of the window's state held.
    pub(crate) unsafe fn show(&self) {
        let visible = |hwnd: HWND, on: bool| {
            if !hwnd.is_invalid() {
                // SAFETY: the window's own children. `SW_SHOWNA` gives no
                // window the focus.
                let _ = unsafe { ShowWindow(hwnd, if on { SW_SHOWNA } else { SW_HIDE }) };
            }
        };
        for (i, &shown) in self.shown.iter().enumerate() {
            visible(self.views[i], shown);
            visible(self.strips[i], shown && !self.strips_hidden);
        }
        visible(self.splitter, self.shown == [true, true]);
    }

    /// Lay the views out in the editor cell, which is `cell_w` wide and
    /// starts at `(x, y)`: each view's strip, `strip_h` high
    /// ([`Self::strip_height`]), over its editor, in `h` pixels together.
    /// `open_below` is set where another window, the Find-in-Files dock's
    /// splitter, stands flush below the editors and is their border there.
    ///
    /// # Safety
    ///
    /// As for [`Self::show`].
    pub(crate) unsafe fn place(
        &self,
        (x, y): (i32, i32),
        cell_w: i32,
        h: i32,
        strip_h: i32,
        open_below: bool,
    ) {
        let move_to = |hwnd: HWND, x: i32, y: i32, w: i32, h: i32| {
            if !hwnd.is_invalid() {
                // SAFETY: the window's own children.
                let _ = unsafe { MoveWindow(hwnd, x, y, w.max(0), h.max(0), true) };
            }
        };
        let (cols, splitter) = columns(cell_w, self.shown, self.split);
        // The strips `EDITOR_BORDER_PX` wide left free around each editor
        // show the border the main window paints.
        let edges = if open_below { 1 } else { 2 };
        for (i, col) in cols.iter().enumerate() {
            if !self.shown[i] {
                continue;
            }
            move_to(self.strips[i], x + col.x, y, col.w, strip_h);
            move_to(
                self.views[i],
                x + col.x + EDITOR_BORDER_PX,
                y + strip_h + EDITOR_BORDER_PX,
                col.w - 2 * EDITOR_BORDER_PX,
                h - strip_h - edges * EDITOR_BORDER_PX,
            );
        }
        if let Some(at) = splitter {
            move_to(self.splitter, x + at, y, VIEW_SPLITTER_PX, h);
        }
    }
}

/// Show the views the shell has tabs in, and give the keyboard to the one
/// in front, if it was in the other or in a tab strip. Does nothing while
/// neither changed, so it is called after anything that may have moved a
/// tab or the front.
///
/// # Safety
///
/// On the UI thread; `hwnd` is the main window, and no borrow of its state
/// is held.
pub(crate) unsafe fn sync_views(hwnd: HWND) {
    // SAFETY: the caller's contract; each borrow ends with its statement.
    unsafe {
        let Some((relayout, refocus)) = state_from_hwnd(hwnd).map(|state| {
            let shown = state.shown_panes();
            let front = state.shell.front_pane();
            let changed = (shown != state.laid_out_panes, front != state.focused_pane);
            state.laid_out_panes = shown;
            state.focused_pane = front;
            changed
        }) else {
            return;
        };
        if !relayout && !refocus {
            return;
        }
        let focus = GetFocus();
        if relayout {
            relayout_now(hwnd);
        }
        let Some((front, was_here)) = state_from_hwnd(hwnd).map(|state| {
            state.invalidate_strips();
            let was_here = state.pane_of_view(focus).is_some()
                || state.pane_of_strip(focus).is_some()
                || focus == hwnd;
            (state.editor_hwnd(), was_here)
        }) else {
            return;
        };
        // Not out of a dialog or a plugin's window.
        if was_here && focus != front {
            let _ = SetFocus(Some(front));
        }
    }
}

/// The editor window `view` has taken the keyboard (`SCN_FOCUSIN`). If it
/// is the one whose tab is not in front, that view comes to the front, as
/// in Notepad++: at once where the host may act, so that a plugin that set
/// the focus finds it done, and otherwise from a message posted to the
/// window.
///
/// # Safety
///
/// As for [`sync_views`].
pub(crate) unsafe fn view_focused(hwnd: HWND, view: HWND) {
    // SAFETY: the caller's contract; the borrow ends with the statement.
    let Some(pane) = (unsafe { state_from_hwnd(hwnd) }).and_then(|state| {
        state
            .pane_of_view(view)
            .filter(|&pane| pane != state.shell.front_pane() && state.shell.pane_is_shown(pane))
    }) else {
        return;
    };
    if host_may_act() && !crate::quitting() {
        // SAFETY: the caller's contract.
        unsafe { go_to_pane(hwnd, pane) };
        return;
    }
    // SAFETY: posting only queues.
    let _ = unsafe { PostMessageW(Some(hwnd), WM_APP_VIEW_FOCUSED, WPARAM(0), LPARAM(0)) };
}

/// Answer [`WM_APP_VIEW_FOCUSED`], or the timer it sets: go to the view that
/// has the keyboard now, if that is not the one in front. Where the host
/// still may not act, as in a message loop a plugin runs inside a dispatch,
/// it is asked again shortly, from a timer so that such a loop does not spin.
///
/// # Safety
///
/// As for [`sync_views`].
pub(crate) unsafe fn on_view_focused(hwnd: HWND) {
    // SAFETY: the caller's contract; the borrow ends with the statement, and
    // the timer is this window's own.
    unsafe {
        let _ = KillTimer(Some(hwnd), VIEW_FOCUS_TIMER_ID);
        if crate::quitting() {
            return;
        }
        if !host_may_act() {
            let _ = SetTimer(Some(hwnd), VIEW_FOCUS_TIMER_ID, VIEW_FOCUS_RETRY_MS, None);
            return;
        }
        let focus = GetFocus();
        let pane = state_from_hwnd(hwnd).and_then(|state| state.pane_of_view(focus));
        if let Some(pane) = pane {
            go_to_pane(hwnd, pane);
        }
    }
}

/// Whether a view the keyboard came to may be brought to the front now: no
/// state borrow is live, no document is telling of itself, and no prompt
/// holds the tab in front to what it was asked about.
pub(crate) fn host_may_act() -> bool {
    sci_relay::frame_is_free()
        && !NppmDispatchUnderWay::active()
        && !document_is_notifying()
        && !crate::DrainFreeze::active()
}

/// While a view is bound, filled and lexed under the state's borrow, what it
/// notifies finds no state: each arm would otherwise take it a second time.
/// `front_moved` refreshes afterwards what those arms would have.
pub(crate) fn relexing() -> Option<PluginCallGuard> {
    (!PLUGIN_CALL_ACTIVE.load(Ordering::Acquire)).then(PluginCallGuard::enter)
}

/// Bring `pane` to the front, with the tab it shows: a click into its text,
/// and View → Focus on Another View.
///
/// # Safety
///
/// As for [`sync_views`].
pub(crate) unsafe fn go_to_pane(hwnd: HWND, pane: Pane) {
    // SAFETY: the caller's contract; the borrow ends with the block.
    let moved = unsafe { state_from_hwnd(hwnd) }.is_some_and(|state| {
        let _guard = relexing();
        let (shell, mut ui) = state.split();
        shell.go_to_pane(&mut ui, pane)
    });
    if moved {
        // SAFETY: as above.
        unsafe { front_moved(hwnd) };
    }
}

/// A tab of the strip `strip` was pressed: go to its view. Pressing the tab
/// that view already shows is no change of selection, so the strip itself
/// tells nobody.
///
/// # Safety
///
/// As for [`sync_views`].
pub(crate) unsafe fn go_to_pressed_strip(hwnd: HWND, strip: HWND) {
    // SAFETY: the caller's contract; the borrow ends with the statement.
    if let Some(pane) = unsafe { state_from_hwnd(hwnd) }.and_then(|s| s.pane_of_strip(strip)) {
        // SAFETY: as above.
        unsafe { go_to_pane(hwnd, pane) };
    }
}

/// View → Focus on Another View.
///
/// # Safety
///
/// As for [`sync_views`].
pub(crate) unsafe fn focus_other_view(hwnd: HWND) {
    // SAFETY: the caller's contract; the borrow ends with the statement.
    let other = unsafe { state_from_hwnd(hwnd) }.and_then(|s| s.shell.other_pane_to_focus());
    if let Some(pane) = other {
        // SAFETY: as above.
        unsafe { go_to_pane(hwnd, pane) };
    }
}

/// Move the tab in front to the other view (`Shell::move_to_other_pane`),
/// making that view first if need be.
///
/// # Safety
///
/// As for [`sync_views`].
pub(crate) unsafe fn move_to_other_view(hwnd: HWND) {
    // SAFETY: the caller's contract.
    unsafe {
        put_in_other_view(hwnd, Shell::can_move_to_other_pane, |shell, ui| {
            shell.move_to_other_pane(ui)
        });
    }
}

/// Show the tab in front in the other view too
/// (`Shell::clone_to_other_pane`), making that view first if need be.
///
/// # Safety
///
/// As for [`sync_views`].
pub(crate) unsafe fn clone_to_other_view(hwnd: HWND) {
    // SAFETY: the caller's contract.
    unsafe {
        put_in_other_view(hwnd, Shell::can_clone_to_other_pane, |shell, ui| {
            shell.clone_to_other_pane(ui)
        });
    }
}

/// Leave the tab in front in this view alone, before it is closed for good.
///
/// # Safety
///
/// As for [`sync_views`].
pub(crate) unsafe fn leave_one_view(hwnd: HWND) {
    let _plumbing = codepp_editor::HostPlumbing::enter();
    // SAFETY: the caller's contract; the borrow ends with the block.
    if let Some(state) = unsafe { state_from_hwnd(hwnd) } {
        let _guard = relexing();
        let (shell, mut ui) = state.split();
        if let Some(idx) = shell.active_tab {
            shell.leave_one_view(&mut ui, idx);
        }
    }
    // The close that follows may not happen: the strips show what is.
    unsafe { super::refresh_tab_chrome(hwnd) };
}

/// `put` the tab in front in the other view, if it `can` go there.
///
/// # Safety
///
/// As for [`sync_views`].
unsafe fn put_in_other_view(
    hwnd: HWND,
    can: fn(&Shell) -> bool,
    put: fn(&mut Shell, &mut Win32Ui) -> bool,
) {
    // Not from inside a notification of a document's own: this takes
    // documents on and off the views.
    if document_is_notifying() {
        return;
    }
    // SAFETY: the caller's contract; each borrow ends with its statement.
    let can = unsafe { state_from_hwnd(hwnd) }.is_some_and(|s| can(&s.shell));
    // SAFETY: as above.
    if !can || unsafe { ensure_second_view(hwnd) }.is_null() {
        return;
    }
    // The host's own work: no plugin hears of what the documents going on
    // and off the views notify.
    let plumbing = codepp_editor::HostPlumbing::enter();
    // SAFETY: as above.
    let moved = unsafe { state_from_hwnd(hwnd) }.is_some_and(|state| {
        let _guard = relexing();
        let (shell, mut ui) = state.split();
        put(shell, &mut ui)
    });
    drop(plumbing);
    if moved {
        // SAFETY: as above.
        unsafe { front_moved(hwnd) };
    }
}

/// What follows the front from one view to the other, beside what the shell
/// has done: both strips, the window's title and layout, the keyboard, the
/// toolbar and the Document Map. Then the plugins are told.
///
/// # Safety
///
/// As for [`sync_views`].
unsafe fn front_moved(hwnd: HWND) {
    // SAFETY: the caller's contract; each borrow ends with its statement.
    unsafe {
        if let Some(state) = state_from_hwnd(hwnd) {
            // Begin/End Select counts from a place in the buffer before.
            state.select_mark = SelectMarkMode::None;
            toolbar::refresh_state(state.toolbar_hwnd, &state.editor());
        }
        refresh_tab_chrome(hwnd);
        if let Some(state) = state_from_hwnd(hwnd) {
            state.invalidate_strips();
        }
        sync_docmap_to_active_tab(hwnd);
        fire_queued_notifications(hwnd);
    }
}

/// The splitter between the two views: drag to share the cell out anew.
extern "system" fn view_splitter_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: this window's own messages, on the UI thread.
        unsafe { on_splitter_message(hwnd, msg, wparam) }
    }));
    match result {
        Ok(Some(answer)) => answer,
        // SAFETY: as above.
        Ok(None) | Err(_) => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe fn on_splitter_message(hwnd: HWND, msg: u32, wparam: WPARAM) -> Option<LRESULT> {
    // SAFETY: the caller's contract; each borrow ends with its statement.
    unsafe {
        match msg {
            WM_ERASEBKGND => return Some(dark_chrome::erase(hwnd, wparam)),
            WM_SETCURSOR => {
                SetCursor(LoadCursorW(None, IDC_SIZEWE).ok());
                return Some(LRESULT(1));
            }
            WM_LBUTTONDOWN => {
                state_from_hwnd(GetParent(hwnd).ok()?)?.view_splitter_dragged = true;
                let _ = SetCapture(hwnd);
            }
            WM_MOUSEMOVE => drag_splitter(hwnd)?,
            WM_LBUTTONUP | WM_CAPTURECHANGED => {
                state_from_hwnd(GetParent(hwnd).ok()?)?.view_splitter_dragged = false;
                if msg == WM_LBUTTONUP {
                    let _ = ReleaseCapture();
                }
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

/// Put the splitter under the cursor, while it is dragged.
unsafe fn drag_splitter(hwnd: HWND) -> Option<()> {
    // SAFETY: as for `on_splitter_message`.
    unsafe {
        let main = GetParent(hwnd).ok()?;
        let windows = {
            let state = state_from_hwnd(main)?;
            if !state.view_splitter_dragged {
                return Some(());
            }
            ViewWindows::of(state)
        };
        let mut cursor = POINT::default();
        GetCursorPos(&raw mut cursor).ok()?;
        // The cell runs from the main view's left border to the second
        // one's right border, on the screen as the cursor is.
        let on_screen = |view: HWND| {
            let mut rect = RECT::default();
            GetWindowRect(view, &raw mut rect).ok().map(|()| rect)
        };
        let left = on_screen(windows.views[0])?.left - EDITOR_BORDER_PX;
        let right = on_screen(windows.views[1])?.right + EDITOR_BORDER_PX;
        let split = split_for(right - left, cursor.x - left);
        let state = state_from_hwnd(main)?;
        if view_split(&state.shell) == split {
            return Some(());
        }
        state
            .shell
            .set_view_split(u32::try_from(split).unwrap_or_default());
        let _redraw = windows
            .views
            .map(|view| crate::ScintillaRedrawGuard::enter(view));
        relayout_now(main);
        Some(())
    }
}

/// The main view's share of the editor cell ([`columns`]): where the user
/// left the splitter, in this session or an earlier one.
fn view_split(shell: &Shell) -> i32 {
    shell
        .view_split()
        .and_then(|share| i32::try_from(share).ok())
        .unwrap_or(DEFAULT_VIEW_SPLIT)
}

/// The split that puts the middle of the splitter at `at` in a cell `w`
/// wide, in ten-thousandths of the room the views have.
pub(crate) fn split_for(w: i32, at: i32) -> i32 {
    let room = (w - VIEW_SPLITTER_PX).max(1);
    let left = split_at(room, i64::from(at - VIEW_SPLITTER_PX / 2));
    i32::try_from(i64::from(left) * 10_000 / i64::from(room)).unwrap_or(DEFAULT_VIEW_SPLIT)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::plugin_reentry_guards::{code_without_strings, fn_body};
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongPtrW, GWL_STYLE, WS_POPUP};

    /// This file without its tests, as the source checks read it.
    pub(crate) fn production_src() -> &'static str {
        let src = include_str!("panes.rs");
        src.split_once("#[cfg(test)]").expect("the tests").0
    }

    fn squashed(text: &str) -> String {
        code_without_strings(text)
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect()
    }

    /// A view alone has the whole cell, and two share it without a gap but
    /// the splitter, each at least as wide as a view is made while there is
    /// room for that.
    #[test]
    fn the_views_fill_the_cell() {
        let whole = Column { x: 0, w: 900 };
        let none = Column::default();
        assert_eq!(columns(900, [true, false], 5000), ([whole, none], None));
        assert_eq!(columns(900, [false, true], 5000), ([none, whole], None));
        assert_eq!(columns(-5, [true, false], 5000).0[0].w, 0);
        for w in [0, 3, 6, 40, 125, 126, 127, 500, 1921] {
            for split in [0, 1, 2500, 5000, 9999, 10_000, i32::MAX, -7] {
                let ([a, b], at) = columns(w, [true, true], split);
                assert_eq!(a.x, 0);
                assert_eq!(at, Some(a.w), "the splitter starts where the first ends");
                assert_eq!(b.x, a.w + VIEW_SPLITTER_PX, "{w} {split}");
                assert!(a.w >= 0 && b.w >= 0);
                assert_eq!(a.w + b.w, (w - VIEW_SPLITTER_PX).max(0), "{w} {split}");
                if w >= 2 * MIN_VIEW_PX + VIEW_SPLITTER_PX {
                    assert!(a.w >= MIN_VIEW_PX && b.w >= MIN_VIEW_PX, "{w} {split}");
                }
            }
        }
        let ([a, b], _) = columns(1006, [true, true], DEFAULT_VIEW_SPLIT);
        assert_eq!((a.w, b.w), (500, 500));
    }

    /// The splitter stays under the cursor that drags it, to the pixel, and
    /// stops where a view would become too narrow.
    #[test]
    fn the_splitter_follows_the_cursor() {
        for w in [126, 400, 1280, 3833] {
            for at in -50..w + 50 {
                let (_, splitter) = columns(w, [true, true], split_for(w, at));
                let left = splitter.expect("both are shown");
                let wanted = (at - VIEW_SPLITTER_PX / 2)
                    .clamp(MIN_VIEW_PX, w - VIEW_SPLITTER_PX - MIN_VIEW_PX);
                assert!((left - wanted).abs() <= 1, "{w} at {at}: {left}");
            }
        }
    }

    /// A window of this test's, with the two views' chrome in it and plain
    /// windows for the editors.
    struct Rig {
        top: HWND,
        windows: ViewWindows,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            // SAFETY: the test's own window, on its thread.
            let _ = unsafe { DestroyWindow(self.top) };
        }
    }

    fn rig() -> Rig {
        // SAFETY: windows of this test's, of a system class, never shown.
        unsafe {
            let window = |parent: Option<HWND>, style| {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("STATIC"),
                    PCWSTR::null(),
                    style,
                    -32000,
                    -32000,
                    1200,
                    900,
                    parent,
                    None,
                    None,
                    None,
                )
                .expect("a window")
            };
            let top = window(None, WS_POPUP);
            let main_strip = create_tab_strip(top).expect("a strip");
            let (strip, splitter) = create_second_chrome(top).expect("the second view's chrome");
            let windows = ViewWindows {
                strips: [main_strip, strip],
                views: [window(Some(top), WS_CHILD), window(Some(top), WS_CHILD)],
                splitter,
                shown: [true, false],
                split: DEFAULT_VIEW_SPLIT,
                strips_hidden: false,
            };
            Rig { top, windows }
        }
    }

    impl Rig {
        /// Where `hwnd` is in the window, or `None` while it is hidden.
        fn at(&self, hwnd: HWND) -> Option<[i32; 4]> {
            // SAFETY: live windows of this test's.
            unsafe {
                // The window's own style: the one it is in is never shown.
                if GetWindowLongPtrW(hwnd, GWL_STYLE) & 0x1000_0000 == 0 {
                    return None;
                }
                let mut rect = RECT::default();
                GetWindowRect(hwnd, &raw mut rect).expect("a rectangle");
                let mut origin = POINT {
                    x: rect.left,
                    y: rect.top,
                };
                assert!(ScreenToClient(self.top, &raw mut origin).as_bool());
                Some([
                    origin.x,
                    origin.y,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                ])
            }
        }

        /// Lay out a cell at (10, 20) of 406 by 300, strips 30 high.
        fn lay_out(&self, open_below: bool) -> [Option<[i32; 4]>; 5] {
            let w = &self.windows;
            // SAFETY: as above.
            unsafe {
                w.show();
                w.place((10, 20), 406, 300, w.strip_height(30), open_below);
            }
            [w.strips[0], w.views[0], w.splitter, w.strips[1], w.views[1]].map(|hwnd| self.at(hwnd))
        }
    }

    /// Each shown view is under its own strip, inside its border, with the
    /// splitter between the two; a hidden view takes its strip and the
    /// splitter with it.
    #[test]
    fn each_view_is_laid_out_under_its_strip() {
        let mut rig = rig();
        assert_eq!(
            rig.lay_out(false),
            [
                Some([10, 20, 406, 30]),
                Some([12, 52, 402, 266]),
                None,
                None,
                None
            ]
        );
        rig.windows.shown = [true, true];
        let both = [
            Some([10, 20, 200, 30]),
            Some([12, 52, 196, 266]),
            Some([210, 20, 6, 300]),
            Some([216, 20, 200, 30]),
            Some([218, 52, 196, 266]),
        ];
        assert_eq!(rig.lay_out(false), both);
        // The dock's splitter is the border below.
        let open = rig.lay_out(true);
        assert_eq!(open[1], Some([12, 52, 196, 268]));
        assert_eq!(open[4], Some([218, 52, 196, 268]));
        rig.windows.strips_hidden = true;
        let bare = rig.lay_out(false);
        assert_eq!((bare[0], bare[3]), (None, None));
        assert_eq!(bare[1], Some([12, 22, 196, 296]));
        assert_eq!(bare[2], both[2]);
        rig.windows.strips_hidden = false;
        rig.windows.shown = [false, true];
        assert_eq!(
            rig.lay_out(false),
            [
                None,
                None,
                None,
                Some([10, 20, 406, 30]),
                Some([12, 52, 402, 266])
            ]
        );
    }

    /// A plugin cannot dock the splitter: its class is one of the host's.
    #[test]
    fn the_splitter_is_the_hosts_own() {
        // SAFETY: a constant string.
        let class = unsafe { VIEW_SPLITTER_CLASS.to_string() }.expect("ASCII");
        assert!(crate::class_is_host_owned(&class), "{class}");
    }

    /// The keyboard moving to the other view moves the front there: at once
    /// only with the host free, outside a plugin's message and outside a
    /// document's own notification, and otherwise by a message that looks
    /// again at where the keyboard is.
    #[test]
    fn the_front_follows_the_keyboard_only_when_the_host_may_act() {
        let body = squashed(&fn_body(production_src(), "view_focused"));
        assert!(
            body.contains(
                "ifhost_may_act()&&!crate::quitting(){unsafe{go_to_pane(hwnd,pane)};return;}"
            ),
            "{body}"
        );
        assert!(body.contains("PostMessageW(Some(hwnd),WM_APP_VIEW_FOCUSED,"));
        let later = squashed(&fn_body(production_src(), "on_view_focused"));
        assert!(
            later.contains(
                "let_=KillTimer(Some(hwnd),VIEW_FOCUS_TIMER_ID);ifcrate::quitting(){return;}\
                 if!host_may_act(){let_=SetTimer(Some(hwnd),VIEW_FOCUS_TIMER_ID,\
                 VIEW_FOCUS_RETRY_MS,None);return;}letfocus=GetFocus();"
            ),
            "{later}"
        );
        assert_eq!(
            squashed(&fn_body(production_src(), "host_may_act")),
            "{sci_relay::frame_is_free()&&!NppmDispatchUnderWay::active()\
             &&!document_is_notifying()&&!crate::DrainFreeze::active()}"
        );
        let timer = squashed(include_str!("lib.rs"));
        assert!(timer.contains(
            "ifwparam.0==panes::VIEW_FOCUS_TIMER_ID{panes::on_view_focused(hwnd);returnLRESULT(0);}"
        ));
        // Nothing a view notifies while it is filled takes the state again.
        for name in ["go_to_pane", "put_in_other_view", "leave_one_view"] {
            let body = squashed(&fn_body(production_src(), name));
            assert!(
                body.contains("{let_guard=relexing();let(shell,mutui)=state.split();"),
                "{name}: {body}"
            );
        }
    }

    /// The editor is the one in front, a place on a strip is one in what its
    /// view has, the keyboard is not taken out of a dialog, and
    /// what follows the front (the toolbar, the Document Map, the plugins)
    /// follows it from one view to the other.
    #[test]
    fn what_shows_the_front_follows_it() {
        let body = |name: &str| squashed(&fn_body(production_src(), name));
        assert!(body("editor")
            .contains("self.view(self.shell.front_pane()).unwrap_or(self.main_editor)"));
        assert!(body("tab_at")
            .contains("self.shell.strip(self.pane_of_strip(hwnd)?);strip.get(place).copied()"));
        assert!(body("sync_views").contains("ifwas_here&&focus!=front{"));
        let moved = body("front_moved");
        let mut at = 0;
        for step in [
            "state.select_mark=SelectMarkMode::None;",
            "toolbar::refresh_state(state.toolbar_hwnd,&state.editor());",
            "refresh_tab_chrome(hwnd);",
            "state.invalidate_strips();",
            "sync_docmap_to_active_tab(hwnd);",
            "fire_queued_notifications(hwnd);",
        ] {
            at += moved[at..]
                .find(step)
                .unwrap_or_else(|| panic!("`{step}` is gone or out of order: {moved}"));
        }
    }

    /// A tab's move or clone makes the second view first, with no borrow held, and
    /// tells no plugin of the documents that come and go.
    #[test]
    fn a_tab_moves_with_the_view_made_and_the_documents_unheard() {
        for (name, calls) in [
            (
                "move_to_other_view",
                "put_in_other_view(hwnd,Shell::can_move_to_other_pane,\
                 |shell,ui|{shell.move_to_other_pane(ui)});",
            ),
            (
                "clone_to_other_view",
                "put_in_other_view(hwnd,Shell::can_clone_to_other_pane,\
                 |shell,ui|{shell.clone_to_other_pane(ui)});",
            ),
        ] {
            let body = squashed(&fn_body(production_src(), name));
            assert!(body.contains(calls), "{name}: {body}");
        }
        let body = squashed(&fn_body(production_src(), "put_in_other_view"));
        let mut at = 0;
        for step in [
            "ifdocument_is_notifying(){return;}",
            "is_some_and(|s|can(&s.shell));",
            "if!can||unsafe{ensure_second_view(hwnd)}.is_null(){return;}",
            "letplumbing=codepp_editor::HostPlumbing::enter();",
            "put(shell,&mutui)});",
            "drop(plumbing);",
            "ifmoved{unsafe{front_moved(hwnd)};}",
        ] {
            at += body[at..]
                .find(step)
                .unwrap_or_else(|| panic!("`{step}` is gone or out of order: {body}"));
        }
    }
}
