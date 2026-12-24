//! The editor's context menu on Win32.
//!
//! Scintilla's own is switched off (`SCI_USEPOPUP`), so a right click in one
//! of the host's two views, or the menu key, reaches the main window as a
//! `WM_CONTEXTMENU`. [`show`] brings that view to the front and shows the
//! menu `codepp_shell` builds for it ([`codepp_shell::editor_menu()`]). The
//! chosen entry is posted as the `WM_COMMAND` its menu-bar counterpart
//! sends, so it runs with no popup loop on the stack.

use codepp_shell::{editor_menu, EditorMenuItem, Pane};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, HBITMAP};
use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, PostMessageW, HMENU, WM_COMMAND};

use super::tab_menu::{append_command, append_separator, append_submenu, track};
use super::{active_tab_is, panes, plugin_command, quitting, state_from_hwnd, DrainFreeze};

/// Answer the main window's `WM_CONTEXTMENU` from the window `view`, at
/// `screen`, or at the caret where it is `None` (the keyboard). Answers
/// whether `view` is one of the host's editors, and the message is done with.
///
/// # Safety
///
/// Call on the UI thread, with no borrow of the window's state held.
pub(crate) unsafe fn show(main_hwnd: HWND, view: HWND, screen: Option<POINT>) -> bool {
    // SAFETY: the caller's contract, here and below; each borrow ends with
    // its statement.
    let pane = unsafe { state_from_hwnd(main_hwnd) }.and_then(|state| state.pane_of_view(view));
    let Some(pane) = pane else {
        return false;
    };
    // The commands are the front view's, so this has to be it. Where the host
    // may not act, as in a loop a plugin runs, there is no menu.
    if quitting() || !panes::host_may_act() {
        return true;
    }
    unsafe { panes::view_focused(main_hwnd, view) };
    let Some((tab, items, at)) = unsafe { state_from_hwnd(main_hwnd) }.and_then(|state| {
        let front = state.shell.front_pane();
        let tab = state.shell.active().filter(|_| front == pane)?;
        let editor = state.editor();
        let items = editor_menu(editor.can_do(), state.shell.colour_scheme());
        Some((
            tab.id,
            items,
            screen.unwrap_or_else(|| below_caret(&editor)),
        ))
    }) else {
        return true;
    };
    let mut bitmaps = Vec::new();
    let Some(menu) = (unsafe { build_menu(&items, &mut bitmaps) }) else {
        return true;
    };
    // Nothing a worker found out may change the front while the menu is up.
    let freeze = DrainFreeze::new(main_hwnd);
    let chosen = unsafe { track(menu, bitmaps, main_hwnd, at) };
    if chosen != 0 && unsafe { still_in_front(main_hwnd, pane, tab) } {
        // SAFETY: posting only queues. The freeze posts what it held back
        // after it.
        let _ = unsafe { PostMessageW(Some(main_hwnd), WM_COMMAND, WPARAM(chosen), LPARAM(0)) };
    }
    drop(freeze);
    true
}

/// Whether `pane` is the view in front, and shows the buffer `tab`.
///
/// # Safety
///
/// As for [`show`].
unsafe fn still_in_front(main_hwnd: HWND, pane: Pane, tab: i32) -> bool {
    // SAFETY: the caller's contract.
    unsafe {
        state_from_hwnd(main_hwnd).is_some_and(|state| state.shell.front_pane() == pane)
            && active_tab_is(main_hwnd, tab)
    }
}

/// The point below the caret of `editor`, on the screen.
fn below_caret(editor: &codepp_editor::EditorHandle) -> POINT {
    let (x, y) = editor.point_below_caret();
    let mut point = POINT { x, y };
    // SAFETY: the live view's window and a local.
    let _ = unsafe { ClientToScreen(HWND(editor.hwnd()), &raw mut point) };
    point
}

/// A popup menu holding `items`. The bitmaps it shows are pushed onto
/// `bitmaps`, for [`track`] to delete with it.
///
/// # Safety
///
/// Call on the UI thread.
unsafe fn build_menu(items: &[EditorMenuItem], bitmaps: &mut Vec<HBITMAP>) -> Option<HMENU> {
    // SAFETY: a new menu, handed on or tracked by the caller.
    let menu = unsafe { CreatePopupMenu() }.ok()?;
    for item in items {
        // SAFETY: as above, for all three.
        match item {
            EditorMenuItem::Separator => unsafe { append_separator(menu) },
            EditorMenuItem::Command {
                label,
                command,
                enabled,
                swatch,
            } => {
                if let Some(id) = plugin_command::menu_id(command) {
                    unsafe { append_command(menu, label, id, *enabled, *swatch, bitmaps) };
                }
            }
            EditorMenuItem::Submenu {
                label,
                enabled,
                items,
            } => {
                if let Some(sub) = unsafe { build_menu(items, bitmaps) } {
                    unsafe { append_submenu(menu, label, sub, *enabled) };
                }
            }
        }
    }
    Some(menu)
}

#[cfg(test)]
mod tests {
    use codepp_core::colour::ColourScheme;
    use codepp_editor::occurrences::CanDo;
    use windows::Win32::Graphics::Gdi::DeleteObject;
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyMenu, GetMenuItemCount, GetMenuItemInfoW, GetSubMenu, MENUITEMINFOW, MFS_GRAYED,
        MIIM_BITMAP, MIIM_ID, MIIM_STATE,
    };

    use super::*;

    /// The production half of `src` without whitespace.
    fn squashed(src: &str) -> String {
        let production = src.split("#[cfg(test)]").next().unwrap_or(src);
        production.split_whitespace().collect()
    }

    /// The id, whether it can be chosen and whether it has a square, of the
    /// entry at `place`.
    fn entry(menu: HMENU, place: u32) -> (u32, bool, bool) {
        let mut info = MENUITEMINFOW {
            cbSize: u32::try_from(size_of::<MENUITEMINFOW>()).unwrap(),
            fMask: MIIM_ID | MIIM_STATE | MIIM_BITMAP,
            ..Default::default()
        };
        // SAFETY: a live menu and a local of the size it names.
        unsafe { GetMenuItemInfoW(menu, place, true, &raw mut info) }.unwrap();
        let greyed = info.fState.0 & MFS_GRAYED.0 != 0;
        (info.wID, !greyed, !info.hbmpItem.is_invalid())
    }

    /// Every entry of the shell's menu is there, with the command of its
    /// counterpart in the menu bar.
    #[test]
    fn the_menu_has_the_commands_of_the_menu_bar() {
        let can = CanDo {
            copy: true,
            style_token: true,
            ..CanDo::default()
        };
        let items = editor_menu(can, ColourScheme::Light);
        let mut bitmaps = Vec::new();
        // SAFETY: the menu is destroyed below, on the thread that made it.
        let menu = unsafe { build_menu(&items, &mut bitmaps) }.unwrap();
        let count = |menu| usize::try_from(unsafe { GetMenuItemCount(Some(menu)) }).unwrap();
        assert_eq!(count(menu), items.len());
        assert_eq!(
            entry(menu, 0),
            (u32::from(crate::ID_EDIT_UNDO), false, false)
        );
        assert_eq!(
            entry(menu, 4),
            (u32::from(crate::ID_EDIT_COPY), true, false)
        );

        let submenu = |place| unsafe { GetSubMenu(menu, place) };
        let ids = |menu: HMENU| -> Vec<(u32, bool, bool)> {
            (0..u32::try_from(count(menu)).unwrap())
                .map(|place| entry(menu, place))
                .collect()
        };
        let styles = |base: u16, enabled| (0..5).map(move |n| (u32::from(base + n), enabled, true));
        let all = styles(crate::ID_SEARCH_STYLE_BASE, true);
        assert_eq!(ids(submenu(10)), all.collect::<Vec<_>>());
        let one = styles(crate::ID_SEARCH_STYLE_ONE_BASE, false);
        assert_eq!(ids(submenu(11)), one.collect::<Vec<_>>());
        let every = (u32::from(crate::ID_SEARCH_UNSTYLE_ALL), true, false);
        let clear = styles(crate::ID_SEARCH_UNSTYLE_BASE, true).chain([every]);
        assert_eq!(ids(submenu(12)), clear.collect::<Vec<_>>());
        assert_eq!(bitmaps.len(), 15);
        // SAFETY: made above, and in no other menu.
        unsafe {
            DestroyMenu(menu).unwrap();
            for bitmap in bitmaps {
                assert!(DeleteObject(bitmap.into()).as_bool());
            }
        }
    }

    /// Scintilla's own menu is off in both views, the message reaches
    /// [`show`], and a choice is posted only for the view and buffer the menu
    /// was for, before what the freeze held back.
    #[test]
    fn the_menu_replaces_scintillas_and_its_choice_is_for_the_same_view() {
        let lib = squashed(include_str!("lib.rs"));
        let configure = lib.split("fnconfigure_editor_view(").nth(1).unwrap();
        let popup = "editor.send(SCI_USEPOPUP,SC_POPUP_NEVERasusize,0);";
        assert!(configure.split("}fn").next().unwrap().contains(popup));
        assert!(lib.contains("ifeditor_menu::show(hwnd,view,screen){returnLRESULT(0);}"));

        let show = squashed(include_str!("editor_menu.rs"));
        let order = [
            "ifquitting()||!panes::host_may_act(){returntrue;}",
            "panes::view_focused(main_hwnd,view)",
            ".filter(|_|front==pane)?",
            "letfreeze=DrainFreeze::new(main_hwnd);",
            "track(menu,bitmaps,main_hwnd,at)",
            "ifchosen!=0&&unsafe{still_in_front(main_hwnd,pane,tab)}",
            "PostMessageW(Some(main_hwnd),WM_COMMAND,",
            "drop(freeze);",
        ];
        let places = order.map(|part| show.find(part).unwrap_or_else(|| panic!("no {part}")));
        assert!(places.is_sorted(), "{places:?}");
    }
}
