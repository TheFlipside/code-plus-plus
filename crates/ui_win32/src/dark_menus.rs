//! Dark menus: the menu bar and every popup menu in the dark scheme.
//!
//! Step 3's second slice of dark mode (DESIGN.md §7.4, the dark-mode
//! entry). Windows has no documented way to draw a classic Win32 menu
//! dark, so this uses two undocumented mechanisms, as the maintainer
//! approved for this step:
//!
//! * **Popup menus** (every menu that drops from the bar, context menus,
//!   the system menu) follow the application's *preferred app mode*,
//!   which uxtheme sets through `SetPreferredAppMode` (ordinal 135, from
//!   Windows 10 1903, build 18362). `FlushMenuThemes` (136) makes menus
//!   already built pick it up, and `RefreshImmersiveColorPolicyState` (104)
//!   makes uxtheme read the policy again first. `AllowDarkModeForWindow`
//!   (133) marks the main window as one that may be drawn dark. These
//!   functions are exported by ordinal only, so they are looked up by
//!   ordinal, on a build where the ordinal is known to mean them; on any
//!   other build, or where one is missing, the menus stay light.
//! * **The menu bar** is not drawn by the theme at all in either mode.
//!   Windows asks the window to draw it with two undocumented messages,
//!   `WM_UAHDRAWMENU` (the bar's background) and `WM_UAHDRAWMENUITEM`
//!   (each item), which `DefWindowProcW` answers by drawing it light. In
//!   the dark scheme the main window answers them itself ([`draw_bar`],
//!   [`draw_bar_item`]), and paints over the one-pixel light line Windows
//!   leaves between the bar and the client area ([`paint_bar_bottom_line`]).
//!   The layouts of the structures they carry are a widely published
//!   reverse-engineering result, pinned here by size tests.
//!
//! The `+` at the bar's right edge is owner-drawn in the light scheme, and
//! that is what decides the second mechanism: measured on Windows 11 build
//! 26300, a bar with an owner-drawn item gets neither message. So the dark
//! scheme makes the `+` a text item (`menu_bar_plus::set_owner_drawn`),
//! which [`draw_bar_item`] tells apart by its item data and draws at 120%
//! as the owner-drawn one is (`menu_bar_plus::paint`).
//!
//! Nothing here runs in the light scheme unless the dark one was applied
//! first: a light start loads no library and calls nothing.
//!
//! High contrast keeps the menus to Windows: its colours are the user's,
//! and drawing over them would defeat the setting.

use std::cell::Cell;
use std::sync::OnceLock;

use codepp_core::colour::ColourScheme;
use windows::core::{w, PCSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, DrawTextW, FillRect, GetWindowDC, MapWindowPoints, OffsetRect,
    ReleaseDC, SetBkMode, SetTextColor, BACKGROUND_MODE, DT_CENTER, DT_HIDEPREFIX, DT_SINGLELINE,
    DT_VCENTER, HBRUSH, HDC, HGDIOBJ, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::Win32::System::Threading::GetCurrentThreadStackLimits;
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, ODS_DISABLED, ODS_FLAGS, ODS_GRAYED, ODS_HOTLIGHT, ODS_NOACCEL, ODS_SELECTED,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DrawMenuBar, GetClientRect, GetMenuBarInfo, GetMenuItemInfoW, GetWindowRect,
    SystemParametersInfoW, HMENU, MENUBARINFO, MENUITEMINFOW, MFT_BITMAP, MFT_OWNERDRAW, MIIM_DATA,
    MIIM_FTYPE, MIIM_STRING, OBJID_MENU, SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

/// Asks the window to draw the menu bar's background. `lParam` points at
/// a [`UahMenu`].
pub(crate) const WM_UAHDRAWMENU: u32 = 0x0091;

/// Asks the window to draw one item of the menu bar. `lParam` points at a
/// [`UahDrawMenuItem`].
pub(crate) const WM_UAHDRAWMENUITEM: u32 = 0x0092;

/// The first Windows build on which uxtheme's ordinal 135 is
/// `SetPreferredAppMode` (Windows 10 1903). On build 17763 it is
/// `AllowDarkModeForApp(bool)`, which takes another argument, so a build
/// before this one gets no dark menus at all.
pub(crate) const FIRST_SUPPORTED_BUILD: u32 = 18362;

/// `SetPreferredAppMode`'s argument: the menus follow neither the system
/// nor the app, and are light (uxtheme's own default).
const APP_MODE_DEFAULT: i32 = 0;

/// `SetPreferredAppMode`'s argument: the menus are dark whatever the
/// system's app mode says.
const APP_MODE_FORCE_DARK: i32 = 2;

/// The `MENU` the bar-drawing messages carry: the menu, the DC to draw in,
/// and flags this module does not read.
#[repr(C)]
pub(crate) struct UahMenu {
    pub(crate) hmenu: HMENU,
    pub(crate) hdc: HDC,
    pub(crate) flags: u32,
}

/// The size information `WM_UAHDRAWMENUITEM` carries for an item: a union
/// of two or four `SIZE`s, read here as the larger.
#[repr(C)]
struct UahMenuItemMetrics {
    sizes: [[u32; 2]; 4],
}

/// The popup metrics `WM_UAHDRAWMENUITEM` carries: four widths and a
/// two-bit field in a `DWORD`.
#[repr(C)]
struct UahMenuPopupMetrics {
    widths: [u32; 4],
    update_max_widths: u32,
}

/// The item `WM_UAHDRAWMENUITEM` is about: its position in the menu.
#[repr(C)]
struct UahMenuItem {
    position: i32,
    metrics: UahMenuItemMetrics,
    popup_metrics: UahMenuPopupMetrics,
}

/// What `WM_UAHDRAWMENUITEM` points at.
#[repr(C)]
pub(crate) struct UahDrawMenuItem {
    dis: DRAWITEMSTRUCT,
    menu: UahMenu,
    item: UahMenuItem,
}

/// The dark menu bar's colours, as `0x00BBGGRR`: the bar the same grey as
/// Windows 11's dark title bar above it, white text, a mid grey for items
/// that are greyed, and a lighter grey under the item that is hot or open.
pub(crate) const DARK_BAR: u32 = 0x0020_2020;
/// The dark menu bar's text.
pub(crate) const DARK_TEXT: u32 = 0x00FF_FFFF;
/// The dark menu bar's greyed text.
pub(crate) const DARK_GRAYED_TEXT: u32 = 0x0080_8080;
/// The dark menu bar under the hot or open item.
pub(crate) const DARK_HIGHLIGHT: u32 = 0x003D_3D3D;

/// The fill and text colours of a dark menu-bar item in `state`.
pub(crate) fn item_colours(state: ODS_FLAGS) -> (COLORREF, COLORREF) {
    let highlighted = state.0 & (ODS_HOTLIGHT.0 | ODS_SELECTED.0) != 0;
    let grayed = state.0 & (ODS_GRAYED.0 | ODS_DISABLED.0) != 0;
    let fill = if highlighted {
        DARK_HIGHLIGHT
    } else {
        DARK_BAR
    };
    let text = if grayed { DARK_GRAYED_TEXT } else { DARK_TEXT };
    (COLORREF(fill), COLORREF(text))
}

/// Whether the menus are drawn dark: the dark scheme, a Windows whose
/// uxtheme can do it, and no high contrast.
pub(crate) const fn menus_dark(scheme: ColourScheme, supported: bool, high_contrast: bool) -> bool {
    matches!(scheme, ColourScheme::Dark) && supported && !high_contrast
}

/// Whether a Windows build is one this module knows the ordinals of.
pub(crate) const fn build_is_supported(build: u32) -> bool {
    build >= FIRST_SUPPORTED_BUILD
}

thread_local! {
    /// Whether the menus are dark now, as [`apply`] last left them. Read
    /// by the menu-bar messages, which may arrive under any borrow.
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    /// Whether [`apply`] ever set the app mode, so that a light start
    /// calls nothing.
    static TOUCHED: Cell<bool> = const { Cell::new(false) };
}

/// Whether the menus are dark now.
pub(crate) fn active() -> bool {
    ACTIVE.with(Cell::get)
}

type SetPreferredAppModeFn = unsafe extern "system" fn(i32) -> i32;
// C++ `bool`: one byte as argument and as result. The result is taken as a
// `u8`, since only its low byte is defined, and is not read.
type AllowDarkModeForWindowFn = unsafe extern "system" fn(HWND, bool) -> u8;
type VoidFn = unsafe extern "system" fn();

/// uxtheme's functions, where this Windows has them.
#[derive(Clone, Copy)]
struct UxTheme {
    set_preferred_app_mode: SetPreferredAppModeFn,
    flush_menu_themes: VoidFn,
    allow_dark_mode_for_window: Option<AllowDarkModeForWindowFn>,
    refresh_policy: Option<VoidFn>,
}

/// The Windows build number, from `RtlGetVersion`, which is not lied to
/// by compatibility shims as `GetVersionExW` is.
pub(crate) fn windows_build() -> Option<u32> {
    type RtlGetVersionFn = unsafe extern "system" fn(*mut OSVERSIONINFOW) -> i32;
    // SAFETY: ntdll is mapped in every process; the name is a literal.
    let proc = unsafe {
        let ntdll = GetModuleHandleW(w!("ntdll.dll")).ok()?;
        GetProcAddress(ntdll, windows::core::s!("RtlGetVersion"))?
    };
    // SAFETY: ntdll's `RtlGetVersion` has this signature.
    let get = unsafe { std::mem::transmute::<usize, RtlGetVersionFn>(proc as usize) };
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: u32::try_from(std::mem::size_of::<OSVERSIONINFOW>()).ok()?,
        ..Default::default()
    };
    // SAFETY: `info` is sized as its first field says, and outlives the
    // call.
    let status = unsafe { get(&raw mut info) };
    (status == 0).then_some(info.dwBuildNumber)
}

/// uxtheme's functions, looked up once, on a supported build.
fn uxtheme() -> Option<UxTheme> {
    static FUNCTIONS: OnceLock<Option<UxTheme>> = OnceLock::new();
    *FUNCTIONS.get_or_init(|| {
        // Only 64-bit builds call the ordinals: there the arguments travel
        // in registers, so a signature that changed under a future Windows
        // would misbehave rather than unbalance the stack, as `stdcall`
        // would on 32-bit x86. Code++ ships 64-bit builds only.
        if cfg!(not(target_pointer_width = "64")) {
            return None;
        }
        let build = windows_build()?;
        if !build_is_supported(build) {
            tracing::info!(build, "this Windows has no dark menus; keeping them light");
            return None;
        }
        // SAFETY: loads a system DLL from System32 only, which a themed
        // process has mapped already; it is never freed.
        let module =
            unsafe { LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
                .ok()?;
        // SAFETY: an ordinal is passed as a pointer-sized integer below
        // 0x10000, which `GetProcAddress` takes for an ordinal.
        let by_ordinal = |ordinal: u16| unsafe {
            GetProcAddress(module, PCSTR(usize::from(ordinal) as *const u8)).map(|p| p as usize)
        };
        let (Some(mode), Some(flush)) = (by_ordinal(135), by_ordinal(136)) else {
            tracing::info!(
                build,
                "uxtheme lacks the dark-menu ordinals; keeping them light"
            );
            return None;
        };
        // SAFETY: on a supported build these ordinals are the functions
        // whose signatures the types above give.
        unsafe {
            Some(UxTheme {
                set_preferred_app_mode: std::mem::transmute::<usize, SetPreferredAppModeFn>(mode),
                flush_menu_themes: std::mem::transmute::<usize, VoidFn>(flush),
                allow_dark_mode_for_window: by_ordinal(133)
                    .map(|p| std::mem::transmute::<usize, AllowDarkModeForWindowFn>(p)),
                refresh_policy: by_ordinal(104).map(|p| std::mem::transmute::<usize, VoidFn>(p)),
            })
        }
    })
}

/// Marks `hwnd` as a window that may be drawn dark, or not: what lets a
/// control styled `DarkMode_Explorer` draw its scroll bars dark
/// (`dark_chrome`). Does nothing where uxtheme lacks the function.
pub(crate) fn allow_dark_mode_for_window(hwnd: HWND, allow: bool) {
    if let Some(allow_fn) = uxtheme().and_then(|ux| ux.allow_dark_mode_for_window) {
        // SAFETY: uxtheme's function (see `uxtheme`), on the UI thread,
        // with a window of it.
        unsafe {
            allow_fn(hwnd, allow);
        }
    }
}

/// Whether high contrast is on.
pub(crate) fn high_contrast() -> bool {
    let mut hc = HIGHCONTRASTW {
        cbSize: u32::try_from(std::mem::size_of::<HIGHCONTRASTW>()).unwrap_or(0),
        ..Default::default()
    };
    // SAFETY: `hc` is sized as its first field says, and outlives the
    // call.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            hc.cbSize,
            Some((&raw mut hc).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    ok.is_ok() && hc.dwFlags.0 & HCF_HIGHCONTRASTON.0 != 0
}

/// Makes the menus follow `scheme`: dark popups through the app mode, and
/// the bar drawn by hand. Called at startup before the window is shown,
/// when the scheme changes, and when high contrast is switched.
///
/// The menu-bar messages it changes the answer to arrive with no state, so
/// this needs none.
///
/// # Safety
///
/// Called on the UI thread that owns `hwnd`, the main window.
pub(crate) unsafe fn apply(hwnd: HWND, scheme: ColourScheme) {
    let wants_dark = matches!(scheme, ColourScheme::Dark);
    if !wants_dark && !TOUCHED.with(Cell::get) {
        // A light start: nothing to undo, and nothing is loaded.
        return;
    }
    let Some(ux) = uxtheme() else {
        ACTIVE.with(|a| a.set(false));
        return;
    };
    let dark = menus_dark(scheme, true, high_contrast());
    TOUCHED.with(|t| t.set(true));
    // SAFETY: the functions are uxtheme's (see `uxtheme`), called on the
    // UI thread with the arguments their signatures give.
    unsafe {
        if let Some(allow) = ux.allow_dark_mode_for_window {
            allow(hwnd, dark);
        }
        (ux.set_preferred_app_mode)(if dark {
            APP_MODE_FORCE_DARK
        } else {
            APP_MODE_DEFAULT
        });
        if let Some(refresh) = ux.refresh_policy {
            refresh();
        }
        (ux.flush_menu_themes)();
    }
    // The bar is drawn by hand only once the `+` is a text item: an
    // owner-drawn one keeps Windows from asking. A swap that failed leaves
    // the bar to Windows, light, beside dark popups.
    let swapped = crate::menu_bar_plus::set_owner_drawn_recorded(!dark);
    if dark && !swapped {
        tracing::warn!("the menu bar's + could not be made a text item; the bar stays light");
    }
    ACTIVE.with(|a| a.set(dark && swapped));
    // SAFETY: `hwnd` is the main window; a hidden or absent bar is a no-op.
    unsafe {
        let _ = DrawMenuBar(hwnd);
    }
}

/// A brush this module made, deleted when dropped.
struct OwnedBrush(HBRUSH);

impl OwnedBrush {
    fn solid(colour: u32) -> Option<Self> {
        // SAFETY: creates a GDI object; no pointers.
        let brush = unsafe { CreateSolidBrush(COLORREF(colour)) };
        (!brush.is_invalid()).then_some(Self(brush))
    }
}

impl Drop for OwnedBrush {
    fn drop(&mut self) {
        // SAFETY: the brush is this guard's and selected into no DC.
        unsafe {
            let _ = DeleteObject(HGDIOBJ(self.0 .0));
        }
    }
}

/// The menu bar's rectangle in `hwnd`'s window coordinates, the frame
/// included, as `GetWindowDC` draws.
fn bar_rect(hwnd: HWND) -> Option<RECT> {
    let mut mbi = MENUBARINFO {
        cbSize: u32::try_from(std::mem::size_of::<MENUBARINFO>()).ok()?,
        ..Default::default()
    };
    let mut window = RECT::default();
    // SAFETY: `hwnd` is the caller's window; the structures outlive the
    // calls. A window with no bar, or a hidden one, fails the first call.
    unsafe {
        GetMenuBarInfo(hwnd, OBJID_MENU, 0, &raw mut mbi).ok()?;
        GetWindowRect(hwnd, &raw mut window).ok()?;
    }
    let mut bar = mbi.rcBar;
    // SAFETY: plain arithmetic on a local rectangle.
    unsafe {
        let _ = OffsetRect(&raw mut bar, -window.left, -window.top);
    }
    Some(bar)
}

/// Whether `size` bytes at `address` lie, aligned to `align`, in this
/// thread's stack between this function's frame and the stack's top: in a
/// frame of one of its callers.
///
/// Windows sends the menu-bar messages from user32 on the window's own
/// thread, with the structure in a frame of its own below the window
/// procedure's caller, so a real message passes. A message another process
/// posts or sends carries whatever number it chose, and a pointer outside
/// that range is not read: being committed and in use, the range cannot
/// fault, whatever a guessed address inside it holds. The handlers then
/// read an `HMENU` and an `HDC` from it, which Windows validates.
#[inline(never)]
fn in_a_callers_frame(address: isize, size: usize, align: usize) -> bool {
    let Ok(address) = usize::try_from(address) else {
        return false;
    };
    if address == 0 || align == 0 || address % align != 0 {
        return false;
    }
    let mut low = 0usize;
    let mut high = 0usize;
    // SAFETY: writes two `usize`s the call is handed.
    unsafe { GetCurrentThreadStackLimits(&raw mut low, &raw mut high) };
    // A local of this frame: everything above it up to `high` is in use.
    let here = std::hint::black_box(0u8);
    let floor = (&raw const here as usize).max(low);
    address > floor && address.checked_add(size).is_some_and(|end| end <= high)
}

/// Answers `WM_UAHDRAWMENU` in the dark scheme: fills the bar's background.
/// Returns whether it did; otherwise the caller hands the message on.
///
/// # Safety
///
/// `lparam` must be what Windows sent with the message: a pointer to a
/// [`UahMenu`], or NULL.
pub(crate) unsafe fn draw_bar(hwnd: HWND, lparam: LPARAM) -> bool {
    if !active() {
        return false;
    }
    let menu = lparam.0 as *const UahMenu;
    if !in_a_callers_frame(
        lparam.0,
        std::mem::size_of::<UahMenu>(),
        std::mem::align_of::<UahMenu>(),
    ) {
        return false;
    }
    // SAFETY: the caller's contract; checked to lie, aligned, in a frame
    // of this thread's stack above this one.
    let hdc = unsafe { (*menu).hdc };
    let (Some(mut rect), Some(brush)) = (bar_rect(hwnd), OwnedBrush::solid(DARK_BAR)) else {
        return false;
    };
    // One pixel above the bar's rectangle too, as published recipes fill,
    // for a light row Windows is said to leave there. Not established: the
    // dark title bar above is the same colour either way.
    rect.top -= 1;
    // SAFETY: the DC Windows handed over for this message.
    unsafe {
        FillRect(hdc, &raw const rect, brush.0);
    }
    true
}

/// Answers `WM_UAHDRAWMENUITEM` in the dark scheme: draws one text item of
/// the bar, the `+` at its larger size. Returns whether it did; owner-drawn
/// and bitmap items, and any item whose text cannot be read, are left to
/// Windows.
///
/// # Safety
///
/// `lparam` must be what Windows sent with the message: a pointer to a
/// [`UahDrawMenuItem`], or NULL. `hwnd` is the main window.
pub(crate) unsafe fn draw_bar_item(hwnd: HWND, lparam: LPARAM) -> bool {
    if !active() {
        return false;
    }
    let item = lparam.0 as *const UahDrawMenuItem;
    if !in_a_callers_frame(
        lparam.0,
        std::mem::size_of::<UahDrawMenuItem>(),
        std::mem::align_of::<UahDrawMenuItem>(),
    ) {
        return false;
    }
    // SAFETY: the caller's contract; checked to lie, aligned, in a frame
    // of this thread's stack above this one.
    let item = unsafe { &*item };
    let Ok(position) = u32::try_from(item.item.position) else {
        return false;
    };
    let mut text = [0u16; 256];
    let mut info = MENUITEMINFOW {
        cbSize: u32::try_from(std::mem::size_of::<MENUITEMINFOW>()).unwrap_or(0),
        fMask: MIIM_STRING | MIIM_FTYPE | MIIM_DATA,
        dwTypeData: windows::core::PWSTR(text.as_mut_ptr()),
        cch: u32::try_from(text.len() - 1).unwrap_or(0),
        ..Default::default()
    };
    // SAFETY: `info` describes `text`, which outlives the call.
    if unsafe { GetMenuItemInfoW(item.menu.hmenu, position, true, &raw mut info) }.is_err() {
        return false;
    }
    if info.fType.0 & (MFT_OWNERDRAW.0 | MFT_BITMAP.0) != 0 {
        return false;
    }
    let dis = &item.dis;
    if info.dwItemData == crate::menu_bar_plus::PLUS_ITEM_DATA {
        // SAFETY: the DC and rectangle Windows handed over.
        return unsafe { crate::menu_bar_plus::paint(hwnd, dis.hDC, dis.rcItem, dis.itemState) };
    }
    let len = usize::try_from(info.cch).unwrap_or(0).min(text.len() - 1);
    let (fill, colour) = item_colours(dis.itemState);
    let Some(brush) = OwnedBrush::solid(fill.0) else {
        return false;
    };
    let mut rect = dis.rcItem;
    let mut format = DT_CENTER | DT_SINGLELINE | DT_VCENTER;
    if dis.itemState.0 & ODS_NOACCEL.0 != 0 {
        format |= DT_HIDEPREFIX;
    }
    // SAFETY: the DC and rectangle Windows handed over for this message,
    // with the menu font selected (measured: the dark bar's items sit where
    // the light one's do); the colour and mode are put back.
    unsafe {
        FillRect(dis.hDC, &raw const rect, brush.0);
        let old_mode = SetBkMode(dis.hDC, TRANSPARENT);
        let old_colour = SetTextColor(dis.hDC, colour);
        DrawTextW(dis.hDC, &mut text[..len], &raw mut rect, format);
        SetTextColor(dis.hDC, old_colour);
        SetBkMode(
            dis.hDC,
            BACKGROUND_MODE(u32::try_from(old_mode).unwrap_or(TRANSPARENT.0)),
        );
    }
    true
}

/// Paints over the one-pixel line Windows draws in the menu colour between
/// the bar and the client area, in the dark scheme. Called after
/// `DefWindowProcW` has answered `WM_NCPAINT` or `WM_NCACTIVATE`.
///
/// # Safety
///
/// `hwnd` must be the main window, on its UI thread.
pub(crate) unsafe fn paint_bar_bottom_line(hwnd: HWND) {
    if !active() || bar_rect(hwnd).is_none_or(|bar| bar.bottom <= bar.top) {
        return;
    }
    let mut client = RECT::default();
    let mut window = RECT::default();
    // SAFETY: `hwnd` is the caller's window; the rectangles outlive the
    // calls.
    unsafe {
        if GetClientRect(hwnd, &raw mut client).is_err()
            || GetWindowRect(hwnd, &raw mut window).is_err()
        {
            return;
        }
        let points = std::slice::from_raw_parts_mut((&raw mut client).cast::<POINT>(), 2);
        MapWindowPoints(Some(hwnd), None, points);
        let _ = OffsetRect(&raw mut client, -window.left, -window.top);
    }
    let line = RECT {
        left: client.left,
        top: client.top - 1,
        right: client.right,
        bottom: client.top,
    };
    let Some(brush) = OwnedBrush::solid(DARK_BAR) else {
        return;
    };
    // SAFETY: the window DC, released below; the line is inside the window.
    unsafe {
        let hdc = GetWindowDC(Some(hwnd));
        if hdc.is_invalid() {
            return;
        }
        FillRect(hdc, &raw const line, brush.0);
        ReleaseDC(Some(hwnd), hdc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codepp_core::colour::{contrast_ratio, to_colorref, MIN_TEXT_CONTRAST};
    use windows::Win32::UI::Controls::ODS_INACTIVE;

    /// The layouts the menu-bar messages carry, on a 64-bit build: the
    /// item's position follows the `DRAWITEMSTRUCT` and the menu.
    #[test]
    #[cfg(target_pointer_width = "64")]
    fn the_message_structures_have_their_published_layout() {
        assert_eq!(std::mem::size_of::<UahMenu>(), 24);
        assert_eq!(std::mem::size_of::<UahMenuItemMetrics>(), 32);
        assert_eq!(std::mem::size_of::<UahMenuPopupMetrics>(), 20);
        assert_eq!(std::mem::size_of::<UahMenuItem>(), 56);
        assert_eq!(std::mem::size_of::<DRAWITEMSTRUCT>(), 64);
        assert_eq!(std::mem::offset_of!(UahDrawMenuItem, menu), 64);
        assert_eq!(std::mem::offset_of!(UahDrawMenuItem, item), 88);
        assert_eq!(std::mem::size_of::<UahDrawMenuItem>(), 144);
    }

    #[test]
    fn only_a_build_with_set_preferred_app_mode_is_supported() {
        assert!(!build_is_supported(17763));
        assert!(!build_is_supported(18361));
        assert!(build_is_supported(18362));
        assert!(build_is_supported(26300));
    }

    #[test]
    fn the_menus_are_dark_only_in_the_dark_scheme_without_high_contrast() {
        assert!(menus_dark(ColourScheme::Dark, true, false));
        assert!(!menus_dark(ColourScheme::Light, true, false));
        assert!(!menus_dark(ColourScheme::Dark, false, false));
        assert!(!menus_dark(ColourScheme::Dark, true, true));
    }

    #[test]
    fn the_text_is_readable_on_the_bar_and_the_highlight() {
        // `to_colorref` swaps red and blue, so it also turns a COLORREF
        // back into the 0xRRGGBB the contrast helper takes.
        for fill in [DARK_BAR, DARK_HIGHLIGHT] {
            let ratio = contrast_ratio(to_colorref(DARK_TEXT), to_colorref(fill));
            assert!(ratio >= MIN_TEXT_CONTRAST, "{ratio} on {fill:06X}");
        }
    }

    #[test]
    fn the_item_colours_follow_its_state() {
        let plain = (COLORREF(DARK_BAR), COLORREF(DARK_TEXT));
        assert_eq!(item_colours(ODS_FLAGS(0)), plain);
        assert_eq!(item_colours(ODS_INACTIVE), plain);
        assert_eq!(
            item_colours(ODS_HOTLIGHT),
            (COLORREF(DARK_HIGHLIGHT), COLORREF(DARK_TEXT))
        );
        assert_eq!(item_colours(ODS_SELECTED).0, COLORREF(DARK_HIGHLIGHT));
        assert_eq!(item_colours(ODS_GRAYED).1, COLORREF(DARK_GRAYED_TEXT));
        assert_eq!(item_colours(ODS_DISABLED).1, COLORREF(DARK_GRAYED_TEXT));
    }

    #[test]
    fn a_light_start_calls_nothing() {
        // SAFETY: a null window; a light start returns before using it.
        unsafe { apply(HWND::default(), ColourScheme::Light) };
        assert!(!TOUCHED.with(Cell::get));
        assert!(!active());
    }

    /// A structure in a caller's frame passes; one in this frame, on the
    /// heap, at a made-up address or misaligned does not.
    #[test]
    fn only_a_pointer_into_a_callers_frame_is_read() {
        #[inline(never)]
        fn callee(address: isize) -> bool {
            in_a_callers_frame(address, 24, 8)
        }
        let on_stack = std::hint::black_box([0u64; 3]);
        let address = (&raw const on_stack) as isize;
        assert!(callee(address), "a caller's frame");
        assert!(!callee(address + 1), "misaligned");
        let heap = Box::new([0u64; 3]);
        assert!(!callee((&raw const *heap) as isize), "the heap");
        assert!(!callee(0x1000), "a made-up address");
        assert!(!callee(0));
        assert!(!callee(-8));
        assert!(!in_a_callers_frame(isize::MAX - 7, 24, 8), "past the top");
    }

    #[test]
    fn nothing_is_drawn_while_the_menus_are_light() {
        // SAFETY: the menus are not active on a fresh test thread, so the
        // pointer is never read.
        unsafe {
            assert!(!draw_bar(HWND::default(), LPARAM(8)));
            assert!(!draw_bar_item(HWND::default(), LPARAM(8)));
        }
    }
}
