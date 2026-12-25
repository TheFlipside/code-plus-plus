//! Which command a `WM_COMMAND` at the main window is for.
//!
//! A plugin drives the editor by Notepad++'s menu command ids, in two
//! ways Notepad++ treats alike: `NPPM_MENUCOMMAND`, and a `WM_COMMAND`
//! sent to the main window. Both run the command before the plugin's
//! `SendMessage` returns (measured, 8.9.9.1; DESIGN.md §7.4), so a plugin
//! asks for a new tab and writes into it on the next line.
//! [`run_menu_command`] makes the first into the second, and [`route`],
//! which the main window's `WM_COMMAND` asks first, reads the id:
//!
//! * one of Notepad++'s that Code++ has a command for
//!   ([`codepp_shell::host_command()`]) becomes Code++'s own id, and the
//!   window goes on to it as to a click in its menu;
//! * one a plugin allocated with `NPPM_ALLOCATECMDID` goes to every
//!   plugin's `messageProc`, as in Notepad++;
//! * every other goes on as it is: Code++'s own menu, a plugin's menu
//!   item, or nothing.
//!
//! Notepad++'s ids and Code++'s own never share a number, which
//! `idm_mapping_tests` checks.
//!
//! # A command asked for from inside a dispatch waits for its end
//!
//! Some `NPPM_*` messages run plugin code while the dispatch has the
//! window's state borrowed ([`NppmDispatchUnderWay`]). A command takes
//! that state again and runs every plugin's handlers, so one that arrives
//! there is kept and posted to the window as the outermost dispatch ends
//! ([`post_deferred`]). Kept, and not posted at once: a loop such plugin
//! code runs would be handed the posted message straight back.

use std::cell::RefCell;

use codepp_core::{Encoding, Ending};
use codepp_plugin_host::sci_relay::document_is_notifying;
use codepp_plugin_host::{is_plugin_cmd_id, PLUGIN_ALLOC_CMD_BASE, PLUGIN_ALLOC_CMD_LIMIT};
use codepp_shell::{
    host_command, CommandUnderWay, FoldTarget, HostCommand, TabTarget, ViewToggle, FOLD_MENU,
};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, SendMessageW, WM_COMMAND};

// Every command id of the crate, and the handlers.
#[allow(clippy::wildcard_imports)]
use super::*;

/// The notification a Scintilla sends its parent's `WM_COMMAND` as it
/// takes focus (`SCEN_SETFOCUS` in `Scintilla.h`).
const SCEN_SETFOCUS: usize = 512;

/// What carries a [`HostCommand`] out in this window.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Local {
    /// The `WM_COMMAND` id of Code++'s own menu item for it.
    Id(u16),
    /// No menu item has it: a tab is brought to the front.
    ActivateTab(TabTarget),
    /// No menu item has it: the active tab moves one place.
    MoveTab {
        /// To the right, not the left.
        forward: bool,
    },
}

/// The id of `command`'s entry in the menu bar, or `None` where it has none.
pub(crate) fn menu_id(command: &HostCommand) -> Option<u16> {
    match local(command)? {
        Local::Id(id) => Some(id),
        _ => None,
    }
}

/// How this window carries out `command`, or `None` when the command's
/// own range has no such entry.
fn local(command: &HostCommand) -> Option<Local> {
    use HostCommand as H;
    // The id `index` places after `base`, up to `end`.
    let nth = |base: u16, end: u16, index: usize| {
        u16::try_from(index)
            .ok()
            .and_then(|i| base.checked_add(i))
            .filter(|id| *id <= end)
    };
    Some(Local::Id(match command {
        H::New => ID_FILE_NEW,
        H::Open => ID_FILE_OPEN,
        H::CloseAll => ID_FILE_CLOSE_ALL,
        H::SaveAll => ID_FILE_SAVE_ALL,
        H::LoadSession => ID_FILE_LOAD_SESSION,
        H::SaveSession => ID_FILE_SAVE_SESSION,
        H::PrintNow => ID_FILE_PRINT_NOW,
        H::Exit => ID_FILE_EXIT,
        H::OpenFolderAsWorkspace => ID_FILE_OPEN_FOLDER_AS_WORKSPACE,
        H::RestoreRecentFile => ID_FILE_RESTORE_RECENT,
        H::OpenAllRecentFiles => ID_FILE_OPEN_ALL_RECENT,
        H::EmptyRecentFiles => ID_FILE_EMPTY_RECENT,
        H::OpenRecentFile(i) => nth(ID_FILE_RECENT_BASE, ID_FILE_RECENT_END, *i)?,
        H::Undo => ID_EDIT_UNDO,
        H::Redo => ID_EDIT_REDO,
        H::Cut => ID_EDIT_CUT,
        H::Copy => ID_EDIT_COPY,
        H::Paste => ID_EDIT_PASTE,
        H::Delete => ID_EDIT_DELETE,
        H::SelectAll => ID_EDIT_SELECTALL,
        H::BeginEndSelect { column: false } => ID_EDIT_BEGIN_END_SELECT,
        H::BeginEndSelect { column: true } => ID_EDIT_BEGIN_END_SELECT_COLUMN,
        H::ConvertEol(Ending::CrLf) => ID_EDIT_EOL_WINDOWS,
        H::ConvertEol(Ending::Lf) => ID_EDIT_EOL_UNIX,
        H::ConvertEol(Ending::Cr) => ID_EDIT_EOL_MAC,
        H::Find => ID_SEARCH_FIND,
        H::FindNext => ID_SEARCH_FINDNEXT,
        H::FindPrevious => ID_SEARCH_FINDPREV,
        H::Replace => ID_SEARCH_REPLACE,
        H::FindInFiles => ID_SEARCH_FINDINFILES,
        H::GoToLine => ID_SEARCH_GOTOLINE,
        H::StyleToken(i) => nth(ID_SEARCH_STYLE_BASE, ID_SEARCH_STYLE_END, *i)?,
        H::StyleOneToken(i) => nth(ID_SEARCH_STYLE_ONE_BASE, ID_SEARCH_STYLE_ONE_END, *i)?,
        H::ClearTokenStyle(Some(i)) => nth(ID_SEARCH_UNSTYLE_BASE, ID_SEARCH_UNSTYLE_END, *i)?,
        H::ClearTokenStyle(None) => ID_SEARCH_UNSTYLE_ALL,
        H::ToggleView(ViewToggle::WordWrap) => ID_VIEW_WORDWRAP,
        H::ToggleView(ViewToggle::Whitespace) => ID_VIEW_SHOWWS,
        H::ToggleView(ViewToggle::Eol) => ID_VIEW_SHOWEOL,
        H::ToggleView(ViewToggle::AllCharacters) => ID_VIEW_SHOW_ALL_CHARS,
        H::ToggleView(ViewToggle::IndentGuides) => ID_VIEW_SHOW_INDENT_GUIDE,
        H::Fold { target, contract } => match (target, contract) {
            (FoldTarget::Level(level), contract) => {
                let i = usize::from(*level).checked_sub(1)?;
                if *contract {
                    nth(ID_VIEW_FOLD_LEVEL_BASE, ID_VIEW_FOLD_LEVEL_END, i)?
                } else {
                    nth(ID_VIEW_UNFOLD_LEVEL_BASE, ID_VIEW_UNFOLD_LEVEL_END, i)?
                }
            }
            row => {
                let i = FOLD_MENU.iter().position(|(_, t, c)| (t, c) == row)?;
                nth(ID_VIEW_FOLD_BASE, ID_VIEW_FOLD_END, i)?
            }
        },
        H::ZoomIn => ID_VIEW_ZOOMIN,
        H::ZoomOut => ID_VIEW_ZOOMOUT,
        H::ZoomReset => ID_VIEW_ZOOMRESET,
        H::ToggleDocumentMap => ID_VIEW_DOCMAP,
        H::ToggleWorkspace => ID_VIEW_FOLDER_AS_WORKSPACE,
        H::FocusOtherView => ID_VIEW_FOCUS_OTHER,
        H::ActivateTab(target) => return Some(Local::ActivateTab(*target)),
        H::MoveTab { forward } => return Some(Local::MoveTab { forward: *forward }),
        H::SetEncoding(Encoding::Utf8) => ID_ENCODING_UTF8,
        H::SetEncoding(Encoding::Utf8Bom) => ID_ENCODING_UTF8_BOM,
        H::SetEncoding(Encoding::Utf16LeBom) => ID_ENCODING_UTF16_LE,
        H::SetEncoding(Encoding::Utf16BeBom) => ID_ENCODING_UTF16_BE,
        // `host_command` names no other encoding.
        H::SetEncoding(_) => return None,
        // A plugin's lexer has a row of its own band.
        H::SetLanguage(lang) if lang.as_npp_id() >= codepp_core::lang::L_EXTERNAL.as_npp_id() => {
            crate::plugin_lexer_item_id(lang.as_npp_id())?
        }
        H::SetLanguage(lang) => nth(
            ID_LANGUAGE_BASE,
            ID_LANGUAGE_END,
            usize::try_from(lang.as_npp_id()).ok()?,
        )?,
        H::SetUserLanguage(i) => nth(ID_UDL_ITEM_BASE, ID_UDL_ITEM_END, *i)?,
        H::DefineLanguage => ID_UDL_DEFINE_LANGUAGE,
        H::OpenUserLanguageFolder => ID_UDL_OPEN_FOLDER,
        H::OpenUserLanguageCollection => ID_UDL_OPEN_COLLECTION,
        H::Preferences => ID_SETTINGS_PREFERENCES,
        H::StyleConfigurator => ID_SETTINGS_STYLECONFIGURATOR,
        H::PluginManager => ID_PLUGINS_ADMIN,
        H::OpenPluginsFolder => ID_PLUGINS_OPEN_FOLDER,
        H::About => ID_HELP_ABOUT,
        H::HomePage => ID_HELP_HOME,
        H::ProjectPage => ID_HELP_PROJECT,
        H::Community => ID_HELP_COMMUNITY,
        H::Update => ID_HELP_UPDATE,
        H::Tab(command) => tab_menu::command_id(*command),
    }))
}

/// The id of the menu item `idm` means in `NPPM_SETMENUITEMCHECK`: Code++'s
/// own for one of Notepad++'s commands that has one, a plugin's command as
/// it is, or `None`.
///
/// Anything else is refused, not passed on: marking the item of whatever
/// command sits at an id the plugin did not mean is as wrong as running it.
pub(crate) fn menu_item(idm: i32) -> Option<u32> {
    if let Some(command) = host_command(idm) {
        return match local(&command)? {
            Local::Id(id) => Some(u32::from(id)),
            Local::ActivateTab(_) | Local::MoveTab { .. } => None,
        };
    }
    is_plugin_cmd_id(idm)
        .then(|| u32::try_from(idm).ok())
        .flatten()
}

/// Run the menu command `id` a plugin asked for with `NPPM_MENUCOMMAND`,
/// before its `SendMessage` returns, by sending this window the
/// `WM_COMMAND` a click sends ([`route`]).
///
/// An id Notepad++ would run nothing for is dropped here, before its low
/// 16 bits could name something else: `WM_COMMAND` carries no more, and
/// `NPPM_MENUCOMMAND` carries an `int`.
///
/// While a `PluginCallGuard` is armed the window's state cannot be had, so
/// no command could do anything; the message is posted, for the window to
/// carry out once the call that armed it is over.
///
/// # Safety
///
/// `hwnd` must be the main window's handle, on its own thread. The caller
/// itself holds no borrow of the window's state.
pub(crate) unsafe fn run_menu_command(hwnd: HWND, id: i32) {
    if host_command(id).is_none() && !is_plugin_cmd_id(id) {
        tracing::debug!(id, "NPPM_MENUCOMMAND names a command Code++ does not have");
        return;
    }
    let Ok(wparam) = usize::try_from(id) else {
        return;
    };
    if PLUGIN_CALL_ACTIVE.load(Ordering::Acquire) {
        // SAFETY: posting only enqueues.
        let _ = unsafe { PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(wparam), LPARAM(0)) };
        return;
    }
    // SAFETY: caller's contract; a same-thread send calls this window's
    // own procedure.
    unsafe { SendMessageW(hwnd, WM_COMMAND, Some(WPARAM(wparam)), Some(LPARAM(0))) };
}

/// What the main window's `WM_COMMAND` is to do: go on to the id in the
/// first field, holding the second until it has, or, for `None`, nothing
/// more.
///
/// One of Notepad++'s ids, or one a plugin allocated, is a command
/// whatever the high word, as in Notepad++: a control of a plugin's own in
/// this window, made with an id it allocated, is heard that way. The one
/// exception is Notepad++'s too, the focus notification a Scintilla sends.
/// Under any other id, only a menu's 0 and an accelerator's 1 in the high
/// word make a command of it; the rest are notifications of Code++'s own
/// controls, which go on as they are.
///
/// # Safety
///
/// `hwnd` must be the main window's handle, on its own thread, with no
/// borrow of the window's state held by the caller.
pub(crate) unsafe fn route(
    hwnd: HWND,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<(u16, Option<CommandUnderWay>)> {
    let id = (wparam.0 & 0xFFFF) as u16;
    let code = (wparam.0 >> 16) & 0xFFFF;
    let theirs = host_command(i32::from(id)).is_some()
        || (PLUGIN_ALLOC_CMD_BASE..PLUGIN_ALLOC_CMD_LIMIT).contains(&i32::from(id));
    if id == 0 || code == SCEN_SETFOCUS || (code > 1 && !theirs) {
        return Some((id, None));
    }
    if NppmDispatchUnderWay::active()
        || (document_is_notifying() && !is_plugin_cmd_id(i32::from(id)))
    {
        defer(hwnd, wparam, lparam);
        return None;
    }
    let Some(under_way) = CommandUnderWay::enter() else {
        tracing::warn!(
            id,
            "a command asked for from inside {} others was not run",
            codepp_shell::MAX_NESTED_COMMANDS
        );
        return None;
    };
    let Some(command) = host_command(i32::from(id)) else {
        // SAFETY: caller's contract; the borrow ends with the statement.
        let targets = unsafe { state_from_hwnd(hwnd) }
            .map(|state| state.shell.allocated_command_targets(i32::from(id)))
            .unwrap_or_default();
        if targets.is_empty() {
            tracing::debug!(
                id,
                "no plugin to tell of a command: not an allocated id, or the host is busy"
            );
            return Some((id, Some(under_way)));
        }
        // SAFETY: caller's contract.
        unsafe { tell_plugins(hwnd, i32::from(id), &targets) };
        return None;
    };
    match local(&command) {
        Some(Local::Id(local)) => Some((local, Some(under_way))),
        Some(Local::ActivateTab(target)) => {
            // SAFETY: caller's contract; the borrow ends with the statement.
            let tab = unsafe { state_from_hwnd(hwnd) }
                .and_then(|state| state.shell.tab_at_target(target));
            if let Some(tab) = tab {
                // SAFETY: caller's contract.
                unsafe { handle_window_menu_click(hwnd, tab) };
            }
            None
        }
        Some(Local::MoveTab { forward }) => {
            // SAFETY: caller's contract; the borrow ends with the block.
            unsafe {
                if let Some(state) = state_from_hwnd(hwnd) {
                    if state.shell.move_active_tab(forward) {
                        force_tab_strip_resync(state);
                    }
                }
                fire_queued_notifications(hwnd);
            }
            None
        }
        None => None,
    }
}

/// Tell every plugin that the command `id`, one of them allocated, was
/// chosen. Nothing once the quit has begun, and not a plugin a stopped
/// load pass left unannounced, as for a plugin's menu command.
///
/// # Safety
///
/// As for [`route`].
unsafe fn tell_plugins(hwnd: HWND, id: i32, targets: &[codepp_plugin_host::PluginMessageProc]) {
    for target in targets {
        if quitting() {
            return;
        }
        if refuse_unannounced(id, target.owner()) {
            continue;
        }
        // With nothing borrowed, a Scintilla notification the plugin's own
        // edit raises reaches the plugins inside it.
        sci_relay::claim_borrow_free();
        // SAFETY: on the UI thread; the plugin's library stays mapped.
        unsafe { target.send_command(id) };
    }
    // What a plugin queued, as after a plugin's menu command.
    // SAFETY: caller's contract; every borrow has ended.
    unsafe { present_deferred_dialogs(hwnd) };
}

/// A `WM_COMMAND` waiting for the dispatch it arrived in to end: the
/// window, the `wParam` and the `lParam`.
type Deferred = (HWND, WPARAM, LPARAM);

/// How many commands may wait. A plugin would have to ask for this many
/// from inside one message.
const MAX_DEFERRED: usize = 64;

thread_local! {
    static DEFERRED: RefCell<Vec<Deferred>> = const { RefCell::new(Vec::new()) };
}

/// Keep a command that arrived while an `NPPM_*` dispatch is under way, or
/// from inside a notification of Scintilla's document.
fn defer(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) {
    DEFERRED.with_borrow_mut(|waiting| {
        if waiting.len() < MAX_DEFERRED {
            waiting.push((hwnd, wparam, lparam));
        } else {
            tracing::warn!(
                id = wparam.0 & 0xFFFF,
                "too many commands asked for from inside one message or notification; dropped"
            );
        }
    });
}

/// Post the commands that waited, in order, once nothing they waited for
/// is under way any more. [`NppmDispatchUnderWay`] calls it as it is
/// dropped, and the relay after it passed a notification on.
pub(crate) fn post_deferred() {
    if NppmDispatchUnderWay::active() || document_is_notifying() {
        return;
    }
    for (hwnd, wparam, lparam) in DEFERRED.take() {
        // SAFETY: posting only enqueues, and fails for a window that has
        // gone.
        let _ = unsafe { PostMessageW(Some(hwnd), WM_COMMAND, wparam, lparam) };
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::plugin_reentry_guards::{code_only, fn_body, production_src};
    use super::*;
    use codepp_plugin_host::idm::{
        IDM_EDIT_AUTOCOMPLETE, IDM_FILE_NEW, IDM_FORMAT_TODOS, IDM_VIEW_TAB1, IDM_VIEW_WRAP,
    };
    use codepp_plugin_host::{
        PLUGIN_ALLOC_CMD_BASE, PLUGIN_ALLOC_CMD_LIMIT, PLUGIN_CMD_ID_BASE, PLUGIN_CMD_ID_LIMIT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{PeekMessageW, MSG, PM_REMOVE};

    /// Every command Notepad++ has an id for that Code++ has too goes
    /// somewhere, and to its own menu item. Each is named with the
    /// constant its item is built with, so two swapped ids fail.
    #[test]
    #[allow(clippy::too_many_lines)] // one row for each command
    fn each_command_is_the_menu_item_that_runs_it() {
        for (id, item) in [
            (41_001, ID_FILE_NEW),
            (41_002, ID_FILE_OPEN),
            (41_003, ID_FILE_CLOSE),
            (41_004, ID_FILE_CLOSE_ALL),
            (41_005, ID_FILE_CLOSE_ALL_BUT_ACTIVE),
            (41_006, ID_FILE_SAVE),
            (41_007, ID_FILE_SAVE_ALL),
            (41_008, ID_FILE_SAVE_AS),
            (41_009, ID_FILE_CLOSE_ALL_TO_LEFT),
            (41_010, ID_FILE_PRINT),
            (1_001, ID_FILE_PRINT_NOW),
            (41_011, ID_FILE_EXIT),
            (41_012, ID_FILE_LOAD_SESSION),
            (41_013, ID_FILE_SAVE_SESSION),
            (41_014, ID_FILE_RELOAD),
            (41_017, ID_FILE_RENAME),
            (41_018, ID_FILE_CLOSE_ALL_TO_RIGHT),
            (41_021, ID_FILE_RESTORE_RECENT),
            (41_022, ID_FILE_OPEN_FOLDER_AS_WORKSPACE),
            (41_028, ID_FILE_RECENT_BASE),
            (42_001, ID_EDIT_CUT),
            (42_002, ID_EDIT_COPY),
            (42_003, ID_EDIT_UNDO),
            (42_004, ID_EDIT_REDO),
            (42_005, ID_EDIT_PASTE),
            (42_006, ID_EDIT_DELETE),
            (42_007, ID_EDIT_SELECTALL),
            (42_020, ID_EDIT_BEGIN_END_SELECT),
            (42_040, ID_FILE_OPEN_ALL_RECENT),
            (42_041, ID_FILE_EMPTY_RECENT),
            (42_089, ID_EDIT_BEGIN_END_SELECT_COLUMN),
            (43_001, ID_SEARCH_FIND),
            (43_002, ID_SEARCH_FINDNEXT),
            (43_003, ID_SEARCH_REPLACE),
            (43_004, ID_SEARCH_GOTOLINE),
            (43_010, ID_SEARCH_FINDPREV),
            (43_013, ID_SEARCH_FINDINFILES),
            (43_022, ID_SEARCH_STYLE_BASE),
            (43_031, ID_SEARCH_UNSTYLE_END),
            (43_032, ID_SEARCH_UNSTYLE_ALL),
            (43_062, ID_SEARCH_STYLE_ONE_BASE),
            (43_066, ID_SEARCH_STYLE_ONE_END),
            (44_019, ID_VIEW_SHOW_ALL_CHARS),
            (44_020, ID_VIEW_SHOW_INDENT_GUIDE),
            (44_022, ID_VIEW_WORDWRAP),
            (44_010, ID_VIEW_FOLD_BASE),
            (44_029, ID_VIEW_FOLD_BASE + 1),
            (44_030, ID_VIEW_FOLD_BASE + 2),
            (44_031, ID_VIEW_FOLD_END),
            (44_051, ID_VIEW_FOLD_LEVEL_BASE),
            (44_058, ID_VIEW_FOLD_LEVEL_END),
            (44_061, ID_VIEW_UNFOLD_LEVEL_BASE),
            (44_068, ID_VIEW_UNFOLD_LEVEL_END),
            (44_023, ID_VIEW_ZOOMIN),
            (44_024, ID_VIEW_ZOOMOUT),
            (44_025, ID_VIEW_SHOWWS),
            (44_026, ID_VIEW_SHOWEOL),
            (44_033, ID_VIEW_ZOOMRESET),
            (44_080, ID_VIEW_DOCMAP),
            (44_085, ID_VIEW_FOLDER_AS_WORKSPACE),
            (45_001, ID_EDIT_EOL_WINDOWS),
            (45_002, ID_EDIT_EOL_UNIX),
            (45_003, ID_EDIT_EOL_MAC),
            // Notepad++'s `IDM_FORMAT_UTF_8` is UTF-8 with the byte-order
            // mark and `IDM_FORMAT_AS_UTF_8` without.
            (45_005, ID_ENCODING_UTF8_BOM),
            (45_006, ID_ENCODING_UTF16_BE),
            (45_007, ID_ENCODING_UTF16_LE),
            (45_008, ID_ENCODING_UTF8),
            (46_001, ID_SETTINGS_STYLECONFIGURATOR),
            // C, which is language 2.
            (46_002, ID_LANGUAGE_BASE + 2),
            (46_181, ID_UDL_ITEM_BASE),
            (46_250, ID_UDL_DEFINE_LANGUAGE),
            (46_300, ID_UDL_OPEN_FOLDER),
            (46_301, ID_UDL_OPEN_COLLECTION),
            (47_000, ID_HELP_ABOUT),
            (47_001, ID_HELP_HOME),
            (47_002, ID_HELP_PROJECT),
            (47_004, ID_HELP_COMMUNITY),
            (47_006, ID_HELP_UPDATE),
            (48_011, ID_SETTINGS_PREFERENCES),
            (48_014, ID_PLUGINS_OPEN_FOLDER),
            (48_015, ID_PLUGINS_ADMIN),
        ] {
            assert_eq!(menu_item(id), Some(u32::from(item)), "{id}");
        }
        // And none of them is dropped: every id the table knows is a menu
        // item's, or a tab's.
        for id in 0..=0xFFFF {
            if let Some(command) = host_command(id) {
                assert!(local(&command).is_some(), "{id}: {command:?} goes nowhere");
            }
        }
    }

    /// `NPPM_SETMENUITEMCHECK` marks what the plugin meant or nothing.
    #[test]
    fn a_menu_item_is_one_the_plugin_meant() {
        assert_eq!(menu_item(IDM_VIEW_WRAP), Some(u32::from(ID_VIEW_WORDWRAP)));
        for plugin in [
            PLUGIN_CMD_ID_BASE,
            PLUGIN_CMD_ID_LIMIT - 1,
            PLUGIN_ALLOC_CMD_BASE,
            PLUGIN_ALLOC_CMD_LIMIT - 1,
        ] {
            assert_eq!(menu_item(plugin), u32::try_from(plugin).ok(), "{plugin}");
        }
        for other in [
            IDM_EDIT_AUTOCOMPLETE,
            // A tab is brought to the front by no menu item of its own.
            IDM_VIEW_TAB1,
            PLUGIN_CMD_ID_BASE - 1,
            PLUGIN_CMD_ID_LIMIT,
            PLUGIN_ALLOC_CMD_LIMIT,
            65_536 + i32::from(ID_FILE_SAVE),
            i32::from(ID_FILE_SAVE),
            0,
            -1,
            i32::MAX,
        ] {
            assert_eq!(menu_item(other), None, "{other}");
        }
    }

    /// The `WM_COMMAND` ids waiting in this thread's own queue, where a
    /// message posted to no window lands.
    pub(crate) fn posted() -> Vec<usize> {
        let mut ids = Vec::new();
        let mut msg = MSG::default();
        while unsafe { PeekMessageW(&raw mut msg, None, WM_COMMAND, WM_COMMAND, PM_REMOVE) }
            .as_bool()
        {
            ids.push(msg.wParam.0);
        }
        ids
    }

    /// A command that arrives while a dispatch holds the state is kept
    /// until the outermost one has ended, then posted, in order; and only
    /// so many are kept.
    #[test]
    fn a_command_asked_for_inside_a_dispatch_waits_for_its_end() {
        let nobody = HWND::default();
        let command = |id: i32| WPARAM(usize::try_from(id).unwrap());
        let _ = posted();
        {
            let _outer = NppmDispatchUnderWay::enter();
            {
                let _inner = NppmDispatchUnderWay::enter();
                let routed = unsafe { route(nobody, command(IDM_FILE_NEW), LPARAM(0)) };
                assert!(routed.is_none(), "a command ran inside a dispatch");
            }
            let routed = unsafe { route(nobody, command(IDM_FORMAT_TODOS), LPARAM(0)) };
            assert!(routed.is_none());
            assert_eq!(posted(), [0; 0], "posted before the outer dispatch ended");
        }
        let ids = [IDM_FILE_NEW, IDM_FORMAT_TODOS].map(|id| usize::try_from(id).unwrap());
        assert_eq!(posted(), ids);

        {
            let _dispatch = NppmDispatchUnderWay::enter();
            for _ in 0..=MAX_DEFERRED {
                let _ = unsafe { route(nobody, command(IDM_FILE_NEW), LPARAM(0)) };
            }
        }
        assert_eq!(posted().len(), MAX_DEFERRED);
    }

    /// What `route` makes of the ids that need no window: Code++'s own and
    /// a control's notification go on as they are, a Notepad++ id becomes
    /// Code++'s, from a menu and from an accelerator.
    #[test]
    fn a_command_goes_on_under_code_plus_plus_own_id() {
        let nobody = HWND::default();
        let to = |wparam: usize| {
            unsafe { route(nobody, WPARAM(wparam), LPARAM(0)) }
                .map(|(id, under_way)| (id, under_way.is_some()))
        };
        let new = usize::try_from(IDM_FILE_NEW).unwrap();
        assert_eq!(to(new), Some((ID_FILE_NEW, true)));
        assert_eq!(to(1 << 16 | new), Some((ID_FILE_NEW, true)));
        assert_eq!(to(usize::from(ID_FILE_SAVE)), Some((ID_FILE_SAVE, true)));
        // A notify code makes no difference to a Notepad++ id, but for a
        // Scintilla's focus; under Code++'s own it is a control's
        // `EN_CHANGE` or its like.
        assert_eq!(to(0x0300 << 16 | new), Some((ID_FILE_NEW, true)));
        assert_eq!(
            to(SCEN_SETFOCUS << 16 | new),
            Some((u16::try_from(new).unwrap(), false))
        );
        assert_eq!(
            to(0x0300 << 16 | usize::from(ID_FILE_SAVE)),
            Some((ID_FILE_SAVE, false))
        );
        assert_eq!(to(0), Some((0, false)));
    }

    /// Past so many commands inside one another the next is dropped.
    #[test]
    fn commands_stop_nesting() {
        let held: Vec<_> = (0..codepp_shell::MAX_NESTED_COMMANDS)
            .map(|_| CommandUnderWay::enter().expect("room"))
            .collect();
        let new = WPARAM(usize::try_from(IDM_FILE_NEW).unwrap());
        assert!(unsafe { route(HWND::default(), new, LPARAM(0)) }.is_none());
        drop(held);
        assert!(unsafe { route(HWND::default(), new, LPARAM(0)) }.is_some());
    }

    /// The placements no test can see: the main window asks `route` before
    /// it reads the id, holds what `route` returned until the command is
    /// done, and an `NPPM_MENUCOMMAND` is sent on, not posted, unless the
    /// state cannot be had.
    #[test]
    fn the_window_routes_a_command_before_it_reads_the_id() {
        let squash = |s: &str| s.split_whitespace().collect::<String>();
        let window = squash(&code_only(production_src()));
        assert!(window.contains(
            "WM_COMMAND=>{letSome((cmd_u16,_under_way))=\
             plugin_command::route(hwnd,wparam,lparam)else{returnLRESULT(0);};\
             letcmd_i32=i32::from(cmd_u16);"
        ));
        let own = include_str!("plugin_command.rs");
        let own = own.split("\n#[cfg(test)]").next().unwrap();
        let run = squash(&code_only(&fn_body(own, "run_menu_command")));
        assert!(
            run.ends_with(
                "ifPLUGIN_CALL_ACTIVE.load(Ordering::Acquire){\
                 let_=unsafe{PostMessageW(Some(hwnd),WM_COMMAND,WPARAM(wparam),LPARAM(0))};\
                 return;}\
                 unsafe{SendMessageW(hwnd,WM_COMMAND,Some(WPARAM(wparam)),Some(LPARAM(0)))};}"
            ),
            "{run}"
        );
        let tell = squash(&code_only(&fn_body(own, "tell_plugins")));
        assert!(
            tell.contains(
                "ifquitting(){return;}ifrefuse_unannounced(id,target.owner()){continue;}\
                 sci_relay::claim_borrow_free();unsafe{target.send_command(id)};"
            ),
            "{tell}"
        );
    }
}
