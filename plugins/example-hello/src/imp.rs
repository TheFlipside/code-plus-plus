//! Entry-point implementations for the example-hello plugin.
//!
//! Six C-ABI exports per DESIGN.md §6.2 / `PluginInterface.h`:
//!   `setInfo`, `getName`, `getFuncsArray`, `beNotified`,
//!   `messageProc`, `isUnicode`.
//!
//! Most of the FFI scaffolding lives in `codepp-plugin-sdk`
//! (handle storage, `SyncCell`, the `SendMessageW` link, common
//! NPPM constants). This file keeps only the example-specific
//! bits: the plugin name, the one-item `FUNCS` array, and the
//! menu callback that inserts "Hello from plugin" via
//! `SCI_INSERTTEXT`.

#![cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]

use codepp_plugin_sdk::{self as sdk, FuncItem, NppData, SCNotification, SyncCell};

/// `SCI_INSERTTEXT` isn't part of the SDK's shared message set
/// (only example-hello uses it; the other plugins go through the
/// SDK's selection-replacement helper), so the constant lives
/// locally.
const SCI_INSERTTEXT: u32 = 2003;

/// Plugin name returned by `getName`. Wide-char, null-terminated,
/// stable for the lifetime of the loaded DLL. Notepad++'s
/// convention is that the pointer remains valid until shutdown; a
/// static array is the simplest way to honour that.
const PLUGIN_NAME: [u16; 14] = make_plugin_name();

const fn make_plugin_name() -> [u16; 14] {
    // "Example Hello\0" — 13 ASCII chars + NUL. ASCII codepoints
    // map 1:1 to UTF-16 units, so byte == u16.
    let mut buf = [0u16; 14];
    let bytes = b"Example Hello";
    let mut i = 0;
    while i < bytes.len() {
        buf[i] = bytes[i] as u16;
        i += 1;
    }
    buf
}

/// Number of entries in [`FUNCS`]. Single-sourced: it is both the
/// array's length and the count `getFuncsArray` reports, and the
/// host indexes the array with the number we report — so a literal
/// left stale after adding an item is an out-of-bounds read on the
/// host's side.
const FUNCS_COUNT: usize = 9;

/// Index of "Show Dock Panel" in [`FUNCS`] — the first panel's
/// `tTbData.dlgID`.
///
/// `dlgID` is not an arbitrary identifier: it names the menu command
/// that opens the panel, and the host *runs that command* at startup
/// to bring back a panel the user left open, exactly as Notepad++
/// does. So it has to be the index of a command that shows the panel.
/// Getting it wrong is not cosmetic — an index of 0 would run "Insert
/// Hello" into the user's buffer on every start. Named here, next to
/// the array it indexes, and pinned by a test against it.
pub(crate) const CMD_SHOW_DOCK_PANEL: i32 = 1;

/// Index of "Show Second Dock Panel" in [`FUNCS`] — the second
/// panel's `tTbData.dlgID`. See [`CMD_SHOW_DOCK_PANEL`].
pub(crate) const CMD_SHOW_SECOND_DOCK_PANEL: i32 = 3;

/// Index of "Trim Trailing Spaces on Save" in [`FUNCS`], whose item is
/// ticked while the plugin trims ([`crate::trim`]).
pub(crate) const CMD_TRIM_ON_SAVE: i32 = 6;

/// Index of "Close Brackets While Typing" in [`FUNCS`], whose item is
/// ticked while the plugin closes them ([`crate::pairs`]).
pub(crate) const CMD_CLOSE_BRACKETS: i32 = 7;

/// The command id the host gave the item at `index` in [`FUNCS`] when it
/// loaded the plugin — what `NPPM_SETMENUITEMCHECK` and
/// `NPPM_ADDTOOLBARICON` address a command by.
pub(crate) fn command_id(index: i32) -> Option<i32> {
    let index = usize::try_from(index).ok()?;
    // SAFETY: single-threaded — the host writes `cmd_id` once at load, on
    // the UI thread this runs on too — and reading one `i32` field.
    unsafe { (*FUNCS.get()).get(index).map(|f| f.cmd_id) }
}

/// Tick or untick the menu item at `index` in [`FUNCS`] — "Show Dock
/// Panel" is ticked while its panel is open and unticked when the user
/// closes it, the way `NppExec`'s "Show Console" tracks its console.
pub(crate) fn set_item_check(index: i32, checked: bool) {
    if let Some(cmd_id) = command_id(index) {
        sdk::set_menu_item_check(cmd_id, checked);
    }
}

/// The plugin's contributed menu items. `cmd_id` is written by the
/// host during load; we leave it 0 in the static initialiser per
/// the ABI contract.
///
/// The docking entries drive the host's `NPPM_DMM*` surface — see
/// [`crate::dock`] for what each one demonstrates. The array is the
/// same on every platform.
static FUNCS: SyncCell<[FuncItem; FUNCS_COUNT]> = SyncCell::new([
    FuncItem {
        item_name: sdk::menu_label(b"Insert Hello"),
        p_func: Some(plugin_cmd_insert_hello),
        cmd_id: 0,
        init2_check: 0,
        p_sh_key: core::ptr::null_mut(),
    },
    FuncItem {
        item_name: sdk::menu_label(b"Show Dock Panel"),
        p_func: Some(plugin_cmd_show_dock_panel),
        cmd_id: 0,
        init2_check: 0,
        p_sh_key: core::ptr::null_mut(),
    },
    FuncItem {
        item_name: sdk::menu_label(b"Rename Dock Panel"),
        p_func: Some(plugin_cmd_rename_dock_panel),
        cmd_id: 0,
        init2_check: 0,
        p_sh_key: core::ptr::null_mut(),
    },
    FuncItem {
        item_name: sdk::menu_label(b"Show Second Dock Panel"),
        p_func: Some(plugin_cmd_show_second_dock_panel),
        cmd_id: 0,
        init2_check: 0,
        p_sh_key: core::ptr::null_mut(),
    },
    FuncItem {
        item_name: sdk::menu_label(b"Switch To Other Dock Panel"),
        p_func: Some(plugin_cmd_view_other_dock_tab),
        cmd_id: 0,
        init2_check: 0,
        p_sh_key: core::ptr::null_mut(),
    },
    FuncItem {
        item_name: sdk::menu_label(b"Show Modeless Dialog"),
        p_func: Some(plugin_cmd_show_modeless_dialog),
        cmd_id: 0,
        init2_check: 0,
        p_sh_key: core::ptr::null_mut(),
    },
    FuncItem {
        item_name: sdk::menu_label(b"Trim Trailing Spaces on Save"),
        p_func: Some(plugin_cmd_trim_on_save),
        cmd_id: 0,
        init2_check: 0,
        p_sh_key: core::ptr::null_mut(),
    },
    FuncItem {
        item_name: sdk::menu_label(b"Close Brackets While Typing"),
        p_func: Some(plugin_cmd_close_brackets),
        cmd_id: 0,
        init2_check: 0,
        p_sh_key: core::ptr::null_mut(),
    },
    FuncItem {
        item_name: sdk::menu_label(b"New Tab With Hello"),
        p_func: Some(plugin_cmd_new_tab_with_hello),
        cmd_id: 0,
        init2_check: 0,
        p_sh_key: core::ptr::null_mut(),
    },
]);

#[no_mangle]
pub extern "C" fn setInfo(data: NppData) {
    sdk::store_handles(data);
}

#[no_mangle]
pub extern "C" fn getName() -> *const u16 {
    PLUGIN_NAME.as_ptr()
}

#[no_mangle]
pub extern "C" fn getFuncsArray(nb: *mut i32) -> *mut FuncItem {
    if !nb.is_null() {
        // SAFETY: per the ABI, `nb` is a valid out-pointer the host
        // owns for the duration of this call. Writing one `i32`
        // through it does not exceed its bounds.
        unsafe { *nb = FUNCS_COUNT as i32 };
    }
    FUNCS.get().cast::<FuncItem>()
}

/// `beNotified`: dispatch on `nmhdr.code`.
///
/// `NPPN_TBMODIFICATION` is where the first dock panel is registered
/// — see [`crate::dock::register_panels`], which also says why the
/// second one deliberately is not — and, on Linux and macOS, where "Show
/// Dock Panel" gets its toolbar button. `NPPN_SHUTDOWN` unregisters the
/// modeless dialog ([`crate::dialog`]).
///
/// `NPPN_FILEBEFORESAVE` is where "Trim Trailing Spaces on Save" does its
/// work, when the user has ticked it: the host tells the plugin before it
/// reads the buffer, so the trimmed text is what the save writes
/// ([`crate::trim`]).
///
/// `SCN_CHARADDED` is one of Scintilla's own notifications, which the
/// host passes on as Notepad++ does. "Close Brackets While Typing"
/// answers it, when the user has ticked it ([`crate::pairs`]).
///
/// The other event example-hello handles is `NPPN_FILEBEFORECLOSE`,
/// and it handles it the way real Notepad++ plugins do — by calling
/// **back into the host from inside the notification** to resolve
/// the closing buffer's path, then reporting it on the status bar
/// (`Closing: C:\…\file.txt`). That round trip is the point: the
/// host has to deliver FILEBEFORECLOSE while the tab is still open
/// *and* answer `NPPM_*` from inside `beNotified`, or the lookup
/// comes back empty. It is the demo for DESIGN.md §7.4's
/// synchronous-notification item, observable in the running app.
#[no_mangle]
pub extern "C" fn beNotified(notification: *const SCNotification) {
    if notification.is_null() {
        return;
    }
    // SAFETY: per the ABI the host hands a valid `SCNotification`
    // that stays live for the duration of this synchronous call.
    let header = unsafe { &(*notification).nmhdr };
    match header.code {
        // The docking manager is up: register the first panel now.
        // The second is left to its own menu command, which the host
        // runs at startup when that panel was open — see
        // `register_panels`.
        sdk::NPPN_TBMODIFICATION => {
            crate::dock::register_panels();
            crate::dock::add_toolbar_button();
        }
        sdk::NPPN_SHUTDOWN => crate::dialog::shutdown(),
        sdk::NPPN_FILEBEFORESAVE => crate::trim::before_save(header.id_from),
        // SAFETY: as for `header`: the whole `SCNotification` is valid
        // for the call.
        sdk::SCN_CHARADDED => crate::pairs::char_added(unsafe { &*notification }),
        sdk::NPPN_FILEBEFORECLOSE => match sdk::buffer_path(header.id_from) {
            Some(path) => sdk::set_status(&format!("Closing: {path}")),
            None => sdk::set_status("Closing: (unknown buffer)"),
        },
        _ => {}
    }
}

/// `messageProc`: example-hello has no host-to-plugin custom messages of
/// its own, but off Windows this is where the host delivers the `DMN_*`
/// notifications about its dock panels — `WM_NOTIFY`, `wParam` naming
/// the panel — and the notifications of the Scintilla widgets or views
/// the host made for it — the Notes panel's, and on Linux the modeless
/// dialog's note — since a GTK widget or an `NSView` has no window
/// procedure to receive them at. The docking module decides; on
/// Windows it answers 0, the notifications arriving at the panel's own
/// window procedure instead.
#[no_mangle]
pub extern "C" fn messageProc(msg: u32, wparam: usize, lparam: isize) -> isize {
    crate::dock::message(msg, wparam, lparam)
}

#[no_mangle]
pub extern "C" fn isUnicode() -> i32 {
    // TRUE — we operate on UTF-16 strings throughout.
    1
}

/// Menu callback. Invoked by the host (single-threaded UI dispatch)
/// when the user clicks our "Insert Hello" menu item.
extern "C" fn plugin_cmd_insert_hello() {
    // SCI_INSERTTEXT(pos, text). `pos == -1` means the current
    // caret; wparam is `Sci_Position` (signed `intptr_t`) — we pass
    // the 2's-complement bit pattern of -1 as `usize`. The lparam
    // is a null-terminated UTF-8 byte string.
    // Hoisted above the first statement so clippy's
    // `items_after_statements` rule is satisfied.
    const HELLO: &[u8] = b"Hello from plugin\0";

    let sci = sdk::active_scintilla();
    if sci.is_null() {
        return;
    }

    let neg_one = (-1isize) as usize;
    // SAFETY: `HELLO` is static and outlives the SendMessage call;
    // SCI_INSERTTEXT does not retain the pointer past the call.
    unsafe {
        sdk::SendMessageW(sci, SCI_INSERTTEXT, neg_one, HELLO.as_ptr() as isize);
    }
}

/// Menu callback: create-register-show the docking panel.
extern "C" fn plugin_cmd_show_dock_panel() {
    crate::dock::show_panel();
}

/// Menu callback: re-point the panel's `psz_name` and refresh it
/// through `NPPM_DMMUPDATEDISPINFO`.
extern "C" fn plugin_cmd_rename_dock_panel() {
    crate::dock::rename_panel();
}

/// Menu callback: register and show a *second* dock panel, so
/// `NPPM_DMMVIEWOTHERTAB` has something to switch between.
extern "C" fn plugin_cmd_show_second_dock_panel() {
    crate::dock::show_second_panel();
}

/// Menu callback: `NPPM_DMMVIEWOTHERTAB` at the first panel. Drag one
/// panel's tab onto the other first and this switches the visible tab.
extern "C" fn plugin_cmd_view_other_dock_tab() {
    crate::dock::view_other_tab();
}

/// Menu callback: open the modeless dialog, registering it with
/// `NPPM_MODELESSDIALOG` the first time.
extern "C" fn plugin_cmd_show_modeless_dialog() {
    crate::dialog::show();
}

/// Menu callback: turn "trim trailing spaces before each save" on or off.
extern "C" fn plugin_cmd_trim_on_save() {
    crate::trim::toggle();
}

/// Menu callback: turn "close a bracket as it is typed" on or off.
extern "C" fn plugin_cmd_close_brackets() {
    crate::pairs::toggle();
}

/// Menu callback: ask the host for a new tab, by Notepad++'s id for File →
/// New, and write into it. The host has run the command by the time
/// `NPPM_MENUCOMMAND` returns, as Notepad++ has, so the text goes into the
/// new tab and not into the one the user was in.
extern "C" fn plugin_cmd_new_tab_with_hello() {
    sdk::run_menu_command(sdk::idm::IDM_FILE_NEW);
    plugin_cmd_insert_hello();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name_at(index: i32) -> String {
        // SAFETY: nothing else touches `FUNCS` in a unit test; the host
        // that writes `cmd_id` into it is not running.
        let funcs = unsafe { &*FUNCS.get() };
        let raw = &funcs[usize::try_from(index).expect("non-negative")].item_name;
        let len = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
        String::from_utf16_lossy(&raw[..len])
    }

    /// The host runs `FuncItem[dlgID]` to restore a panel, so each
    /// panel's `dlgID` must be the index of the command that shows it.
    #[test]
    fn each_panels_dlg_id_names_its_show_command() {
        assert_eq!(name_at(CMD_SHOW_DOCK_PANEL), "Show Dock Panel");
        assert_eq!(
            name_at(CMD_SHOW_SECOND_DOCK_PANEL),
            "Show Second Dock Panel"
        );
    }

    /// The item the trim command ticks is found by its index.
    #[test]
    fn the_trim_command_ticks_its_own_item() {
        assert_eq!(name_at(CMD_TRIM_ON_SAVE), "Trim Trailing Spaces on Save");
    }

    /// And so is the item the bracket command ticks.
    #[test]
    fn the_bracket_command_ticks_its_own_item() {
        assert_eq!(name_at(CMD_CLOSE_BRACKETS), "Close Brackets While Typing");
    }
}
