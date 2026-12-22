//! Dialogs in the dark scheme: a plugin's, through
//! `NPPM_DARKMODESUBCLASSANDTHEME` and when it docks a panel, and Code++'s
//! own ([`adopt_host_dialog`]).
//!
//! Step 3's fourth slice of dark mode (DESIGN.md §7.4, the dark-mode
//! entry). Classic Win32 dialogs have no dark mode of their own, so a
//! dialog is made dark the way the chrome is (`dark_chrome`), in three
//! parts:
//!
//! * **The dialog itself** is subclassed ([`SUBCLASS_PARENT`]): in the
//!   dark scheme it erases with the chrome's face and answers its
//!   controls' `WM_CTLCOLOR*` with light text on dark backgrounds. In the
//!   light scheme the subclass passes everything on.
//! * **Its controls** are given the dark visual style Windows has for
//!   them ([`THEME_CHILDREN`]): push buttons, scroll bars, combo boxes,
//!   list and tree views, the spin control; a progress bar is drawn
//!   classic, in dark colours. Check boxes, radio buttons, group boxes
//!   and tab controls have no dark style whose text is light, so they are
//!   subclassed and painted here ([`SUBCLASS_CHILDREN`]), and so is the
//!   border of an edit or list box with a client edge.
//! * **Its title bar** follows the scheme through DWM ([`TITLE_BAR`]).
//!
//! The flags and what each answers are Notepad++'s (read from its source
//! at 8.9.9.1 for interface facts, and measured with a probe plugin; the
//! entry has the table). Which control gets which style is read from the
//! same source; the painting is Code++'s own.
//!
//! A window whose parent subclass is in place is recorded, and at every
//! scheme change its controls are styled again and it is redrawn, so a
//! plugin that does not answer `NPPN_DARKMODECHANGED` still follows.
//! Notepad++ leaves that to the plugin, but for its own modeless dialogs
//! and dock panels. The record goes when the window is destroyed.
//!
//! A plugin's dock panel is adopted this way when it registers, unless
//! its `tTbData.uMask` has `DWS_USEOWNDARKMODE`, as in Notepad++. The
//! registration only queues it ([`queue_dock_panel`]); the dock
//! reconciler adopts it ([`adopt_queued`]) with no state borrow held,
//! since styling a control runs the plugin's own window procedures.
//!
//! Code++'s own dialogs are adopted at the end of their `WM_INITDIALOG`,
//! and the colour picker popup and Print Preview before they are shown
//! ([`adopt_host_dialog`], [`adopt_self_painting_window`]), with a
//! subclass of their own ([`host_proc`]): each answers its controls'
//! colours itself, a red status line or a blue link among them, and in
//! the dark scheme that answer is turned dark rather than replaced, so
//! the hues stay. Print Preview paints its own client area, so its erase
//! is left to it. Etched frames and lines are
//! drawn in the border grey, by a subclass of each static that has one.
//!
//! Only windows of the UI thread are taken: subclassing a window of
//! another thread fails, and styling one would send it messages across
//! threads. The plugin's routes, the message and a dock panel's
//! adoption, refuse the host's main window and chrome, as a dock
//! registration does; they do not tell Code++'s own dialogs from a
//! plugin's (`is_host_window`). The host adopts its own dialogs itself
//! ([`adopt_host_dialog`]).

use std::cell::{Cell, RefCell};

use codepp_core::colour::ColourScheme;
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
    DrawFocusRect, DrawTextW, EndPaint, ExcludeClipRect, FillRect, FrameRect, GetObjectW,
    GetSysColor, GetTextColor, GetWindowDC, InvalidateRect, MapWindowPoints, RedrawWindow,
    ReleaseDC, RestoreDC, SaveDC, SelectObject, SetBkColor, SetBkMode, SetTextColor, BS_SOLID,
    COLOR_BTNTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT, DT_CALCRECT, DT_CENTER, DT_HIDEPREFIX, DT_LEFT,
    DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, HBRUSH, HDC, HGDIOBJ, LOGBRUSH, PAINTSTRUCT,
    RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Controls::{
    CloseThemeData, DrawThemeBackground, EnableThemeDialogTexture, GetComboBoxInfo,
    GetThemePartSize, IsThemeDialogTextureEnabled, OpenThemeData, SetWindowTheme, CLR_DEFAULT,
    COMBOBOXINFO, ETDT_DISABLE, ETDT_ENABLE, ETDT_USETABTEXTURE, LIF_ITEMINDEX, LIF_STATE,
    LIS_DEFAULTCOLORS, LITEM, LM_SETITEM, LVM_GETBKCOLOR, LVM_GETTEXTBKCOLOR, LVM_GETTEXTCOLOR,
    LVM_SETBKCOLOR, LVM_SETTEXTBKCOLOR, LVM_SETTEXTCOLOR, PBM_GETBARCOLOR, PBM_GETBKCOLOR,
    PBM_SETBARCOLOR, PBM_SETBKCOLOR, TCIF_TEXT, TCITEMW, TCM_GETCURSEL, TCM_GETIMAGELIST,
    TCM_GETITEMCOUNT, TCM_GETITEMRECT, TCM_GETITEMW, TCS_BOTTOM, TCS_BUTTONS, TCS_OWNERDRAWFIXED,
    TCS_VERTICAL, TS_DRAW, TVM_GETBKCOLOR, TVM_GETLINECOLOR, TVM_GETTEXTCOLOR, TVM_SETBKCOLOR,
    TVM_SETLINECOLOR, TVM_SETTEXTCOLOR,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, IsWindowEnabled};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetClassNameW, GetClientRect, GetParent, GetWindow, GetWindowLongPtrW,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsWindow,
    SendMessageW, BM_GETCHECK, BM_GETSTATE, BM_SETCHECK, BM_SETSTATE, GWL_EXSTYLE, GWL_STYLE,
    GW_HWNDFIRST, GW_HWNDNEXT, WM_CTLCOLORBTN, WM_CTLCOLORDLG, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX,
    WM_CTLCOLORSTATIC, WM_ENABLE, WM_ERASEBKGND, WM_GETFONT, WM_KILLFOCUS, WM_NCDESTROY,
    WM_NCPAINT, WM_PAINT, WM_PRINTCLIENT, WM_QUERYUISTATE, WM_SETFOCUS, WM_SETTEXT,
    WM_UPDATEUISTATE, WS_CAPTION, WS_EX_CLIENTEDGE, WS_VISIBLE,
};

use crate::dark_chrome::{self, Kind};

/// Subclass the window itself, so that it erases and colours its
/// controls dark in the dark scheme.
pub(crate) const SUBCLASS_PARENT: u32 = 0x01;
/// Subclass its controls that are painted here, and style them all.
pub(crate) const SUBCLASS_CHILDREN: u32 = 0x02;
/// Style its controls for the scheme, without subclassing any.
pub(crate) const THEME_CHILDREN: u32 = 0x04;
/// Make its title bar follow the scheme. Taken only for a window with a
/// caption.
pub(crate) const TITLE_BAR: u32 = 0x08;
/// Give the window itself the dark Explorer style, for its own scroll
/// bars and tooltips.
pub(crate) const THEME_DIRECTLY: u32 = 0x10;
/// Every flag the message knows.
pub(crate) const ALL_FLAGS: u32 =
    SUBCLASS_PARENT | SUBCLASS_CHILDREN | THEME_CHILDREN | TITLE_BAR | THEME_DIRECTLY;

/// The subclass id, shared by the procedures here: "CPDD".
const SUBCLASS_ID: usize = 0x4350_4444;

/// The grey the dark scheme draws edges in, an edit's border and an etched
/// frame among them; the colour picker's swatches are outlined in it too.
pub(crate) const EDGE: u32 = colours::EDGE;

/// The colours a dialog takes in the dark scheme, beyond the chrome's.
mod colours {
    /// The background of an edit or a list box: a step lighter than the
    /// dialog, so a field reads as one.
    pub(super) const FIELD: u32 = 0x0038_3838;
    /// A link's text.
    pub(super) const LINK: u32 = 0x00FF_B86C;
    /// A progress bar's bar: Windows' accent blue.
    pub(super) const BAR: u32 = 0x00D4_7800;
    /// The border of an edit or list box, and a group box's frame.
    pub(super) const EDGE: u32 = 0x0064_6464;
    /// That border while the control has the focus.
    pub(super) const EDGE_FOCUS: u32 = 0x009B_9B9B;
}

thread_local! {
    /// The windows whose parent subclass is in place, with the flags
    /// they asked for, styled again at each scheme change.
    static THEMED: RefCell<Vec<(isize, u32)>> = const { RefCell::new(Vec::new()) };
    /// Dock panels registered and not yet adopted.
    static QUEUED: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
    /// The controls this module has styled dark, each with what it had
    /// before where that is kept: what the light scheme undoes, and
    /// nothing else. Kept here, not on the window, so that nothing
    /// outside the host can forge it.
    static STYLED: RefCell<std::collections::HashMap<isize, Option<Saved>>> =
        RefCell::new(std::collections::HashMap::new());
    /// The dialogs whose tab texture this module turned off for the dark
    /// scheme: the light scheme turns it back on for these, and only
    /// these, unless the plugin asks for theming in light itself.
    static TEXTURE_OFF: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
    /// Whether this module is styling windows now: styling a control sends
    /// it messages, and a plugin that asks for styling again from their
    /// handlers would otherwise recurse until the stack ran out.
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

/// Holds [`BUSY`] for its life, or is not made when it is held already.
struct Busy;

impl Busy {
    fn enter() -> Option<Self> {
        BUSY.with(|b| (!b.replace(true)).then_some(Self))
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        BUSY.with(|b| b.set(false));
    }
}

/// Whether `hwnd` is a live window of this thread, the only kind this
/// module touches.
fn of_this_thread(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    // SAFETY: both take any value.
    unsafe {
        IsWindow(Some(hwnd)).as_bool()
            && GetWindowThreadProcessId(hwnd, None) == GetCurrentThreadId()
    }
}

/// `hwnd`'s class name, up to 63 units.
fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    // SAFETY: the buffer outlives the call, which writes at most its
    // length.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..usize::try_from(n).unwrap_or(0).min(buf.len())])
}

/// The classes of the host's own controls that are direct children of
/// the main window: the toolbar, the status bar and the tab strips.
const HOST_CHILD_CLASSES: [&str; 3] = ["ToolbarWindow32", "msctls_statusbar32", "SysTabControl32"];

/// Whether `hwnd` is one of the host's own windows: the main window, one
/// of a class only this crate registers, a Scintilla view (none is a
/// dialog), or the toolbar, status bar or a tab strip under the main
/// window. Bug containment, not a boundary (DESIGN.md §6.5): Code++'s own
/// dialogs are not told apart from a plugin's.
fn is_host_window(main: HWND, hwnd: HWND) -> bool {
    if hwnd == main {
        return true;
    }
    // SAFETY: takes any value.
    let parent = unsafe { GetParent(hwnd) }.unwrap_or_default();
    is_host_class(&class_name(hwnd), parent == main)
}

/// [`is_host_window`]'s rule on a window's class, and whether its parent
/// is the main window.
fn is_host_class(class: &str, child_of_main: bool) -> bool {
    class.starts_with(crate::HOST_CLASS_PREFIX)
        || class.eq_ignore_ascii_case("Scintilla")
        || (child_of_main
            && HOST_CHILD_CLASSES
                .iter()
                .any(|c| class.eq_ignore_ascii_case(c)))
}

fn style_of(hwnd: HWND) -> u32 {
    // SAFETY: takes any value; 0 for a window that is gone.
    unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 }
}

fn ex_style_of(hwnd: HWND) -> u32 {
    // SAFETY: as `style_of`.
    unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 }
}

/// Whether this Windows is 11 or later, whose dark Explorer style draws
/// check boxes and radio buttons dark.
fn windows_11() -> bool {
    crate::dark_menus::windows_build().is_some_and(|b| b >= 22_000)
}

/// Answers `NPPM_DARKMODESUBCLASSANDTHEME`: does what `flags` ask to
/// `hwnd` and returns the flags it did, as Notepad++ does. Nothing for a
/// null window, no flag it knows, a window of another thread, one of the
/// host's own windows ([`is_host_window`]), or a call made while this
/// module is styling windows already.
///
/// Asking for [`SUBCLASS_CHILDREN`] styles the controls too, so the
/// answer then has [`THEME_CHILDREN`] as well, and [`TITLE_BAR`] is
/// answered only for a window with a caption whose title bar DWM took.
/// In the light scheme only what this module made dark is undone: a
/// control it never styled keeps the style and colours its plugin gave
/// it.
///
/// # Safety
///
/// On the UI thread, which owns `main`, the main window, with no
/// `WindowState` borrow held: styling a control sends it messages, which
/// its plugin may answer with messages of its own to the host.
pub(crate) unsafe fn subclass_and_theme(main: HWND, hwnd: HWND, flags: u32) -> u32 {
    if flags & ALL_FLAGS == 0 || !of_this_thread(hwnd) || is_host_window(main, hwnd) {
        return 0;
    }
    let Some(_busy) = Busy::enter() else {
        tracing::debug!("NPPM_DARKMODESUBCLASSANDTHEME from inside styling; refused");
        return 0;
    };
    let dark = dark_chrome::is_dark();
    let mut done = 0;
    // Recorded at once, so that a window a plugin's handler destroys
    // while it is styled is forgotten by its own WM_NCDESTROY, and never
    // added back after it.
    if flags & SUBCLASS_PARENT != 0 && subclass_parent(hwnd) {
        record(hwnd);
        done |= SUBCLASS_PARENT;
    }
    let subclass_children = flags & SUBCLASS_CHILDREN != 0;
    if subclass_children || flags & THEME_CHILDREN != 0 {
        // SAFETY: the caller's contract; `hwnd` is a live window of this
        // thread.
        unsafe {
            style_children(
                hwnd,
                &Children {
                    subclass: subclass_children,
                    theme: true,
                    dark,
                    asked: true,
                },
            );
        };
        done |= THEME_CHILDREN;
        if subclass_children {
            done |= SUBCLASS_CHILDREN;
        }
    }
    if flags & TITLE_BAR != 0 && of_this_thread(hwnd) && title_bar(hwnd, dark) {
        done |= TITLE_BAR;
    }
    if flags & THEME_DIRECTLY != 0 {
        if of_this_thread(hwnd) {
            // SAFETY: as above.
            unsafe { theme_one(hwnd, dark, w!("DarkMode_Explorer")) };
        }
        done |= THEME_DIRECTLY;
    }
    add_flags(hwnd, done & !SUBCLASS_PARENT);
    if of_this_thread(hwnd) {
        redraw(hwnd);
    }
    done
}

/// Queues a plugin's dock panel to be adopted: its window and controls
/// subclassed, and styled when the scheme is dark. Called by the
/// registration, which holds the state.
pub(crate) fn queue_dock_panel(hwnd: HWND) {
    QUEUED.with(|q| {
        let mut q = q.borrow_mut();
        let key = hwnd.0 as isize;
        if !q.contains(&key) {
            q.push(key);
        }
    });
}

/// Adopts the queued dock panels. In the light scheme nothing about them
/// changes on screen: the subclasses pass everything on, and no control
/// is given another style. The scheme change that makes the dialogs dark
/// styles them. A queued window the host's styling is already under way
/// for waits for the next pass.
///
/// # Safety
///
/// On the UI thread, which owns `main`, with no `WindowState` borrow
/// held: as [`subclass_and_theme`].
pub(crate) unsafe fn adopt_queued(main: HWND) {
    let Some(_busy) = Busy::enter() else {
        return;
    };
    let queued = QUEUED.with(|q| std::mem::take(&mut *q.borrow_mut()));
    let dark = dark_chrome::is_dark();
    for key in queued {
        let hwnd = HWND(key as *mut core::ffi::c_void);
        if !of_this_thread(hwnd) || is_host_window(main, hwnd) || !subclass_parent(hwnd) {
            continue;
        }
        record(hwnd);
        // SAFETY: the caller's contract; a live window of this thread.
        unsafe {
            style_children(
                hwnd,
                &Children {
                    subclass: true,
                    theme: dark,
                    dark,
                    asked: false,
                },
            );
        };
        add_flags(hwnd, SUBCLASS_CHILDREN | THEME_CHILDREN);
        if dark && of_this_thread(hwnd) {
            redraw(hwnd);
        }
    }
}

/// Makes every recorded window follow the chrome's scheme, as
/// `dark_chrome::apply` last set it: styles its controls again,
/// subclassing any that came since, sets its title bar and redraws it.
/// Called when the scheme changed. In the light scheme only what was
/// made dark is undone: the controls this module styled get back their
/// colours and the default visual style, and the tab texture comes back
/// where it was turned off; nothing else is touched.
///
/// # Safety
///
/// On the UI thread, with no `WindowState` borrow held: as
/// [`subclass_and_theme`].
pub(crate) unsafe fn apply() {
    let Some(_busy) = Busy::enter() else {
        tracing::debug!("a scheme change from inside styling; the dialogs wait for the next");
        return;
    };
    let dark = dark_chrome::is_dark();
    let themed = THEMED.with(|t| {
        let mut t = t.borrow_mut();
        t.retain(|&(h, _)| of_this_thread(HWND(h as *mut core::ffi::c_void)));
        t.clone()
    });
    for (key, flags) in themed {
        let hwnd = HWND(key as *mut core::ffi::c_void);
        // A plugin's handler run for an earlier window may have destroyed
        // this one.
        if !of_this_thread(hwnd) || !is_recorded(hwnd) {
            continue;
        }
        if flags & (SUBCLASS_CHILDREN | THEME_CHILDREN) != 0 {
            // SAFETY: the caller's contract; a live window of this thread.
            unsafe {
                style_children(
                    hwnd,
                    &Children {
                        subclass: flags & SUBCLASS_CHILDREN != 0,
                        theme: true,
                        dark,
                        asked: false,
                    },
                );
            };
        }
        if flags & TITLE_BAR != 0 && of_this_thread(hwnd) {
            title_bar(hwnd, dark);
        }
        if flags & THEME_DIRECTLY != 0 && of_this_thread(hwnd) {
            // SAFETY: as above.
            unsafe { theme_one(hwnd, dark, w!("DarkMode_Explorer")) };
        }
        if of_this_thread(hwnd) {
            redraw(hwnd);
        }
    }
}

fn is_recorded(hwnd: HWND) -> bool {
    let key = hwnd.0 as isize;
    THEMED.with(|t| t.borrow().iter().any(|&(h, _)| h == key))
}

/// Records `hwnd`, whose parent subclass is in place, with no flags yet.
fn record(hwnd: HWND) {
    let key = hwnd.0 as isize;
    THEMED.with(|t| {
        let mut t = t.borrow_mut();
        if !t.iter().any(|&(h, _)| h == key) {
            t.push((key, 0));
        }
    });
}

/// Adds `flags` to `hwnd`'s record, if it has one.
fn add_flags(hwnd: HWND, flags: u32) {
    let key = hwnd.0 as isize;
    THEMED.with(|t| {
        if let Some(entry) = t.borrow_mut().iter_mut().find(|(h, _)| *h == key) {
            entry.1 |= flags;
        }
    });
}

fn forget(hwnd: HWND) {
    let key = hwnd.0 as isize;
    THEMED.with(|t| t.borrow_mut().retain(|&(h, _)| h != key));
    TEXTURE_OFF.with(|t| t.borrow_mut().retain(|&h| h != key));
}

fn redraw(hwnd: HWND) {
    // SAFETY: takes any window; queues a repaint only.
    unsafe {
        let _ = RedrawWindow(
            Some(hwnd),
            None,
            None,
            RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN,
        );
    }
}

/// The title bar for the scheme, for a window with a caption. Whether DWM
/// took it.
fn title_bar(hwnd: HWND, dark: bool) -> bool {
    style_of(hwnd) & WS_CAPTION.0 == WS_CAPTION.0
        && crate::scheme::apply_title_bar(
            hwnd,
            if dark {
                ColourScheme::Dark
            } else {
                ColourScheme::Light
            },
        )
}

/// `class` in the dark scheme, the default style in the light one.
///
/// # Safety
///
/// `hwnd` must be a live window of the UI thread.
unsafe fn set_theme(hwnd: HWND, dark: bool, class: PCWSTR) {
    crate::dark_menus::allow_dark_mode_for_window(hwnd, dark);
    // SAFETY: the caller's contract. No names restore the default style.
    unsafe {
        let _ = if dark {
            SetWindowTheme(hwnd, class, PCWSTR::null())
        } else {
            SetWindowTheme(hwnd, PCWSTR::null(), PCWSTR::null())
        };
    }
}

/// What a window looked like before this module styled it dark, kept in
/// [`STYLED`]: three colours, by the control's kind.
type Saved = [u32; 3];

/// The marker subclass a window carries while this module has styled it
/// dark. It forgets the window in [`STYLED`] as the window is destroyed,
/// so a handle Windows gives to another window never reads as styled.
unsafe extern "system" fn styled_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    // SAFETY: a subclass procedure on this window's thread.
    unsafe {
        if msg == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(hwnd, Some(styled_proc), id);
            STYLED.with(|m| m.borrow_mut().remove(&(hwnd.0 as isize)));
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

/// The marker's contents: what the window had before, where that was
/// kept.
#[derive(Clone, Copy)]
struct Styled(Option<Saved>);

/// Whether `hwnd` carries the marker, and its contents.
fn styled(hwnd: HWND) -> Option<Styled> {
    STYLED.with(|m| m.borrow().get(&(hwnd.0 as isize)).copied().map(Styled))
}

/// Marks `hwnd` as styled dark, with `saved`.
fn mark_styled(hwnd: HWND, saved: Option<Saved>) {
    // SAFETY: a window of this thread, which `SetWindowSubclass` needs.
    if unsafe { SetWindowSubclass(hwnd, Some(styled_proc), SUBCLASS_ID, 0) }.as_bool() {
        STYLED.with(|m| m.borrow_mut().insert(hwnd.0 as isize, saved));
    }
}

/// Puts the marker subclass back on a marked window, in case a plugin
/// that subclassed it before the host put its own procedure back and
/// took the chain off: the subclass is what forgets the window as it is
/// destroyed. Setting it again changes nothing when it is there.
fn keep_marker(hwnd: HWND) {
    // SAFETY: a window of this thread.
    unsafe {
        let _ = SetWindowSubclass(hwnd, Some(styled_proc), SUBCLASS_ID, 0);
    }
}

/// Takes the mark off `hwnd`.
fn unmark_styled(hwnd: HWND) {
    // SAFETY: a window of this thread; removing a subclass it does not
    // have does nothing.
    unsafe {
        let _ = RemoveWindowSubclass(hwnd, Some(styled_proc), SUBCLASS_ID);
    }
    STYLED.with(|m| m.borrow_mut().remove(&(hwnd.0 as isize)));
}

/// Styles `hwnd` dark, or undoes it: in the dark scheme it is marked,
/// with what `save` reads first, and `act(true, None)` runs; in the light
/// one `act(false, saved)` runs only for a marked window, which is then
/// unmarked. A window this module never made dark is left as its plugin
/// made it.
///
/// # Safety
///
/// `hwnd` must be a live window of the UI thread.
unsafe fn restyle(
    hwnd: HWND,
    dark: bool,
    save: impl FnOnce() -> Option<Saved>,
    act: impl FnOnce(bool, Option<Saved>),
) {
    if dark {
        match styled(hwnd) {
            None => mark_styled(hwnd, save()),
            // Marked by a styling that kept nothing, `0x10` on the
            // control itself say: what this one changes is kept now. Only
            // an entry still there is updated, since `save` sends the
            // control messages, and a handler may destroy it.
            Some(Styled(None)) => {
                if let Some(saved) = save() {
                    STYLED.with(|m| {
                        if let Some(entry) = m.borrow_mut().get_mut(&(hwnd.0 as isize)) {
                            *entry = Some(saved);
                        }
                    });
                }
                keep_marker(hwnd);
            }
            Some(Styled(Some(_))) => keep_marker(hwnd),
        }
        act(true, None);
    } else if let Some(Styled(saved)) = styled(hwnd) {
        act(false, saved);
        unmark_styled(hwnd);
    }
}

/// [`restyle`] with a visual style alone.
///
/// # Safety
///
/// As [`restyle`].
unsafe fn theme_one(hwnd: HWND, dark: bool, class: PCWSTR) {
    // SAFETY: the caller's contract.
    unsafe {
        // Colours kept by another styling of this control are left for
        // that styling to give back: the mark stays, with them.
        if !dark && matches!(styled(hwnd), Some(Styled(Some(_)))) {
            set_theme(hwnd, false, class);
            return;
        }
        restyle(hwnd, dark, || None, |d, _| set_theme(hwnd, d, class));
    }
}

/// A list box's dark style: `DarkMode_Explorer` for its scroll bar, but
/// without uxtheme's per-window dark mode, under which a list box draws
/// its selected item as a white bar with the text white on it (seen in
/// Code++'s Preferences and Style Configurator, whatever the class).
///
/// # Safety
///
/// `hwnd` must be a live list box of the UI thread.
unsafe fn theme_list_box(hwnd: HWND, dark: bool) {
    // SAFETY: the caller's contract.
    unsafe {
        restyle(
            hwnd,
            dark,
            || None,
            |d, _| {
                let _ = if d {
                    SetWindowTheme(hwnd, w!("DarkMode_Explorer"), PCWSTR::null())
                } else {
                    // A plugin may have had it themed directly
                    // (`THEME_DIRECTLY`), which allows the per-window dark
                    // mode: that is taken back too.
                    crate::dark_menus::allow_dark_mode_for_window(hwnd, false);
                    SetWindowTheme(hwnd, PCWSTR::null(), PCWSTR::null())
                };
            },
        );
    }
}

fn subclass_parent(hwnd: HWND) -> bool {
    // SAFETY: a window of this thread, which `SetWindowSubclass` needs;
    // it refuses any other.
    unsafe { SetWindowSubclass(hwnd, Some(parent_proc), SUBCLASS_ID, 0).as_bool() }
}

/// What `style_children` was asked to do, handed to the enumeration.
#[derive(Clone, Copy)]
struct Children {
    subclass: bool,
    theme: bool,
    dark: bool,
    /// The plugin asked for the styling itself, rather than a scheme
    /// change or an adoption: the light scheme then gives the dialog
    /// the tab texture, as Notepad++ does.
    asked: bool,
}

/// Subclasses and styles every control below `parent` by its class.
///
/// `theme` asks for the dialog's tab texture too: off in the dark
/// scheme, and in the light one on where the plugin asked for theming
/// itself (`asked`), as in Notepad++, and otherwise only where this
/// module had turned off a texture the dialog had.
///
/// # Safety
///
/// `parent` must be a live window of the UI thread, with no
/// `WindowState` borrow held.
unsafe fn style_children(parent: HWND, what: &Children) {
    let Children {
        theme, dark, asked, ..
    } = *what;
    // SAFETY: the caller's contract; `what` outlives the enumeration,
    // which calls back on this thread only.
    unsafe {
        if theme {
            let key = parent.0 as isize;
            if dark {
                let was_on = IsThemeDialogTextureEnabled(parent).as_bool();
                let _ = EnableThemeDialogTexture(parent, ETDT_DISABLE);
                // Kept for a recorded dialog that had it, which `forget`
                // drops with its window.
                if was_on && is_recorded(parent) {
                    TEXTURE_OFF.with(|t| {
                        let mut t = t.borrow_mut();
                        if !t.contains(&key) {
                            t.push(key);
                        }
                    });
                }
            } else {
                let was_off = TEXTURE_OFF.with(|t| {
                    let mut t = t.borrow_mut();
                    let had = t.contains(&key);
                    t.retain(|&h| h != key);
                    had
                });
                if let Some(texture) = texture_in_light(asked, was_off) {
                    let _ = EnableThemeDialogTexture(parent, texture);
                }
            }
        }
        let _ = EnumChildWindows(
            Some(parent),
            Some(style_child),
            LPARAM(std::ptr::from_ref(what) as isize),
        );
    }
}

/// The dialog texture the light scheme gives a dialog, if any: the tab's,
/// where the plugin asked for its dialog to be themed (Notepad++'s
/// answer), and otherwise the plain one a dialog has by default where
/// the dark scheme took it away. The tab's texture there would draw the
/// dialog as a tab page, which Code++'s own dialogs never were.
fn texture_in_light(asked: bool, was_off: bool) -> Option<u32> {
    if asked {
        Some(ETDT_ENABLE | ETDT_USETABTEXTURE)
    } else if was_off {
        Some(ETDT_ENABLE)
    } else {
        None
    }
}

unsafe extern "system" fn style_child(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // A descendant of another thread or process is left alone: subclassing
    // it fails, and styling it would send it messages across threads, which
    // a thread that is not pumping would never answer.
    if !of_this_thread(hwnd) {
        return BOOL(1);
    }
    // SAFETY: `lparam` is `style_children`'s `Children`, alive for the
    // enumeration.
    let what = unsafe { &*(lparam.0 as *const Children) };
    // SAFETY: a child window of this thread the enumeration found.
    unsafe { style_control(hwnd, &class_name(hwnd), what) };
    BOOL(1)
}

/// The button types (`BS_TYPEMASK`).
const BS_TYPEMASK: u32 = 0x0F;
const BS_PUSHBUTTON: u32 = 0x00;
const BS_DEFPUSHBUTTON: u32 = 0x01;
const BS_CHECKBOX: u32 = 0x02;
const BS_AUTOCHECKBOX: u32 = 0x03;
const BS_RADIOBUTTON: u32 = 0x04;
const BS_3STATE: u32 = 0x05;
const BS_AUTO3STATE: u32 = 0x06;
const BS_GROUPBOX: u32 = 0x07;
const BS_AUTORADIOBUTTON: u32 = 0x09;
const BS_SPLITBUTTON: u32 = 0x0C;
const BS_DEFSPLITBUTTON: u32 = 0x0D;
const BS_RIGHTBUTTON: u32 = 0x20;
const BS_ICON: u32 = 0x40;
const BS_BITMAP: u32 = 0x80;
const BS_PUSHLIKE: u32 = 0x1000;
const BS_MULTILINE: u32 = 0x2000;
const BS_TOP: u32 = 0x400;
const BS_BOTTOM: u32 = 0x800;
/// `BS_TOP | BS_BOTTOM`: `BS_VCENTER` is both.
const BS_VMASK: u32 = 0x0C00;
const CBS_DROPDOWN: u32 = 0x02;
const LBS_COMBOBOX: u32 = 0x8000;
const WS_HSCROLL: u32 = 0x0010_0000;
const WS_VSCROLL: u32 = 0x0020_0000;
const ES_READONLY: u32 = 0x0800;

/// What a control of `class` is given: the classes Notepad++ styles,
/// with the style it gives each, but for a progress bar, which Notepad++
/// paints itself and this draws classic. Controls of any other class, a
/// track bar or a toolbar among them, are left as they are.
///
/// # Safety
///
/// `hwnd` must be a live window of the UI thread.
unsafe fn style_control(hwnd: HWND, class: &str, what: &Children) {
    let style = style_of(hwnd);
    let explorer = w!("DarkMode_Explorer");
    let dark = what.dark;
    // SAFETY: the caller's contract, for each call below.
    unsafe {
        match class.to_ascii_lowercase().as_str() {
            "button" => match style & BS_TYPEMASK {
                BS_CHECKBOX | BS_AUTOCHECKBOX | BS_3STATE | BS_AUTO3STATE | BS_RADIOBUTTON
                | BS_AUTORADIOBUTTON => {
                    if style & BS_PUSHLIKE != 0 {
                        if what.theme {
                            theme_one(hwnd, dark, explorer);
                        }
                        return;
                    }
                    // Windows 11's dark style draws the box and the dot
                    // dark; Windows 10's has none, and keeps them light.
                    if what.theme && windows_11() {
                        theme_one(hwnd, dark, explorer);
                    }
                    if what.subclass {
                        let _ = SetWindowSubclass(hwnd, Some(check_proc), SUBCLASS_ID, 0);
                    }
                }
                BS_GROUPBOX if what.subclass => {
                    let _ = SetWindowSubclass(hwnd, Some(group_proc), SUBCLASS_ID, 0);
                }
                BS_PUSHBUTTON | BS_DEFPUSHBUTTON | BS_SPLITBUTTON | BS_DEFSPLITBUTTON
                    if what.theme =>
                {
                    theme_one(hwnd, dark, explorer);
                }
                _ => {}
            },
            "combobox" => {
                if style & CBS_DROPDOWN == 0 || !what.theme {
                    return;
                }
                let mut info = COMBOBOXINFO {
                    cbSize: u32::try_from(std::mem::size_of::<COMBOBOXINFO>()).unwrap_or(0),
                    ..Default::default()
                };
                if GetComboBoxInfo(hwnd, &raw mut info).is_ok() && of_this_thread(info.hwndList) {
                    theme_list_box(info.hwndList, dark);
                }
                theme_one(hwnd, dark, w!("DarkMode_CFD"));
            }
            "edit" => {
                if what.theme && style & (WS_HSCROLL | WS_VSCROLL) != 0 {
                    theme_one(hwnd, dark, explorer);
                }
                if what.subclass && ex_style_of(hwnd) & WS_EX_CLIENTEDGE.0 != 0 {
                    let _ = SetWindowSubclass(hwnd, Some(border_proc), SUBCLASS_ID, 0);
                }
            }
            "listbox" => {
                if what.theme {
                    theme_list_box(hwnd, dark);
                }
                if what.subclass
                    && ex_style_of(hwnd) & WS_EX_CLIENTEDGE.0 != 0
                    && style & LBS_COMBOBOX == 0
                {
                    let _ = SetWindowSubclass(hwnd, Some(border_proc), SUBCLASS_ID, 0);
                }
            }
            "syslistview32" if what.theme => list_colours(hwnd, dark),
            "systreeview32" if what.theme => tree_colours(hwnd, dark),
            "msctls_updown32" | "richedit20w" | "richedit50w" if what.theme => {
                theme_one(hwnd, dark, explorer);
            }
            "static" if what.subclass && etched(style).is_some() => {
                let _ = SetWindowSubclass(hwnd, Some(etched_proc), SUBCLASS_ID, 0);
            }
            "syslink" if what.theme => {
                restyle(hwnd, dark, || None, |d, _| link_colours(hwnd, d));
            }
            "systabcontrol32" if what.subclass => {
                let _ = SetWindowSubclass(hwnd, Some(tab_proc), SUBCLASS_ID, 0);
            }
            "msctls_progress32" if what.theme => progress_colours(hwnd, dark),
            _ => {}
        }
    }
}

/// A plugin's list view, dark with the chrome's colours, and back to its
/// own colours and style in the light scheme.
///
/// # Safety
///
/// `hwnd` must be a live list view of the UI thread.
unsafe fn list_colours(hwnd: HWND, dark: bool) {
    // SAFETY: the caller's contract; the messages take values.
    unsafe {
        let get = |msg| SendMessageW(hwnd, msg, None, None).0 as u32;
        restyle(
            hwnd,
            dark,
            || {
                Some([
                    get(LVM_GETBKCOLOR),
                    get(LVM_GETTEXTCOLOR),
                    get(LVM_GETTEXTBKCOLOR),
                ])
            },
            |d, saved| {
                dark_chrome::style_control(hwnd, Kind::List, d);
                if let Some([bk, text, text_bk]) = saved {
                    let set = |msg, c: u32| {
                        SendMessageW(hwnd, msg, None, Some(LPARAM(c as isize)));
                    };
                    set(LVM_SETBKCOLOR, bk);
                    set(LVM_SETTEXTCOLOR, text);
                    set(LVM_SETTEXTBKCOLOR, text_bk);
                }
            },
        );
    }
}

/// A plugin's tree view, as [`list_colours`].
///
/// # Safety
///
/// `hwnd` must be a live tree view of the UI thread.
unsafe fn tree_colours(hwnd: HWND, dark: bool) {
    // SAFETY: the caller's contract; the messages take values.
    unsafe {
        let get = |msg| SendMessageW(hwnd, msg, None, None).0 as u32;
        restyle(
            hwnd,
            dark,
            || {
                Some([
                    get(TVM_GETBKCOLOR),
                    get(TVM_GETTEXTCOLOR),
                    get(TVM_GETLINECOLOR),
                ])
            },
            |d, saved| {
                dark_chrome::style_control(hwnd, Kind::Tree, d);
                if let Some([bk, text, line]) = saved {
                    // Each answer is what the setter takes: -1 or
                    // `CLR_DEFAULT` for the system's colour.
                    let set = |msg, c: u32| {
                        SendMessageW(hwnd, msg, None, Some(LPARAM(c as i32 as isize)));
                    };
                    set(TVM_SETBKCOLOR, bk);
                    set(TVM_SETTEXTCOLOR, text);
                    set(TVM_SETLINECOLOR, line);
                }
            },
        );
    }
}

/// Has a link control draw its links in the colour its parent answers
/// `WM_CTLCOLORSTATIC` with, in the dark scheme, or in its own in the
/// light one.
///
/// # Safety
///
/// `hwnd` must be a live link control of the UI thread.
unsafe fn link_colours(hwnd: HWND, dark: bool) {
    let mut item = LITEM {
        mask: LIF_ITEMINDEX | LIF_STATE,
        state: if dark {
            LIS_DEFAULTCOLORS
        } else {
            windows::Win32::UI::Controls::LIST_ITEM_STATE_FLAGS::default()
        },
        stateMask: LIS_DEFAULTCOLORS,
        ..Default::default()
    };
    // A link control holds at most a few links; the bound keeps a control
    // that answers TRUE for every index from looping for good.
    for index in 0..256 {
        item.iLink = index;
        // SAFETY: the caller's contract; `item` outlives the call.
        let set = unsafe {
            SendMessageW(
                hwnd,
                LM_SETITEM,
                None,
                Some(LPARAM((&raw const item) as isize)),
            )
        };
        if set.0 == 0 {
            break;
        }
    }
}

/// A progress bar in the dark scheme: drawn classic, which takes a
/// background colour, on the field's colour, its bar in Windows'
/// accent blue. The light scheme gives it back its visual style and the
/// colours it had.
///
/// # Safety
///
/// `hwnd` must be a live progress bar of the UI thread.
unsafe fn progress_colours(hwnd: HWND, dark: bool) {
    // SAFETY: the caller's contract; the messages take values.
    unsafe {
        let get = |msg| SendMessageW(hwnd, msg, None, None).0 as u32;
        restyle(
            hwnd,
            dark,
            || Some([get(PBM_GETBKCOLOR), get(PBM_GETBARCOLOR), 0]),
            |d, saved| {
                let _ = if d {
                    // Empty names, unlike none, take the visual style away.
                    SetWindowTheme(hwnd, w!(""), w!(""))
                } else {
                    SetWindowTheme(hwnd, PCWSTR::null(), PCWSTR::null())
                };
                let (back, bar) = match saved {
                    _ if d => (colours::FIELD, colours::BAR),
                    Some([back, bar, _]) => (back, bar),
                    None => (CLR_DEFAULT as u32, CLR_DEFAULT as u32),
                };
                SendMessageW(
                    hwnd,
                    PBM_SETBKCOLOR,
                    None,
                    Some(LPARAM(back as i32 as isize)),
                );
                SendMessageW(
                    hwnd,
                    PBM_SETBARCOLOR,
                    None,
                    Some(LPARAM(bar as i32 as isize)),
                );
            },
        );
    }
}

/// Fills `hdc`'s text and background colour and answers with `colour`'s
/// brush.
///
/// # Safety
///
/// `hdc` must be the DC a `WM_CTLCOLOR*` carries.
unsafe fn answer(hdc: HDC, text: u32, colour: u32) -> LRESULT {
    // SAFETY: the caller's contract.
    unsafe {
        SetTextColor(hdc, COLORREF(text));
        SetBkColor(hdc, COLORREF(colour));
    }
    LRESULT(dark_chrome::brush(colour).0 as isize)
}

/// What the dialog answers its controls' `WM_CTLCOLOR*` with in the dark
/// scheme, by message and the control's class and state: a field's
/// background for an edit you can type in and a list box, a link's text
/// for a link control, the dialog's own background for the rest.
fn ctl_colours(msg: u32, class: &str, enabled: bool, read_only: bool) -> (u32, u32) {
    let text = dark_chrome::colours().text;
    let face = dark_chrome::colours().face;
    match msg {
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => (text, colours::FIELD),
        WM_CTLCOLORSTATIC if class.eq_ignore_ascii_case("syslink") => (colours::LINK, face),
        WM_CTLCOLORSTATIC if class.eq_ignore_ascii_case("edit") && enabled && !read_only => {
            (text, colours::FIELD)
        }
        _ => (text, face),
    }
}

/// The dialog's subclass: in the dark scheme it erases with the chrome's
/// face and colours its controls; in the light one it passes everything
/// on. Removed as the window is destroyed, which forgets its record.
unsafe extern "system" fn parent_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    // SAFETY: a subclass procedure, called by Windows with this window's
    // messages on its thread; each arm reads only what its message
    // carries.
    unsafe {
        if msg == WM_NCDESTROY {
            forget(hwnd);
            let _ = RemoveWindowSubclass(hwnd, Some(parent_proc), id);
            return DefSubclassProc(hwnd, msg, wparam, lparam);
        }
        if !dark_chrome::is_dark() {
            return DefSubclassProc(hwnd, msg, wparam, lparam);
        }
        match msg {
            WM_ERASEBKGND => dark_chrome::erase(hwnd, wparam),
            WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                let control = HWND(lparam.0 as *mut core::ffi::c_void);
                let class = class_name(control);
                let (text, colour) = ctl_colours(
                    msg,
                    &class,
                    IsWindowEnabled(control).as_bool(),
                    style_of(control) & ES_READONLY != 0,
                );
                answer(HDC(wparam.0 as *mut core::ffi::c_void), text, colour)
            }
            // A control drawing its parent's background behind itself
            // gets nothing drawn, which the erase above has covered.
            WM_PRINTCLIENT => LRESULT(1),
            _ => DefSubclassProc(hwnd, msg, wparam, lparam),
        }
    }
}

/// Adopts one of Code++'s own dialogs, or a window that serves as one:
/// subclasses it with [`host_proc`], and styles its controls as a
/// plugin's dialog is styled, now if the scheme is dark and at every
/// scheme change. Called once the window's controls exist and before it
/// is first shown: at the end of each dialog's `WM_INITDIALOG`, and for
/// the Style Configurator's colour picker popup, a plain window, before
/// its `ShowWindow`.
///
/// # Safety
///
/// On the UI thread, with a live window of it, and with no `WindowState`
/// borrow held: styling sends the controls messages.
pub(crate) unsafe fn adopt_host_dialog(hwnd: HWND) {
    // SAFETY: the caller's contract.
    unsafe { adopt_host(hwnd, 0) }
}

/// [`adopt_host_dialog`] for a window that paints its whole client area
/// itself and answers `WM_ERASEBKGND` so as not to flicker, Print
/// Preview's: its erase is left to it, and only its controls and their
/// colours follow the scheme. The window fills its client area in the
/// scheme's colour itself.
///
/// # Safety
///
/// As [`adopt_host_dialog`].
pub(crate) unsafe fn adopt_self_painting_window(hwnd: HWND) {
    // SAFETY: the caller's contract.
    unsafe { adopt_host(hwnd, PAINTS_ITSELF) }
}

/// [`host_proc`]'s data for a window whose erase is its own.
const PAINTS_ITSELF: usize = 1;

/// What [`adopt_host_dialog`] and [`adopt_self_painting_window`] do,
/// with `data` handed to [`host_proc`].
///
/// # Safety
///
/// As [`adopt_host_dialog`].
unsafe fn adopt_host(hwnd: HWND, data: usize) {
    if !of_this_thread(hwnd) {
        return;
    }
    let Some(_busy) = Busy::enter() else {
        return;
    };
    // SAFETY: the caller's contract; a window of this thread.
    unsafe {
        if !SetWindowSubclass(hwnd, Some(host_proc), SUBCLASS_ID, data).as_bool() {
            return;
        }
        record(hwnd);
        let dark = dark_chrome::is_dark();
        style_children(
            hwnd,
            &Children {
                subclass: true,
                theme: dark,
                dark,
                asked: false,
            },
        );
        add_flags(hwnd, SUBCLASS_CHILDREN | THEME_CHILDREN | TITLE_BAR);
        if dark && of_this_thread(hwnd) {
            title_bar(hwnd, true);
        }
    }
}

/// The subclass of Code++'s own dialogs. Each dialog answers its
/// controls' colours itself, a status line in red or a link in blue
/// among them; in the dark scheme this takes the answer and makes it
/// dark ([`darken_answer`]), and erases the dialog with the chrome's face,
/// but for a window adopted with [`adopt_self_painting_window`]
/// ([`PAINTS_ITSELF`] in `data`), whose erase is its own. In the light
/// scheme it passes everything on.
unsafe extern "system" fn host_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    // SAFETY: a subclass procedure, called by Windows with this window's
    // messages on its thread.
    unsafe {
        if msg == WM_NCDESTROY {
            forget(hwnd);
            let _ = RemoveWindowSubclass(hwnd, Some(host_proc), id);
            return DefSubclassProc(hwnd, msg, wparam, lparam);
        }
        if !dark_chrome::is_dark() {
            return DefSubclassProc(hwnd, msg, wparam, lparam);
        }
        match msg {
            WM_ERASEBKGND | WM_PRINTCLIENT if data & PAINTS_ITSELF == 0 => {
                dark_chrome::erase(hwnd, wparam)
            }
            WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLOREDIT
            | WM_CTLCOLORLISTBOX => {
                let answer = DefSubclassProc(hwnd, msg, wparam, lparam);
                darken_answer(HDC(wparam.0 as *mut core::ffi::c_void), answer)
            }
            _ => DefSubclassProc(hwnd, msg, wparam, lparam),
        }
    }
}

/// `0x00BBGGRR` as `0xRRGGBB`, and back: the swap is its own inverse.
const fn swap_rb(c: u32) -> u32 {
    ((c & 0xFF) << 16) | (c & 0xFF00) | ((c >> 16) & 0xFF)
}

/// The dark scheme's answer to a control-colour message one of Code++'s
/// own dialogs answered as it does in light: a light solid brush becomes
/// the field's colour if it was the window colour and the dialog face's
/// otherwise; a dark or patterned one is kept. The text colour becomes
/// the chrome's where it was the system's default, and otherwise keeps
/// its hue, made readable on the new background
/// ([`codepp_core::colour::readable_on`]).
///
/// # Safety
///
/// `hdc` must be the DC the message carried.
unsafe fn darken_answer(hdc: HDC, answer: LRESULT) -> LRESULT {
    let colours = dark_chrome::colours();
    // SAFETY: the caller's contract; the brush is only asked about.
    unsafe {
        let brush = HBRUSH(answer.0 as *mut core::ffi::c_void);
        let mut log = LOGBRUSH::default();
        let solid = !brush.is_invalid()
            && GetObjectW(
                HGDIOBJ(brush.0),
                i32::try_from(std::mem::size_of::<LOGBRUSH>()).unwrap_or(0),
                Some((&raw mut log).cast()),
            ) != 0
            && log.lbStyle == BS_SOLID;
        let (brush, back) = match dark_background(solid.then_some(log.lbColor.0)) {
            Background::Replace(back) => (dark_chrome::brush(back), back),
            Background::Keep(back) => (brush, back),
            Background::Hollow => (brush, colours.face),
        };
        if solid {
            SetBkColor(hdc, COLORREF(back));
        }
        let text = GetTextColor(hdc).0;
        SetTextColor(hdc, COLORREF(dark_text(text, back)));
        LRESULT(brush.0 as isize)
    }
}

/// What [`darken_answer`] does with the background a dialog answered.
#[derive(Debug, PartialEq, Eq)]
enum Background {
    /// A light brush: this dark colour instead.
    Replace(u32),
    /// A dark brush, kept: its colour.
    Keep(u32),
    /// No solid brush: kept, with the face behind it.
    Hollow,
}

/// [`darken_answer`]'s rule for a background, a `COLORREF` or none.
fn dark_background(solid: Option<u32>) -> Background {
    let Some(colour) = solid else {
        return Background::Hollow;
    };
    if codepp_core::colour::relative_luminance(swap_rb(colour)) < 0.5 {
        return Background::Keep(colour);
    }
    // SAFETY: takes a value.
    let window = unsafe { GetSysColor(COLOR_WINDOW) };
    Background::Replace(if colour == window {
        colours::FIELD
    } else {
        dark_chrome::colours().face
    })
}

/// [`darken_answer`]'s rule for a text colour on `back`, both
/// `COLORREF`s.
fn dark_text(text: u32, back: u32) -> u32 {
    // SAFETY: takes values.
    let defaults = unsafe { [GetSysColor(COLOR_WINDOWTEXT), GetSysColor(COLOR_BTNTEXT)] };
    if defaults.contains(&text) {
        return dark_chrome::colours().text;
    }
    swap_rb(codepp_core::colour::readable_on(
        swap_rb(text),
        swap_rb(back),
    ))
}

/// Whether the button's keyboard cues are hidden: the accelerator's
/// underline, and the focus rectangle.
fn ui_state(hwnd: HWND) -> (bool, bool) {
    // SAFETY: the message takes no pointers.
    let state = unsafe { SendMessageW(hwnd, WM_QUERYUISTATE, None, None).0 };
    (state & 0x1 != 0, state & 0x2 != 0)
}

/// The window's text.
fn text_of(hwnd: HWND) -> Vec<u16> {
    // SAFETY: the buffer is sized from the length asked for, plus the
    // NUL; a text that grew meanwhile is cut, not overrun.
    unsafe {
        // A control's caption longer than this is cut: the answer is the
        // control's own, and a plugin's bug must not size an allocation.
        let len = usize::try_from(GetWindowTextLengthW(hwnd))
            .unwrap_or(0)
            .min(4096);
        let mut buf = vec![0u16; len + 1];
        let n = usize::try_from(GetWindowTextW(hwnd, &mut buf)).unwrap_or(0);
        buf.truncate(n.min(len));
        buf
    }
}

/// The part and state a check box or radio button is drawn in, from its
/// type, its check, its push and hot state and whether it is enabled:
/// `BP_CHECKBOX` (3) or `BP_RADIOBUTTON` (2), and the state counted from
/// 1 in fours, unchecked, checked, then mixed, each normal, hot, pressed
/// and disabled.
pub(crate) fn check_part_state(kind: u32, check: u32, state: u32, enabled: bool) -> (i32, i32) {
    let radio = matches!(kind, BS_RADIOBUTTON | BS_AUTORADIOBUTTON);
    let part = if radio { 2 } else { 3 };
    // A radio button has no mixed state.
    let check = if radio { check.min(1) } else { check.min(2) };
    let step = if !enabled {
        4
    } else if state & 0x0004 != 0 {
        3
    } else if state & 0x0200 != 0 {
        2
    } else {
        1
    };
    (part, i32::try_from(check).unwrap_or(0) * 4 + step)
}

/// Where a check box's or radio button's glyph goes down its height: at
/// the top for `BS_TOP`, at the bottom for `BS_BOTTOM`, and in the middle
/// for `BS_VCENTER`, which is both, and for neither.
fn glyph_top(style: u32, height: i32, glyph: i32) -> i32 {
    match style & BS_VMASK {
        BS_TOP => 0,
        BS_BOTTOM => height - glyph,
        _ => (height - glyph) / 2,
    }
}

/// A memory DC the size of a client rectangle, painted into and then
/// copied to the window in one go, so a control drawn twice does not
/// flicker.
struct Buffer {
    dc: HDC,
    bitmap: HGDIOBJ,
    old: HGDIOBJ,
}

impl Buffer {
    /// # Safety
    ///
    /// `target` must be a valid DC.
    unsafe fn new(target: HDC, rect: &RECT) -> Option<Self> {
        // SAFETY: the caller's contract; the objects are this value's.
        unsafe {
            let dc = CreateCompatibleDC(Some(target));
            if dc.is_invalid() {
                return None;
            }
            let bitmap = CreateCompatibleBitmap(target, rect.right.max(1), rect.bottom.max(1));
            if bitmap.is_invalid() {
                let _ = DeleteDC(dc);
                return None;
            }
            let bitmap = HGDIOBJ(bitmap.0);
            let old = SelectObject(dc, bitmap);
            Some(Self { dc, bitmap, old })
        }
    }

    /// # Safety
    ///
    /// `target` must be a valid DC.
    unsafe fn copy_to(&self, target: HDC, rect: &RECT) {
        // SAFETY: the caller's contract; both DCs live.
        unsafe {
            let _ = BitBlt(
                target,
                0,
                0,
                rect.right,
                rect.bottom,
                Some(self.dc),
                0,
                0,
                SRCCOPY,
            );
        }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: the objects this value made, the bitmap deselected first.
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.dc);
        }
    }
}

/// Paints a check box or radio button dark: the box or dot from the
/// visual style, the text light, the focus rectangle around the text.
///
/// # Safety
///
/// `hwnd` must be a live button of the UI thread, `hdc` a DC for its
/// client area.
unsafe fn paint_check(hwnd: HWND, hdc: HDC) {
    let mut rect = RECT::default();
    // SAFETY: the caller's contract; every object made is freed below.
    unsafe {
        let _ = GetClientRect(hwnd, &raw mut rect);
        let Some(buffer) = Buffer::new(hdc, &rect) else {
            return;
        };
        let dc = buffer.dc;
        let colours = dark_chrome::colours();
        FillRect(dc, &raw const rect, dark_chrome::brush(colours.face));

        let style = style_of(hwnd);
        let enabled = IsWindowEnabled(hwnd).as_bool();
        let check = SendMessageW(hwnd, BM_GETCHECK, None, None).0 as u32;
        let state = SendMessageW(hwnd, BM_GETSTATE, None, None).0 as u32;
        let (part, part_state) = check_part_state(style & BS_TYPEMASK, check, state, enabled);

        let font = HGDIOBJ(SendMessageW(hwnd, WM_GETFONT, None, None).0 as *mut core::ffi::c_void);
        let old_font = (!font.is_invalid()).then(|| SelectObject(dc, font));

        let theme = OpenThemeData(Some(hwnd), w!("Button"));
        let mut glyph = SIZE { cx: 13, cy: 13 };
        if !theme.is_invalid() {
            if let Ok(size) = GetThemePartSize(theme, Some(dc), part, part_state, None, TS_DRAW) {
                glyph = size;
            }
        }
        let top = glyph_top(style, rect.bottom, glyph.cy);
        let right_button = style & BS_RIGHTBUTTON != 0;
        let left = if right_button {
            rect.right - glyph.cx
        } else {
            0
        };
        let glyph_rect = RECT {
            left,
            top,
            right: left + glyph.cx,
            bottom: top + glyph.cy,
        };
        if !theme.is_invalid() {
            let _ = DrawThemeBackground(theme, dc, part, part_state, &raw const glyph_rect, None);
            let _ = CloseThemeData(theme);
        }

        let gap = (glyph.cx / 3).max(3);
        let mut text_rect = if right_button {
            RECT {
                left: 0,
                top: 0,
                right: rect.right - glyph.cx - gap,
                bottom: rect.bottom,
            }
        } else {
            RECT {
                left: glyph.cx + gap,
                top: 0,
                right: rect.right,
                bottom: rect.bottom,
            }
        };
        let (hide_accel, hide_focus) = ui_state(hwnd);
        let mut format = DT_LEFT;
        format |= if style & BS_MULTILINE != 0 {
            DT_WORDBREAK
        } else {
            DT_SINGLELINE | DT_VCENTER
        };
        if hide_accel {
            format |= DT_HIDEPREFIX;
        }
        let mut text = text_of(hwnd);
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(
            dc,
            COLORREF(if enabled {
                colours.text
            } else {
                colours.dim_text
            }),
        );
        DrawTextW(dc, &mut text, &raw mut text_rect, format);
        if GetFocus() == hwnd && !hide_focus && !text.is_empty() {
            let mut measured = text_rect;
            DrawTextW(dc, &mut text, &raw mut measured, format | DT_CALCRECT);
            let height = measured.bottom - measured.top;
            let focus = RECT {
                left: measured.left - 1,
                top: (text_rect.top + text_rect.bottom - height) / 2 - 1,
                right: measured.right + 1,
                bottom: (text_rect.top + text_rect.bottom + height) / 2 + 1,
            };
            let _ = DrawFocusRect(dc, &raw const focus);
        }
        if let Some(old) = old_font {
            SelectObject(dc, old);
        }
        buffer.copy_to(hdc, &rect);
    }
}

/// Paints a group box dark: the frame in the edge colour, the caption
/// light on the dialog's background. The inside is left to what is
/// behind it.
///
/// # Safety
///
/// As [`paint_check`], for a group box.
unsafe fn paint_group(hwnd: HWND, hdc: HDC) {
    let mut rect = RECT::default();
    // SAFETY: the caller's contract; the font is put back.
    unsafe {
        let _ = GetClientRect(hwnd, &raw mut rect);
        let colours = dark_chrome::colours();
        let font = HGDIOBJ(SendMessageW(hwnd, WM_GETFONT, None, None).0 as *mut core::ffi::c_void);
        let old_font = (!font.is_invalid()).then(|| SelectObject(hdc, font));
        let mut text = text_of(hwnd);
        let mut measured = RECT::default();
        DrawTextW(
            hdc,
            &mut text,
            &raw mut measured,
            DT_SINGLELINE | DT_CALCRECT,
        );
        let line = if text.is_empty() {
            0
        } else {
            (measured.bottom - measured.top) / 2
        };
        // The band the caption sits in, cleared first, so a shorter
        // caption leaves nothing of a longer one behind, but for the
        // controls that sit on it, a check box used as the caption say.
        let band = RECT {
            bottom: measured.bottom.max(line + 1),
            ..rect
        };
        let saved = SaveDC(hdc);
        clip_out_siblings(hwnd, hdc, &band);
        FillRect(hdc, &raw const band, dark_chrome::brush(colours.face));
        let _ = RestoreDC(hdc, saved);
        let frame = RECT { top: line, ..rect };
        FrameRect(hdc, &raw const frame, dark_chrome::brush(colours::EDGE));
        if !text.is_empty() {
            let inset = 8;
            let mut caption = RECT {
                left: inset,
                top: 0,
                right: (inset + measured.right + 4).min(rect.right),
                bottom: measured.bottom,
            };
            FillRect(hdc, &raw const caption, dark_chrome::brush(colours.face));
            caption.left += 2;
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(
                hdc,
                COLORREF(if IsWindowEnabled(hwnd).as_bool() {
                    colours.text
                } else {
                    colours.dim_text
                }),
            );
            let hide = if ui_state(hwnd).0 {
                DT_HIDEPREFIX
            } else {
                DT_LEFT
            };
            DrawTextW(hdc, &mut text, &raw mut caption, DT_SINGLELINE | hide);
        }
        if let Some(old) = old_font {
            SelectObject(hdc, old);
        }
    }
}

/// Paints a tab control dark: its tabs, the selected one in the
/// dialog's colour and joined to the page below, the others a step
/// lighter, and a frame round the page.
///
/// # Safety
///
/// As [`paint_check`], for a tab control.
unsafe fn paint_tab(hwnd: HWND, hdc: HDC) {
    let mut rect = RECT::default();
    // SAFETY: the caller's contract; the buffer's objects are freed when
    // it drops, and the font is put back.
    unsafe {
        let _ = GetClientRect(hwnd, &raw mut rect);
        let Some(buffer) = Buffer::new(hdc, &rect) else {
            return;
        };
        let dc = buffer.dc;
        let c = dark_chrome::colours();
        FillRect(dc, &raw const rect, dark_chrome::brush(c.face));
        let count = SendMessageW(hwnd, TCM_GETITEMCOUNT, None, None).0;
        let selected = SendMessageW(hwnd, TCM_GETCURSEL, None, None).0;
        let font = HGDIOBJ(SendMessageW(hwnd, WM_GETFONT, None, None).0 as *mut core::ffi::c_void);
        let old_font = (!font.is_invalid()).then(|| SelectObject(dc, font));
        SetBkMode(dc, TRANSPARENT);
        // The page: below the lowest row of tabs.
        let mut row_bottom = 0;
        let mut tabs = Vec::new();
        for i in 0..count.clamp(0, 256) {
            let mut tab = RECT::default();
            let got = SendMessageW(
                hwnd,
                TCM_GETITEMRECT,
                Some(WPARAM(i as usize)),
                Some(LPARAM((&raw mut tab) as isize)),
            );
            if got.0 != 0 {
                row_bottom = row_bottom.max(tab.bottom);
                tabs.push((i, tab));
            }
        }
        let page = RECT {
            top: row_bottom,
            ..rect
        };
        FrameRect(dc, &raw const page, dark_chrome::brush(colours::EDGE));
        for (i, tab) in tabs {
            let current = i == selected;
            let mut cell = tab;
            if current {
                // Reaches over the page's frame, which it hides below it.
                cell.bottom += 1;
            }
            FillRect(
                dc,
                &raw const cell,
                dark_chrome::brush(if current { c.face } else { c.raised }),
            );
            FrameRect(dc, &raw const cell, dark_chrome::brush(colours::EDGE));
            if current {
                let join = RECT {
                    left: cell.left + 1,
                    top: cell.bottom - 1,
                    right: cell.right - 1,
                    bottom: cell.bottom,
                };
                FillRect(dc, &raw const join, dark_chrome::brush(c.face));
            }
            let mut text = [0u16; 128];
            let mut item = TCITEMW {
                mask: TCIF_TEXT,
                pszText: windows::core::PWSTR(text.as_mut_ptr()),
                cchTextMax: 127,
                ..Default::default()
            };
            let ok = SendMessageW(
                hwnd,
                TCM_GETITEMW,
                Some(WPARAM(i as usize)),
                Some(LPARAM((&raw mut item) as isize)),
            );
            if ok.0 != 0 {
                // The control may have pointed `pszText` at text of its
                // own, NUL-terminated as this buffer is.
                let source = if item.pszText.is_null() {
                    &text[..0]
                } else {
                    let p = item.pszText.0;
                    let mut n = 0;
                    while n < 127 && *p.add(n) != 0 {
                        n += 1;
                    }
                    std::slice::from_raw_parts(p, n)
                };
                let mut label = source.to_vec();
                SetTextColor(dc, COLORREF(if current { c.text } else { c.dim_text }));
                let mut at = tab;
                DrawTextW(
                    dc,
                    &mut label,
                    &raw mut at,
                    DT_SINGLELINE | DT_VCENTER | DT_CENTER,
                );
            }
        }
        if let Some(old) = old_font {
            SelectObject(dc, old);
        }
        buffer.copy_to(hdc, &rect);
    }
}

/// Whether the tab paint draws this tab control right: tabs along the
/// top, drawn as tabs, with text and no images, and not owner-drawn.
fn tab_can_paint(hwnd: HWND) -> bool {
    // SAFETY: takes any window; the message takes no pointer.
    let images = unsafe { SendMessageW(hwnd, TCM_GETIMAGELIST, None, None).0 };
    style_of(hwnd) & (TCS_BOTTOM | TCS_VERTICAL | TCS_BUTTONS | TCS_OWNERDRAWFIXED) == 0
        && images == 0
}

/// Whether the check paint draws this button right: text, not an icon or
/// a bitmap.
fn check_can_paint(hwnd: HWND) -> bool {
    style_of(hwnd) & (BS_ICON | BS_BITMAP) == 0
}

/// A tab control's subclass, as [`check_proc`].
unsafe extern "system" fn tab_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    // SAFETY: as above.
    unsafe {
        control_proc(
            hwnd,
            msg,
            wparam,
            lparam,
            id,
            tab_proc,
            paint_tab,
            true,
            tab_can_paint,
        )
    }
}

/// Paints into the DC a `WM_PAINT` or `WM_PRINTCLIENT` gives.
///
/// # Safety
///
/// `hwnd` must be a live window of the UI thread; for `WM_PRINTCLIENT`,
/// `wparam` the DC it carries.
unsafe fn paint_with(hwnd: HWND, msg: u32, wparam: WPARAM, paint: unsafe fn(HWND, HDC)) {
    // SAFETY: the caller's contract.
    unsafe {
        if msg == WM_PRINTCLIENT {
            paint(hwnd, HDC(wparam.0 as *mut core::ffi::c_void));
        } else {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &raw mut ps);
            if !hdc.is_invalid() {
                paint(hwnd, hdc);
            }
            let _ = EndPaint(hwnd, &raw const ps);
        }
    }
}

/// Takes out of `hdc`'s clip region the parts of `band`, in `hwnd`'s
/// client coordinates, that `hwnd`'s visible sibling windows cover, at
/// most 256 of them. A sibling that covers the whole of `hwnd`, an outer
/// group box or a tab control behind a page, is passed over: it is
/// behind `hwnd`, not on its caption line.
///
/// # Safety
///
/// `hdc` must be a DC for `hwnd`'s client area.
unsafe fn clip_out_siblings(hwnd: HWND, hdc: HDC, band: &RECT) {
    // SAFETY: the caller's contract; the window functions take any value,
    // and the rectangles outlive the calls.
    unsafe {
        let mut own = RECT::default();
        let _ = GetWindowRect(hwnd, &raw mut own);
        let mut sibling = GetWindow(hwnd, GW_HWNDFIRST).ok();
        for _ in 0..256 {
            let Some(other) = sibling else {
                break;
            };
            let mut r = RECT::default();
            // The window's own bit: siblings share a parent, and a
            // dialog not yet shown still has its controls' places.
            if other != hwnd
                && style_of(other) & WS_VISIBLE.0 != 0
                && GetWindowRect(other, &raw mut r).is_ok()
                && !(r.left <= own.left
                    && r.top <= own.top
                    && r.right >= own.right
                    && r.bottom >= own.bottom)
            {
                let mut points = [
                    POINT {
                        x: r.left,
                        y: r.top,
                    },
                    POINT {
                        x: r.right,
                        y: r.bottom,
                    },
                ];
                let _ = MapWindowPoints(None, Some(hwnd), &mut points);
                if points[0].x < band.right
                    && points[1].x > band.left
                    && points[0].y < band.bottom
                    && points[1].y > band.top
                {
                    let _ =
                        ExcludeClipRect(hdc, points[0].x, points[0].y, points[1].x, points[1].y);
                }
            }
            sibling = GetWindow(other, GW_HWNDNEXT).ok();
        }
    }
}

/// Whether a message changes how a button looks without the button
/// asking to be painted: after it, the button is repainted.
fn changes_look(msg: u32) -> bool {
    matches!(
        msg,
        WM_ENABLE
            | WM_SETTEXT
            | WM_SETFOCUS
            | WM_KILLFOCUS
            | WM_UPDATEUISTATE
            | BM_SETCHECK
            | BM_SETSTATE
    )
}

/// A check box's or radio button's subclass: painted here in the dark
/// scheme, passed on in the light one.
unsafe extern "system" fn check_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    // SAFETY: a subclass procedure on this window's thread.
    unsafe {
        control_proc(
            hwnd,
            msg,
            wparam,
            lparam,
            id,
            check_proc,
            paint_check,
            true,
            check_can_paint,
        )
    }
}

/// `SS_ETCHEDHORZ`, `SS_ETCHEDVERT` and `SS_ETCHEDFRAME`, in a static's
/// `SS_TYPEMASK`.
const SS_TYPEMASK: u32 = 0x1F;
const SS_ETCHEDHORZ: u32 = 0x10;
const SS_ETCHEDVERT: u32 = 0x11;
const SS_ETCHEDFRAME: u32 = 0x12;

/// Which of the etched lines a static with `style` draws, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Etched {
    Horizontal,
    Vertical,
    Frame,
}

fn etched(style: u32) -> Option<Etched> {
    match style & SS_TYPEMASK {
        SS_ETCHEDHORZ => Some(Etched::Horizontal),
        SS_ETCHEDVERT => Some(Etched::Vertical),
        SS_ETCHEDFRAME => Some(Etched::Frame),
        _ => None,
    }
}

/// An etched static's line in the dark scheme: one pixel of the border
/// grey where Windows draws a white and a grey line. Its inside is left
/// as it is, as Windows leaves it.
///
/// # Safety
///
/// `hwnd` must be a live static of the UI thread, `hdc` a DC for it.
unsafe fn paint_etched(hwnd: HWND, hdc: HDC) {
    let mut rect = RECT::default();
    // SAFETY: the caller's contract; the rectangles outlive the calls.
    unsafe {
        let _ = GetClientRect(hwnd, &raw mut rect);
        let brush = dark_chrome::brush(colours::EDGE);
        match etched(style_of(hwnd)) {
            Some(Etched::Frame) => {
                FrameRect(hdc, &raw const rect, brush);
            }
            Some(Etched::Horizontal) => {
                let line = RECT {
                    bottom: rect.top + 1,
                    ..rect
                };
                FillRect(hdc, &raw const line, brush);
            }
            Some(Etched::Vertical) => {
                let line = RECT {
                    right: rect.left + 1,
                    ..rect
                };
                FillRect(hdc, &raw const line, brush);
            }
            None => {}
        }
    }
}

/// An etched static's subclass, as [`check_proc`].
unsafe extern "system" fn etched_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    // SAFETY: as above.
    unsafe {
        control_proc(
            hwnd,
            msg,
            wparam,
            lparam,
            id,
            etched_proc,
            paint_etched,
            false,
            |hwnd| etched(style_of(hwnd)).is_some(),
        )
    }
}

/// A group box's subclass, as [`check_proc`].
unsafe extern "system" fn group_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    // SAFETY: as above.
    unsafe {
        control_proc(
            hwnd,
            msg,
            wparam,
            lparam,
            id,
            group_proc,
            paint_group,
            false,
            |_| true,
        )
    }
}

type SubclassFn = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM, usize, usize) -> LRESULT;

/// The body the painting subclasses share. `opaque` says the paint fills
/// the whole control, so its own erase is skipped; `can_paint` says
/// whether this control is one the paint draws right, and one it is not
/// is left to Windows.
///
/// # Safety
///
/// A subclass procedure's: called by Windows for `hwnd` on its thread.
#[allow(clippy::too_many_arguments)]
unsafe fn control_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    me: SubclassFn,
    paint: unsafe fn(HWND, HDC),
    opaque: bool,
    can_paint: fn(HWND) -> bool,
) -> LRESULT {
    // SAFETY: the caller's contract.
    unsafe {
        if msg == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(hwnd, Some(me), id);
            return DefSubclassProc(hwnd, msg, wparam, lparam);
        }
        if !dark_chrome::is_dark() {
            return DefSubclassProc(hwnd, msg, wparam, lparam);
        }
        // Asked only for the messages that paint: `can_paint` may send
        // the control a message of its own, which comes back here.
        let paints = matches!(msg, WM_PAINT | WM_PRINTCLIENT | WM_ERASEBKGND) || changes_look(msg);
        if paints && !can_paint(hwnd) {
            return DefSubclassProc(hwnd, msg, wparam, lparam);
        }
        match msg {
            WM_PAINT | WM_PRINTCLIENT => {
                paint_with(hwnd, msg, wparam, paint);
                LRESULT(0)
            }
            WM_ERASEBKGND if opaque => LRESULT(1),
            _ if changes_look(msg) => {
                let answer = DefSubclassProc(hwnd, msg, wparam, lparam);
                let _ = InvalidateRect(Some(hwnd), None, false);
                answer
            }
            _ => DefSubclassProc(hwnd, msg, wparam, lparam),
        }
    }
}

/// The colours of an edit's or list box's border in the dark scheme: the
/// outer line, then the inner one, which joins the field.
fn border_colours(focused: bool, enabled: bool, read_only: bool) -> (u32, u32) {
    let edge = if focused && enabled {
        colours::EDGE_FOCUS
    } else {
        colours::EDGE
    };
    let inner = if enabled && !read_only {
        colours::FIELD
    } else {
        dark_chrome::colours().face
    };
    (edge, inner)
}

/// An edit's or list box's subclass, for one with a client edge: in the
/// dark scheme its two-pixel edge is drawn over, a line in the edge
/// colour and one in the field's, after Windows has drawn the rest of its
/// frame, scroll bars included.
unsafe extern "system" fn border_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    // SAFETY: a subclass procedure on this window's thread.
    unsafe {
        if msg == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(hwnd, Some(border_proc), id);
            return DefSubclassProc(hwnd, msg, wparam, lparam);
        }
        if !dark_chrome::is_dark() {
            return DefSubclassProc(hwnd, msg, wparam, lparam);
        }
        match msg {
            WM_NCPAINT => {
                let answer = DefSubclassProc(hwnd, msg, wparam, lparam);
                paint_border(hwnd);
                answer
            }
            WM_SETFOCUS | WM_KILLFOCUS | WM_ENABLE => {
                let answer = DefSubclassProc(hwnd, msg, wparam, lparam);
                let _ = RedrawWindow(Some(hwnd), None, None, RDW_FRAME | RDW_INVALIDATE);
                answer
            }
            _ => DefSubclassProc(hwnd, msg, wparam, lparam),
        }
    }
}

/// Draws an edit's or list box's border dark.
///
/// # Safety
///
/// `hwnd` must be a live window of the UI thread with a client edge.
unsafe fn paint_border(hwnd: HWND) {
    // SAFETY: the caller's contract; the window DC is released.
    unsafe {
        let mut window = RECT::default();
        if GetWindowRect(hwnd, &raw mut window).is_err() {
            return;
        }
        let outer = RECT {
            left: 0,
            top: 0,
            right: window.right - window.left,
            bottom: window.bottom - window.top,
        };
        let inner = RECT {
            left: 1,
            top: 1,
            right: outer.right - 1,
            bottom: outer.bottom - 1,
        };
        let (edge, fill) = border_colours(
            GetFocus() == hwnd,
            IsWindowEnabled(hwnd).as_bool(),
            style_of(hwnd) & ES_READONLY != 0 && class_name(hwnd).eq_ignore_ascii_case("edit"),
        );
        let dc = GetWindowDC(Some(hwnd));
        if dc.is_invalid() {
            return;
        }
        FrameRect(dc, &raw const outer, dark_chrome::brush(edge));
        FrameRect(dc, &raw const inner, dark_chrome::brush(fill));
        ReleaseDC(Some(hwnd), dc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WS_CHILD, WS_POPUP,
        WS_VISIBLE,
    };

    /// A window of `class` on this thread, with `style`.
    fn window(class: PCWSTR, parent: Option<HWND>, style: u32, ex: u32) -> HWND {
        // SAFETY: a system class; the window is destroyed by the test.
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(ex),
                class,
                w!("x"),
                WINDOW_STYLE(style),
                0,
                0,
                120,
                40,
                parent,
                None,
                None,
                None,
            )
            .expect("a window")
        }
    }

    fn destroy(hwnd: HWND) {
        // SAFETY: a window this test made, on this thread.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }

    #[test]
    fn the_flags_answered_are_notepad_plus_plus_s() {
        let main = window(w!("STATIC"), None, WS_POPUP.0, 0);
        let captioned = || window(w!("STATIC"), None, WS_POPUP.0 | WS_CAPTION.0, 0);
        // SAFETY: windows of this thread, no state anywhere.
        unsafe {
            assert_eq!(subclass_and_theme(main, HWND::default(), 0x0B), 0);
            let plain = window(w!("STATIC"), None, WS_POPUP.0, 0);
            assert_eq!(subclass_and_theme(main, plain, 0), 0, "no flag known");
            assert_eq!(subclass_and_theme(main, plain, 0x20), 0, "no flag known");
            assert_eq!(
                subclass_and_theme(main, plain, 0x0B),
                0x07,
                "no caption, no title bar"
            );
            assert_eq!(subclass_and_theme(main, plain, 0x1F), 0x17);
            destroy(plain);
            for (asked, answered) in [(0x01, 0x01), (0x02, 0x06), (0x04, 0x04), (0x10, 0x10)] {
                let d = captioned();
                assert_eq!(subclass_and_theme(main, d, asked), answered, "{asked:#x}");
                destroy(d);
            }
            // The title bar is answered where DWM takes it, which a
            // session with DWM does for a captioned window.
            let d = captioned();
            let title = subclass_and_theme(main, d, 0x08);
            assert!(title == 0x08 || title == 0, "{title:#x}");
            let init = subclass_and_theme(main, d, 0x0B);
            assert_eq!(init & 0x07, 0x07);
            assert_eq!(init & 0x08, title);
            destroy(d);
            assert_eq!(subclass_and_theme(main, main, 0x0B), 0, "the main window");
        }
        destroy(main);
    }

    #[test]
    fn a_window_of_another_thread_or_the_host_is_refused() {
        let main = window(w!("STATIC"), None, WS_POPUP.0, 0);
        // A live window of another thread, kept alive until the test has
        // asked: its thread waits for the word to destroy it.
        let (made_tx, made_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let other = std::thread::spawn(move || {
            let hwnd = window(w!("STATIC"), None, WS_POPUP.0, 0);
            made_tx.send(hwnd.0 as isize).expect("the test");
            let _ = done_rx.recv();
            destroy(hwnd);
        });
        let hwnd = HWND(made_rx.recv().expect("the window") as *mut core::ffi::c_void);
        // SAFETY: as above; the other thread's window is only asked about.
        unsafe {
            assert!(
                IsWindow(Some(hwnd)).as_bool(),
                "the other thread's window lives"
            );
            assert_eq!(subclass_and_theme(main, hwnd, 0x0B), 0);
        }
        done_tx.send(()).expect("the thread");
        other.join().expect("the thread");
        assert!(is_host_window(main, main));
        destroy(main);
    }

    #[test]
    fn a_control_of_another_thread_is_left_alone() {
        use windows::Win32::UI::Controls::LVM_GETBKCOLOR;
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, PeekMessageW, MSG, PM_REMOVE,
        };
        let d = window(w!("STATIC"), None, WS_POPUP.0, 0);
        let parent = d.0 as isize;
        let (made_tx, made_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        // A list view of another thread inside the dialog, its thread
        // answering whatever is sent to it until the test is done.
        let other = std::thread::spawn(move || {
            let list = window(
                w!("SysListView32"),
                Some(HWND(parent as *mut core::ffi::c_void)),
                WS_CHILD.0,
                0,
            );
            made_tx.send(list.0 as isize).expect("the test");
            while done_rx.try_recv().is_err() {
                let mut msg = MSG::default();
                // SAFETY: this thread's own queue.
                unsafe {
                    while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&raw const msg);
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            destroy(list);
        });
        // The child's creation sends the dialog messages, so this thread
        // answers them while it waits.
        let list = loop {
            if let Ok(list) = made_rx.try_recv() {
                break HWND(list as *mut core::ffi::c_void);
            }
            let mut msg = MSG::default();
            // SAFETY: this thread's own queue.
            unsafe {
                while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&raw const msg);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        };
        // SAFETY: windows of this thread, and a query of the other
        // thread's list, whose thread answers it.
        let bk = unsafe {
            dark_chrome::set_dark_for_test(true);
            subclass_and_theme(HWND::default(), d, 0x0B);
            dark_chrome::set_dark_for_test(false);
            SendMessageW(list, LVM_GETBKCOLOR, None, None).0 as u32
        };
        done_tx.send(()).expect("the thread");
        // The list's destruction sends the dialog messages too.
        while !other.is_finished() {
            let mut msg = MSG::default();
            // SAFETY: this thread's own queue.
            unsafe {
                while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&raw const msg);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        other.join().expect("the thread");
        destroy(d);
        assert_ne!(bk, dark_chrome::colours().view, "not styled across threads");
    }

    #[test]
    fn a_subclassed_window_is_recorded_until_it_is_destroyed() {
        let main = window(w!("STATIC"), None, WS_POPUP.0, 0);
        let d = window(w!("STATIC"), None, WS_POPUP.0, 0);
        // SAFETY: as above.
        unsafe {
            assert_eq!(subclass_and_theme(main, d, THEME_CHILDREN), THEME_CHILDREN);
            assert!(
                !is_recorded(d),
                "no parent subclass, nothing to forget it by"
            );
            subclass_and_theme(main, d, 0x0B);
            assert!(is_recorded(d));
        }
        destroy(d);
        assert!(!is_recorded(d));
        destroy(main);
    }

    #[test]
    fn the_dialog_colours_its_controls_only_in_the_dark_scheme() {
        let main = window(w!("STATIC"), None, WS_POPUP.0, 0);
        let d = window(w!("STATIC"), None, WS_POPUP.0, 0);
        let edit = window(w!("EDIT"), Some(d), WS_CHILD.0 | WS_VISIBLE.0, 0);
        let link = window(w!("STATIC"), Some(d), WS_CHILD.0, 0);
        // SAFETY: as above; the DC is this test's.
        unsafe {
            subclass_and_theme(main, d, SUBCLASS_PARENT);
            let dc = CreateCompatibleDC(None);
            let ask = |msg: u32, control: HWND| {
                SendMessageW(
                    d,
                    msg,
                    Some(WPARAM(dc.0 as usize)),
                    Some(LPARAM(control.0 as isize)),
                )
                .0
            };
            dark_chrome::set_dark_for_test(true);
            assert_eq!(
                ask(WM_CTLCOLOREDIT, edit),
                dark_chrome::brush(colours::FIELD).0 as isize
            );
            assert_eq!(
                windows::Win32::Graphics::Gdi::GetTextColor(dc).0,
                dark_chrome::colours().text
            );
            assert_eq!(
                ask(WM_CTLCOLORSTATIC, link),
                dark_chrome::brush(dark_chrome::colours().face).0 as isize
            );
            dark_chrome::set_dark_for_test(false);
            assert_ne!(
                ask(WM_CTLCOLOREDIT, edit),
                dark_chrome::brush(colours::FIELD).0 as isize
            );
            let _ = DeleteDC(dc);
        }
        destroy(d);
        destroy(main);
    }

    #[test]
    fn ctl_colours_by_control() {
        let c = dark_chrome::colours();
        assert_eq!(
            ctl_colours(WM_CTLCOLOREDIT, "Edit", true, false),
            (c.text, colours::FIELD)
        );
        assert_eq!(
            ctl_colours(WM_CTLCOLORLISTBOX, "ComboLBox", true, false),
            (c.text, colours::FIELD)
        );
        assert_eq!(
            ctl_colours(WM_CTLCOLORSTATIC, "SysLink", true, false),
            (colours::LINK, c.face)
        );
        assert_eq!(
            ctl_colours(WM_CTLCOLORSTATIC, "Edit", true, true),
            (c.text, c.face)
        );
        assert_eq!(
            ctl_colours(WM_CTLCOLORSTATIC, "Edit", false, false),
            (c.text, c.face)
        );
        assert_eq!(
            ctl_colours(WM_CTLCOLORSTATIC, "Static", true, false),
            (c.text, c.face)
        );
        assert_eq!(
            ctl_colours(WM_CTLCOLORDLG, "#32770", true, false),
            (c.text, c.face)
        );
    }

    #[test]
    fn the_colours_are_readable() {
        use codepp_core::colour::{contrast_ratio, to_colorref, MIN_TEXT_CONTRAST};
        let ratio = |a: u32, b: u32| contrast_ratio(to_colorref(a), to_colorref(b));
        let c = dark_chrome::colours();
        assert!(ratio(c.text, colours::FIELD) >= MIN_TEXT_CONTRAST);
        assert!(ratio(colours::LINK, c.face) >= MIN_TEXT_CONTRAST);
        assert!(ratio(c.dim_text, c.face) >= MIN_TEXT_CONTRAST);
    }

    #[test]
    fn a_check_box_is_drawn_in_its_part_and_state() {
        // Unchecked, checked and mixed, each normal, hot, pressed and
        // disabled.
        assert_eq!(check_part_state(BS_AUTOCHECKBOX, 0, 0, true), (3, 1));
        assert_eq!(check_part_state(BS_AUTOCHECKBOX, 1, 0x0200, true), (3, 6));
        assert_eq!(check_part_state(BS_AUTO3STATE, 2, 0x0004, true), (3, 11));
        assert_eq!(check_part_state(BS_CHECKBOX, 1, 0, false), (3, 8));
        assert_eq!(check_part_state(BS_AUTORADIOBUTTON, 1, 0, true), (2, 5));
        assert_eq!(
            check_part_state(BS_RADIOBUTTON, 2, 0, true),
            (2, 5),
            "no mixed radio"
        );
    }

    #[test]
    fn a_border_s_colours() {
        let face = dark_chrome::colours().face;
        assert_eq!(
            border_colours(true, true, false),
            (colours::EDGE_FOCUS, colours::FIELD)
        );
        assert_eq!(
            border_colours(false, true, false),
            (colours::EDGE, colours::FIELD)
        );
        assert_eq!(border_colours(true, false, false), (colours::EDGE, face));
        assert_eq!(border_colours(false, true, true), (colours::EDGE, face));
    }

    #[test]
    fn a_dark_check_box_paints_its_whole_area() {
        let parent = window(w!("STATIC"), None, WS_POPUP.0, 0);
        let check = window(
            w!("BUTTON"),
            Some(parent),
            WS_CHILD.0 | WS_VISIBLE.0 | BS_AUTOCHECKBOX,
            0,
        );
        // SAFETY: windows and DCs of this test.
        unsafe {
            let _ = SetWindowSubclass(check, Some(check_proc), SUBCLASS_ID, 0);
            let screen = windows::Win32::Graphics::Gdi::GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            let bitmap = CreateCompatibleBitmap(screen, 120, 40);
            let old = SelectObject(dc, HGDIOBJ(bitmap.0));
            let corner = |dc: HDC| windows::Win32::Graphics::Gdi::GetPixel(dc, 118, 2).0;
            dark_chrome::set_dark_for_test(true);
            SendMessageW(
                check,
                WM_PRINTCLIENT,
                Some(WPARAM(dc.0 as usize)),
                Some(LPARAM(4)),
            );
            assert_eq!(corner(dc), dark_chrome::colours().face);
            dark_chrome::set_dark_for_test(false);
            let all = RECT {
                left: 0,
                top: 0,
                right: 120,
                bottom: 40,
            };
            FillRect(dc, &raw const all, dark_chrome::brush(0x0012_3456));
            SendMessageW(
                check,
                WM_PRINTCLIENT,
                Some(WPARAM(dc.0 as usize)),
                Some(LPARAM(4)),
            );
            assert_ne!(
                corner(dc),
                dark_chrome::colours().face,
                "light: Windows paints it"
            );
            SelectObject(dc, old);
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(dc);
            ReleaseDC(None, screen);
        }
        destroy(parent);
    }

    #[test]
    fn a_group_box_clears_its_caption_line_but_for_a_control_on_it() {
        use windows::Win32::UI::WindowsAndMessaging::{SetWindowPos, SWP_NOZORDER};
        let parent = window(w!("STATIC"), None, WS_POPUP.0, 0);
        let group = window(w!("BUTTON"), Some(parent), WS_CHILD.0 | BS_GROUPBOX, 0);
        let check = window(
            w!("BUTTON"),
            Some(parent),
            WS_CHILD.0 | WS_VISIBLE.0 | BS_AUTOCHECKBOX,
            0,
        );
        // SAFETY: windows and DCs of this test.
        unsafe {
            let _ = SetWindowPos(check, None, 60, 0, 40, 10, SWP_NOZORDER);
            // An outer group box around this one, which is behind it.
            let outer = window(
                w!("BUTTON"),
                Some(parent),
                WS_CHILD.0 | WS_VISIBLE.0 | BS_GROUPBOX,
                0,
            );
            let _ = SetWindowPos(outer, None, -5, -5, 130, 50, SWP_NOZORDER);
            let _ = SetWindowSubclass(group, Some(group_proc), SUBCLASS_ID, 0);
            let screen = windows::Win32::Graphics::Gdi::GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            let bitmap = CreateCompatibleBitmap(screen, 120, 40);
            let old = SelectObject(dc, HGDIOBJ(bitmap.0));
            let all = RECT {
                left: 0,
                top: 0,
                right: 120,
                bottom: 40,
            };
            FillRect(dc, &raw const all, dark_chrome::brush(0x0012_3456));
            dark_chrome::set_dark_for_test(true);
            SendMessageW(
                group,
                WM_PRINTCLIENT,
                Some(WPARAM(dc.0 as usize)),
                Some(LPARAM(4)),
            );
            dark_chrome::set_dark_for_test(false);
            let pixel = |x, y| windows::Win32::Graphics::Gdi::GetPixel(dc, x, y).0;
            assert_eq!(
                pixel(110, 2),
                dark_chrome::colours().face,
                "the band cleared"
            );
            assert_eq!(pixel(80, 2), 0x0012_3456, "the check box's area left alone");
            SelectObject(dc, old);
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(dc);
            ReleaseDC(None, screen);
        }
        destroy(parent);
    }

    #[test]
    fn a_dark_progress_bar_draws_its_bar_on_the_field() {
        let parent = window(w!("STATIC"), None, WS_POPUP.0, 0);
        let bar = window(
            w!("msctls_progress32"),
            Some(parent),
            WS_CHILD.0 | WS_VISIBLE.0,
            0,
        );
        // SAFETY: windows and DCs of this test.
        unsafe {
            SendMessageW(
                bar,
                windows::Win32::UI::Controls::PBM_SETPOS,
                Some(WPARAM(50)),
                None,
            );
            progress_colours(bar, true);
            let screen = windows::Win32::Graphics::Gdi::GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            let bitmap = CreateCompatibleBitmap(screen, 120, 40);
            let old = SelectObject(dc, HGDIOBJ(bitmap.0));
            // A real paint erases first, which is where a classic
            // progress bar draws its background.
            SendMessageW(bar, WM_ERASEBKGND, Some(WPARAM(dc.0 as usize)), None);
            SendMessageW(
                bar,
                WM_PRINTCLIENT,
                Some(WPARAM(dc.0 as usize)),
                Some(LPARAM(4)),
            );
            let at = |x| windows::Win32::Graphics::Gdi::GetPixel(dc, x, 20).0;
            assert_eq!(at(20), colours::BAR, "the bar, in its first half");
            assert_eq!(at(100), colours::FIELD, "the rest, on the field");
            SelectObject(dc, old);
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(dc);
            ReleaseDC(None, screen);
        }
        destroy(parent);
    }

    #[test]
    fn a_scheme_change_restyles_a_themed_dialog_s_controls() {
        use windows::Win32::UI::Controls::LVM_GETBKCOLOR;
        let main = window(w!("STATIC"), None, WS_POPUP.0, 0);
        let d = window(w!("STATIC"), None, WS_POPUP.0, 0);
        let list = window(w!("SysListView32"), Some(d), WS_CHILD.0, 0);
        let bk = || {
            // SAFETY: a live list view of this thread.
            unsafe { SendMessageW(list, LVM_GETBKCOLOR, None, None).0 as u32 }
        };
        // SAFETY: windows of this thread.
        unsafe {
            dark_chrome::set_dark_for_test(true);
            apply();
            assert_eq!(
                subclass_and_theme(main, d, 0x0B) & THEME_CHILDREN,
                THEME_CHILDREN
            );
            assert_eq!(bk(), dark_chrome::colours().view);
            dark_chrome::set_dark_for_test(false);
            apply();
            assert_ne!(bk(), dark_chrome::colours().view, "light again");
            let made_since = window(w!("SysListView32"), Some(d), WS_CHILD.0, 0);
            dark_chrome::set_dark_for_test(true);
            apply();
            assert_eq!(bk(), dark_chrome::colours().view, "dark again");
            assert_eq!(
                SendMessageW(made_since, LVM_GETBKCOLOR, None, None).0 as u32,
                dark_chrome::colours().view,
                "a control made since is styled too"
            );
            dark_chrome::set_dark_for_test(false);
            apply();
        }
        destroy(d);
        destroy(main);
    }

    #[test]
    fn a_window_themed_only_once_is_not_restyled_at_a_change() {
        use windows::Win32::UI::Controls::LVM_GETBKCOLOR;
        let main = window(w!("STATIC"), None, WS_POPUP.0, 0);
        let d = window(w!("STATIC"), None, WS_POPUP.0, 0);
        let list = window(w!("SysListView32"), Some(d), WS_CHILD.0, 0);
        // SAFETY: windows of this thread.
        unsafe {
            dark_chrome::set_dark_for_test(false);
            apply();
            subclass_and_theme(main, d, THEME_CHILDREN);
            let light = SendMessageW(list, LVM_GETBKCOLOR, None, None).0 as u32;
            dark_chrome::set_dark_for_test(true);
            apply();
            assert_eq!(
                SendMessageW(list, LVM_GETBKCOLOR, None, None).0 as u32,
                light,
                "no parent subclass: the plugin restyles it, as in Notepad++"
            );
            dark_chrome::set_dark_for_test(false);
            apply();
        }
        destroy(d);
        destroy(main);
    }

    #[test]
    fn a_dark_tab_control_paints_its_strip_and_page() {
        use windows::Win32::UI::Controls::{TCIF_TEXT, TCITEMW, TCM_INSERTITEMW};
        let parent = window(w!("STATIC"), None, WS_POPUP.0, 0);
        let tab = window(
            w!("SysTabControl32"),
            Some(parent),
            WS_CHILD.0 | WS_VISIBLE.0,
            0,
        );
        let mut name: Vec<u16> = "One".encode_utf16().chain([0]).collect();
        // SAFETY: windows and DCs of this test; `item` outlives the call.
        unsafe {
            let item = TCITEMW {
                mask: TCIF_TEXT,
                pszText: windows::core::PWSTR(name.as_mut_ptr()),
                ..Default::default()
            };
            SendMessageW(
                tab,
                TCM_INSERTITEMW,
                Some(WPARAM(0)),
                Some(LPARAM((&raw const item) as isize)),
            );
            let _ = SetWindowSubclass(tab, Some(tab_proc), SUBCLASS_ID, 0);
            let screen = windows::Win32::Graphics::Gdi::GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            let bitmap = CreateCompatibleBitmap(screen, 120, 40);
            let old = SelectObject(dc, HGDIOBJ(bitmap.0));
            dark_chrome::set_dark_for_test(true);
            SendMessageW(
                tab,
                WM_PRINTCLIENT,
                Some(WPARAM(dc.0 as usize)),
                Some(LPARAM(4)),
            );
            // The far right of the strip, beyond the one tab, and inside
            // the page.
            let at = |x, y| windows::Win32::Graphics::Gdi::GetPixel(dc, x, y).0;
            assert_eq!(at(110, 3), dark_chrome::colours().face);
            assert_eq!(at(60, 34), dark_chrome::colours().face);
            assert_eq!(at(119, 34), colours::EDGE, "the page's frame");
            dark_chrome::set_dark_for_test(false);
            SelectObject(dc, old);
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(dc);
            ReleaseDC(None, screen);
        }
        destroy(parent);
    }

    #[test]
    fn the_host_s_windows_are_told_by_class() {
        assert!(is_host_class("CodePlusPlusDockGroup", false));
        assert!(is_host_class("Scintilla", false), "any Scintilla view");
        assert!(is_host_class("ToolbarWindow32", true));
        assert!(is_host_class("msctls_statusbar32", true));
        assert!(is_host_class("SysTabControl32", true));
        assert!(
            !is_host_class("SysTabControl32", false),
            "a plugin's tab control"
        );
        assert!(
            !is_host_class("#32770", true),
            "a plugin panel parked under the main window"
        );
        assert!(!is_host_class("Button", false));
        let main = window(w!("STATIC"), None, WS_POPUP.0, 0);
        let bar = window(w!("msctls_statusbar32"), Some(main), WS_CHILD.0, 0);
        // SAFETY: windows of this thread.
        unsafe {
            assert_eq!(
                subclass_and_theme(main, bar, 0x0B),
                0,
                "the host's status bar"
            );
        };
        destroy(main);
    }

    #[test]
    fn a_vertically_centred_glyph_is_centred() {
        assert_eq!(glyph_top(BS_TOP, 40, 14), 0);
        assert_eq!(glyph_top(BS_BOTTOM, 40, 14), 26);
        assert_eq!(
            glyph_top(BS_VMASK, 40, 14),
            13,
            "BS_VCENTER is BS_TOP | BS_BOTTOM"
        );
        assert_eq!(glyph_top(0, 40, 14), 13);
    }

    #[test]
    fn only_controls_the_paint_draws_right_are_painted() {
        let parent = window(w!("STATIC"), None, WS_POPUP.0, 0);
        let plain = window(w!("SysTabControl32"), Some(parent), WS_CHILD.0, 0);
        let bottom = window(
            w!("SysTabControl32"),
            Some(parent),
            WS_CHILD.0 | TCS_BOTTOM,
            0,
        );
        let owner = window(
            w!("SysTabControl32"),
            Some(parent),
            WS_CHILD.0 | TCS_OWNERDRAWFIXED,
            0,
        );
        assert!(tab_can_paint(plain));
        assert!(!tab_can_paint(bottom));
        assert!(!tab_can_paint(owner));
        let text = window(w!("BUTTON"), Some(parent), WS_CHILD.0 | BS_AUTOCHECKBOX, 0);
        let icon = window(
            w!("BUTTON"),
            Some(parent),
            WS_CHILD.0 | BS_AUTOCHECKBOX | BS_ICON,
            0,
        );
        assert!(check_can_paint(text));
        assert!(!check_can_paint(icon));
        destroy(parent);
    }

    thread_local! {
        static NESTED: Cell<Option<u32>> = const { Cell::new(None) };
        static NEST_TARGET: Cell<isize> = const { Cell::new(0) };
    }

    /// A plugin's button that asks for its dialog to be styled again
    /// whenever its theme changes.
    unsafe extern "system" fn asks_again(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        if msg == 0x031A {
            // WM_THEMECHANGED
            let dialog = HWND(NEST_TARGET.with(Cell::get) as *mut core::ffi::c_void);
            // SAFETY: windows of this thread.
            let r = unsafe { subclass_and_theme(HWND::default(), dialog, 0x0B) };
            NESTED.with(|n| n.set(Some(r)));
        }
        // SAFETY: a subclass procedure's own call.
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }

    #[test]
    fn a_call_from_inside_the_styling_is_refused() {
        let d = window(w!("STATIC"), None, WS_POPUP.0, 0);
        let push = window(w!("BUTTON"), Some(d), WS_CHILD.0 | BS_PUSHBUTTON, 0);
        NEST_TARGET.with(|t| t.set(d.0 as isize));
        // SAFETY: windows of this thread.
        unsafe {
            let _ = SetWindowSubclass(push, Some(asks_again), 7, 0);
            dark_chrome::set_dark_for_test(true);
            let outer = subclass_and_theme(HWND::default(), d, 0x0B);
            dark_chrome::set_dark_for_test(false);
            apply();
            assert_eq!(outer & 0x07, 0x07);
        }
        assert_eq!(
            NESTED.with(Cell::get),
            Some(0),
            "the nested call answered 0"
        );
        destroy(d);
    }

    #[test]
    fn a_dark_start_then_a_switch_to_light_undoes_the_styling() {
        use windows::Win32::UI::Controls::{LVM_GETBKCOLOR, LVM_SETBKCOLOR};
        let d = window(w!("STATIC"), None, WS_POPUP.0, 0);
        let list = window(w!("SysListView32"), Some(d), WS_CHILD.0, 0);
        // SAFETY: a list view of this thread; the messages take values.
        let bk = || unsafe { SendMessageW(list, LVM_GETBKCOLOR, None, None).0 as u32 };
        // SAFETY: as above.
        unsafe { SendMessageW(list, LVM_SETBKCOLOR, None, Some(LPARAM(0x0012_3456))) };
        // SAFETY: windows of this thread.
        unsafe {
            // Dark from the start: nothing called `apply` before.
            dark_chrome::set_dark_for_test(true);
            subclass_and_theme(HWND::default(), d, 0x0B);
            assert_eq!(bk(), dark_chrome::colours().view);
            dark_chrome::set_dark_for_test(false);
            apply();
        }
        assert_eq!(bk(), 0x0012_3456, "the plugin's own colour is back");
        destroy(d);
    }

    #[test]
    fn a_control_styled_directly_first_still_gets_its_colours_back() {
        use windows::Win32::UI::Controls::{LVM_GETBKCOLOR, LVM_SETBKCOLOR};
        let d = window(w!("STATIC"), None, WS_POPUP.0, 0);
        let list = window(w!("SysListView32"), Some(d), WS_CHILD.0, 0);
        // SAFETY: windows of this thread; the messages take values.
        unsafe {
            SendMessageW(list, LVM_SETBKCOLOR, None, Some(LPARAM(0x0012_3456)));
            dark_chrome::set_dark_for_test(true);
            // `0x10` on the list itself marks it, keeping nothing.
            subclass_and_theme(HWND::default(), list, THEME_DIRECTLY);
            subclass_and_theme(HWND::default(), d, 0x0B);
            dark_chrome::set_dark_for_test(false);
            apply();
            assert_eq!(
                SendMessageW(list, LVM_GETBKCOLOR, None, None).0 as u32,
                0x0012_3456
            );
        }
        destroy(d);
    }

    #[test]
    fn a_light_visual_style_alone_keeps_the_colours_for_their_styling() {
        use windows::Win32::UI::Controls::{LVM_GETBKCOLOR, LVM_SETBKCOLOR};
        let d = window(w!("STATIC"), None, WS_POPUP.0, 0);
        let list = window(w!("SysListView32"), Some(d), WS_CHILD.0, 0);
        // SAFETY: windows of this thread; the messages take values.
        unsafe {
            SendMessageW(list, LVM_SETBKCOLOR, None, Some(LPARAM(0x0012_3456)));
            dark_chrome::set_dark_for_test(true);
            // Themed without the subclass, so no scheme change restyles it.
            subclass_and_theme(HWND::default(), d, THEME_CHILDREN);
            dark_chrome::set_dark_for_test(false);
            // The plugin's own `0x10` on the list comes first.
            subclass_and_theme(HWND::default(), list, THEME_DIRECTLY);
            subclass_and_theme(HWND::default(), d, THEME_CHILDREN);
            assert_eq!(
                SendMessageW(list, LVM_GETBKCOLOR, None, None).0 as u32,
                0x0012_3456
            );
        }
        destroy(d);
    }

    #[test]
    fn a_light_theming_leaves_a_plugin_s_own_colours() {
        use windows::Win32::UI::Controls::{LVM_GETBKCOLOR, LVM_SETBKCOLOR};
        let d = window(w!("STATIC"), None, WS_POPUP.0, 0);
        let list = window(w!("SysListView32"), Some(d), WS_CHILD.0, 0);
        // SAFETY: as above.
        unsafe {
            SendMessageW(list, LVM_SETBKCOLOR, None, Some(LPARAM(0x0012_3456)));
            dark_chrome::set_dark_for_test(false);
            assert_eq!(subclass_and_theme(HWND::default(), d, 0x0B) & 0x07, 0x07);
            assert_eq!(
                SendMessageW(list, LVM_GETBKCOLOR, None, None).0 as u32,
                0x0012_3456
            );
        }
        destroy(d);
    }

    #[test]
    fn a_dock_panel_adopted_dark_is_styled_and_given_back_in_light() {
        use windows::Win32::UI::Controls::{LVM_GETBKCOLOR, LVM_SETBKCOLOR};
        let panel = window(w!("STATIC"), None, WS_POPUP.0, 0);
        let list = window(w!("SysListView32"), Some(panel), WS_CHILD.0, 0);
        // SAFETY: a list view of this thread; the messages take values.
        let bk = || unsafe { SendMessageW(list, LVM_GETBKCOLOR, None, None).0 as u32 };
        // SAFETY: as above.
        unsafe { SendMessageW(list, LVM_SETBKCOLOR, None, Some(LPARAM(0x0012_3456))) };
        queue_dock_panel(panel);
        // SAFETY: windows of this thread.
        unsafe {
            dark_chrome::set_dark_for_test(true);
            adopt_queued(HWND::default());
            assert_eq!(
                bk(),
                dark_chrome::colours().view,
                "styled dark at registration"
            );
            dark_chrome::set_dark_for_test(false);
            apply();
            assert_eq!(bk(), 0x0012_3456, "its own colour back");
            assert!(
                !IsThemeDialogTextureEnabled(panel).as_bool(),
                "no texture it never had"
            );
        }
        destroy(panel);
    }

    #[test]
    fn a_dock_panel_adopted_light_is_styled_by_the_first_change_to_dark() {
        use windows::Win32::UI::Controls::LVM_GETBKCOLOR;
        let panel = window(w!("STATIC"), None, WS_POPUP.0, 0);
        let list = window(w!("SysListView32"), Some(panel), WS_CHILD.0, 0);
        // SAFETY: a list view of this thread; the message takes values.
        let bk = || unsafe { SendMessageW(list, LVM_GETBKCOLOR, None, None).0 as u32 };
        let own = bk();
        queue_dock_panel(panel);
        // SAFETY: windows of this thread.
        unsafe {
            dark_chrome::set_dark_for_test(false);
            adopt_queued(HWND::default());
            dark_chrome::set_dark_for_test(true);
            apply();
            assert_eq!(bk(), dark_chrome::colours().view, "styled by the change");
            dark_chrome::set_dark_for_test(false);
            apply();
            assert_eq!(bk(), own);
            assert!(!IsThemeDialogTextureEnabled(panel).as_bool(), "no texture");
        }
        destroy(panel);
    }

    #[test]
    fn a_host_dialog_s_light_answers_are_turned_dark() {
        let c = dark_chrome::colours();
        // SAFETY: values only.
        let window = unsafe { GetSysColor(COLOR_WINDOW) };
        let face = unsafe { GetSysColor(windows::Win32::Graphics::Gdi::COLOR_3DFACE) };
        assert_eq!(dark_background(None), Background::Hollow);
        assert_eq!(
            dark_background(Some(window)),
            Background::Replace(colours::FIELD)
        );
        assert_eq!(dark_background(Some(face)), Background::Replace(c.face));
        assert_eq!(
            dark_background(Some(0x00FF_E0C0)),
            Background::Replace(c.face),
            "a light blue"
        );
        assert_eq!(
            dark_background(Some(0x00D4_7800)),
            Background::Keep(0x00D4_7800),
            "a dark blue"
        );
        assert_eq!(
            dark_background(Some(colours::EDGE)),
            Background::Keep(colours::EDGE)
        );
        // SAFETY: values only.
        let (window_text, button_text) =
            unsafe { (GetSysColor(COLOR_WINDOWTEXT), GetSysColor(COLOR_BTNTEXT)) };
        assert_eq!(dark_text(window_text, c.face), c.text);
        assert_eq!(dark_text(button_text, colours::FIELD), c.text);
        // The Find dialog's red status line, and a link's blue, keep their
        // hue and become readable.
        for colour in [0x0000_00DC_u32, 0x00EE_0000, 0x00FF_0000] {
            let dark = dark_text(colour, c.face);
            assert!(
                codepp_core::colour::contrast_ratio(swap_rb(dark), swap_rb(c.face))
                    >= codepp_core::colour::MIN_TEXT_CONTRAST,
                "{colour:#08x} -> {dark:#08x}"
            );
            let channel = |x: u32| [x & 0xFF, (x >> 8) & 0xFF, (x >> 16) & 0xFF];
            let (old, new) = (channel(colour), channel(dark));
            let largest = |v: [u32; 3]| (0..3).max_by_key(|&i| v[i]).unwrap_or(0);
            assert_eq!(largest(old), largest(new), "{colour:#08x} -> {dark:#08x}");
        }
        assert_eq!(swap_rb(swap_rb(0x0012_3456)), 0x0012_3456);
        assert_eq!(swap_rb(0x0012_3456), 0x0056_3412);
    }

    /// The dialog procedure of [`a_host_dialog_is_styled_and_its_answers_made_dark`]:
    /// it answers a static as Code++'s Find dialog answers its status line,
    /// red on the face brush, an edit with the window brush, and a third
    /// static with no brush.
    unsafe extern "system" fn test_host_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> isize {
        use windows::Win32::Graphics::Gdi::GetSysColorBrush;
        use windows::Win32::Graphics::Gdi::{GetStockObject, NULL_BRUSH};
        use windows::Win32::UI::WindowsAndMessaging::GetDlgCtrlID;
        let hdc = HDC(wparam.0 as *mut core::ffi::c_void);
        // SAFETY: a dialog procedure, with the message's own DC.
        unsafe {
            match msg {
                WM_CTLCOLORSTATIC => match GetDlgCtrlID(HWND(lparam.0 as *mut core::ffi::c_void)) {
                    1 => {
                        SetTextColor(hdc, COLORREF(0x0000_00DC));
                        GetSysColorBrush(windows::Win32::Graphics::Gdi::COLOR_3DFACE).0 as isize
                    }
                    2 => {
                        let _ = SetBkMode(hdc, windows::Win32::Graphics::Gdi::TRANSPARENT);
                        GetStockObject(NULL_BRUSH).0 as isize
                    }
                    _ => dark_chrome::brush(colours::EDGE).0 as isize,
                },
                WM_CTLCOLOREDIT => GetSysColorBrush(COLOR_WINDOW).0 as isize,
                _ => {
                    let _ = hwnd;
                    0
                }
            }
        }
    }

    #[test]
    fn a_host_dialog_is_styled_and_its_answers_made_dark() {
        use windows::Win32::Graphics::Gdi::{GetBkColor, GetStockObject, NULL_BRUSH};
        use windows::Win32::Graphics::Gdi::{GetDC, GetSysColorBrush};
        use windows::Win32::UI::WindowsAndMessaging::HMENU;
        let template = crate::dlgtemplate::DialogTemplate::new(
            "Host",
            crate::dlgtemplate::dialog_style(),
            0,
            100,
            60,
        )
        .finish();
        // SAFETY: windows of this thread; the DC is this test's.
        unsafe {
            let instance =
                windows::Win32::System::LibraryLoader::GetModuleHandleW(None).expect("the module");
            let d = crate::dlgtemplate::create_modeless(
                instance,
                &template,
                HWND::default(),
                Some(test_host_proc),
                0,
            )
            .expect("a dialog");
            let child = |class: PCWSTR, id: isize, style: u32| {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    class,
                    w!("x"),
                    WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | style),
                    0,
                    0,
                    40,
                    20,
                    Some(d),
                    Some(HMENU(id as *mut core::ffi::c_void)),
                    None,
                    None,
                )
                .expect("a control")
            };
            let status = child(w!("STATIC"), 1, 0);
            let hollow = child(w!("STATIC"), 2, 0);
            let custom = child(w!("STATIC"), 3, 0);
            let edit = child(w!("EDIT"), 4, 0);
            let frame = child(w!("STATIC"), 5, SS_ETCHEDFRAME);
            let check = child(w!("BUTTON"), 6, BS_AUTOCHECKBOX);
            let dc = CreateCompatibleDC(None);
            let ask = |msg: u32, control: HWND| {
                SetTextColor(dc, COLORREF(GetSysColor(COLOR_WINDOWTEXT)));
                SendMessageW(
                    d,
                    msg,
                    Some(WPARAM(dc.0 as usize)),
                    Some(LPARAM(control.0 as isize)),
                )
                .0
            };
            let c = dark_chrome::colours();
            dark_chrome::set_dark_for_test(true);
            adopt_host_dialog(d);
            assert!(is_recorded(d));
            assert!(
                styled(check).is_some() == windows_11(),
                "the check box is styled"
            );
            assert_eq!(
                ask(WM_CTLCOLORSTATIC, status),
                dark_chrome::brush(c.face).0 as isize
            );
            assert_eq!(GetBkColor(dc).0, c.face);
            let red = GetTextColor(dc).0;
            assert!(
                red & 0xFF > (red >> 8) & 0xFF && red & 0xFF > (red >> 16) & 0xFF,
                "{red:#08x}"
            );
            assert_ne!(red, 0x0000_00DC, "made readable on the dark face");
            assert_eq!(
                ask(WM_CTLCOLOREDIT, edit),
                dark_chrome::brush(colours::FIELD).0 as isize
            );
            assert_eq!(GetBkColor(dc).0, colours::FIELD);
            assert_eq!(GetTextColor(dc).0, c.text);
            assert_eq!(
                ask(WM_CTLCOLORSTATIC, hollow),
                GetStockObject(NULL_BRUSH).0 as isize
            );
            assert_eq!(GetTextColor(dc).0, c.text);
            assert_eq!(
                ask(WM_CTLCOLORSTATIC, custom),
                dark_chrome::brush(colours::EDGE).0 as isize
            );
            // The etched frame is drawn in the border grey.
            let mem = CreateCompatibleDC(None);
            let screen = GetDC(None);
            let bitmap = windows::Win32::Graphics::Gdi::CreateCompatibleBitmap(screen, 40, 20);
            let _ = windows::Win32::Graphics::Gdi::ReleaseDC(None, screen);
            let old = windows::Win32::Graphics::Gdi::SelectObject(mem, bitmap.into());
            SendMessageW(
                frame,
                WM_PRINTCLIENT,
                Some(WPARAM(mem.0 as usize)),
                Some(LPARAM(0)),
            );
            assert_eq!(
                windows::Win32::Graphics::Gdi::GetPixel(mem, 0, 0).0,
                colours::EDGE
            );
            assert_eq!(
                windows::Win32::Graphics::Gdi::GetPixel(mem, 39, 19).0,
                colours::EDGE
            );
            windows::Win32::Graphics::Gdi::SelectObject(mem, old);
            let _ = windows::Win32::Graphics::Gdi::DeleteObject(bitmap.into());
            let _ = DeleteDC(mem);
            // In the light scheme the dialog's own answers pass unchanged.
            dark_chrome::set_dark_for_test(false);
            apply();
            assert_eq!(
                ask(WM_CTLCOLORSTATIC, status),
                GetSysColorBrush(windows::Win32::Graphics::Gdi::COLOR_3DFACE).0 as isize
            );
            assert_eq!(GetTextColor(dc).0, 0x0000_00DC);
            assert_eq!(
                ask(WM_CTLCOLOREDIT, edit),
                GetSysColorBrush(COLOR_WINDOW).0 as isize
            );
            // On Windows 10 the check box was never styled, so this
            // checks nothing there.
            assert!(styled(check).is_none(), "given back");
            let _ = DeleteDC(dc);
            destroy(d);
            assert!(!is_recorded(d));
        }
    }

    #[test]
    fn the_light_scheme_gives_back_the_texture_a_dialog_had() {
        assert_eq!(
            texture_in_light(true, false),
            Some(ETDT_ENABLE | ETDT_USETABTEXTURE),
            "asked for, as Notepad++"
        );
        assert_eq!(
            texture_in_light(true, true),
            Some(ETDT_ENABLE | ETDT_USETABTEXTURE)
        );
        assert_eq!(
            texture_in_light(false, true),
            Some(ETDT_ENABLE),
            "a plain dialog's"
        );
        assert_eq!(texture_in_light(false, false), None);
    }

    /// A round trip leaves the dialog's texture on, and its answer to
    /// `WM_CTLCOLORDLG` as it was. The test process has no Common Controls
    /// 6 manifest, so no texture is drawn here, and this cannot tell the
    /// plain texture from the tab's: that choice is pinned by
    /// [`the_light_scheme_gives_back_the_texture_a_dialog_had`] and by
    /// `wiring_guards::the_light_scheme_s_texture_is_the_one_decided`.
    #[test]
    fn a_host_dialog_s_texture_comes_back_as_it_was() {
        use windows::Win32::UI::WindowsAndMessaging::WM_CTLCOLORDLG;
        let template = crate::dlgtemplate::DialogTemplate::new(
            "Host",
            crate::dlgtemplate::dialog_style(),
            0,
            100,
            60,
        )
        .finish();
        // SAFETY: windows of this thread; the DC is this test's.
        unsafe {
            let instance =
                windows::Win32::System::LibraryLoader::GetModuleHandleW(None).expect("the module");
            let d = crate::dlgtemplate::create_modeless(
                instance,
                &template,
                HWND::default(),
                Some(test_host_proc),
                0,
            )
            .expect("a dialog");
            let dc = CreateCompatibleDC(None);
            let brush_style = || {
                let brush = SendMessageW(
                    d,
                    WM_CTLCOLORDLG,
                    Some(WPARAM(dc.0 as usize)),
                    Some(LPARAM(d.0 as isize)),
                )
                .0;
                let mut log = LOGBRUSH::default();
                let _ = GetObjectW(
                    HGDIOBJ(brush as *mut core::ffi::c_void),
                    i32::try_from(std::mem::size_of::<LOGBRUSH>()).unwrap_or(0),
                    Some((&raw mut log).cast()),
                );
                (
                    IsThemeDialogTextureEnabled(d).as_bool(),
                    log.lbStyle,
                    log.lbColor.0,
                )
            };
            dark_chrome::set_dark_for_test(false);
            let start = brush_style();
            dark_chrome::set_dark_for_test(true);
            adopt_host_dialog(d);
            dark_chrome::set_dark_for_test(false);
            apply();
            assert_eq!(
                brush_style(),
                start,
                "a plain dialog keeps the texture it had"
            );
            let _ = DeleteDC(dc);
            destroy(d);
        }
    }

    #[test]
    fn an_owner_drawn_backdrop_follows_the_scheme() {
        dark_chrome::set_dark_for_test(true);
        assert_eq!(
            crate::dialog_face_brush().0,
            dark_chrome::brush(dark_chrome::colours().face).0
        );
        dark_chrome::set_dark_for_test(false);
        // SAFETY: takes a value.
        let light = unsafe {
            windows::Win32::Graphics::Gdi::GetSysColorBrush(
                windows::Win32::Graphics::Gdi::COLOR_3DFACE,
            )
        };
        assert_eq!(crate::dialog_face_brush().0, light.0);
    }

    #[test]
    fn the_colour_picker_s_swatches_are_outlined_for_the_scheme() {
        dark_chrome::set_dark_for_test(true);
        assert_eq!(crate::swatch_border_colour(), EDGE);
        dark_chrome::set_dark_for_test(false);
        assert_eq!(crate::swatch_border_colour(), 0x0030_3030, "as before");
    }

    thread_local! {
        static ERASED_ITSELF: Cell<bool> = const { Cell::new(false) };
    }

    /// A window that erases itself, as Print Preview does: it notes that
    /// its own procedure saw the erase, and answers it.
    unsafe extern "system" fn self_painting_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == windows::Win32::UI::WindowsAndMessaging::WM_ERASEBKGND {
            ERASED_ITSELF.set(true);
            return LRESULT(1);
        }
        // SAFETY: a window procedure passing on its message.
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }

    #[test]
    fn a_self_painting_window_keeps_its_erase_and_a_dialog_does_not() {
        use windows::Win32::UI::WindowsAndMessaging::{
            RegisterClassExW, WM_ERASEBKGND, WNDCLASSEXW,
        };
        // SAFETY: a class and windows of this test, on this thread.
        unsafe {
            let instance =
                windows::Win32::System::LibraryLoader::GetModuleHandleW(None).expect("the module");
            let class = WNDCLASSEXW {
                cbSize: u32::try_from(std::mem::size_of::<WNDCLASSEXW>()).unwrap_or(0),
                lpfnWndProc: Some(self_painting_proc),
                hInstance: instance.into(),
                lpszClassName: w!("CodeppTestSelfPainting"),
                ..Default::default()
            };
            let _ = RegisterClassExW(&raw const class);
            let painter = window(w!("CodeppTestSelfPainting"), None, WS_POPUP.0, 0);
            let dialog = window(w!("CodeppTestSelfPainting"), None, WS_POPUP.0, 0);
            dark_chrome::set_dark_for_test(true);
            adopt_self_painting_window(painter);
            adopt_host_dialog(dialog);
            assert!(is_recorded(painter), "adopted");
            let dc = CreateCompatibleDC(None);
            // Its controls' colours are still made dark: the preview's
            // buttons and page label rely on that.
            let label = window(w!("STATIC"), Some(painter), WS_CHILD.0, 0);
            assert_eq!(
                SendMessageW(
                    painter,
                    WM_CTLCOLORSTATIC,
                    Some(WPARAM(dc.0 as usize)),
                    Some(LPARAM(label.0 as isize)),
                )
                .0,
                dark_chrome::brush(dark_chrome::colours().face).0 as isize
            );
            assert_eq!(GetTextColor(dc).0, dark_chrome::colours().text);
            let erase = |hwnd: HWND| {
                ERASED_ITSELF.set(false);
                SendMessageW(
                    hwnd,
                    WM_ERASEBKGND,
                    Some(WPARAM(dc.0 as usize)),
                    Some(LPARAM(0)),
                );
                ERASED_ITSELF.get()
            };
            assert!(erase(painter), "its erase is its own");
            assert!(!erase(dialog), "erased with the face");
            dark_chrome::set_dark_for_test(false);
            assert!(erase(dialog), "passed on in light");
            let _ = DeleteDC(dc);
            destroy(painter);
            destroy(dialog);
            assert!(!is_recorded(painter) && !is_recorded(dialog));
        }
    }

    #[test]
    fn a_light_dialog_that_had_the_texture_gets_it_back() {
        let d = window(w!("STATIC"), None, WS_POPUP.0, 0);
        // SAFETY: windows of this thread.
        unsafe {
            dark_chrome::set_dark_for_test(false);
            subclass_and_theme(HWND::default(), d, 0x0B);
            assert!(
                IsThemeDialogTextureEnabled(d).as_bool(),
                "as Notepad++ in light"
            );
            dark_chrome::set_dark_for_test(true);
            apply();
            assert!(!IsThemeDialogTextureEnabled(d).as_bool());
            dark_chrome::set_dark_for_test(false);
            apply();
            assert!(IsThemeDialogTextureEnabled(d).as_bool(), "back on");
        }
        destroy(d);
    }

    #[test]
    fn nothing_is_adopted_or_restyled_while_styling_is_under_way() {
        use windows::Win32::UI::Controls::LVM_GETBKCOLOR;
        let panel = window(w!("STATIC"), None, WS_POPUP.0, 0);
        let list = window(w!("SysListView32"), Some(panel), WS_CHILD.0, 0);
        // SAFETY: a list view of this thread; the message takes values.
        let bk = || unsafe { SendMessageW(list, LVM_GETBKCOLOR, None, None).0 as u32 };
        let own = bk();
        queue_dock_panel(panel);
        {
            let _busy = Busy::enter().expect("free");
            dark_chrome::set_dark_for_test(true);
            // SAFETY: windows of this thread.
            unsafe {
                adopt_queued(HWND::default());
                apply();
            }
            assert!(!is_recorded(panel), "not adopted");
            assert_eq!(bk(), own, "not styled");
            QUEUED.with(|q| assert_eq!(q.borrow().len(), 1, "kept for the next pass"));
        }
        // SAFETY: as above.
        unsafe { adopt_queued(HWND::default()) };
        dark_chrome::set_dark_for_test(false);
        assert!(is_recorded(panel));
        destroy(panel);
    }

    #[test]
    fn a_queued_dock_panel_is_subclassed_when_adopted() {
        use windows::Win32::UI::Controls::{LVM_GETBKCOLOR, LVM_SETBKCOLOR};
        let panel = window(w!("STATIC"), None, WS_POPUP.0, 0);
        let list = window(w!("SysListView32"), Some(panel), WS_CHILD.0, 0);
        // SAFETY: a list view of this thread; the message takes values.
        let bk = || unsafe { SendMessageW(list, LVM_GETBKCOLOR, None, None).0 as u32 };
        // The plugin's own colour, which a light adoption leaves alone.
        // SAFETY: as above.
        unsafe { SendMessageW(list, LVM_SETBKCOLOR, None, Some(LPARAM(0x0012_3456))) };
        queue_dock_panel(panel);
        queue_dock_panel(panel);
        assert!(!is_recorded(panel));
        dark_chrome::set_dark_for_test(false);
        // SAFETY: a window of this thread.
        unsafe { adopt_queued(HWND::default()) };
        assert!(is_recorded(panel));
        assert_eq!(bk(), 0x0012_3456, "the light scheme styles nothing");
        // SAFETY: a query of a window of this thread.
        let texture = unsafe { IsThemeDialogTextureEnabled(panel).as_bool() };
        assert!(!texture, "nor gives the panel the dialog texture");
        QUEUED.with(|q| assert!(q.borrow().is_empty()));
        destroy(panel);
        assert!(!is_recorded(panel));
    }
}

/// What a unit test cannot see: where the host calls this module.
#[cfg(test)]
mod wiring_guards {
    /// `text` without `//` comments and whitespace, so a guard matches
    /// code and rustfmt's layout cannot move a match.
    fn squashed(text: &str) -> String {
        text.lines()
            .map(|l| l.split("//").next().unwrap_or(""))
            .flat_map(str::chars)
            .filter(|c| !c.is_whitespace())
            .collect()
    }

    #[test]
    fn a_plugin_s_message_is_answered_before_the_dispatch_takes_the_state() {
        let lib = squashed(include_str!("lib.rs"));
        let asked = lib
            .find(
                "letanswer=ifletSome(message)=\
                 codepp_plugin_host::plugin_dark_mode_theme(m,wparam.0,lparam.0){\
                 LRESULT(ifNppmDispatchUnderWay::active(){0}else{\
                 dark_dialogs::subclass_and_theme(hwnd,\
                 HWND(message.window()as*mutcore::ffi::c_void),\
                 message.flags(),)asisize})}",
            )
            .expect("NPPM_DARKMODESUBCLASSANDTHEME is no longer answered at the top of the arm");
        let save = lib
            .find("codepp_plugin_host::plugin_save(m,wparam.0,lparam.0)")
            .expect("the save's classifier");
        assert!(
            asked < save,
            "answered after the classifiers, or inside the dispatch"
        );
    }

    #[test]
    fn a_dock_panel_is_queued_unless_it_draws_its_own_dark_mode() {
        let lib = squashed(include_str!("lib.rs"));
        assert!(
            lib.contains(
                "ifparams.u_mask&codepp_plugin_host::DWS_USEOWNDARKMODE==0{\
                 dark_dialogs::queue_dock_panel(h_client);}"
            ),
            "the registration no longer queues the panel, or ignores DWS_USEOWNDARKMODE"
        );
    }

    #[test]
    fn the_reconciler_adopts_the_queued_panels_before_it_shows_any() {
        let dock = squashed(include_str!("dock_panels.rs"));
        let adopt = dock
            .find("crate::dark_dialogs::adopt_queued(main_hwnd);")
            .expect("the reconciler no longer adopts the queued panels");
        let show = dock
            .find("let_=ShowWindow(*panel_hwnd,")
            .expect("the reconciler's show");
        assert!(adopt < show, "a panel is shown before it is styled");
    }

    #[test]
    fn a_scheme_change_restyles_the_dialogs_with_no_borrow_held() {
        let scheme = squashed(include_str!("scheme.rs"));
        let borrow_ends = scheme
            .find("shell.set_colour_scheme(&mutui,scheme)};")
            .expect("the check's borrow");
        let restyle = scheme
            .find(
                "ifchanged{unsafe{crate::dark_dialogs::apply();\
                 crate::fire_queued_notifications(hwnd);}}",
            )
            .expect("a change no longer restyles the dialogs before the plugins are told");
        assert!(borrow_ends < restyle);
        let lib = squashed(include_str!("lib.rs"));
        assert!(
            lib.contains(
                "dark_chrome::apply(hwnd,scheme::current());\
                 ifpanes::host_may_act(){dark_dialogs::apply();}"
            ),
            "a high-contrast switch no longer restyles the dialogs"
        );
    }

    #[test]
    fn each_of_code_plus_plus_s_dialogs_is_adopted() {
        let lib = squashed(include_str!("lib.rs"));
        for site in [
            "build_about_controls(hwnd,state){dark_dialogs::adopt_host_dialog(hwnd);",
            "build_style_config_controls(hwnd,&mut*state_ptr){dark_dialogs::adopt_host_dialog(hwnd);",
            "build_plugin_admin_controls(hwnd,state){dark_dialogs::adopt_host_dialog(hwnd);",
            "populate_axis_boxes(state);lettarget=state.target_hwnd;dark_dialogs::adopt_host_dialog(hwnd);",
            "EndDialog(hwnd,IDCANCEL.0asisize);return1;}letedit=state.edit_hwnd;dark_dialogs::adopt_host_dialog(hwnd);",
            "build_find_replace_controls(hwnd,&mut*state_ptr).is_none(){",
            "let_=DestroyWindow(hwnd);return1;}dark_dialogs::adopt_host_dialog(hwnd);0",
            "build_fif_progress_controls(hwnd,HWND(lparam.0as*mutc_void)).is_none(){let_=DestroyWindow(hwnd);}else{dark_dialogs::adopt_host_dialog(hwnd);}",
        ] {
            assert!(lib.contains(site), "no longer adopted: {site}");
        }
        assert_eq!(
            lib.matches("dark_dialogs::adopt_host_dialog(hwnd);")
                .count(),
            7,
            "About, Style Configurator, Plugin Manager, Go To, Rename, Find, Find in Files"
        );
        let prefs = squashed(include_str!("preferences.rs"));
        assert!(
            prefs.contains("populate_controls(hwnd);crate::dark_dialogs::adopt_host_dialog(hwnd);")
        );
        let udl = squashed(include_str!("udl_editor.rs"));
        assert!(
            udl.contains("state.controls_ready=true;crate::dark_dialogs::adopt_host_dialog(hwnd);")
        );
    }

    #[test]
    fn the_light_scheme_s_texture_is_the_one_decided() {
        let me = include_str!("dark_dialogs.rs");
        let production = squashed(&me[..me.find("#[cfg(test)]").expect("the tests")]);
        assert!(
            production.contains(
                "ifletSome(texture)=texture_in_light(asked,was_off){\
                 let_=EnableThemeDialogTexture(parent,texture);}"
            ),
            "the light scheme no longer gives the texture `texture_in_light` decides"
        );
        assert_eq!(
            production.matches("EnableThemeDialogTexture(").count(),
            2,
            "one call takes the texture away, the other gives it back"
        );
    }

    #[test]
    fn the_colour_picker_popup_is_adopted_before_it_is_shown() {
        let lib = squashed(include_str!("lib.rs"));
        assert!(
            lib.contains(
                "apply_dialog_font(more,font);dark_dialogs::adopt_host_dialog(popup);\
                 let_=ShowWindow(popup,SW_SHOW);"
            ),
            "the colour picker popup is no longer adopted before it is shown"
        );
        assert!(
            lib.contains("CreatePen(PS_SOLID,1,COLORREF(swatch_border_colour()));"),
            "the swatches' outline no longer follows the scheme"
        );
    }
}
