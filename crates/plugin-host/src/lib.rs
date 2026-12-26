//! Notepad++-compatible plugin host for Code++.
//!
//! Phase 3 milestone 2 landed the C-ABI types (`ffi`) and the
//! discovery / loading / lifecycle layer (`host`). Milestone 3 adds
//! the NPPM/NPPN dispatcher (`dispatch`): synchronous handlers for
//! the v1 NPPM_* set and a notify-all path for NPPN_* delivery.
//! Menu integration and the in-tree `example-hello` plugin land in
//! the next milestone. See DESIGN.md §6.
//!
//! # Allowed pedantic lints, with rationale
//!
//! - `clippy::cast_possible_truncation`
//! - `clippy::cast_possible_wrap`
//! - `clippy::cast_sign_loss`
//!
//! Plugin-host is the NPPM/NPPN dispatcher — every public
//! handler in this crate translates between Win32 plugin ABI
//! types (`isize`, `i32`, `usize`, `LRESULT`) and Rust types,
//! and the value-range invariants come from Notepad++'s
//! documented ABI (and from `Notepad_plus_msgs.h` in
//! `plugins/nppcompat-headers/`), not from Rust's type
//! system. Marking each cast `#[allow(...)]` individually
//! would add 75+ attribute lines to the dispatch routes; the
//! inner attributes here document the trade-off once.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

// The whole crate is pure `#[repr(C)]` FFI types + platform-neutral
// discovery/dispatch logic — no `windows`-crate usage. It was
// Windows-only through Phase 4 because only Win32 wired a plugin host;
// Phase 5 ports the host to GTK/Linux (loader in `platform::dynlib`,
// message transport in `codepp-plugin-sdk`), so these are unconditional.
pub mod caller;
pub mod codepp_ext;
pub mod dispatch;
pub mod docking;
pub mod ffi;
pub mod guard;
pub mod host;
pub mod idm;
pub mod menu_checks;
pub mod plugin_limits;
pub mod sci_relay;

pub use caller::{
    calling_plugin, plugin_route, CallingPlugin, PluginCommand, PluginMessageProc,
    MAX_ROUTED_PLUGINS,
};
pub use codepp_ext::{
    ClipEntry, ClipboardSetRequest, ExportSaveRequest, CLIP_FORMAT_HTML, CLIP_FORMAT_PLAIN,
    CLIP_FORMAT_RTF, CODEPPMSG, CODEPPMSG_RANGE, CODEPPM_EXPORTSAVEDIALOG, CODEPPM_GETZOOMLEVEL,
    CODEPPM_SETCLIPBOARD, EXPORT_KIND_HTML, EXPORT_KIND_OTHER, EXPORT_KIND_RTF,
};

pub use ffi::{
    without_mnemonic, BeNotifiedFn, CommunicationInfo, FuncItem, GetFuncsArrayFn, GetNameFn,
    HostDispatchFn, Hwnd, IsUnicodeFn, MessageProcFn, NppDarkModeColors, NppData, PluginCmd,
    SCNotification, SciNotifyHeader, SessionInfo, SetInfoFn, ShortcutKey, TbData, TbRect,
    ToolbarIcons, ToolbarIconsWithDarkMode, CONT_BOTTOM, CONT_LEFT, CONT_RIGHT, CONT_TOP,
    DMN_CLOSE, DMN_DOCK, DMN_FIRST, DMN_FLOAT, DMN_FLOATDROPPED, DMN_SWITCHIN, DMN_SWITCHOFF,
    DOCKCONT_MAX, DWS_ADDINFO, DWS_DF_CONT_BOTTOM, DWS_DF_CONT_LEFT, DWS_DF_CONT_RIGHT,
    DWS_DF_CONT_TOP, DWS_DF_FLOATING, DWS_ICONBAR, DWS_ICONTAB, DWS_USEOWNDARKMODE,
    MENU_TITLE_LENGTH, WM_COMMAND, WM_NOTIFY,
};

pub use dispatch::{
    dispatch_nppm, notify_all, path_message_answer, plugin_command, plugin_dark_mode_theme,
    plugin_relay, plugin_save, read_dock_disp_info, relay_to, BufferPathName, DockDialogParams,
    DockDispInfo, HostServices, Notification, NotifyTargets, PluginCommandMessage,
    PluginDarkModeMessage, PluginRelayMessage, PluginSave, PluginSaveMessage, ALL_OPEN_FILES,
    LINENUMWIDTH_CONSTANT, LINENUMWIDTH_DYNAMIC, MAC_FORMAT, MODELESSDIALOGADD,
    MODELESSDIALOGREMOVE, NPPMAINMENU, NPPMSG, NPPMSG_RANGE, NPPM_DARKMODESUBCLASSANDTHEME,
    NPPPLUGINMENU, PRIMARY_VIEW, RUNCOMMAND_RANGE, RUNCOMMAND_USER, SECOND_VIEW, UNIX_FORMAT,
    UNI_7BIT, UNI_8BIT, UNI_COOKIE, UNI_END, UNI_UTF16BE, UNI_UTF16BE_NO_BOM, UNI_UTF16LE,
    UNI_UTF16LE_NO_BOM, UNI_UTF8, WIN_FORMAT,
};

/// Part of [`HostServices`]: which text at the caret a cursor message
/// asks for.
pub use codepp_editor::CursorText;

#[cfg(any(test, feature = "test-support"))]
pub use host::as_a_load_runs;
#[cfg(target_os = "windows")]
pub use host::unload_plugins_at_exit;
pub use host::{
    execute_load, is_plugin_cmd_id, plugins_are_loading, LexerFactory, LoadNotifications,
    LoadedPlugin, PendingLoad, PluginAdminEntry, PluginHost, PluginInfo, PluginReady,
    MAX_PLUGIN_LEXERS, PLUGIN_ALLOC_CMD_BASE, PLUGIN_ALLOC_CMD_LIMIT, PLUGIN_ALLOC_INDICATOR_BASE,
    PLUGIN_ALLOC_INDICATOR_LIMIT, PLUGIN_ALLOC_MARKER_BASE, PLUGIN_ALLOC_MARKER_LIMIT,
    PLUGIN_CMD_ID_BASE, PLUGIN_CMD_ID_LIMIT,
};

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use guard::set_crash_marker;
pub use guard::{set_crash_reporter, PluginCrash, PluginEntry};
pub use menu_checks::PluginMenuChecks;

pub use plugin_limits::{
    may_make_plugin_scintilla, plugin_toolbar_button_slot, PluginToolbarButtonSlot,
    MAX_PLUGIN_SCINTILLAS, MAX_PLUGIN_SCINTILLAS_PER_PLUGIN, MAX_PLUGIN_TOOLBAR_BUTTONS,
};
