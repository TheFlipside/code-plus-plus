//! The main window's chrome in the dark scheme: the toolbar, the status
//! bar, the tab strip, the dock panels with their captions and tab bars,
//! the splitters, the editor's border strips, the Find-in-Files results
//! and the workspace tree.
//!
//! Step 3's third slice of dark mode (DESIGN.md §7.4, the dark-mode
//! entry). Classic Win32 controls have no dark mode of their own, so the
//! chrome is drawn dark in three ways:
//!
//! * **What Code++ paints itself** (the panels' backgrounds, the
//!   splitters, the editor's border strips, the dock captions and tab
//!   bars, the tab strip's tabs) takes its colours from [`colours`]
//!   while [`is_dark`]; the panels erase through [`erase`] and answer
//!   their static text's `WM_CTLCOLORSTATIC` through [`ctl_color`].
//! * **What a control draws from the theme but lets Code++ take over**:
//!   the toolbar's buttons (custom draw), the status bar and the tab
//!   strip (painted whole by their subclasses in the dark scheme).
//! * **What a control can draw dark itself**: list views, tree views,
//!   push buttons and scroll bars, given the `DarkMode_Explorer` visual
//!   style and uxtheme's `AllowDarkModeForWindow` (`dark_menus`), with
//!   the list's and tree's colours set by message. These are the host's
//!   own controls only, recorded with [`register`] as they are created:
//!   a plugin's window is never restyled from here (that is
//!   `NPPM_DARKMODESUBCLASSANDTHEME`, the dialogs' slice).
//!
//! The light scheme is drawn exactly as before this module: every change
//! here is a branch taken only while [`is_dark`]. High contrast keeps the
//! chrome light, as it keeps the menus to Windows.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use codepp_core::colour::ColourScheme;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DrawTextW, EndPaint, FillRect, GetSysColor, RedrawWindow,
    SelectObject, SetBkColor, SetBkMode, SetTextColor, COLOR_WINDOW, COLOR_WINDOWTEXT,
    DRAW_TEXT_FORMAT, DT_CENTER, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, HBRUSH,
    HDC, HGDIOBJ, PAINTSTRUCT, RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, TRANSPARENT,
};
use windows::Win32::UI::Controls::{
    SetWindowTheme, CDDS_ITEMPREPAINT, CDIS_CHECKED, CDIS_HOT, CDIS_SELECTED, CLR_DEFAULT,
    LVM_GETBKCOLOR, LVM_GETHEADER, LVM_GETTEXTBKCOLOR, LVM_GETTEXTCOLOR, LVM_SETBKCOLOR,
    LVM_SETTEXTBKCOLOR, LVM_SETTEXTCOLOR, NMCUSTOMDRAW, TBCDRF_NOBACKGROUND, TBCDRF_NOEDGES,
    TB_CHANGEBITMAP, TVM_SETBKCOLOR, TVM_SETLINECOLOR, TVM_SETTEXTCOLOR,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowLongPtrW, GetWindowThreadProcessId, IsWindow, SendMessageW, GWL_STYLE,
    WM_GETFONT, WS_CHILD,
};

/// The dark chrome's colours, as `0x00BBGGRR`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Colours {
    /// Panels, toolbar, splitters, dock captions and tab bars: the menu
    /// bar's grey, so the chrome reads as one band from the title bar down.
    pub(crate) face: u32,
    /// A step lighter: the status bar, inactive tabs, the active dock tab.
    pub(crate) raised: u32,
    /// The editor's border strips and the status bar's part separators.
    pub(crate) border: u32,
    /// Text on any of these.
    pub(crate) text: u32,
    /// Text that is less important: inactive tabs.
    pub(crate) dim_text: u32,
    /// Under the toolbar button or tab the mouse is over.
    pub(crate) hot: u32,
    /// Under a toolbar button that is pressed or checked.
    pub(crate) pressed: u32,
    /// The list's and tree's background: the editor's.
    pub(crate) view: u32,
}

/// The dark chrome.
pub(crate) const DARK: Colours = Colours {
    face: 0x0020_2020,
    raised: 0x002B_2B2B,
    border: 0x003F_3F3F,
    text: 0x00E6_E6E6,
    dim_text: 0x00A0_A0A0,
    hot: 0x003D_3D3D,
    pressed: 0x004D_4D4D,
    view: 0x001E_1E1E,
};

/// The dark chrome's colours. Read only while [`is_dark`].
pub(crate) const fn colours() -> &'static Colours {
    &DARK
}

/// Whether the chrome is drawn dark: the dark scheme without high
/// contrast.
pub(crate) const fn chrome_dark(scheme: ColourScheme, high_contrast: bool) -> bool {
    matches!(scheme, ColourScheme::Dark) && !high_contrast
}

thread_local! {
    /// Whether the chrome is dark now, as [`apply`] last left it. Read by
    /// paint code, which may run under any borrow.
    static DARK_NOW: Cell<bool> = const { Cell::new(false) };
    /// One leaked brush per colour asked for: the colours are this
    /// module's constants, so the set is bounded.
    static BRUSHES: RefCell<HashMap<u32, isize>> = RefCell::new(HashMap::new());
    /// The host's own controls that draw dark themselves.
    static REGISTERED: RefCell<Vec<(isize, Kind)>> = const { RefCell::new(Vec::new()) };
    /// Each registered list's own background, text and text background,
    /// as it had them when it was registered, given back in the light
    /// scheme.
    static LIST_COLOURS: RefCell<HashMap<isize, [u32; 3]>> = RefCell::new(HashMap::new());
    /// Plugin toolbar buttons with a dark image: the toolbar, and for
    /// each command its light and dark image's index in the toolbar's
    /// image list.
    static PLUGIN_IMAGES: RefCell<PluginImages> = const { RefCell::new((0, Vec::new())) };
}

/// The toolbar, and for each plugin command with a dark image its
/// command id, light image index and dark image index.
type PluginImages = (isize, Vec<(i32, i32, i32)>);

/// The image a plugin toolbar button shows now: its dark one in the dark
/// scheme, where it has one.
pub(crate) fn plugin_image_for(light: i32, dark: Option<i32>) -> i32 {
    match dark {
        Some(dark) if is_dark() => dark,
        _ => light,
    }
}

/// Records the images of a plugin toolbar button, to be swapped at each
/// scheme change. A request with no dark image drops any record the
/// command had, and a second request for the command replaces the
/// first's: a button the toolbar added for an earlier request keeps the
/// images that request gave it, and is not swapped.
pub(crate) fn record_plugin_image(toolbar: HWND, cmd: i32, light: i32, dark: Option<i32>) {
    PLUGIN_IMAGES.with(|p| {
        let mut p = p.borrow_mut();
        p.1.retain(|&(c, ..)| c != cmd);
        if let Some(dark) = dark {
            p.0 = toolbar.0 as isize;
            p.1.push((cmd, light, dark));
        }
    });
}

/// Shows each recorded plugin button's image for the scheme.
///
/// # Safety
///
/// On the UI thread.
unsafe fn swap_plugin_images(dark: bool) {
    let (toolbar, images) = PLUGIN_IMAGES.with(|p| p.borrow().clone());
    let toolbar = HWND(toolbar as *mut core::ffi::c_void);
    if toolbar.is_invalid() {
        return;
    }
    for (cmd, light, dark_idx) in images {
        let image = if dark { dark_idx } else { light };
        // SAFETY: the caller's contract; the message takes values. A
        // command no longer on the toolbar is refused by it.
        unsafe {
            SendMessageW(
                toolbar,
                TB_CHANGEBITMAP,
                Some(WPARAM(cmd.unsigned_abs() as usize)),
                Some(LPARAM(image as isize)),
            );
        }
    }
}

/// Whether the chrome is dark now.
pub(crate) fn is_dark() -> bool {
    DARK_NOW.with(Cell::get)
}

/// A solid brush of `colour`, made once and kept for the process.
pub(crate) fn brush(colour: u32) -> HBRUSH {
    let raw = BRUSHES.with(|b| {
        *b.borrow_mut().entry(colour).or_insert_with(|| {
            // SAFETY: creates a GDI object; no pointers.
            unsafe { CreateSolidBrush(COLORREF(colour)).0 as isize }
        })
    });
    HBRUSH(raw as *mut core::ffi::c_void)
}

/// The chrome's background brush: the dark face, or the light chrome's
/// own shade.
pub(crate) fn face_brush() -> HBRUSH {
    if is_dark() {
        brush(DARK.face)
    } else {
        crate::dialog_bg_brush()
    }
}

/// Answers `WM_ERASEBKGND` for a chrome window: fills its client area
/// with [`face_brush`].
///
/// # Safety
///
/// `wparam` must be the DC `WM_ERASEBKGND` carries for `hwnd`.
pub(crate) unsafe fn erase(hwnd: HWND, wparam: WPARAM) -> LRESULT {
    let hdc = HDC(wparam.0 as *mut core::ffi::c_void);
    let mut rect = RECT::default();
    // SAFETY: the caller's contract; `rect` outlives the calls.
    unsafe {
        let _ = GetClientRect(hwnd, &raw mut rect);
        FillRect(hdc, &raw const rect, face_brush());
    }
    LRESULT(1)
}

/// Answers `WM_CTLCOLORSTATIC` or `WM_CTLCOLORBTN` for a chrome window's
/// child in the dark scheme: light text on the face. `None` in the light
/// scheme, for the caller's own answer.
///
/// # Safety
///
/// `wparam` must be the DC the message carries.
pub(crate) unsafe fn ctl_color(wparam: WPARAM) -> Option<LRESULT> {
    if !is_dark() {
        return None;
    }
    let hdc = HDC(wparam.0 as *mut core::ffi::c_void);
    // SAFETY: the caller's contract.
    unsafe {
        SetTextColor(hdc, COLORREF(DARK.text));
        SetBkColor(hdc, COLORREF(DARK.face));
    }
    Some(LRESULT(face_brush().0 as isize))
}

/// Answers the toolbar's `NM_CUSTOMDRAW` for one button in the dark
/// scheme: fills the button's back with the hot or pressed shade when it
/// has one, and has the toolbar draw only its image, since the theme's
/// own back and edges are light. `None` in the light scheme, and for any
/// other stage.
pub(crate) fn toolbar_item(nmcd: &NMCUSTOMDRAW) -> Option<LRESULT> {
    if !is_dark() || nmcd.dwDrawStage != CDDS_ITEMPREPAINT {
        return None;
    }
    let state = nmcd.uItemState.0;
    let fill = if state & (CDIS_SELECTED.0 | CDIS_CHECKED.0) != 0 {
        Some(DARK.pressed)
    } else if state & CDIS_HOT.0 != 0 {
        Some(DARK.hot)
    } else {
        None
    };
    if let Some(fill) = fill {
        // SAFETY: the DC and rectangle the toolbar handed over for this
        // notification.
        unsafe {
            FillRect(nmcd.hdc, &raw const nmcd.rc, brush(fill));
        }
    }
    Some(LRESULT((TBCDRF_NOBACKGROUND | TBCDRF_NOEDGES) as isize))
}

/// `SB_GETPARTS`: the number of parts, with `wParam` 0.
const SB_GETPARTS: u32 = 0x0406;
/// `SB_GETRECT`: a part's rectangle.
const SB_GETRECT: u32 = 0x040A;
/// `SB_GETTEXTLENGTHW`: a part's text length in its low word.
const SB_GETTEXTLENGTHW: u32 = 0x040C;
/// `SB_GETTEXTW`: a part's text.
const SB_GETTEXTW: u32 = 0x040D;
/// How far a part's text starts from the part's left edge: where the
/// themed bar starts it (measured in the captures, light and dark).
const STATUS_TEXT_INSET_PX: i32 = 4;

/// How a status-bar part's text is laid out: a status bar centres text
/// that begins with one tab and right-aligns text that begins with two.
/// Returns the alignment and the text without those tabs.
pub(crate) fn status_text_layout(text: &[u16]) -> (DRAW_TEXT_FORMAT, &[u16]) {
    let tab = u16::from(b'\t');
    let tabs = text.iter().take(2).take_while(|&&c| c == tab).count();
    let align = match tabs {
        0 => DT_LEFT,
        1 => DT_CENTER,
        _ => DT_RIGHT,
    };
    (align, &text[tabs..])
}

/// Paints the status bar in the dark scheme: the raised shade, each
/// part's text in the chrome's text colour, and a line between parts.
///
/// # Safety
///
/// `hwnd` must be the status bar, on the UI thread, answering `WM_PAINT`.
pub(crate) unsafe fn paint_status_bar(hwnd: HWND) {
    // SAFETY: the caller's contract. Every message takes a value or a
    // local this frame owns; the text buffer is sized from the length
    // the bar reports, one more for the NUL.
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &raw mut ps);
        if hdc.is_invalid() {
            return;
        }
        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &raw mut client);
        FillRect(hdc, &raw const client, brush(DARK.raised));
        let font = SendMessageW(hwnd, WM_GETFONT, None, None).0;
        let old_font =
            (font != 0).then(|| SelectObject(hdc, HGDIOBJ(font as *mut core::ffi::c_void)));
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, COLORREF(DARK.text));
        let parts = SendMessageW(hwnd, SB_GETPARTS, Some(WPARAM(0)), Some(LPARAM(0)))
            .0
            .clamp(0, 256);
        for i in 0..parts {
            let part = WPARAM(i.unsigned_abs());
            let mut rc = RECT::default();
            if SendMessageW(
                hwnd,
                SB_GETRECT,
                Some(part),
                Some(LPARAM((&raw mut rc) as isize)),
            )
            .0 == 0
            {
                continue;
            }
            if i + 1 < parts {
                let line = RECT {
                    left: rc.right,
                    top: rc.top + 2,
                    right: rc.right + 1,
                    bottom: rc.bottom - 2,
                };
                FillRect(hdc, &raw const line, brush(DARK.border));
            }
            // The low word is the length, and `SB_GETTEXTW` copies without
            // a bound, so a part longer than the cap is left blank. A text
            // of 65 536 units or more cannot be told by its length; only a
            // plugin sending `SB_SETTEXTW` to the bar itself could set one.
            let len =
                usize::try_from(SendMessageW(hwnd, SB_GETTEXTLENGTHW, Some(part), None).0 & 0xFFFF)
                    .unwrap_or(0);
            if len == 0 || len > MAX_STATUS_TEXT_UNITS {
                continue;
            }
            let mut text = vec![0u16; len + 1];
            SendMessageW(
                hwnd,
                SB_GETTEXTW,
                Some(part),
                Some(LPARAM(text.as_mut_ptr() as isize)),
            );
            let end = text.iter().position(|&c| c == 0).unwrap_or(len);
            let (align, shown) = status_text_layout(&text[..end]);
            let mut shown = shown.to_vec();
            let mut text_rc = RECT {
                left: rc.left + STATUS_TEXT_INSET_PX,
                top: rc.top,
                right: rc.right,
                bottom: rc.bottom,
            };
            DrawTextW(
                hdc,
                &mut shown,
                &raw mut text_rc,
                // Clipped at the part's edge, as the themed bar clips it.
                align | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
            );
        }
        if let Some(old) = old_font {
            SelectObject(hdc, old);
        }
        let _ = EndPaint(hwnd, &raw const ps);
    }
}

/// The longest status-bar part [`paint_status_bar`] draws, in UTF-16
/// units. The host's own parts are far shorter, and a plugin's text is
/// cut at `MAX_PATH`; only text sent to the bar directly could be longer.
const MAX_STATUS_TEXT_UNITS: usize = 4096;

/// What a registered control is, which decides how it is made dark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A push button or a window whose scroll bars are the point (a
    /// Scintilla view): the visual style alone.
    Themed,
    /// A list view: the visual style, its colours and its header's style.
    List,
    /// A tree view: the visual style and its colours.
    Tree,
    /// A window Code++ paints itself, a dock group: redrawn on a change,
    /// with a floating one's frame dark or light as the title bar is.
    Redraw,
}

/// Whether `hwnd` is one of the host's own controls: an editor view, the
/// Document Map, the workspace tree, the Find-in-Files results, or a button
/// of their panels.
pub(crate) fn is_host_control(hwnd: HWND) -> bool {
    let key = hwnd.0 as isize;
    REGISTERED.with(|r| {
        r.try_borrow()
            .is_ok_and(|r| r.iter().any(|&(h, kind)| h == key && kind != Kind::Redraw))
    })
}

/// Records one of the host's own controls, to be restyled at each scheme
/// change, and styles it for the scheme in effect now.
pub(crate) fn register(hwnd: HWND, kind: Kind) {
    if hwnd.is_invalid() {
        return;
    }
    let key = hwnd.0 as isize;
    REGISTERED.with(|r| {
        let mut r = r.borrow_mut();
        // Windows gone since, and an earlier record of this one, are
        // dropped, so the list holds live windows only, each once.
        // SAFETY: `IsWindow` takes any value.
        r.retain(|&(h, _)| {
            h != key && unsafe { IsWindow(Some(HWND(h as *mut core::ffi::c_void))) }.as_bool()
        });
        r.push((key, kind));
        LIST_COLOURS.with(|l| {
            let mut l = l.borrow_mut();
            l.retain(|h, _| r.iter().any(|&(k, _)| k == *h));
            if kind == Kind::List {
                // SAFETY: a live window of the UI thread, the caller's
                // contract; the messages take no pointers.
                let get = |msg| unsafe { SendMessageW(hwnd, msg, None, None).0 as u32 };
                l.insert(
                    key,
                    [
                        get(LVM_GETBKCOLOR),
                        get(LVM_GETTEXTCOLOR),
                        get(LVM_GETTEXTBKCOLOR),
                    ],
                );
            }
        });
    });
    if is_dark() {
        // SAFETY: a live window of the UI thread, just created.
        unsafe { style(hwnd, kind, true) };
    }
}

/// Whether `hwnd` is a child window, which has no frame of its own.
fn is_child(hwnd: HWND) -> bool {
    // SAFETY: `GetWindowLongPtrW` takes any value and answers 0 for a
    // window that is gone.
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) };
    style & WS_CHILD.0 as isize != 0
}

/// Forgets a control about to be destroyed, so that its handle, which
/// Windows may give to another window, is never restyled.
pub(crate) fn unregister(hwnd: HWND) {
    let key = hwnd.0 as isize;
    REGISTERED.with(|r| r.borrow_mut().retain(|&(h, _)| h != key));
    LIST_COLOURS.with(|l| l.borrow_mut().remove(&key));
}

/// The visual style for the scheme: `DarkMode_Explorer`, or the default.
///
/// # Safety
///
/// `hwnd` must be a live window of the UI thread.
unsafe fn set_theme(hwnd: HWND, dark: bool, class: PCWSTR) {
    crate::dark_menus::allow_dark_mode_for_window(hwnd, dark);
    // SAFETY: the caller's contract. Passing no names restores the
    // default style. A failure leaves the control in its old style.
    unsafe {
        let _ = if dark {
            SetWindowTheme(hwnd, class, PCWSTR::null())
        } else {
            SetWindowTheme(hwnd, PCWSTR::null(), PCWSTR::null())
        };
    }
}

/// Styles one registered control for the scheme.
///
/// # Safety
///
/// `hwnd` must be a live window of the UI thread.
unsafe fn style(hwnd: HWND, kind: Kind, dark: bool) {
    // SAFETY: the caller's contract. The colour messages take values,
    // not pointers.
    unsafe {
        let (bg, fg) = if dark {
            (DARK.view, DARK.text)
        } else {
            (GetSysColor(COLOR_WINDOW), GetSysColor(COLOR_WINDOWTEXT))
        };
        match kind {
            Kind::Themed => set_theme(hwnd, dark, w!("DarkMode_Explorer")),
            Kind::List => {
                set_theme(hwnd, dark, w!("DarkMode_Explorer"));
                let header =
                    HWND(SendMessageW(hwnd, LVM_GETHEADER, None, None).0 as *mut core::ffi::c_void);
                // A real header is the list's own, on its thread; a list
                // a plugin subclassed to answer otherwise is not followed.
                if !header.is_invalid()
                    && GetWindowThreadProcessId(header, None)
                        == GetWindowThreadProcessId(hwnd, None)
                {
                    set_theme(header, dark, w!("DarkMode_ItemsView"));
                }
                // The light scheme gives the list back the colours it had
                // when it was registered: a fresh list's text background
                // is `CLR_NONE`, not the window colour.
                let own = LIST_COLOURS.with(|l| l.borrow().get(&(hwnd.0 as isize)).copied());
                let [bg, fg, text_bg] = match own {
                    Some(own) if !dark => own,
                    _ => [bg, fg, bg],
                };
                SendMessageW(hwnd, LVM_SETBKCOLOR, None, Some(LPARAM(bg as isize)));
                SendMessageW(
                    hwnd,
                    LVM_SETTEXTBKCOLOR,
                    None,
                    Some(LPARAM(text_bg as isize)),
                );
                SendMessageW(hwnd, LVM_SETTEXTCOLOR, None, Some(LPARAM(fg as isize)));
            }
            Kind::Tree => {
                set_theme(hwnd, dark, w!("DarkMode_Explorer"));
                // The background and text take -1 for the system's colour,
                // and the lines `CLR_DEFAULT`: -1 is no colour for them,
                // which the tree draws black (measured).
                let (bg, fg, line) = if dark {
                    (bg as isize, fg as isize, DARK.dim_text as isize)
                } else {
                    (-1, -1, CLR_DEFAULT as isize)
                };
                SendMessageW(hwnd, TVM_SETBKCOLOR, None, Some(LPARAM(bg)));
                SendMessageW(hwnd, TVM_SETTEXTCOLOR, None, Some(LPARAM(fg)));
                SendMessageW(hwnd, TVM_SETLINECOLOR, None, Some(LPARAM(line)));
            }
            // Only a floating group has a frame of its own; a docked one
            // is a child window, which DWM would refuse.
            Kind::Redraw if !is_child(hwnd) => {
                crate::scheme::apply_title_bar(
                    hwnd,
                    if dark {
                        ColourScheme::Dark
                    } else {
                        ColourScheme::Light
                    },
                );
            }
            Kind::Redraw => {}
        }
    }
}

/// Styles one of the host's controls, or a plugin's that a dialog's
/// theming reaches (`dark_dialogs`), for the scheme, without recording
/// it.
///
/// # Safety
///
/// `hwnd` must be a live window of the UI thread.
pub(crate) unsafe fn style_control(hwnd: HWND, kind: Kind, dark: bool) {
    // SAFETY: the caller's contract.
    unsafe { style(hwnd, kind, dark) };
}

/// Sets whether the chrome is dark, for a test of code that reads it.
#[cfg(test)]
pub(crate) fn set_dark_for_test(dark: bool) {
    DARK_NOW.with(|d| d.set(dark));
}

/// Makes the chrome follow `scheme`: restyles the registered controls
/// and redraws the main window's chrome and the floating dock groups.
/// Called at startup once the chrome exists, at every scheme change and
/// when high contrast is switched.
///
/// A light start with nothing to undo does nothing.
///
/// # Safety
///
/// Called on the UI thread that owns `main`, the main window.
pub(crate) unsafe fn apply(main: HWND, scheme: ColourScheme) {
    let dark = chrome_dark(scheme, crate::dark_menus::high_contrast());
    if dark == is_dark() {
        return;
    }
    DARK_NOW.with(|d| d.set(dark));
    // SAFETY: on the UI thread, the caller's contract.
    unsafe { swap_plugin_images(dark) };
    let controls = REGISTERED.with(|r| {
        let mut r = r.borrow_mut();
        // SAFETY: `IsWindow` takes any value.
        r.retain(|&(h, _)| unsafe { IsWindow(Some(HWND(h as *mut core::ffi::c_void))) }.as_bool());
        r.clone()
    });
    for (h, kind) in controls {
        let hwnd = HWND(h as *mut core::ffi::c_void);
        // SAFETY: a live window of the UI thread, checked above.
        unsafe {
            style(hwnd, kind, dark);
            let _ = RedrawWindow(
                Some(hwnd),
                None,
                None,
                RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN,
            );
        }
    }
    // SAFETY: `main` is the main window.
    unsafe {
        let _ = RedrawWindow(
            Some(main),
            None,
            None,
            RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codepp_core::colour::{contrast_ratio, to_colorref, MIN_TEXT_CONTRAST};

    #[test]
    fn the_chrome_is_dark_only_in_the_dark_scheme_without_high_contrast() {
        assert!(chrome_dark(ColourScheme::Dark, false));
        assert!(!chrome_dark(ColourScheme::Dark, true));
        assert!(!chrome_dark(ColourScheme::Light, false));
        assert!(!chrome_dark(ColourScheme::Light, true));
    }

    /// `to_colorref` swaps red and blue, so it also turns a COLORREF back
    /// into the 0xRRGGBB the contrast helper takes.
    fn ratio(a: u32, b: u32) -> f64 {
        contrast_ratio(to_colorref(a), to_colorref(b))
    }

    #[test]
    fn the_text_is_readable_on_every_dark_surface() {
        for surface in [DARK.face, DARK.raised, DARK.hot, DARK.pressed, DARK.view] {
            let r = ratio(DARK.text, surface);
            assert!(r >= MIN_TEXT_CONTRAST, "{r} on {surface:06X}");
        }
        for surface in [DARK.face, DARK.raised] {
            let r = ratio(DARK.dim_text, surface);
            assert!(r >= MIN_TEXT_CONTRAST, "dim {r} on {surface:06X}");
        }
    }

    #[test]
    fn a_brush_is_made_once_per_colour() {
        let a = brush(0x0012_3456);
        assert_eq!(brush(0x0012_3456), a);
        assert_ne!(brush(0x0065_4321), a);
    }

    #[test]
    fn a_status_parts_tabs_say_how_it_is_aligned() {
        let w = |t: &str| t.encode_utf16().collect::<Vec<u16>>();
        assert_eq!(status_text_layout(&w("INS")), (DT_LEFT, &w("INS")[..]));
        assert_eq!(
            status_text_layout(&w("\tUTF-8")),
            (DT_CENTER, &w("UTF-8")[..])
        );
        assert_eq!(
            status_text_layout(&w("\t\tLn: 1")),
            (DT_RIGHT, &w("Ln: 1")[..])
        );
        assert_eq!(status_text_layout(&w("\t\t\tx")), (DT_RIGHT, &w("\tx")[..]));
        assert_eq!(status_text_layout(&[]), (DT_LEFT, &[][..]));
    }

    #[test]
    fn a_light_start_does_nothing() {
        // SAFETY: a null window; the light scheme with nothing to undo
        // returns before using it.
        unsafe { apply(HWND::default(), ColourScheme::Light) };
        assert!(!is_dark());
    }

    /// Sets the chrome's state for this test thread, as `apply` would.
    fn set_dark(dark: bool) {
        DARK_NOW.with(|d| d.set(dark));
    }

    /// A 4x4 memory DC, for reading back what was drawn.
    struct Canvas {
        dc: HDC,
        bitmap: windows::Win32::Graphics::Gdi::HBITMAP,
    }

    impl Canvas {
        fn new() -> Self {
            use windows::Win32::Graphics::Gdi::{
                CreateCompatibleBitmap, CreateCompatibleDC, GetDC, ReleaseDC,
            };
            // SAFETY: a screen DC, released at once; the memory DC and
            // bitmap are this value's, freed when it drops.
            unsafe {
                let screen = GetDC(None);
                let dc = CreateCompatibleDC(Some(screen));
                let bitmap = CreateCompatibleBitmap(screen, 4, 4);
                ReleaseDC(None, screen);
                SelectObject(dc, HGDIOBJ(bitmap.0));
                Self { dc, bitmap }
            }
        }

        fn pixel(&self) -> u32 {
            // SAFETY: the canvas's own DC.
            unsafe { windows::Win32::Graphics::Gdi::GetPixel(self.dc, 1, 1).0 }
        }
    }

    impl Drop for Canvas {
        fn drop(&mut self) {
            use windows::Win32::Graphics::Gdi::{DeleteDC, DeleteObject};
            // SAFETY: the canvas's own objects.
            unsafe {
                let _ = DeleteDC(self.dc);
                let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            }
        }
    }

    /// The toolbar's per-button hook: nothing in the light scheme or at
    /// another stage; in the dark one, the hot and pressed shades under
    /// the button, and the theme's back and edges left out.
    #[test]
    fn the_toolbar_buttons_take_the_dark_shades() {
        use windows::Win32::UI::Controls::{CDDS_PREPAINT, NMCUSTOMDRAW_DRAW_STATE_FLAGS};
        let canvas = Canvas::new();
        let item = |state: u32| NMCUSTOMDRAW {
            dwDrawStage: CDDS_ITEMPREPAINT,
            hdc: canvas.dc,
            rc: RECT {
                left: 0,
                top: 0,
                right: 4,
                bottom: 4,
            },
            uItemState: NMCUSTOMDRAW_DRAW_STATE_FLAGS(state),
            ..Default::default()
        };
        set_dark(false);
        assert_eq!(toolbar_item(&item(CDIS_HOT.0)), None);
        set_dark(true);
        let answer = Some(LRESULT((TBCDRF_NOBACKGROUND | TBCDRF_NOEDGES) as isize));
        let mut other = item(0);
        other.dwDrawStage = CDDS_PREPAINT;
        assert_eq!(toolbar_item(&other), None);
        for (state, shade) in [
            (CDIS_HOT.0, DARK.hot),
            (CDIS_SELECTED.0, DARK.pressed),
            (CDIS_CHECKED.0, DARK.pressed),
            (CDIS_CHECKED.0 | CDIS_HOT.0, DARK.pressed),
        ] {
            assert_eq!(toolbar_item(&item(state)), answer);
            assert_eq!(canvas.pixel(), shade, "state {state:#x}");
        }
        // A plain button leaves what is under it: the toolbar's back.
        // SAFETY: the canvas's own DC.
        unsafe {
            let all = RECT {
                left: 0,
                top: 0,
                right: 4,
                bottom: 4,
            };
            FillRect(canvas.dc, &raw const all, brush(0x0012_3456));
        }
        assert_eq!(toolbar_item(&item(0)), answer);
        assert_eq!(canvas.pixel(), 0x0012_3456);
        set_dark(false);
    }

    /// Static text and buttons on a chrome panel: the panel's own answer
    /// in the light scheme, light text on the face in the dark one.
    #[test]
    fn the_panels_text_takes_the_dark_colours() {
        use windows::Win32::Graphics::Gdi::{GetBkColor, GetTextColor};
        let canvas = Canvas::new();
        let wparam = WPARAM(canvas.dc.0 as usize);
        set_dark(false);
        // SAFETY: the canvas's own DC.
        assert_eq!(unsafe { ctl_color(wparam) }, None);
        set_dark(true);
        // SAFETY: as above.
        let answer = unsafe { ctl_color(wparam) };
        assert_eq!(answer, Some(LRESULT(brush(DARK.face).0 as isize)));
        // SAFETY: as above.
        unsafe {
            assert_eq!(GetTextColor(canvas.dc).0, DARK.text);
            assert_eq!(GetBkColor(canvas.dc).0, DARK.face);
        }
        set_dark(false);
    }

    /// A real list and tree, styled dark and back: their colours are the
    /// dark ones, then the system's again. The tree's lines must come back
    /// as `CLR_DEFAULT`: -1, which the other two messages take, draws them
    /// black (seen in the real app).
    #[test]
    fn a_list_and_a_tree_take_the_dark_colours_and_give_them_back() {
        use windows::Win32::UI::Controls::{
            InitCommonControlsEx, ICC_LISTVIEW_CLASSES, ICC_TREEVIEW_CLASSES, INITCOMMONCONTROLSEX,
            LVM_GETBKCOLOR, LVM_GETTEXTBKCOLOR, LVM_GETTEXTCOLOR, TVM_GETBKCOLOR, TVM_GETLINECOLOR,
            TVM_GETTEXTCOLOR, WC_LISTVIEWW, WC_TREEVIEWW,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP,
        };
        let icc = INITCOMMONCONTROLSEX {
            dwSize: u32::try_from(std::mem::size_of::<INITCOMMONCONTROLSEX>()).unwrap(),
            dwICC: ICC_LISTVIEW_CLASSES | ICC_TREEVIEW_CLASSES,
        };
        // SAFETY: windows of this test, never shown, destroyed at its end.
        unsafe {
            let _ = InitCommonControlsEx(&raw const icc);
            let make = |class| {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    class,
                    PCWSTR::null(),
                    WS_POPUP,
                    0,
                    0,
                    100,
                    100,
                    None,
                    None,
                    None,
                    None,
                )
                .expect("a control")
            };
            let ask = |hwnd, msg| SendMessageW(hwnd, msg, None, None).0 as u32;
            let list = make(WC_LISTVIEWW);
            let list_colours = |list| {
                (
                    ask(list, LVM_GETBKCOLOR),
                    ask(list, LVM_GETTEXTCOLOR),
                    ask(list, LVM_GETTEXTBKCOLOR),
                )
            };
            let fresh = list_colours(list);
            // Registered in the light scheme, so only its colours are
            // noted, as at a light start.
            set_dark(false);
            register(list, Kind::List);
            assert_eq!(list_colours(list), fresh);
            style(list, Kind::List, true);
            assert_eq!(list_colours(list), (DARK.view, DARK.text, DARK.view));
            style(list, Kind::List, false);
            assert_eq!(
                list_colours(list),
                fresh,
                "the list's colours as a fresh list has them, its text background included"
            );
            unregister(list);

            let tree = make(WC_TREEVIEWW);
            let (bg, fg, line) = (
                ask(tree, TVM_GETBKCOLOR),
                ask(tree, TVM_GETTEXTCOLOR),
                ask(tree, TVM_GETLINECOLOR),
            );
            style(tree, Kind::Tree, true);
            assert_eq!(ask(tree, TVM_GETBKCOLOR), DARK.view);
            assert_eq!(ask(tree, TVM_GETTEXTCOLOR), DARK.text);
            assert_eq!(ask(tree, TVM_GETLINECOLOR), DARK.dim_text);
            style(tree, Kind::Tree, false);
            assert_eq!(
                (
                    ask(tree, TVM_GETBKCOLOR),
                    ask(tree, TVM_GETTEXTCOLOR),
                    ask(tree, TVM_GETLINECOLOR)
                ),
                (bg, fg, line),
                "the tree's colours as a fresh tree has them"
            );
            let _ = DestroyWindow(list);
            let _ = DestroyWindow(tree);
        }
    }

    #[test]
    fn a_plugin_button_shows_the_schemes_image() {
        set_dark(false);
        assert_eq!(plugin_image_for(3, Some(4)), 3);
        assert_eq!(plugin_image_for(3, None), 3);
        set_dark(true);
        assert_eq!(plugin_image_for(3, Some(4)), 4);
        assert_eq!(plugin_image_for(3, None), 3);
        set_dark(false);
    }

    /// The registry holds live windows only, each once: a window gone
    /// since, or registered again, leaves no stale record whose handle
    /// another window could be given.
    #[test]
    fn the_registry_keeps_live_windows_once() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP,
        };
        let records = || REGISTERED.with(|r| r.borrow().clone());
        set_dark(false);
        // SAFETY: windows of this test, never shown, destroyed at its end.
        unsafe {
            let make = || {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("STATIC"),
                    PCWSTR::null(),
                    WS_POPUP,
                    0,
                    0,
                    10,
                    10,
                    None,
                    None,
                    None,
                    None,
                )
                .expect("a window")
            };
            let (a, b) = (make(), make());
            register(a, Kind::Redraw);
            register(a, Kind::Redraw);
            assert_eq!(records(), vec![(a.0 as isize, Kind::Redraw)]);
            let _ = DestroyWindow(a);
            register(b, Kind::Redraw);
            assert_eq!(records(), vec![(b.0 as isize, Kind::Redraw)]);
            unregister(b);
            assert_eq!(records(), vec![]);
            let _ = DestroyWindow(b);
        }
    }

    #[test]
    fn a_second_request_for_a_command_replaces_its_record() {
        let toolbar = HWND(8 as *mut core::ffi::c_void);
        record_plugin_image(toolbar, 51_000, 1, Some(2));
        record_plugin_image(toolbar, 51_000, 3, Some(4));
        record_plugin_image(toolbar, 51_001, 5, Some(6));
        let images = PLUGIN_IMAGES.with(|p| p.borrow().1.clone());
        assert_eq!(images, vec![(51_000, 3, 4), (51_001, 5, 6)]);
        // A request with no dark image drops the command's record, so a
        // scheme change does not put an earlier request's image back.
        record_plugin_image(toolbar, 51_000, 7, None);
        let images = PLUGIN_IMAGES.with(|p| p.borrow().1.clone());
        assert_eq!(images, vec![(51_001, 5, 6)]);
    }

    #[test]
    fn the_light_chrome_keeps_its_own_brush() {
        assert!(!is_dark());
        assert_eq!(face_brush(), crate::dialog_bg_brush());
    }
}
