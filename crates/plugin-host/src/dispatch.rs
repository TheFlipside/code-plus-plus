//! Inbound NPPM_* and outbound NPPN_* dispatch.
//!
//! Two halves:
//!
//! **Outbound** ([`notify_all`]): Code++ events become a [`Notification`]
//! and the dispatcher synthesizes an `SCNotification`, then calls every
//! loaded plugin's `beNotified` entry point. A crash in one is caught
//! and reported where Notepad++ catches one ([`crate::guard`]).
//!
//! **Inbound** ([`dispatch_nppm`]): plugins call `SendMessage(npp_handle,
//! NPPM_*, wParam, lParam)`. The Win32 `wnd_proc` routes those messages
//! into this function. The dispatcher pulls live state from the
//! [`HostServices`] trait — implemented by `shell` so the plugin host
//! crate stays free of `Session` / `EditorHandle` knowledge.
//!
//! This file ships the **v1** subset of NPPM_* tagged in
//! `plugins/nppcompat-headers/Notepad_plus_msgs.h` and tracked in
//! `docs/nppm-coverage.md`. Plugins that send an unimplemented message
//! receive `0` and a `tracing::warn!` is logged — that's the
//! documented contract, so plugins always *link* and Code++ surfaces
//! coverage gaps at runtime, not at plugin-build time.
//!
//! On GTK/Linux the Win32 `wnd_proc` routing is replaced by the SDK's
//! host-dispatch handshake (see `codepp-plugin-sdk`): a plugin's
//! `SendMessage(npp_handle, NPPM_*, …)` reaches [`dispatch_nppm`]
//! through the host's routing callback rather than the OS message pump.
//! The dispatcher itself is platform-neutral (pure `HostServices` +
//! `#[repr(C)]` types), so it is unconditional since Phase 5.

use std::borrow::Cow;
use std::cell::Cell;
use std::path::PathBuf;

use codepp_editor::{CursorText, CURSOR_TEXT_MAX_UNITS};

use crate::codepp_ext::{
    CODEPPMSG, CODEPPMSG_RANGE, CODEPPM_EXPORTSAVEDIALOG, CODEPPM_GETZOOMLEVEL,
    CODEPPM_SETCLIPBOARD,
};
use crate::ffi::{Hwnd, SCNotification};
use crate::host::{is_plugin_cmd_id, PluginHost};
use crate::idm::{
    IDM_FORMAT_TODOS, IDM_FORMAT_TOMAC, IDM_FORMAT_TOUNIX, IDM_LANG_USER, IDM_LANG_USER_LIMIT,
};

/// `WM_USER` from `<winuser.h>`. Mirrored here so the dispatcher can
/// be unit-tested without pulling the `windows` crate into a test
/// dependency.
const WM_USER: u32 = 0x0400;

/// `NPPMSG` base — every NPPM_* is `NPPMSG + offset`. Matches the
/// public ABI in `Notepad_plus_msgs.h` so plugins compiled against
/// our header (or against Notepad++'s) hit the same numeric range.
pub const NPPMSG: u32 = WM_USER + 1000;

/// Width of the NPPM_* numeric range the dispatcher claims. The
/// compat header currently tops out at NPPMSG+102; +200 gives
/// headroom for v3 additions before this guard needs revisiting.
/// Exposed publicly so `wnd_proc` pre-filters use the same bound as
/// the dispatcher's internal range check — keeping the two in sync
/// is otherwise a footgun when the bound is bumped.
pub const NPPMSG_RANGE: u32 = 200;

/// Notepad++ split a handful of "host-state-as-environment" queries
/// (the application's own directory, the running executable's full
/// path, …) into a separate `RUNCOMMAND_USER` family at
/// `WM_USER + 3000` rather than tucking them inside the main NPPM
/// range. Mirroring the same base value is the only way plugins
/// compiled against the upstream header hit the right wParam → host
/// route.
pub const RUNCOMMAND_USER: u32 = WM_USER + 3000;

/// Width of the `RUNCOMMAND_USER` range the dispatcher claims.
/// Upstream tops out at +49 today; +100 gives parallel headroom to
/// `NPPMSG_RANGE`. Same wnd_proc-pre-filter / dispatcher-internal
/// constraint applies — keep the two range checks in sync.
pub const RUNCOMMAND_RANGE: u32 = 100;

// --- v1 NPPM_* set ---------------------------------------------------

pub const NPPM_GETCURRENTSCINTILLA: u32 = NPPMSG + 4;
pub const NPPM_GETCURRENTLANGTYPE: u32 = NPPMSG + 5;
pub const NPPM_SETCURRENTLANGTYPE: u32 = NPPMSG + 6;
pub const NPPM_GETNBOPENFILES: u32 = NPPMSG + 7;
pub const NPPM_GETOPENFILENAMES: u32 = NPPMSG + 8;
pub const NPPM_MODELESSDIALOG: u32 = NPPMSG + 12;
pub const NPPM_GETNBSESSIONFILES: u32 = NPPMSG + 13;
pub const NPPM_GETSESSIONFILES: u32 = NPPMSG + 14;
pub const NPPM_SAVESESSION: u32 = NPPMSG + 15;
pub const NPPM_SAVECURRENTSESSION: u32 = NPPMSG + 16;
pub const NPPM_GETOPENFILENAMESPRIMARY: u32 = NPPMSG + 17;
pub const NPPM_GETOPENFILENAMESSECOND: u32 = NPPMSG + 18;
pub const NPPM_CREATESCINTILLAHANDLE: u32 = NPPMSG + 20;
pub const NPPM_GETNBUSERLANG: u32 = NPPMSG + 22;
pub const NPPM_GETCURRENTDOCINDEX: u32 = NPPMSG + 23;
pub const NPPM_SETSTATUSBAR: u32 = NPPMSG + 24;
pub const NPPM_GETMENUHANDLE: u32 = NPPMSG + 25;
pub const NPPM_ENCODESCI: u32 = NPPMSG + 26;
pub const NPPM_DECODESCI: u32 = NPPMSG + 27;
pub const NPPM_ACTIVATEDOC: u32 = NPPMSG + 28;
/// Open the Find in Files dialog, optionally pre-filling the
/// directory (`wparam`, wide string) and filters (`lparam`, wide
/// string). Both pointers may be NULL — N++'s ABI treats them as
/// "use the dialog's current values".
pub const NPPM_LAUNCHFINDINFILESDLG: u32 = NPPMSG + 29;
// --- Docking-manager (DMM) family ---
//
// `NPPM_DMM*` drive plugins' dockable dialogs. Each registered
// `tTbData` becomes a dock panel of the host's own model, so a
// plugin panel docks to any side, floats, shares a container with
// other panels as tabs, reorders by drag and persists across runs —
// the same machinery the host's Folder as Workspace and Document
// Map use. Every host accepts the registration: Win32 adopts an
// `HWND`, GTK a `GtkWidget*`, Cocoa an `NSView*` (DESIGN.md §7.4).
pub const NPPM_DMMSHOW: u32 = NPPMSG + 30;
pub const NPPM_DMMHIDE: u32 = NPPMSG + 31;
pub const NPPM_DMMUPDATEDISPINFO: u32 = NPPMSG + 32;
pub const NPPM_DMMREGASDCKDLG: u32 = NPPMSG + 33;
pub const NPPM_LOADSESSION: u32 = NPPMSG + 34;
pub const NPPM_DMMVIEWOTHERTAB: u32 = NPPMSG + 35;
pub const NPPM_DMMGETPLUGINHWNDBYNAME: u32 = NPPMSG + 43;
pub const NPPM_RELOADFILE: u32 = NPPMSG + 36;
pub const NPPM_SWITCHTOFILE: u32 = NPPMSG + 37;
pub const NPPM_SAVECURRENTFILE: u32 = NPPMSG + 38;
pub const NPPM_SAVEALLFILES: u32 = NPPMSG + 39;
pub const NPPM_SETMENUITEMCHECK: u32 = NPPMSG + 40;
pub const NPPM_ADDTOOLBARICON: u32 = NPPMSG + 41;
/// `NPPM_ADDTOOLBARICON` with an image for the dark scheme as well:
/// lParam is a [`crate::ffi::ToolbarIconsWithDarkMode`]. Upstream's
/// replacement for `NPPM_ADDTOOLBARICON`, which its header now calls
/// `NPPM_ADDTOOLBARICON_DEPRECATED`.
pub const NPPM_ADDTOOLBARICON_FORDARKMODE: u32 = NPPMSG + 101;
pub const NPPM_GETWINDOWSVERSION: u32 = NPPMSG + 42;
pub const NPPM_MAKECURRENTBUFFERDIRTY: u32 = NPPMSG + 44;
pub const NPPM_GETPLUGINSCONFIGDIR: u32 = NPPMSG + 46;
pub const NPPM_MSGTOPLUGIN: u32 = NPPMSG + 47;
pub const NPPM_MENUCOMMAND: u32 = NPPMSG + 48;
pub const NPPM_TRIGGERTABBARCONTEXTMENU: u32 = NPPMSG + 49;
pub const NPPM_GETNPPVERSION: u32 = NPPMSG + 50;
pub const NPPM_HIDETABBAR: u32 = NPPMSG + 51;
pub const NPPM_ISTABBARHIDDEN: u32 = NPPMSG + 52;
pub const NPPM_GETPOSFROMBUFFERID: u32 = NPPMSG + 57;
pub const NPPM_GETFULLPATHFROMBUFFERID: u32 = NPPMSG + 58;
pub const NPPM_GETBUFFERIDFROMPOS: u32 = NPPMSG + 59;
pub const NPPM_GETCURRENTBUFFERID: u32 = NPPMSG + 60;
pub const NPPM_RELOADBUFFERID: u32 = NPPMSG + 61;
pub const NPPM_GETBUFFERLANGTYPE: u32 = NPPMSG + 64;
pub const NPPM_SETBUFFERLANGTYPE: u32 = NPPMSG + 65;
pub const NPPM_GETBUFFERENCODING: u32 = NPPMSG + 66;
pub const NPPM_SETBUFFERENCODING: u32 = NPPMSG + 67;
pub const NPPM_GETBUFFERFORMAT: u32 = NPPMSG + 68;
pub const NPPM_SETBUFFERFORMAT: u32 = NPPMSG + 69;
pub const NPPM_HIDETOOLBAR: u32 = NPPMSG + 70;
pub const NPPM_ISTOOLBARHIDDEN: u32 = NPPMSG + 71;
pub const NPPM_HIDEMENU: u32 = NPPMSG + 72;
pub const NPPM_ISMENUHIDDEN: u32 = NPPMSG + 73;
pub const NPPM_HIDESTATUSBAR: u32 = NPPMSG + 74;
pub const NPPM_ISSTATUSBARHIDDEN: u32 = NPPMSG + 75;
pub const NPPM_GETSHORTCUTBYCMDID: u32 = NPPMSG + 76;
pub const NPPM_DOOPEN: u32 = NPPMSG + 77;
pub const NPPM_SAVECURRENTFILEAS: u32 = NPPMSG + 78;
pub const NPPM_ALLOCATESUPPORTED: u32 = NPPMSG + 80;
pub const NPPM_ALLOCATECMDID: u32 = NPPMSG + 81;
pub const NPPM_ALLOCATEMARKER: u32 = NPPMSG + 82;
pub const NPPM_GETLANGUAGENAME: u32 = NPPMSG + 83;
pub const NPPM_GETLANGUAGEDESC: u32 = NPPMSG + 84;
pub const NPPM_SHOWDOCSWITCHER: u32 = NPPMSG + 85;
pub const NPPM_ISDOCSWITCHERSHOWN: u32 = NPPMSG + 86;
pub const NPPM_GETAPPDATAPLUGINSALLOWED: u32 = NPPMSG + 87;
pub const NPPM_GETCURRENTVIEW: u32 = NPPMSG + 88;
pub const NPPM_DOCSWITCHERDISABLECOLUMN: u32 = NPPMSG + 89;
pub const NPPM_GETEDITORDEFAULTFOREGROUNDCOLOR: u32 = NPPMSG + 90;
pub const NPPM_GETEDITORDEFAULTBACKGROUNDCOLOR: u32 = NPPMSG + 91;
pub const NPPM_SETSMOOTHFONT: u32 = NPPMSG + 92;
pub const NPPM_SETEDITORBORDEREDGE: u32 = NPPMSG + 93;
pub const NPPM_SAVEFILE: u32 = NPPMSG + 94;
pub const NPPM_DISABLEAUTOUPDATE: u32 = NPPMSG + 95;
pub const NPPM_REMOVESHORTCUTBYCMDID: u32 = NPPMSG + 96;
pub const NPPM_GETPLUGINHOMEPATH: u32 = NPPMSG + 97;
pub const NPPM_GETSETTINGSCLOUDPATH: u32 = NPPMSG + 98;
pub const NPPM_SETLINENUMBERWIDTHMODE: u32 = NPPMSG + 99;
pub const NPPM_GETLINENUMBERWIDTHMODE: u32 = NPPMSG + 100;
pub const NPPM_GETBOOKMARKID: u32 = NPPMSG + 111;
// `NPPM_GETZOOMLEVEL` used to live here, at `NPPMSG + 102`. It has
// no upstream counterpart — Notepad++ has no zoom-level message —
// and that number is upstream's `NPPM_DOCLISTDISABLEPATHCOLUMN`, so
// a Code++ invention was sitting on a real plugin's message. It is
// now `CODEPPM_GETZOOMLEVEL` in the extension range.

/// Upstream's deprecated message for a Scintilla from
/// [`NPPM_CREATESCINTILLAHANDLE`]. TRUE, and nothing is done, as in
/// Notepad++: the control is the plugin's to destroy, or goes at exit.
pub const NPPM_DESTROYSCINTILLAHANDLE: u32 = NPPMSG + 21;
/// The code page of the host's translation: UTF-8, 65001, as Notepad++
/// answers for its own English (measured). Code++ has no other.
pub const NPPM_GETCURRENTNATIVELANGENCODING: u32 = NPPMSG + 79;
/// Hide the Document List's path column. There is no such panel: TRUE
/// and nothing done, as for [`NPPM_DOCSWITCHERDISABLECOLUMN`].
pub const NPPM_DOCLISTDISABLEPATHCOLUMN: u32 = NPPMSG + 102;
/// wparam: the name of a language a plugin's lexer brings; lparam: `int*`
/// OUT. Code++ indents no new line by itself, so it keeps no mode for a
/// plugin's lexer: FALSE, and nothing is written, as Notepad++ answers
/// for an unknown name. Notepad++ answers TRUE and the mode for a lexer
/// a loaded plugin gives.
pub const NPPM_GETEXTERNALLEXERAUTOINDENTMODE: u32 = NPPMSG + 103;
/// The setter to [`NPPM_GETEXTERNALLEXERAUTOINDENTMODE`]: FALSE likewise.
pub const NPPM_SETEXTERNALLEXERAUTOINDENTMODE: u32 = NPPMSG + 104;
/// Whether the host indents a new line as the one before. Code++ does
/// not: FALSE.
pub const NPPM_ISAUTOINDENTON: u32 = NPPMSG + 105;
/// `MacroStatus`: 0 idle, 1 recording, 2 recorded, 3 playing. Code++
/// records no macros: 0.
pub const NPPM_GETCURRENTMACROSTATUS: u32 = NPPMSG + 106;
/// wparam: capacity in TCHARs, the NUL included; lparam: TCHAR* OUT, or
/// NULL for the length. The arguments Code++ was started with, the
/// program's own name left out. Returns the length, or 0 when it does
/// not fit.
pub const NPPM_GETCURRENTCMDLINE: u32 = NPPMSG + 109;
/// lparam: a lexer's name. Returns a new `ILexer5*` from the host's
/// Lexilla for `SCI_SETILEXER`, which takes it over, or 0 for a name
/// Lexilla does not know.
pub const NPPM_CREATELEXER: u32 = NPPMSG + 110;
/// wparam: how many; lparam: `int*` OUT. Reserves indicator numbers as
/// [`NPPM_ALLOCATEMARKER`] reserves markers.
pub const NPPM_ALLOCATEINDICATOR: u32 = NPPMSG + 113;
/// wparam: the view, -1 for the one in front; lparam: the tab's position,
/// -1 for the one in front. Returns the tab's colour, 0 to 4, or -1 for
/// none.
pub const NPPM_GETTABCOLORID: u32 = NPPMSG + 114;
/// wparam: a buffer id, 0 or -1 for the current buffer; lparam: the new
/// name. Renames an untitled buffer's tab. TRUE when it did.
pub const NPPM_SETUNTITLEDNAME: u32 = NPPMSG + 115;
/// wparam: capacity in bytes; lparam: `char*` OUT, or NULL. The file name
/// of the host's translation. Code++ has none: 0, and nothing is written.
pub const NPPM_GETNATIVELANGFILENAME: u32 = NPPMSG + 116;
/// Which of Notepad++'s toolbar icon sets is shown. 4, its standard
/// icons, the set a fresh Notepad++ answered (measured): Code++ has one
/// set of its own, of neither of Notepad++'s other kinds.
pub const NPPM_GETTOOLBARICONSETCHOICE: u32 = NPPMSG + 118;
/// Returns `BOOL` — TRUE iff the host is currently rendering its
/// own chrome in dark mode. Plugins watch the system theme via
/// [`NPPN_DARKMODECHANGED`] then re-read this value to know
/// whether the host is actually following the system flip (the
/// user can override host-level dark mode independently of the
/// system setting). Code++ answers from the shell's stored colour
/// scheme: TRUE on GTK while its theme is dark, and on macOS and Win32
/// while Preferences → Dark Mode, or the system's appearance it follows,
/// says dark (DESIGN.md §7.4).
pub const NPPM_ISDARKMODEENABLED: u32 = NPPMSG + 107;
/// wparam: size of the plugin's `NppDarkModeColors` struct
///         (host validates against `sizeof(NppDarkModeColors)`).
/// lparam: pointer to the plugin's `NppDarkModeColors`.
/// Returns `BOOL` — TRUE if the host wrote 12 `COLORREF`s into
/// the buffer, FALSE otherwise.
///
/// Code++ answers TRUE in either scheme, as Notepad++ does (read in
/// its source, not measured): on GTK in the dark scheme with colours
/// from the GTK theme, and otherwise with Code++'s own dark colours
/// ([`crate::ffi::NppDarkModeColors::codepp`]), which are what a
/// plugin's dark path would draw with (DESIGN.md §7.4).
pub const NPPM_GETDARKMODECOLORS: u32 = NPPMSG + 108;
/// wparam: `dmFlags` — `dmfInit` (`0x0B`) once a plugin dialog's
///         children exist, `dmfHandleChange` (`0x0C`) from
///         `NPPN_DARKMODECHANGED`.
/// lparam: the plugin dialog's `HWND`.
/// Returns the flags the host applied.
///
/// The host is asked to subclass and theme a plugin dialog so it
/// follows the host's dark mode. The Windows backend answers it before
/// its dispatch takes the state (`ui_win32::dark_dialogs`, DESIGN.md
/// §7.4, the dark-mode entry), with Notepad++'s answers. A host that
/// hands it here has nothing to theme: on Linux and macOS the toolkit
/// draws a plugin's dialog in the scheme already. So the dispatcher
/// answers 0, which a plugin reads as an older host and falls back to
/// its own handling.
pub const NPPM_DARKMODESUBCLASSANDTHEME: u32 = NPPMSG + 112;
/// wparam: capacity in TCHARs, the NUL included.
/// lparam: TCHAR* OUT, or NULL to ask for the length.
/// Returns the length of the directory Code++ keeps its own settings
/// in, `config.xml` and `session.xml` among them, the NUL not counted:
/// from a NULL lparam, and from a write that fits. Contract as the
/// other directory messages, [`NPPM_GETPLUGINHOMEPATH`] among them.
/// Notepad++ answers its settings directory (`-settingsDir`, the cloud
/// directory, `%APPDATA%\Notepad++` or its own folder, whichever is in
/// use); Code++ has one, its configuration directory.
pub const NPPM_GETNPPSETTINGSDIRPATH: u32 = NPPMSG + 119;
/// wparam: unused. lparam: `SC_MOD_*` / `SC_PERFORMED_*` flags to add.
/// Returns TRUE.
/// Plugins are passed an `SCN_MODIFIED` only when it carries one of the
/// flags in a mask, which starts as Notepad++'s five
/// ([`crate::sci_relay::DEFAULT_MODIFIED_MASK`]). This adds to the mask,
/// for every plugin and for the rest of the session, as in Notepad++
/// (measured against 8.9.9.1: after `SC_MOD_BEFOREINSERT` is added, each
/// insertion is preceded by a `0x410` notification, and it answers 1).
pub const NPPM_ADDSCNMODIFIEDFLAGS: u32 = NPPMSG + 117;

/// `NPPM_SETLINENUMBERWIDTHMODE` / `GETLINENUMBERWIDTHMODE`
/// values. Match the upstream `LineNumberWidthMode` enum so
/// plugins compiled against either header use the same wire
/// codes.
///
/// `LINENUMWIDTH_DYNAMIC` (0) — the margin auto-grows as the line
/// count crosses each decimal-digit boundary. The modern default
/// and Code++'s only currently-implemented mode.
pub const LINENUMWIDTH_DYNAMIC: i32 = 0;
/// `LINENUMWIDTH_CONSTANT` (1) — the margin stays at a fixed
/// width sized for the current line count. Plugins requesting
/// this in Code++ today get the request recorded but the Win32
/// backend does not yet flip Scintilla's mode (Phase 4 polish).
pub const LINENUMWIDTH_CONSTANT: i32 = 1;

/// `RUNCOMMAND_USER` family — see [`RUNCOMMAND_USER`].
///
/// The active buffer's full path. The five messages from here to
/// [`NPPM_GETEXTPART`] share one contract, Notepad++'s (measured
/// against 8.9.8.1):
///
/// * wparam: the buffer's capacity in `TCHAR`s, its terminating NUL
///   included, taken as stated, as Notepad++ takes it. 0 means
///   `MAX_PATH`: Notepad++ takes 0 as "large enough" for plugins that
///   predate the capacity, which passed a `MAX_PATH` buffer, and never
///   holds a path long enough to overrun one, since it opens no file
///   whose path is 259 units or more. Code++ opens such files, so it
///   bounds 0 at `MAX_PATH` (see `path_capacity`).
/// * lparam: `TCHAR*` OUT.
/// * Returns TRUE and writes the answer, NUL-terminated, if it fits;
///   FALSE and writes nothing if it does not, for a NULL lparam, or
///   for a path that is not valid Unicode, where the only answer would
///   name another file.
///
/// An untitled buffer answers its tab's name (`new 1`, or the name it
/// was renamed to) as its full path, file name and name part, and an
/// empty directory and extension, as Notepad++ does. A tab whose file
/// is still on its first load answers that file.
pub const NPPM_GETFULLCURRENTPATH: u32 = RUNCOMMAND_USER + 1;
/// The active buffer's directory: its full path without the file
/// name, with no trailing separator except at a drive's root
/// (`C:\`). Contract as [`NPPM_GETFULLCURRENTPATH`].
pub const NPPM_GETCURRENTDIRECTORY: u32 = RUNCOMMAND_USER + 2;
/// The active buffer's file name, its extension included. Contract
/// as [`NPPM_GETFULLCURRENTPATH`].
pub const NPPM_GETFILENAME: u32 = RUNCOMMAND_USER + 3;
/// The active buffer's file name without its extension (see
/// [`NPPM_GETEXTPART`]). Contract as [`NPPM_GETFULLCURRENTPATH`].
pub const NPPM_GETNAMEPART: u32 = RUNCOMMAND_USER + 4;
/// The active buffer's extension, its dot included, by the Windows
/// shell's rule (`PathFindExtension`), on every platform: it runs
/// from the file name's last dot, so `.gitignore` is all extension,
/// and a part holding a space is none (`name.my ext` has no
/// extension). Contract as [`NPPM_GETFULLCURRENTPATH`].
pub const NPPM_GETEXTPART: u32 = RUNCOMMAND_USER + 5;

/// The selection, or the word around the caret, **which is then
/// selected** (see [`codepp_editor::EditorHandle::cursor_text`]). It and
/// [`NPPM_GETCURRENTLINESTR`] share Notepad++'s contract, measured against
/// 8.9.8.1:
///
/// * wparam: the buffer's capacity in `TCHAR`s, its terminating NUL
///   included. 0 means `MAX_PATH`: Notepad++ takes 0 as "large enough"
///   and writes up to 2048 units; Code++ bounds it, as for the path
///   messages.
/// * lparam: `TCHAR*` OUT.
/// * Returns TRUE and writes the answer, NUL-terminated, if it fits;
///   FALSE and writes nothing if it does not, or for a NULL lparam.
///
/// The answer is at most 2047 UTF-16 units, cut between characters, and
/// empty with the caret on a space. A plugin that asks with a NULL
/// lparam is refused before anything is selected, where Notepad++
/// selects the word and answers TRUE. One refused because the answer
/// does not fit its buffer has had the word selected all the same, as in
/// Notepad++: the answer is only known once it is read.
pub const NPPM_GETCURRENTWORD: u32 = RUNCOMMAND_USER + 6;
/// The caret's line, counted from 0. No arguments.
pub const NPPM_GETCURRENTLINE: u32 = RUNCOMMAND_USER + 8;
/// The caret's column, counted from 0, with tabs expanded to the tab
/// width (`SCI_GETCOLUMN`). No arguments.
pub const NPPM_GETCURRENTCOLUMN: u32 = RUNCOMMAND_USER + 9;
/// The file name around the caret: the selection or word as
/// [`NPPM_GETCURRENTWORD`] reads it, selecting it the same way, if it
/// holds a `\` or `/`; otherwise the run of text between Notepad++'s
/// delimiters around where the selected word left the caret, at the
/// word's end, or the word when there is none (see
/// [`codepp_editor::file_name_around`]). wparam and lparam as for
/// [`NPPM_GETCURRENTWORD`], except that a capacity of 0 is refused, as
/// Notepad++ refuses it: this message never took 0 as "large enough".
/// A NULL lparam answers FALSE, as in Notepad++, but selects nothing.
pub const NPPM_GETFILENAMEATCURSOR: u32 = RUNCOMMAND_USER + 11;
/// The caret's line, its line end included. Contract as
/// [`NPPM_GETCURRENTWORD`]; nothing is selected. A line of 2048 bytes
/// or more answers empty, as in Notepad++.
pub const NPPM_GETCURRENTLINESTR: u32 = RUNCOMMAND_USER + 12;

/// The directory that holds `plugins`, as Notepad++'s own does: in Code++
/// the configuration directory, not the executable's. Contract as
/// [`NPPM_GETFULLCURRENTPATH`]; FALSE also when it cannot be resolved.
pub const NPPM_GETNPPDIRECTORY: u32 = RUNCOMMAND_USER + 7;
/// The running executable's full path. Contract as
/// [`NPPM_GETNPPDIRECTORY`].
pub const NPPM_GETNPPFULLFILEPATH: u32 = RUNCOMMAND_USER + 10;

/// Selectors for [`NPPM_GETMENUHANDLE`].
pub const NPPPLUGINMENU: i32 = 0;
pub const NPPMAINMENU: i32 = 1;

/// Selectors for [`NPPM_GETNBOPENFILES`] (`lparam`).
/// `ALL_OPEN_FILES` counts both views; `PRIMARY_VIEW` and `SECOND_VIEW`
/// one each. [`NPPM_GETOPENFILENAMES`] takes no selector, its wParam
/// being the array: it names both views' buffers, and
/// [`NPPM_GETOPENFILENAMESPRIMARY`] and [`NPPM_GETOPENFILENAMESSECOND`]
/// one view's each.
pub const ALL_OPEN_FILES: i32 = 0;
pub const PRIMARY_VIEW: i32 = 1;
pub const SECOND_VIEW: i32 = 2;

// The views, as the messages that take one name them:
// `NPPM_GETCURRENTDOCINDEX`, `NPPM_ACTIVATEDOC`, `NPPM_GETBUFFERIDFROMPOS`
// and `NPPM_GETPOSFROMBUFFERID`. `NPPM_GETNBOPENFILES` counts with
// `PRIMARY_VIEW` and `SECOND_VIEW` instead. A view is hidden while it has
// no tab, the second one until a tab is moved to it, and then holds one
// empty buffer of its own, as Notepad++'s hidden view does.

/// The main view.
pub const MAIN_VIEW: i32 = 0;
/// The second view, hidden while it has no tab.
pub const SUB_VIEW: i32 = 1;

/// Selectors for [`NPPM_MODELESSDIALOG`] (`wparam`).
/// `MODELESSDIALOGADD` registers the plugin's modeless-dialog
/// HWND with the host so the message pump consults it via
/// `IsDialogMessageW` before falling through to the
/// accelerator translator. `MODELESSDIALOGREMOVE` unregisters
/// it (the plugin owns the dialog's lifetime; it MUST call
/// REMOVE before destroying the HWND).
pub const MODELESSDIALOGADD: usize = 0;
pub const MODELESSDIALOGREMOVE: usize = 1;

/// Encoding values returned by [`NPPM_GETBUFFERENCODING`]. Numeric
/// values match Notepad++'s public `UniMode` enum so plugins
/// compiled against either header read the same wire format.
/// `UNI_END` is the sentinel — never returned, but documented so
/// plugins doing `>= UNI_END` bounds checks behave the same way.
pub const UNI_8BIT: i32 = 0;
pub const UNI_UTF8: i32 = 1;
pub const UNI_UTF16BE: i32 = 2;
pub const UNI_UTF16LE: i32 = 3;
pub const UNI_COOKIE: i32 = 4;
pub const UNI_7BIT: i32 = 5;
pub const UNI_UTF16BE_NO_BOM: i32 = 6;
pub const UNI_UTF16LE_NO_BOM: i32 = 7;
pub const UNI_END: i32 = 8;

/// EOL format values returned by [`NPPM_GETBUFFERFORMAT`]. Numeric
/// values match Notepad++'s `EolType` so plugins read the same wire
/// codes here as they do in N++.
pub const WIN_FORMAT: i32 = 0;
pub const MAC_FORMAT: i32 = 1;
pub const UNIX_FORMAT: i32 = 2;

/// Notepad++'s `L_USER`, the language every User Defined Language buffer
/// answers to [`NPPM_GETCURRENTLANGTYPE`] and [`NPPM_GETBUFFERLANGTYPE`].
/// The plugin ABI gives no UDL a number of its own: a plugin learns which
/// one a buffer is in from [`NPPM_GETLANGUAGENAME`] (see
/// [`USER_LANG_NAME`]) and switches a buffer to one with
/// [`NPPM_MENUCOMMAND`] (see [`IDM_LANG_USER`]).
pub const L_USER: i32 = codepp_core::lang::L_USER.0;

/// What [`NPPM_GETLANGUAGENAME`] answers for [`L_USER`]: Notepad++'s short
/// name for it, followed, when the current buffer is in a User Defined
/// Language, by ` - ` and that UDL's own name (`udf - Markdown`). The
/// suffix is the one place the plugin ABI names a buffer's UDL, and it
/// names the *current* buffer's, as Notepad++'s does.
pub const USER_LANG_NAME: &str = "udf";

/// What [`NPPM_GETLANGUAGEDESC`] answers for [`L_USER`], with the same
/// suffix as [`USER_LANG_NAME`].
pub const USER_LANG_DESC: &str = "User Defined language file";

// --- v1 NPPN_* set ---------------------------------------------------

pub const NPPN_FIRST: u32 = 1000;

pub const NPPN_READY: u32 = NPPN_FIRST + 1;
pub const NPPN_TBMODIFICATION: u32 = NPPN_FIRST + 2;
pub const NPPN_FILEBEFORECLOSE: u32 = NPPN_FIRST + 3;
pub const NPPN_FILEOPENED: u32 = NPPN_FIRST + 4;
pub const NPPN_FILECLOSED: u32 = NPPN_FIRST + 5;
pub const NPPN_FILEBEFOREOPEN: u32 = NPPN_FIRST + 6;
pub const NPPN_FILEBEFORESAVE: u32 = NPPN_FIRST + 7;
pub const NPPN_FILESAVED: u32 = NPPN_FIRST + 8;
pub const NPPN_SHUTDOWN: u32 = NPPN_FIRST + 9;
pub const NPPN_BUFFERACTIVATED: u32 = NPPN_FIRST + 10;
pub const NPPN_LANGCHANGED: u32 = NPPN_FIRST + 11;
/// A plugin's command shortcut binding was changed. Code++ today
/// fires this only on the *removal* path (`NPPM_REMOVESHORTCUTBYCMDID`);
/// the upstream contract also covers add/remap, but Code++ has no
/// add path yet (Phase 5 will add `NPPM_SETSHORTCUTBYCMDID`). Per
/// upstream ABI: `nmhdr.idFrom = cmdID`; `nmhdr.hwndFrom = ShortcutKey*`
/// for an add/remap, `NULL` for a removal — Code++ always sends
/// NULL `hwndFrom` for now (matches upstream's REMOVE shape).
pub const NPPN_SHORTCUTREMAPPED: u32 = NPPN_FIRST + 13;
/// The user changed the editor's styles (Style Configurator).
/// `idFrom`: the current buffer's id.
pub const NPPN_WORDSTYLESUPDATED: u32 = NPPN_FIRST + 12;
/// A file is about to be read. `idFrom`: 0.
pub const NPPN_FILEBEFORELOAD: u32 = NPPN_FIRST + 14;
pub const NPPN_FILELOADFAILED: u32 = NPPN_FIRST + 15;
/// A buffer turned read-only or back. Never sent: Code++ has no read-only
/// buffers.
pub const NPPN_READONLYCHANGED: u32 = NPPN_FIRST + 16;
/// A quit was called off. Never sent: a quit of Code++ asks nothing, so
/// nothing calls it off.
pub const NPPN_CANCELSHUTDOWN: u32 = NPPN_FIRST + 20;
/// An untitled buffer is getting another name. Code++ sends it together
/// with [`NPPN_FILERENAMED`], once the name has changed.
pub const NPPN_FILEBEFORERENAME: u32 = NPPN_FIRST + 21;
/// A rename failed. Never sent: a rename Code++ announces has succeeded.
pub const NPPN_FILERENAMECANCEL: u32 = NPPN_FIRST + 22;
/// An untitled buffer has another name. `idFrom`: its id.
pub const NPPN_FILERENAMED: u32 = NPPN_FIRST + 23;
/// The user is having a buffer's file moved to the Recycle Bin. Sent
/// before anything is done to the file.
pub const NPPN_FILEBEFOREDELETE: u32 = NPPN_FIRST + 24;
/// The move announced by [`NPPN_FILEBEFOREDELETE`] failed.
pub const NPPN_FILEDELETEFAILED: u32 = NPPN_FIRST + 25;
/// Never sent: Code++ has no `-pluginMessage=` option.
pub const NPPN_CMDLINEPLUGINMSG: u32 = NPPN_FIRST + 28;
/// A lexer a plugin supplies was given to a buffer: `idFrom` is the
/// buffer's id ([`Notification::ExternalLexerBuffer`]).
pub const NPPN_EXTERNALLEXERBUFFER: u32 = NPPN_FIRST + 29;
/// A Replace All changed a buffer. `hwndFrom`: the buffer's id; `idFrom`:
/// 0. It stands for the `SCN_MODIFIED`s, which no plugin is sent for a
/// Replace All ([`crate::sci_relay::ModificationsWithheld`]).
pub const NPPN_GLOBALMODIFIED: u32 = NPPN_FIRST + 30;
/// Never sent: Code++ has one language.
pub const NPPN_NATIVELANGCHANGED: u32 = NPPN_FIRST + 31;
/// Never sent: Code++ has one set of toolbar icons.
pub const NPPN_TOOLBARICONSETCHANGED: u32 = NPPN_FIRST + 32;
pub const NPPN_DOCORDERCHANGED: u32 = NPPN_FIRST + 17;
pub const NPPN_SNAPSHOTDIRTYFILELOADED: u32 = NPPN_FIRST + 18;
/// A file open in a tab was deleted (or moved out from under us)
/// externally — by another process, the OS file manager, a sync
/// client, etc. Fired by Code++'s file watcher when its
/// `FileChange::Removed` event resolves to a path that's currently
/// open. The buffer text stays in memory (the user can save-as to
/// recover the file). Plugins gating on file lifecycle audit-log
/// this alongside `FILEOPENED` / `FILECLOSED`.
pub const NPPN_FILEDELETED: u32 = NPPN_FIRST + 26;
/// Code++'s colour scheme turned dark or light, and the editor has been
/// restyled in it (`Shell::set_colour_scheme`), so
/// [`NPPM_ISDARKMODEENABLED`] and [`NPPM_GETDARKMODECOLORS`] already
/// answer for the new scheme. On Windows the system's own change is
/// seen as `WM_SETTINGCHANGE` with the `"ImmersiveColorSet"` setting
/// key, and is sent on only when the scheme follows the system and so
/// changed (DESIGN.md §7.4).
pub const NPPN_DARKMODECHANGED: u32 = NPPN_FIRST + 27;
/// App is about to commit to shutdown. Plugins use this to save
/// their own state alongside the host's session save. Upstream
/// allows plugins to *veto* shutdown by responding to this in
/// `beNotified`; Code++'s queue-deferred delivery model means a
/// veto cannot stop teardown that is already in progress, so this
/// is informational only. Fired before [`NPPN_SHUTDOWN`].
pub const NPPN_BEFORESHUTDOWN: u32 = NPPN_FIRST + 19;

/// The Notepad++ release whose plugin ABI Code++ reports itself as,
/// as `(major, minor-digits)`. Answered by `NPPM_GETNPPVERSION`.
///
/// **This is a compatibility claim, not Code++'s own version.** The
/// value was `0.1` until a real plugin proved that wrong: the
/// reasoning recorded here was that reporting below every real
/// release would make a plugin's *feature* gates
/// (`if (version >= 0x00080000)`) fail closed. That is true and it is
/// the less common shape. The common shape is a **minimum-version
/// floor** — "I require N++ ≥ X, otherwise refuse to run" — and
/// against a floor, a version below every real release fails *every*
/// check rather than none. `NppExec` does exactly this and answered
/// with "This version of `NppExec` requires Notepad++ ver. 5.1 or
/// higher", so Code++ shipped a value that locked out the plugins
/// §6.1 exists to support.
///
/// The rule when raising it: the newest release whose messages are all
/// answered, never a newer one. 8.9.9.1's are, some with the answer for a
/// thing Code++ does not have, such as macros. It was 8.4.1
/// until then. Of the 248 64-bit plugins in Notepad++'s own list in
/// December 2026, 46 state that they need a newer one than that, among
/// them `ComparePlus`, which refuses to run on an older host.
pub const NPP_COMPAT_VERSION: (u16, u16) = (8, 991);

/// Pack a `(major, minor)` pair the way `NPPM_GETNPPVERSION` returns
/// it: HIWORD = major, LOWORD = the minor version's digits run
/// together (8.9.9.1 → 991, 6.6.6 → 66, 9 → 0).
///
/// `add_zero_padding` is the message's `wParam`: when set, the minor
/// is right-padded with zeros to three digits (8.4.1 → 410, 6.9 →
/// 900), which is what makes a plain `<` comparison order versions
/// correctly across differing digit counts. Upstream documents both
/// forms and plugins pick per call, so the host cannot answer one and
/// ignore the flag.
#[must_use]
pub fn pack_npp_version(major: u16, minor: u16, add_zero_padding: bool) -> isize {
    let mut minor = u32::from(minor);
    if add_zero_padding {
        // "41" → "410", "9" → "900", "964" → "964". Zero stays zero:
        // v9 reports LOWORD 0 in both forms, per upstream's own
        // documented examples.
        while minor != 0 && minor < 100 {
            minor *= 10;
        }
    }
    ((u32::from(major) << 16) | minor) as isize
}

/// `MAX_PATH` in TCHARs — Win32's documented size for path-shaped
/// out-buffers passed to NPPM messages. A message that carries no
/// buffer size bounds its wide-string write at this length, the NUL
/// included: a slot of `NPPM_GETOPENFILENAMES` or
/// `NPPM_GETSESSIONFILES`, a path message's capacity of 0, and
/// `NPPM_GETFULLPATHFROMBUFFERID` written without its probe. Notepad++
/// opens no file whose path is 259 units or more, so a plugin written
/// for it with a buffer of this size is never overrun there, and the
/// bound keeps it so here, where such files open. A message that says
/// how large the plugin's buffer is writes up to that size instead.
pub const MAX_PATH_TCHARS: usize = 260;

/// The longest path the dispatcher reads from a plugin, in UTF-16 units
/// with the NUL not counted: Windows' longest, `\\?\` paths included. A
/// path message reads its path whole up to this and refuses a longer
/// one, never cutting it: a path cut short names another file. Notepad++
/// opens no file whose path is 259 units or more; Code++ does, so a
/// plugin may hand one back. The plugin SDK allocates for no longer a
/// path either.
pub const MAX_PLUGIN_PATH_UNITS: usize = 32_767;

/// Cap on the file count a single `NPPM_SAVESESSION` call accepts.
/// A malformed plugin claiming `nb_file = i32::MAX` would otherwise
/// force the host into a multi-gigabyte allocation; this cap turns
/// that into a clean rejection. The number itself matches the
/// editor's `MAX_OPEN_TABS` order of magnitude — a session with
/// more than 1024 entries is well outside any reasonable plugin's
/// scope and the plugin contract has no way to signal partial
/// success on truncation.
pub const MAX_SESSION_FILES: usize = 1024;

/// Cap on the number of clipboard formats a single
/// [`CODEPPM_SETCLIPBOARD`] call may carry.
/// Real callers need three (plain/HTML/RTF); this bounds a malformed
/// `count` before the per-entry loop allocates.
const MAX_CLIP_ENTRIES: usize = 16;

/// Cap on the byte length of any single clipboard payload or exported
/// file the host will copy out of a plugin buffer. Defensive against a
/// bad `data_len` (e.g. `usize::MAX`) forcing a runaway allocation —
/// not a tuned limit. 256 MiB is far above any realistic styled-buffer
/// export.
const MAX_PLUGIN_PAYLOAD_BYTES: usize = 256 * 1024 * 1024;

/// Host-owned parameters extracted from a plugin's `tTbData` at
/// `NPPM_DMMREGASDCKDLG` dispatch time. The dispatcher reads the
/// wide-string fields (`pszName`, `pszModuleName`, `pszAddInfo`)
/// using [`read_dock_disp_info`], so the trait impl works against
/// `String`s for the initial registration.
///
/// `h_client` and `h_icon_tab` stay raw because they are HWND /
/// HICON handles, which Win32 owns; the plugin holds the lifetime
/// contract on both. `dlg_id` and `i_prev_cont` and the floating
/// `rc_float` are plain values copied byte-for-byte. `u_mask` is
/// the `DWS_*` bitmask the plugin populated.
#[derive(Debug, Clone)]
pub struct DockDialogParams {
    pub h_client: crate::ffi::Hwnd,
    pub name: String,
    pub module_name: String,
    pub add_info: Option<String>,
    pub h_icon_tab: crate::ffi::Hwnd,
    pub rc_float: crate::ffi::TbRect,
    pub u_mask: u32,
    pub dlg_id: i32,
    pub i_prev_cont: i32,
    /// The plugin's own `tTbData`, retained so
    /// [`HostServices::update_dock_disp_info`] has something to
    /// re-read. **The plugin owns this memory and must keep both
    /// the struct and the buffers its wide-string fields point at
    /// alive for as long as the registration lives** — the same
    /// contract Notepad++ imposes, since it stores the caller's
    /// pointer too.
    ///
    /// **It is not as well defended as `h_client`, despite both
    /// being plugin-owned.** `h_client` is an opaque Win32 handle,
    /// so `IsWindow` is a real OS-backed liveness gate and a stale
    /// one degrades to a decline. There is no equivalent test for
    /// an arbitrary pointer: a plugin that registers a stack
    /// temporary — the mistake this API invites, which is why
    /// `Docking.h` names it — leaves the host reading freed memory
    /// on the next `NPPM_DMMUPDATEDISPINFO`, and whatever now
    /// occupies those bytes is walked as if it were the
    /// `psz_*` pointers. That is an access violation, which is a
    /// hardware exception in the host's own code, which
    /// [`crate::guard`] does not catch. The ABI leaves no room for a
    /// stronger guarantee; the honest mitigation is that the
    /// contract is stated where a plugin author reads it.
    ///
    /// Never null: the dispatcher rejects a null / negative
    /// `lparam` before building this struct.
    pub tb_data: *const crate::ffi::TbData,
    /// Registry index of the plugin whose code sent the registration — see
    /// [`crate::caller`]: the one the host was calling, or, off Windows,
    /// the one whose route the message came in by — or `None` when the
    /// host cannot tell. What decides whether the panel's startup command
    /// is signed: only when this is the plugin [`Self::module_name`]
    /// names.
    pub caller: Option<usize>,
}

/// The three display strings a plugin's `tTbData` carries, decoded
/// host-side. Produced at registration and again on every
/// `NPPM_DMMUPDATEDISPINFO`, which is the whole point of the type:
/// the plugin is allowed to re-point `psz_name` / `psz_add_info` at
/// new buffers and ask the host to notice.
#[derive(Debug, Clone, Default)]
pub struct DockDispInfo {
    /// `psz_name` — the panel caption, and the window name
    /// `NPPM_DMMGETPLUGINHWNDBYNAME` and `NPPM_DMMVIEWOTHERTAB`
    /// compare.
    pub name: String,
    /// `psz_module_name` — the module `NPPM_DMMGETPLUGINHWNDBYNAME`
    /// names.
    pub module_name: String,
    /// `psz_add_info` — `None` for a null or empty buffer.
    pub add_info: Option<String>,
}

/// Decode the display strings out of a live `tTbData`.
///
/// Used by the `NPPM_DMMREGASDCKDLG` arm and, later, by whichever
/// backend implements [`HostServices::update_dock_disp_info`] — the
/// unsafe wide-string walking stays in the crate that owns the FFI
/// types rather than being re-implemented per backend.
///
/// # Safety
///
/// `td` must be null, or a pointer to a live `TbData` whose
/// wide-string fields are null or point at null-terminated buffers.
/// On the update path that means the plugin honoured the lifetime
/// contract on [`DockDialogParams::tb_data`]; there is no way for
/// the host to verify it, exactly as there is none for `h_client`.
///
/// Returns `None` for a null `td`.
#[must_use]
pub unsafe fn read_dock_disp_info(td: *const crate::ffi::TbData) -> Option<DockDispInfo> {
    if td.is_null() {
        return None;
    }
    // Fields are read with `read_unaligned` because a plugin
    // allocation may sit on a packed boundary; an aligned read
    // would be UB on the misaligned case.
    let (psz_name, psz_module_name, psz_add_info) = unsafe {
        (
            core::ptr::read_unaligned(core::ptr::addr_of!((*td).psz_name)),
            core::ptr::read_unaligned(core::ptr::addr_of!((*td).psz_module_name)),
            core::ptr::read_unaligned(core::ptr::addr_of!((*td).psz_add_info)),
        )
    };
    let add_info = if psz_add_info.is_null() {
        None
    } else {
        let s = unsafe { wide_ptr_to_string(psz_add_info) };
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    };
    Some(DockDispInfo {
        name: unsafe { wide_ptr_to_string(psz_name) },
        module_name: unsafe { wide_ptr_to_string(psz_module_name) },
        add_info,
    })
}

// --- Outbound: NPPN_* notifications ----------------------------------

/// High-level event the host wants every loaded plugin to learn about.
/// Each variant maps to one `NPPN_*` code; the dispatcher translates.
#[derive(Debug, Clone)]
pub enum Notification {
    /// Plugin lifecycle: `setInfo` + `getFuncsArray` finished. Fired
    /// once per plugin, immediately after first-touch load completes.
    Ready,
    /// Toolbar-button registration window. Fired after [`Self::Ready`].
    TbModification,
    FileBeforeClose {
        buffer_id: isize,
    },
    /// The styles changed ([`NPPN_WORDSTYLESUPDATED`]).
    WordStylesUpdated {
        buffer_id: isize,
    },
    /// A file is about to be read, ahead of [`Self::FileBeforeOpen`]. By
    /// the time a plugin hears it the read is on its way.
    FileBeforeLoad,
    /// A file is being opened into the buffer named, which answers the
    /// file's path already and holds nothing of it yet. Informational:
    /// nothing a handler does stops the open. Until Phase 5 it named no
    /// buffer, on the belief that Notepad++'s does not; it does
    /// (measured).
    FileBeforeOpen {
        buffer_id: isize,
    },
    FileOpened {
        buffer_id: isize,
    },
    FileClosed {
        buffer_id: isize,
    },
    /// Plugins about to be told a file is being saved. Fired right
    /// before the host writes the buffer text to disk — paired with
    /// `FileSaved` for the post-write notification.
    FileBeforeSave {
        buffer_id: isize,
    },
    FileSaved {
        buffer_id: isize,
    },
    BufferActivated {
        buffer_id: isize,
    },
    LangChanged {
        buffer_id: isize,
    },
    /// A plugin's lexer was applied to this buffer
    /// ([`NPPN_EXTERNALLEXERBUFFER`]), so the plugin that made it can tie
    /// the buffer to its lexer, as Notepad++ sends it each time it gives
    /// a buffer such a lexer (measured, 8.9.9.1).
    ExternalLexerBuffer {
        buffer_id: isize,
    },
    /// A previously-issued open did not complete successfully —
    /// the load worker reported an error or the file was missing
    /// / unreadable. Plugins that observed `FileBeforeOpen`
    /// expecting a matching `FileOpened` should pair it with
    /// this variant instead. Carries a buffer id of 0 (no tab
    /// was bound — the load failed before
    /// `apply_load_result` populated `tab.id`).
    FileLoadFailed,
    /// Tab order changed via the user's drag-to-reorder gesture
    /// or via `Shell::move_tab` (which the same gesture routes
    /// through). Plugins that maintain per-tab UI state can
    /// re-sync from `NPPM_GETOPENFILENAMES` on receipt.
    DocOrderChanged {
        /// The buffer whose tab moved.
        buffer_id: isize,
        /// Where its tab is now. `hwndFrom` carries it.
        index: usize,
    },
    /// An untitled buffer gets another name ([`NPPN_FILEBEFORERENAME`]).
    FileBeforeRename {
        buffer_id: isize,
    },
    /// An untitled buffer has another name.
    FileRenamed {
        buffer_id: isize,
    },
    /// A buffer's file is about to go to the Recycle Bin.
    FileBeforeDelete {
        buffer_id: isize,
    },
    /// It did not go there.
    FileDeleteFailed {
        buffer_id: isize,
    },
    /// A Replace All changed the buffer ([`NPPN_GLOBALMODIFIED`]).
    /// `hwndFrom` carries the id.
    GlobalModified {
        buffer_id: isize,
    },
    /// A session-restored buffer was rehydrated from its dirty
    /// backup file (untitled `new N` or a saved file whose
    /// last-edit was unsaved). Fires once per restored tab,
    /// after the buffer text is populated and the tab's
    /// metadata (encoding, EOL, cursor) is in place. Carries
    /// the freshly-allocated `buffer_id`. Plugins that audit-
    /// log file activity treat this like a `FileOpened` for the
    /// "what happened to last session's unsaved work" path.
    SnapshotDirtyFileLoaded {
        buffer_id: isize,
    },
    /// App is about to commit to shutdown — fired before
    /// [`Self::Shutdown`] so plugins can save their own state
    /// alongside the host's session save. Code++'s queue-
    /// deferred delivery model means plugins cannot veto
    /// shutdown by responding to `beNotified`; the notification
    /// is informational only. Carries no buffer id.
    BeforeShutdown,
    /// A file open in a tab was deleted externally — the file
    /// watcher's `FileChange::Removed` event resolved to a
    /// currently-open tab. The buffer text stays in memory
    /// (the host doesn't auto-close the tab; the user can
    /// save-as to recover the file). Plugins typically use
    /// this to audit file activity and to invalidate any
    /// path-keyed caches.
    FileDeleted {
        buffer_id: isize,
    },
    /// The OS-level dark/light theme preference changed.
    /// Carries no buffer id — it's a global UI signal.
    /// Plugins that paint their own chrome (a docked panel, a
    /// custom dialog) re-read the system colour state and
    /// repaint when they observe this notification.
    DarkModeChanged,
    /// App is about to exit. Fired before any DLL unload.
    Shutdown,
    /// A plugin's command-shortcut binding was changed. Carries
    /// the cmd id whose binding moved. Today fired only on
    /// the *removal* path (Code++ has no `NPPM_SETSHORTCUTBYCMDID`
    /// yet); upstream's `nmhdr.hwndFrom` carries a `ShortcutKey*`
    /// for add/remap, `NULL` for removal — Code++ sends NULL
    /// because every dispatch through this variant is a
    /// removal in Phase 4.
    ShortcutRemapped {
        cmd_id: i32,
    },
}

impl Notification {
    fn code(&self) -> u32 {
        match self {
            Self::Ready => NPPN_READY,
            Self::TbModification => NPPN_TBMODIFICATION,
            Self::FileBeforeClose { .. } => NPPN_FILEBEFORECLOSE,
            Self::WordStylesUpdated { .. } => NPPN_WORDSTYLESUPDATED,
            Self::FileBeforeLoad => NPPN_FILEBEFORELOAD,
            Self::FileBeforeOpen { .. } => NPPN_FILEBEFOREOPEN,
            Self::FileBeforeRename { .. } => NPPN_FILEBEFORERENAME,
            Self::FileRenamed { .. } => NPPN_FILERENAMED,
            Self::FileBeforeDelete { .. } => NPPN_FILEBEFOREDELETE,
            Self::FileDeleteFailed { .. } => NPPN_FILEDELETEFAILED,
            Self::GlobalModified { .. } => NPPN_GLOBALMODIFIED,
            Self::FileOpened { .. } => NPPN_FILEOPENED,
            Self::FileClosed { .. } => NPPN_FILECLOSED,
            Self::FileBeforeSave { .. } => NPPN_FILEBEFORESAVE,
            Self::FileSaved { .. } => NPPN_FILESAVED,
            Self::BufferActivated { .. } => NPPN_BUFFERACTIVATED,
            Self::LangChanged { .. } => NPPN_LANGCHANGED,
            Self::ExternalLexerBuffer { .. } => NPPN_EXTERNALLEXERBUFFER,
            Self::FileLoadFailed => NPPN_FILELOADFAILED,
            Self::DocOrderChanged { .. } => NPPN_DOCORDERCHANGED,
            Self::SnapshotDirtyFileLoaded { .. } => NPPN_SNAPSHOTDIRTYFILELOADED,
            Self::BeforeShutdown => NPPN_BEFORESHUTDOWN,
            Self::FileDeleted { .. } => NPPN_FILEDELETED,
            Self::DarkModeChanged => NPPN_DARKMODECHANGED,
            Self::Shutdown => NPPN_SHUTDOWN,
            Self::ShortcutRemapped { .. } => NPPN_SHORTCUTREMAPPED,
        }
    }

    fn buffer_id(&self) -> isize {
        match self {
            Self::FileBeforeClose { buffer_id }
            | Self::FileOpened { buffer_id }
            | Self::FileClosed { buffer_id }
            | Self::FileBeforeSave { buffer_id }
            | Self::FileSaved { buffer_id }
            | Self::BufferActivated { buffer_id }
            | Self::LangChanged { buffer_id }
            | Self::ExternalLexerBuffer { buffer_id }
            | Self::SnapshotDirtyFileLoaded { buffer_id }
            | Self::WordStylesUpdated { buffer_id }
            | Self::FileBeforeOpen { buffer_id }
            | Self::DocOrderChanged { buffer_id, .. }
            | Self::FileBeforeRename { buffer_id }
            | Self::FileRenamed { buffer_id }
            | Self::FileBeforeDelete { buffer_id }
            | Self::FileDeleteFailed { buffer_id }
            | Self::FileDeleted { buffer_id } => *buffer_id,
            // SHORTCUTREMAPPED's `nmhdr.idFrom` carries the cmd id —
            // we reuse the `buffer_id` slot as the generic
            // "id_from" payload. The cast chain `i32 → isize →
            // usize` (the second cast happens in `notify_all`'s
            // `id_from: ... as usize`) sign-extends negative
            // values, matching upstream Notepad++'s
            // `static_cast<uintptr_t>(cmdID)` on MSVC/GCC. In
            // practice cmd ids always come from the positive
            // `PLUGIN_ALLOC_CMD_BASE` range so the
            // sign-extension never fires; the chain stays
            // upstream-faithful for the negative case anyway.
            Self::ShortcutRemapped { cmd_id } => *cmd_id as isize,
            Self::Ready
            | Self::TbModification
            | Self::FileBeforeLoad
            | Self::FileLoadFailed
            // The buffer is in `hwndFrom`.
            | Self::GlobalModified { .. }
            | Self::BeforeShutdown
            | Self::DarkModeChanged
            | Self::Shutdown => 0,
        }
    }

    /// Per-variant override of `nmhdr.hwndFrom`. The default is
    /// the host's main HWND (so plugins identify the host). A
    /// few notifications repurpose `hwndFrom` as a typed pointer
    /// (e.g. `NPPN_SHORTCUTREMAPPED` carries a `ShortcutKey*`
    /// in `hwndFrom` for add/remap, NULL for removal); those
    /// override here.
    fn hwnd_from(&self, default: Hwnd) -> Hwnd {
        match self {
            // Code++ has no add/remap path yet — every
            // SHORTCUTREMAPPED is a removal, so `hwndFrom` is
            // always NULL per the upstream removal contract.
            Self::ShortcutRemapped { .. } => core::ptr::null_mut(),
            // Numbers in the pointer's place, as upstream's header has
            // it. No plugin may read through either.
            Self::DocOrderChanged { index, .. } => *index as Hwnd,
            Self::GlobalModified { buffer_id } => *buffer_id as Hwnd,
            _ => default,
        }
    }
}

/// Synthesize an `SCNotification` for `notification` and deliver it to
/// every loaded plugin via `beNotified`. `npp_hwnd` is set as
/// `nmhdr.hwndFrom` so plugins can identify the host window.
///
/// Convenience over [`NotifyTargets::snapshot`] + [`NotifyTargets::deliver`]
/// for callers that hold no borrow a plugin could need to re-enter —
/// or that deliberately keep one (the Win32 shutdown sequence). Every
/// ordinary delivery path should take the snapshot under its borrow
/// and deliver after dropping it; see [`NotifyTargets`] for why.
pub fn notify_all(host: &PluginHost, notification: &Notification, npp_hwnd: Hwnd) {
    NotifyTargets::snapshot(host).deliver(notification, npp_hwnd);
}

/// The loaded plugins' `beNotified` entry points, snapshotted so a
/// notification can be delivered **after** the borrow that produced
/// the snapshot has been dropped.
///
/// A plugin's `beNotified` routinely calls back into `NPPM_*`: it reads
/// the closing buffer's path from `NPPN_FILEBEFORECLOSE`, queries the
/// host's version and config directory from `NPPN_READY`, refreshes its
/// own state from `NPPN_BUFFERACTIVATED`. Every one of those callbacks
/// needs the host's state, and it cannot have it while the code that is
/// delivering the notification still holds a borrow on that state — the
/// re-entrant call is declined, and the plugin reads a plausible-looking
/// 0 or -1. So the delivery loop must own no host borrow, and the only
/// thing it needs from the host is this list.
///
/// The function pointers stay valid for as long as their DLL is mapped,
/// and [`PluginHost`] never unloads a plugin before it is itself dropped
/// (`set_disabled` only marks; the one unload, on Windows, comes after the
/// message loop has ended: `unload_plugins_at_exit`). A snapshot
/// must therefore not outlive the `PluginHost` it was taken from; every
/// backend takes one and consumes it within a single UI-thread turn.
#[derive(Clone, Default)]
pub struct NotifyTargets {
    /// `(registry index, display label, beNotified)` per loaded plugin,
    /// in registry order — the same order [`PluginHost::iter`] walks.
    /// The index is marked as the calling plugin while its handler runs
    /// (see [`crate::caller`]).
    targets: Vec<(usize, String, crate::ffi::BeNotifiedFn)>,
}

impl NotifyTargets {
    /// Snapshot every loaded plugin's `beNotified` entry point.
    #[must_use]
    pub fn snapshot(host: &PluginHost) -> Self {
        let targets = host
            .iter()
            .enumerate()
            .filter_map(|(idx, p)| p.be_notified_fn().map(|f| (idx, p.display_label(), f)))
            .collect();
        Self { targets }
    }

    /// Targets that are `handlers` and no plugin's, numbered as registry
    /// indices from 0, so that a test in another crate can run code of its
    /// own where a plugin's `beNotified` runs. Each handler is called as a
    /// plugin's is, with a pointer to an `SCNotification` that is valid
    /// for the call.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    #[must_use]
    pub fn of_handlers(handlers: &[crate::ffi::BeNotifiedFn]) -> Self {
        let targets = handlers
            .iter()
            .enumerate()
            .map(|(idx, &handler)| (idx, format!("test handler {idx}"), handler))
            .collect();
        Self { targets }
    }

    /// Number of plugins a delivery will reach.
    #[must_use]
    pub fn len(&self) -> usize {
        self.targets.len()
    }

    /// True when no plugin is loaded, so a delivery calls nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }

    /// Synthesize an `SCNotification` for `notification` and deliver it
    /// to every snapshotted plugin. `npp_hwnd` is set as `nmhdr.hwndFrom`
    /// so plugins can identify the host window.
    ///
    /// Each plugin is handed a copy of its own, as Notepad++ hands each
    /// one, and a crash in one is caught and reported where Notepad++
    /// catches one ([`crate::guard`]): the others are still told.
    pub fn deliver(&self, notification: &Notification, npp_hwnd: Hwnd) {
        // Nothing of Scintilla's is passed on once the shutdown is
        // announced, as Notepad++ tells its plugins nothing after it.
        if matches!(notification, Notification::Shutdown) {
            crate::sci_relay::close();
        }
        let sci = SCNotification {
            nmhdr: crate::ffi::SciNotifyHeader {
                // Default `hwndFrom = npp_hwnd` lets plugins identify
                // the host. A few variants override this to carry a
                // typed pointer (NULL for the SHORTCUTREMAPPED
                // removal contract — see `Notification::hwnd_from`).
                hwnd_from: notification.hwnd_from(npp_hwnd),
                // `id_from` is `uintptr_t` upstream; we carry the buffer
                // id as `isize` and reinterpret the bits — plugins read
                // it back as a buffer id without sign concerns.
                id_from: notification.buffer_id() as usize,
                code: notification.code(),
            },
            ..SCNotification::default()
        };

        for (idx, label, be_notified) in &self.targets {
            let _span = tracing::trace_span!(
                "plugin_notify",
                plugin = ?label,
                code = notification.code(),
            )
            .entered();
            let _calling = crate::caller::CallingPlugin::enter(*idx);
            let mut copy = sci;
            // SAFETY: `be_notified` has the C ABI declared in
            // PluginInterface.h and its DLL is still mapped (see the
            // type docs); `copy` is a valid #[repr(C)] SCNotification
            // that stays live for the duration of the call (no thread
            // spawning, no async), and is the plugin's to write.
            unsafe { crate::guard::notify(*idx, *be_notified, &raw mut copy) };
        }
    }
}

// --- Inbound: NPPM_* dispatch ----------------------------------------

/// A buffer's full path name, as [`HostServices::buffer_path_name`]
/// answers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BufferPathName {
    /// The buffer's file.
    File(PathBuf),
    /// An untitled buffer's name: `new 1`, or what it was renamed to.
    /// Kept apart from [`Self::File`] so a separator in a name the user
    /// chose is part of the name rather than a directory.
    Untitled(String),
}

/// The answer to one of the `RUNCOMMAND_USER` path messages, from
/// [`NPPM_GETFULLCURRENTPATH`] to [`NPPM_GETEXTPART`], for a buffer
/// whose full path name is `name`. `None` for any other message.
#[must_use]
pub fn path_message_answer(msg: u32, name: &BufferPathName) -> Option<String> {
    let (full, dir, file) = match name {
        // A path that is not valid Unicode has no answer: a lossy one
        // would name another file, which a plugin would then act on.
        BufferPathName::File(path) => (
            path.to_str()?.to_string(),
            path.parent()
                .and_then(std::path::Path::to_str)
                .unwrap_or_default()
                .to_string(),
            path.file_name()
                .and_then(std::ffi::OsStr::to_str)
                .unwrap_or_default()
                .to_string(),
        ),
        BufferPathName::Untitled(name) => (name.clone(), String::new(), name.clone()),
    };
    let ext_at = extension_start(&file).unwrap_or(file.len());
    Some(match msg {
        NPPM_GETFULLCURRENTPATH => full,
        NPPM_GETCURRENTDIRECTORY => dir,
        NPPM_GETFILENAME => file,
        NPPM_GETNAMEPART => file[..ext_at].to_string(),
        NPPM_GETEXTPART => file[ext_at..].to_string(),
        _ => return None,
    })
}

/// The full path name of a buffer whose name is `name`, as
/// [`NPPM_GETFULLPATHFROMBUFFERID`] answers it and
/// [`NPPM_GETOPENFILENAMES`] writes it: the file, or an untitled
/// buffer's name, up to its first NUL, which only an untitled buffer's
/// name could hold, since the plugin's string ends there. `None` for a
/// path that is not valid Unicode.
fn full_path_answer(name: &BufferPathName) -> Option<String> {
    path_message_answer(NPPM_GETFULLCURRENTPATH, name)
        .map(|p| p.split('\0').next().unwrap_or_default().to_owned())
}

/// The view, position and id of the buffer [`NPPM_SWITCHTOFILE`] and
/// [`NPPM_RELOADFILE`] name: a buffer in a shown view whose full path
/// name, as [`NPPM_GETFULLPATHFROMBUFFERID`] answers it, equals `name`
/// regardless of ASCII case. That is Notepad++ 8.9.8.1's rule, measured
/// with a probe plugin: `ÖLFELD.TXT` names `Ölfeld.txt`, `ölfeld.txt` does
/// not, and no other spelling of a path matches, neither forward slashes,
/// a relative path, nor a space before or after. An untitled buffer is
/// matched by its name, `new 1`.
///
/// Only a shown view is searched, as Notepad++ searches only those, so a
/// hidden view's `new 1` is never matched.
///
/// **The buffer whose name is exactly `name` wins**, wherever it is; only
/// when none is does the first in tab order that matches regardless of
/// ASCII case answer, the main view's before the second's. That is the
/// rule `NPPM_SAVEFILE` follows (`Shell::plugin_save_request`). It matters
/// only for two shown buffers whose names differ in ASCII case alone:
/// Code++ can hold `a.txt` and `A.txt` on a case-sensitive file system,
/// where they are two files, and a plugin naming one exactly means that
/// one. Notepad++ cannot hold such a pair (read from its source), so the
/// rule changes nothing a plugin written for it can see.
fn buffer_named<S: HostServices + ?Sized>(services: &S, name: &str) -> Option<(i32, i32, isize)> {
    let shown = |view: &i32| services.current_doc_index(*view) >= 0;
    // Every shown buffer whose name matches regardless of ASCII case, in
    // tab order, the main view's first; each name is asked for once.
    let mut matches = Vec::new();
    for view in [MAIN_VIEW, SUB_VIEW].into_iter().filter(shown) {
        for (pos, id) in services.view_buffer_ids(view).into_iter().enumerate() {
            let Some(full) = services
                .buffer_path_name(id)
                .as_ref()
                .and_then(full_path_answer)
            else {
                continue;
            };
            if full.eq_ignore_ascii_case(name) {
                matches.push((view, pos, id, full == name));
            }
        }
    }
    let (view, pos, id, _) = matches
        .iter()
        .find(|m| m.3)
        .or_else(|| matches.first())
        .copied()?;
    Some((view, i32::try_from(pos).ok()?, id))
}

/// Where a file name's extension starts, by the Windows shell's rule
/// (`PathFindExtension`, measured through Notepad++): at the last dot,
/// unless a space follows it. A leading dot counts, so `.gitignore` is
/// all extension; `name.my ext` has none.
fn extension_start(file: &str) -> Option<usize> {
    let dot = file.rfind('.')?;
    (!file[dot..].contains(' ')).then_some(dot)
}

/// Side-effecting operations the dispatcher needs from the host. The
/// shell crate implements this trait against the live `Session`,
/// `ActiveBuffer`, and `EditorHandle`s.
///
/// Trait methods are split into *queries* (immutable `&self`) and
/// *commands* (mutating `&mut self`) so most of the dispatcher's
/// branches can take only a shared borrow — useful for the future
/// case where a `wnd_proc` handler wants to query state without giving
/// the dispatcher the right to mutate.
///
/// **Phase 3 stubs are explicit:** methods that return `0` / `L_TEXT`
/// / `false` in milestone 3 do so deliberately (no lexer or multi-tab
/// yet); milestones 4 and 5 fill them in. The trait shape is fixed by
/// the plugin-ABI freeze at end of Phase 3 — Phase 4 wires up
/// behaviour without changing signatures.
pub trait HostServices {
    /// HWND of view 0 (main) or 1 (second); NULL for any other, and for
    /// one the host has not made.
    fn scintilla_hwnd_for_view(&self, view: i32) -> Hwnd;
    /// Active buffer's id. Phase 3 single-tab returns a stable
    /// nonzero id; multi-tab returns the per-tab id.
    fn current_buffer_id(&self) -> isize;
    /// Path of the buffer with id `id`. None if the id is unknown.
    fn buffer_path(&self, id: isize) -> Option<PathBuf>;
    /// What Notepad++ calls the buffer's full path name: its file, or
    /// for an untitled buffer its tab's name. A tab whose file is still
    /// on its first load answers that file. None for an unknown id.
    /// Drives [`NPPM_GETFULLCURRENTPATH`] and its four siblings.
    fn buffer_path_name(&self, id: isize) -> Option<BufferPathName>;
    /// The text at the caret in the main view that `which` names, as
    /// [`codepp_editor::EditorHandle::cursor_text`] reads it: the view
    /// the plugin's own `SCI_*` messages reach. [`CursorText::Word`] and
    /// [`CursorText::FileName`] select the word when nothing is
    /// selected. Drives [`NPPM_GETCURRENTWORD`],
    /// [`NPPM_GETCURRENTLINESTR`] and [`NPPM_GETFILENAMEATCURSOR`].
    fn cursor_text(&mut self, which: CursorText) -> String;
    /// The caret's line and column in the main view, both from 0, as
    /// [`codepp_editor::EditorHandle::caret_line_column`] reads them.
    /// Drives [`NPPM_GETCURRENTLINE`] and [`NPPM_GETCURRENTCOLUMN`].
    fn caret_line_column(&self) -> (isize, isize);
    /// Lang-type for buffer `id`, as Notepad++ numbers it, or `-1`
    /// for an unknown id, Notepad++'s answer. A built-in language
    /// answers its own `LangType`, and a buffer in any User Defined
    /// Language answers [`L_USER`]: the ids Code++ gives its UDLs
    /// follow the order of a directory listing and never leave the
    /// process.
    fn buffer_lang_type(&self, id: isize) -> i32;
    /// Short language name for `lang` (`NPPM_GETLANGUAGENAME`). N++
    /// uses the same string the user sees in the Language menu —
    /// "C", "C++", "Rust", "Normal Text". `None` for langs whose
    /// name isn't known to the host (the dispatcher writes a zero-
    /// length wide string in that case so plugins observe "no
    /// name" rather than garbage). Never asked about [`L_USER`], whose
    /// name the dispatcher builds itself (see [`USER_LANG_NAME`]).
    fn language_name(&self, lang: i32) -> Option<&'static str>;
    /// Long language description (`NPPM_GETLANGUAGEDESC`). Same
    /// `None` semantics as [`Self::language_name`], and likewise never
    /// asked about [`L_USER`] (see [`USER_LANG_DESC`]).
    fn language_desc(&self, lang: i32) -> Option<&'static str>;
    /// The name of the User Defined Language the current buffer is in, or
    /// `None` when it is in none or its UDL's name is empty. The dispatcher
    /// adds it to [`L_USER`]'s name and description, Notepad++'s one way of
    /// naming a buffer's UDL.
    fn current_user_lang_name(&self) -> Option<String>;
    /// Per-install plugin config directory.
    fn plugins_config_dir(&self) -> PathBuf;
    /// HMENU for `which` (NPPPLUGINMENU or NPPMAINMENU). NULL means
    /// the menu isn't available yet (e.g. early in startup).
    fn menu_handle(&self, which: i32) -> Hwnd;

    fn set_status_bar(&mut self, section: usize, text: String);
    fn open_file(&mut self, path: PathBuf);
    /// Save the active buffer in place. Drives [`NPPM_SAVECURRENTFILE`],
    /// whose answer is this: `true` if the file was written, `false` if
    /// the save was refused or failed — an untitled buffer, a file still
    /// loading, a write error — so a plugin can tell a save that did not
    /// happen, as Notepad++'s header documents. It documents `FALSE` for
    /// a file that does not need saving too; Code++ writes that buffer and
    /// answers `true`.
    fn save_current_file(&mut self) -> bool;
    /// Run the menu command `cmd_id`, from [`NPPM_MENUCOMMAND`], for a
    /// host that hands that message to the dispatcher. Code++'s backends do
    /// not: a command runs plugin code, so each carries it out before the
    /// dispatch ([`plugin_command`]).
    fn menu_command(&mut self, cmd_id: i32);
    fn make_current_buffer_dirty(&mut self);
    /// Set buffer `id`'s language, from [`NPPM_SETBUFFERLANGTYPE`] and
    /// [`NPPM_SETCURRENTLANGTYPE`]. Returns `false`, changing nothing, for
    /// an unknown id, for a negative number, which names no language
    /// (Notepad++'s `NPPM_SETBUFFERLANGTYPE` refuses one too; its
    /// `NPPM_SETCURRENTLANGTYPE` ignores one and answers TRUE), and for a
    /// number in the host's own
    /// User Defined Language range, which no plugin is ever given (see
    /// [`Self::buffer_lang_type`]). [`L_USER`] names no particular UDL:
    /// it answers `true`, changing nothing, when the buffer is already in
    /// one, so a plugin that reads the language and writes it back changes
    /// nothing, and `false` otherwise. The dispatcher refuses `L_USER` for
    /// `NPPM_SETBUFFERLANGTYPE` before asking, as Notepad++ does. Any other
    /// number is set, whether or not the host knows it, and answers `true`
    /// whether or not it changed anything.
    fn set_buffer_lang_type(&mut self, id: isize, lang: i32) -> bool;
    /// Switch the current buffer to the `index`-th User Defined Language,
    /// in the order the host lists them: what [`NPPM_MENUCOMMAND`] asks
    /// for with [`IDM_LANG_USER`] `+ 1 + index`. Nothing happens when
    /// there is no such UDL; the message answers TRUE either way, as
    /// Notepad++'s does, so nothing is reported back.
    fn set_current_user_lang(&mut self, index: usize);
    fn set_menu_item_check(&mut self, cmd_id: i32, checked: bool);
    /// Activate the buffer at index `pos` in view `view`, [`MAIN_VIEW`] or
    /// [`SUB_VIEW`]. A view that is hidden cannot be switched to, so the
    /// position is taken in the view in front, as Notepad++ does.
    /// Returns whether a buffer was activated, which only the log reads:
    /// [`NPPM_ACTIVATEDOC`] answers TRUE either way, as Notepad++'s does. [`NPPM_SWITCHTOFILE`] activates
    /// the buffer it found by name through this too, and answers what it
    /// returns.
    fn activate_doc(&mut self, view: i32, pos: i32) -> bool;
    /// Open the Find in Files dialog (FIF tab), optionally pre-
    /// filling the directory and filter combobox text. Both args
    /// `None` means "open the dialog with whatever the controls
    /// already hold". Used by `NPPM_LAUNCHFINDINFILESDLG` so a
    /// plugin can drive a project-wide search.
    fn launch_find_in_files_dialog(&mut self, directory: Option<PathBuf>, filters: Option<String>);

    /// Buffer ids of the buffers in `view` ([`MAIN_VIEW`] or
    /// [`SUB_VIEW`]), in tab order: the positions
    /// [`NPPM_GETBUFFERIDFROMPOS`] takes. Every tab, an untitled one
    /// included, as Notepad++ counts its buffers. Drives
    /// [`NPPM_GETNBOPENFILES`] and [`NPPM_GETOPENFILENAMES`]. A hidden view
    /// holds one empty buffer of its own, as in Notepad++, which a host
    /// answers for like any other.
    fn view_buffer_ids(&self, view: i32) -> Vec<isize>;

    /// Index of the active tab in `view` ([`MAIN_VIEW`] or [`SUB_VIEW`])
    /// — same convention as [`Self::scintilla_hwnd_for_view`]. Returns
    /// `-1` when the view has no active tab, and for a hidden view, as
    /// Notepad++ does.
    fn current_doc_index(&self, view: i32) -> i32;

    /// Encoding (`UniMode`) of the buffer with id `id`. Return values
    /// match Notepad++'s `UniMode` enum: see [`UNI_8BIT`] /
    /// [`UNI_UTF8`] / [`UNI_UTF16BE`] / [`UNI_UTF16LE`] /
    /// [`UNI_COOKIE`] / [`UNI_7BIT`] / [`UNI_UTF16BE_NO_BOM`] /
    /// [`UNI_UTF16LE_NO_BOM`]. Returns `-1` when `id` is unknown so
    /// plugins can distinguish "unknown buffer" from "valid 8-bit
    /// buffer" (`UniMode` 0).
    fn buffer_encoding(&self, id: isize) -> i32;

    /// EOL format of the buffer with id `id`. Returns one of
    /// [`WIN_FORMAT`] / [`MAC_FORMAT`] / [`UNIX_FORMAT`], or `-1`
    /// when `id` is unknown. A buffer whose file ends its lines in
    /// more than one way (Code++'s internal `Eol::Mixed`, which N++
    /// does not have) answers the format of its first ending, as
    /// Notepad++ does: the ending Enter inserts there.
    fn buffer_format(&self, id: isize) -> i32;

    /// Reload the buffer identified by `id` from disk, blowing away
    /// any in-memory edits that have not been saved. Drives
    /// [`NPPM_RELOADBUFFERID`], and [`NPPM_RELOADFILE`] once the
    /// dispatcher has found the buffer its name names.
    ///
    /// `with_alert == true` means the plugin asked for the
    /// "reload and discard unsaved edits?" confirmation prompt to
    /// surface; `false` means a silent reload. The shell's
    /// implementation cannot run a modal from inside a synchronous
    /// plugin call, so on the alert path it queues the same
    /// reload prompt the file watcher uses and the backend presents
    /// it as soon as the dispatch returns — the reload then happens
    /// on the user's Yes, or not at all.
    ///
    /// Returns `true` if the reload was issued or the prompt was
    /// queued (the buffer id was known and had an associated
    /// path), `false` otherwise. Same "ok / unknown" shape as
    /// [`Self::set_buffer_lang_type`]. Never "reloaded": the loader
    /// reads the file, and a silent reload is waited for by the backend
    /// once this has returned.
    fn reload_buffer_id(&mut self, id: isize, with_alert: bool) -> bool;

    /// Set the save-time encoding of the buffer with id `id` from a
    /// [`UNI_8BIT`] / [`UNI_UTF8`] / [`UNI_UTF16BE`] / [`UNI_UTF16LE`]
    /// / [`UNI_COOKIE`] / [`UNI_UTF16BE_NO_BOM`] /
    /// [`UNI_UTF16LE_NO_BOM`] numeric. Mirrors the menu-driven
    /// `Shell::set_buffer_encoding` but works on any open buffer
    /// rather than just the active one — that's the contract
    /// `NPPM_SETBUFFERENCODING` plugins expect.
    ///
    /// [`UNI_7BIT`] is rejected (returns `false`): Code++'s detection
    /// pipeline never produces this value (pure ASCII is reported as
    /// `UNI_COOKIE`), and there is no exact-match `Encoding` variant
    /// for "ASCII". A plugin asking for it likely wants `UNI_COOKIE`
    /// (UTF-8 without BOM) which is the natural superset.
    ///
    /// Returns `false` for unknown buffer id, unknown `UniMode` value,
    /// or `UNI_7BIT` per the rule above.
    fn set_buffer_encoding(&mut self, id: isize, unimode: i32) -> bool;

    /// Set the EOL format of the buffer with id `id` from a
    /// [`WIN_FORMAT`] / [`MAC_FORMAT`] / [`UNIX_FORMAT`] numeric,
    /// and rewrite the buffer's existing line endings to match —
    /// the `SCI_CONVERTEOLS` Notepad++ issues on a format change,
    /// so "set the EOL then save" writes a file whose endings are
    /// uniform throughout. The host reaches a non-active buffer's
    /// document through its doc-pointer-swap hook
    /// (`UiPlatform::convert_doc_eols`), and refreshes the status
    /// bar when the addressed buffer is the active one.
    ///
    /// Returns `false` for unknown buffer id or unknown `EolType`.
    fn set_buffer_format(&mut self, id: isize, eoltype: i32) -> bool;

    /// Convert the active buffer of `view` (0 = primary,
    /// 1 = secondary) to UTF-8 (no BOM). The N++ contract for
    /// `NPPM_ENCODESCI`: switch the Scintilla view's bytes to
    /// UTF-8 and report the new encoding. Code++'s Scintilla view
    /// is *always* UTF-8 internally (we set `SC_CP_UTF8` at create
    /// time), so the byte representation needs no work — the only
    /// observable change is `tab.encoding` flipping to
    /// [`codepp_core::Encoding::Utf8`] (`UNI_COOKIE`), which is
    /// what the next save will produce.
    ///
    /// Returns the new encoding numeric ([`UNI_COOKIE`]) on
    /// success, or `-1` if the requested view has no active
    /// buffer. For a hidden view that is its own `new 1`, which no
    /// tab shows.
    fn encode_sci(&mut self, view: i32) -> i32;

    /// Inverse of [`Self::encode_sci`]: switch the active buffer
    /// of `view` to single-byte ANSI (the system codepage). N++
    /// uses `SCI_SETCODEPAGE(0)` here; in Code++ the equivalent is
    /// flipping `tab.encoding` to [`codepp_core::Encoding::Other`]
    /// with the system-codepage WHATWG label. The Scintilla view
    /// itself stays in UTF-8 mode — we don't unwind the
    /// `SC_CP_UTF8` setting because Code++'s internal model
    /// requires UTF-8 in the buffer; the on-disk encoding is what
    /// the user actually picks via the metadata.
    ///
    /// Returns the new encoding numeric ([`UNI_8BIT`]) on
    /// success, or `-1` if the view has no active buffer.
    fn decode_sci(&mut self, view: i32) -> i32;

    /// `true` if the tab strip is currently hidden, `false` if
    /// visible. Drives [`NPPM_ISTABBARHIDDEN`].
    fn is_tabbar_hidden(&self) -> bool;

    /// Toggle the tab strip's visibility. `hidden == true` hides
    /// it, `false` shows it. Returns the *previous* hidden state
    /// — that's the contract `NPPM_HIDETABBAR` plugins read to
    /// know whether they actually changed anything.
    ///
    /// Same-value calls are still routed to the UI so the editor
    /// view layout refreshes idempotently (a UI-only invariant
    /// guard). The previous-state return is the sole signal to
    /// the plugin.
    fn set_tabbar_hidden(&mut self, hidden: bool) -> bool;

    /// `true` if the toolbar is currently hidden, `false` if
    /// visible. Drives [`NPPM_ISTOOLBARHIDDEN`].
    fn is_toolbar_hidden(&self) -> bool;
    /// Toggle the toolbar's visibility. Same return contract as
    /// [`Self::set_tabbar_hidden`] — returns the *previous*
    /// hidden state. Drives [`NPPM_HIDETOOLBAR`].
    fn set_toolbar_hidden(&mut self, hidden: bool) -> bool;

    /// `true` if the main menu bar is currently hidden, `false`
    /// if visible. Drives [`NPPM_ISMENUHIDDEN`].
    fn is_menu_hidden(&self) -> bool;
    /// Toggle the main menu bar's visibility. `SetMenu(NULL)` to
    /// hide; `SetMenu(main_menu)` + `DrawMenuBar` to show. Same
    /// return contract — previous hidden state. Drives
    /// [`NPPM_HIDEMENU`].
    fn set_menu_hidden(&mut self, hidden: bool) -> bool;

    /// `true` if the status bar is currently hidden, `false` if
    /// visible. Drives [`NPPM_ISSTATUSBARHIDDEN`].
    fn is_statusbar_hidden(&self) -> bool;
    /// Toggle the status bar's visibility. Same return contract
    /// as the other chrome toggles. Drives
    /// [`NPPM_HIDESTATUSBAR`].
    fn set_statusbar_hidden(&mut self, hidden: bool) -> bool;

    /// Save every dirty titled tab to disk in one batch. Drives
    /// [`NPPM_SAVEALLFILES`]; matches `Shell::save_all`'s contract:
    /// untitled tabs are skipped (no on-disk path to save to);
    /// per-tab errors are logged but do not abort the batch. The
    /// dispatcher returns 1 unconditionally — N++'s ABI documents
    /// the return as "always TRUE" because the per-file failure
    /// mode is reported via the live error UI, not the message
    /// return.
    fn save_all_files(&mut self);

    /// The folder that holds `plugins` — drives
    /// [`NPPM_GETNPPDIRECTORY`]. In Notepad++ that is the installation's,
    /// and plugins ask for it to find their own files under
    /// `plugins\<name>`; in Code++ it is the configuration folder, not
    /// the executable's. `None` when it can't be resolved; the dispatcher
    /// then reports failure to the plugin rather than handing back a
    /// guessed path.
    fn program_dir(&self) -> Option<PathBuf>;

    /// Full path of the running executable — drives
    /// [`NPPM_GETNPPFULLFILEPATH`]. Same `None` semantics as
    /// [`Self::program_dir`].
    fn program_path(&self) -> Option<PathBuf>;

    /// Notepad++'s `winVer` enum value for the current OS. Drives
    /// [`NPPM_GETWINDOWSVERSION`]. The dispatcher trusts the impl to
    /// stay within the canonical N++ enum (… `WV_WIN10 = 16`,
    /// `WV_WIN11 = 17`, …) so plugins gating on `>= WV_WIN10`
    /// behave the same as in N++.
    fn windows_version(&self) -> i32;

    /// Tab-strip position of the buffer with id `id`, in `view` if it is
    /// there and in the other view otherwise. Returns
    /// `Some((view, idx))` when the buffer exists, `None`
    /// otherwise. Drives [`NPPM_GETPOSFROMBUFFERID`]; the
    /// dispatcher is responsible for the `(idx | view_bit)`
    /// encoding the N++ ABI documents.
    fn buffer_position(&self, id: isize, view: i32) -> Option<(i32, i32)>;

    /// Buffer id of the buffer at index `pos` in `view`, as
    /// [`Self::view_buffer_ids`] lists them. Returns 0 for an
    /// out-of-range index or an unknown view. Drives
    /// [`NPPM_GETBUFFERIDFROMPOS`].
    fn buffer_id_at(&self, view: i32, pos: i32) -> isize;

    /// Save the active buffer to `path`. `as_copy == true` writes a
    /// copy without re-pointing the active tab (the in-memory
    /// buffer continues to track its original on-disk path);
    /// `as_copy == false` is a rename — the tab moves to the new
    /// path and subsequent saves write there. Drives
    /// [`NPPM_SAVECURRENTFILEAS`]. Returns `true` on a successful
    /// write, `false` on any I/O / encoding failure or when there
    /// is no active buffer.
    fn save_current_as(&mut self, path: PathBuf, as_copy: bool) -> bool;

    /// Open every file of the Notepad++ session file at `path`, each in
    /// the view it is listed in, as File → Load Session does. Drives
    /// [`NPPM_LOADSESSION`]. Returns `true` on a successful parse
    /// (even for an empty session — that's "load nothing"),
    /// `false` on I/O / parse failure.
    fn load_session(&mut self, path: PathBuf) -> bool;

    /// Write the files open in each view to a Notepad++ session file at
    /// `path`. Untitled tabs are excluded: they have no path to record.
    /// Drives [`NPPM_SAVECURRENTSESSION`].
    /// Returns `true` on a successful write, `false` on I/O
    /// failure.
    fn save_current_session(&mut self, path: PathBuf) -> bool;

    /// Write a Notepad++ session file at `path` containing the supplied
    /// `files`. Used by [`NPPM_SAVESESSION`], where the plugin
    /// supplies the file list rather than the host's current state.
    /// Returns `true` on success, `false` on I/O failure.
    fn save_session_with_files(&self, path: PathBuf, files: Vec<PathBuf>) -> bool;

    /// Read the Notepad++ session file at `path` and return its files, the
    /// main view's before the second's, one in both views twice. `None`
    /// when the file can't be read or is no session. Drives both
    /// [`NPPM_GETNBSESSIONFILES`] (count returned) and
    /// [`NPPM_GETSESSIONFILES`] (paths written into the plugin's
    /// TCHAR** array).
    fn read_session_file_paths(&self, path: PathBuf) -> Option<Vec<PathBuf>>;

    /// `true` when the host supports `NPPM_ALLOCATECMDID` /
    /// `NPPM_ALLOCATEMARKER` (the plugin-driven id reservation
    /// messages). Drives [`NPPM_ALLOCATESUPPORTED`] — plugins use
    /// this to gate `if (NPPM_ALLOCATESUPPORTED) { … }`. Code++
    /// returns `false` until those messages land in v3.
    fn alloc_supported(&self) -> bool;

    /// Reserve `count` consecutive plugin-command IDs. Drives
    /// [`NPPM_ALLOCATECMDID`]. Returns the starting id on success
    /// (the plugin then uses ids `start..start+count`), `None` on
    /// pool exhaustion or malformed `count` (≤ 0). Allocations
    /// are durable for the host's lifetime; the upstream contract
    /// does not define a deallocate path.
    fn allocate_cmd_id(&mut self, count: i32) -> Option<i32>;

    /// Reserve `count` consecutive Scintilla marker numbers.
    /// Drives [`NPPM_ALLOCATEMARKER`]. Same shape as
    /// [`Self::allocate_cmd_id`]; the marker pool is much
    /// smaller (markers 25..=31 — seven total) so even modest
    /// plugins can exhaust it.
    fn allocate_marker(&mut self, count: i32) -> Option<i32>;

    /// Reserve `count` consecutive Scintilla indicator numbers. Drives
    /// [`NPPM_ALLOCATEINDICATOR`]. Same shape as [`Self::allocate_marker`].
    fn allocate_indicator(&mut self, count: i32) -> Option<i32>;

    /// The colour, 0 to 4, of the tab at `index` in `view`, or -1 for a
    /// tab with none and for no such tab. An `index` of -1 is the tab in
    /// front, and a `view` that is neither [`MAIN_VIEW`] nor [`SUB_VIEW`]
    /// the view in front. Drives [`NPPM_GETTABCOLORID`].
    fn tab_color_id(&self, view: i32, index: i32) -> i32;

    /// Name the untitled buffer `id` (0 and -1: the current one) `name`,
    /// if Notepad++ would. `false` when nothing was renamed. Drives
    /// [`NPPM_SETUNTITLEDNAME`].
    fn set_untitled_name(&mut self, id: isize, name: &str) -> bool;

    /// The arguments the host was started with, on one line, without the
    /// program's name. Drives [`NPPM_GETCURRENTCMDLINE`].
    fn command_line(&self) -> std::ffi::OsString;

    /// `true` when plugins installed under `%APPDATA%\Code++\plugins`
    /// (per-user, no admin rights) are honoured. Drives
    /// [`NPPM_GETAPPDATAPLUGINSALLOWED`]. Code++ always loads from
    /// the per-user dir, so this is unconditionally `true`.
    fn appdata_plugins_allowed(&self) -> bool;

    /// The view in front, [`MAIN_VIEW`] or [`SUB_VIEW`]. Drives
    /// [`NPPM_GETCURRENTVIEW`], and is the view [`NPPM_ACTIVATEDOC`]
    /// takes a wParam that names neither in.
    fn current_view(&self) -> i32;

    /// Per-user plugins directory (the parent of every plugin
    /// subdirectory). Drives [`NPPM_GETPLUGINHOMEPATH`]. `None`
    /// in sandboxed runners with no resolvable config dir, in
    /// which case the dispatcher reports failure.
    fn plugin_home_dir(&self) -> Option<PathBuf>;

    /// Cloud-sync settings directory if the user has opted in.
    /// Drives [`NPPM_GETSETTINGSCLOUDPATH`]. Code++ does not
    /// implement settings cloud-sync, so this is `None` and the
    /// dispatcher answers an empty directory: length 0, and an empty
    /// wide string written.
    fn settings_cloud_dir(&self) -> Option<PathBuf>;

    /// The directory the host keeps its own settings in. Drives
    /// [`NPPM_GETNPPSETTINGSDIRPATH`]. `None` when it cannot be
    /// resolved, which the dispatcher answers with 0.
    fn settings_dir(&self) -> Option<PathBuf>;

    /// Scintilla marker number reserved for bookmarks. Drives
    /// [`NPPM_GETBOOKMARKID`]. Code++ uses N++'s convention of
    /// marker 24 so plugins that install a bookmark via
    /// `SCI_MARKERADD(line, NPPM_GETBOOKMARKID())` work the same
    /// way they would in N++. Note: Code++'s UI does not yet
    /// surface bookmarks as user-visible markers — that's a Phase
    /// 4 polish item — so the marker is set on the buffer but
    /// won't be styled.
    fn bookmark_marker_id(&self) -> i32;

    /// Active editor's zoom level in points (Scintilla
    /// `SCI_GETZOOM`). Drives [`CODEPPM_GETZOOMLEVEL`]. Range is
    /// approximately `[-10, 20]` (Scintilla's documented bounds).
    fn editor_zoom_level(&self) -> i32;

    /// Relay an inter-plugin message (`NPPM_MSGTOPLUGIN`) to the loaded
    /// plugin whose file name is exactly `target_module` (`NppExec.dll`,
    /// its case included), as Notepad++ relays it: the target's
    /// `messageProc(NPPM_MSGTOPLUGIN, wparam, lparam)`, with the two
    /// arguments the sender passed, the name and its `CommunicationInfo`.
    /// `true` when there was such a plugin, whatever its `messageProc`
    /// answered; `false` when there was none.
    ///
    /// The host reads nothing through `lparam`: the target reads the
    /// struct, which the sender keeps live for its `SendMessage`.
    fn forward_plugin_message(&mut self, target_module: &str, wparam: usize, lparam: isize)
        -> bool;

    /// Default foreground colour of the active editor. Drives
    /// [`NPPM_GETEDITORDEFAULTFOREGROUNDCOLOR`]. Returns Win32
    /// `COLORREF` (`0x00BBGGRR`) — Scintilla and Win32 share the
    /// layout, so the value passes through verbatim.
    fn editor_default_fg_color(&self) -> i32;

    /// Default background colour of the active editor. Drives
    /// [`NPPM_GETEDITORDEFAULTBACKGROUNDCOLOR`]. Same `COLORREF`
    /// layout as [`Self::editor_default_fg_color`].
    fn editor_default_bg_color(&self) -> i32;

    /// Toggle Scintilla's font-rendering quality between
    /// LCD-optimised (`smooth == true`, the modern Win32
    /// default) and non-antialiased (`smooth == false`). Drives
    /// [`NPPM_SETSMOOTHFONT`]. Returns the *previous* state — same
    /// "did I change anything?" contract as the chrome toggles.
    fn set_smooth_font(&mut self, smooth: bool) -> bool;

    /// Toggle the `WS_EX_CLIENTEDGE` extended style on the
    /// Scintilla view's HWND. Drives [`NPPM_SETEDITORBORDEREDGE`].
    /// Returns the previous state.
    fn set_editor_border_edge(&mut self, enable: bool) -> bool;

    /// Save the buffer matching `path` to disk. Drives
    /// [`NPPM_SAVEFILE`]. Returns `true` on a successful write,
    /// `false` if the path does not match any open tab or the
    /// write itself failed. A host that hands the message to the
    /// dispatcher saves only the active tab through this. Every backend
    /// makes the save itself instead ([`plugin_save`]), wherever the
    /// buffer is in the tab order.
    fn save_file(&mut self, path: PathBuf) -> bool;

    /// `true` when the doc-switcher panel is currently shown.
    /// Code++ does not yet implement a doc-switcher, so this is
    /// permanently `false`. Drives [`NPPM_ISDOCSWITCHERSHOWN`].
    fn is_doc_switcher_shown(&self) -> bool;

    /// Show / hide the doc-switcher panel. Drives
    /// [`NPPM_SHOWDOCSWITCHER`], which answers TRUE whatever this
    /// returns. Code++ has no such panel: a no-op, returning `false`.
    fn set_doc_switcher_shown(&mut self, shown: bool) -> bool;

    /// Hide a column of the doc-switcher, 0 its extension column and 1
    /// its path column. Drives [`NPPM_DOCSWITCHERDISABLECOLUMN`] and
    /// [`NPPM_DOCLISTDISABLEPATHCOLUMN`]. Code++'s no-op equivalent —
    /// there's no listview to mutate.
    fn doc_switcher_disable_column(&mut self, column_idx: i32, disable: bool);

    /// Current line-number margin width mode (`DYNAMIC` or
    /// `CONSTANT`). Drives [`NPPM_GETLINENUMBERWIDTHMODE`].
    /// Code++ uses `LINENUMWIDTH_DYNAMIC` everywhere right now.
    fn line_number_width_mode(&self) -> i32;

    /// Set the line-number margin width mode. Drives
    /// [`NPPM_SETLINENUMBERWIDTHMODE`]. Code++ accepts
    /// `LINENUMWIDTH_DYNAMIC` and records `LINENUMWIDTH_CONSTANT`
    /// without rejecting (UI-side mode flip is a Phase 4 polish
    /// item). Returns `false` for unknown values.
    fn set_line_number_width_mode(&mut self, mode: i32) -> bool;

    /// Number of User Defined Languages the host has loaded. Drives
    /// [`NPPM_GETNBUSERLANG`].
    fn user_lang_count(&self) -> i32;

    /// The keyboard shortcut of a plugin's command. Drives
    /// [`NPPM_GETSHORTCUTBYCMDID`]. Returns the matching
    /// `ShortcutKey` (Ctrl/Alt/Shift bits + virtual key) when the
    /// command has one; `None` when it has none, or no loaded plugin
    /// published it.
    ///
    /// The dispatcher asks only for a plugin command id
    /// ([`is_plugin_cmd_id`]), and refuses any other itself: Notepad++
    /// answers this message for plugin commands only, and an id below
    /// the plugin ranges is one of Code++'s own commands.
    fn shortcut_for_cmd_id(&self, cmd_id: i32) -> Option<crate::ffi::ShortcutKey>;

    /// Remove the keyboard shortcut of a plugin's command. Drives
    /// [`NPPM_REMOVESHORTCUTBYCMDID`]. Returns `true` if the command
    /// had one and it no longer fires; `false` if it had none, in
    /// which case nothing changes.
    ///
    /// The dispatcher passes only a plugin command id
    /// ([`is_plugin_cmd_id`]), as Notepad++ does, so a plugin cannot
    /// strip one of Code++'s own shortcuts. The shell's implementation
    /// drops the command's entry from the plugin shortcut cache, which
    /// every backend fires from, and on Win32 the accelerator too.
    fn remove_shortcut_for_cmd_id(&mut self, cmd_id: i32) -> bool;

    /// Show the tab-bar context menu for the active tab. Drives
    /// [`NPPM_TRIGGERTABBARCONTEXTMENU`]. Code++ does not yet
    /// ship a tab-bar context menu (a Phase 4 polish item — N++
    /// surfaces Close / Close Others / Move-to-other-view /
    /// Rename / Delete-from-disk on right-click); for now this
    /// is a no-op returning `false`. Plugins that gate on the
    /// return value already see the right "menu didn't open"
    /// answer.
    fn trigger_tab_context_menu(&mut self, view: i32, tab_idx: i32) -> bool;

    /// Register or unregister a plugin-owned modeless-dialog
    /// HWND with the host's message pump. Drives
    /// [`NPPM_MODELESSDIALOG`]. `register == true` adds the
    /// HWND so each pump iteration calls `IsDialogMessageW`
    /// against it (so Tab / Enter / Esc / mnemonic handling
    /// works inside the dialog); `register == false` removes
    /// it. The plugin owns the dialog's lifetime; the host
    /// MUST be told to unregister BEFORE the plugin destroys
    /// the HWND, otherwise the pump will pass a freed handle
    /// to `IsDialogMessageW`. Returns `true` on success.
    ///
    /// On macOS the handle is an `NSWindow*` and registering changes
    /// nothing — AppKit moves focus within a window itself, and plugin
    /// shortcuts fire only in the main window — so the host checks the
    /// handle and answers it, as Notepad++ does. On GTK it is a
    /// `GtkWindow*`, checked the same way; nothing is routed there
    /// either, but registering makes the dialog transient for the main
    /// window when it has no transient parent of its own.
    fn register_modeless_dialog(&mut self, dlg: crate::ffi::Hwnd, register: bool) -> bool;

    /// Create a fresh Scintilla control as a child of the
    /// plugin-supplied `parent` HWND. Drives
    /// [`NPPM_CREATESCINTILLAHANDLE`]. Returns the new HWND on
    /// success, NULL on failure (dead parent HWND,
    /// `CreateWindowExW` failure, …).
    ///
    /// **A null `parent` means the host's own window**, as a NULL
    /// lParam does in Notepad++, and an implementation takes it
    /// exactly as it takes the npp handle for a parent: on Win32 the
    /// control is a hidden child of the main window, and on macOS and
    /// GTK, where the npp handle is no window, it is in no window or
    /// container. The dispatcher hands null through and never a
    /// negative value.
    ///
    /// The plugin owns the new control's lifetime; it MUST
    /// `DestroyWindow` the HWND before its parent goes away.
    /// (Win32 will destroy children when the parent dies, but
    /// plugins typically host the new Scintilla in a dialog
    /// they create separately and they're responsible for
    /// destroying both in tandem.)
    ///
    /// The new control is initialised with `SCI_SETCODEPAGE
    /// = SC_CP_UTF8` so it matches the host's UTF-8-internal
    /// invariant. Plugins are free to override that and any
    /// other Scintilla setting via direct `SendMessage` calls
    /// (or via `SCI_GETDIRECTFUNCTION` / `SCI_GETDIRECTPOINTER`
    /// for the hot-path direct-call API).
    ///
    /// On macOS `parent` is an `NSView*`: the new view goes into it,
    /// hidden and zero-sized, for the plugin to size and show. On GTK
    /// it is a `GtkContainer*`, and the new widget goes in hidden
    /// through the container's own `add`. The npp handle as `parent`
    /// makes one in no window or container. Either way the host keeps
    /// a reference to it for the rest of the process, as Notepad++
    /// keeps the Scintillas it makes for plugins, and its
    /// notifications go to the plugin's `messageProc`. On GTK the
    /// widget is still the plugin's to destroy, after which the host
    /// routes nothing to it.
    fn create_plugin_scintilla(&mut self, parent: crate::ffi::Hwnd) -> crate::ffi::Hwnd;

    /// Register a plugin's HWND as a dockable dialog. Drives
    /// [`NPPM_DMMREGASDCKDLG`]. The host restyles
    /// `params.h_client` as a child window and adopts it as the
    /// content of a dock panel captioned `params.name`, whose
    /// first position comes from the `DWS_DF_CONT_*` nibble of
    /// `params.u_mask` — a *container* on that side, as upstream
    /// means it, so two panels asking for the same one become two
    /// tabs of one group. The host then shows the panel, as
    /// Notepad++ does, unless the plugin is loading
    /// ([`crate::plugins_are_loading`]).
    ///
    /// The plugin keeps ownership of `h_client`: the host hides
    /// the panel rather than destroying anything. A plugin that
    /// destroys it, or takes it out of the host's containers, ends
    /// the registration (`Docking.h` states the contract for each
    /// platform).
    /// `DockDialogParams` carries owned host-side copies of the
    /// plugin's wide-char fields, so nothing the *initial*
    /// registration needs outlives this call — but
    /// [`DockDialogParams::tb_data`] is retained for the later
    /// `NPPM_DMMUPDATEDISPINFO` re-read, and that pointer does
    /// carry a lifetime contract on the plugin. See its field
    /// doc.
    ///
    /// `params.h_icon_tab` is drawn on the panel's tab when
    /// `params.u_mask` carries `DWS_ICONTAB`. `params.rc_float` is
    /// snapshotted but not acted on: the host decides a float's
    /// rectangle itself.
    ///
    /// Returns `true` on success, `false` for a dead `h_client`,
    /// one belonging to another process or to the host itself, a
    /// second panel under an identity one already holds, or the
    /// per-session registration cap. The dispatcher rejects a null
    /// `h_client` before reaching the trait.
    ///
    /// On Windows, registering again a window whose registration
    /// stands is no duplicate: it refreshes that registration from
    /// the `tTbData` given now and answers `true`, as Notepad++
    /// answers TRUE for it (DESIGN.md §7.4).
    fn register_dock_dialog(&mut self, params: DockDialogParams) -> bool;

    /// Show the panel whose content is `h_client`, bringing it to
    /// the front of its group if it is behind another tab. Drives
    /// [`NPPM_DMMSHOW`]. The `h_client` must already have been
    /// registered via `NPPM_DMMREGASDCKDLG`; calls against an
    /// unregistered HWND return `false`.
    ///
    /// The answer does not reach the plugin, here or for the two
    /// methods below: each message answers `1` whatever the handle,
    /// as Notepad++'s does, and the dispatcher only logs a `false`.
    fn show_dock_dialog(&mut self, h_client: crate::ffi::Hwnd) -> bool;

    /// Hide the panel whose content is `h_client`. Drives
    /// [`NPPM_DMMHIDE`]. The registration survives, and so does
    /// the panel's position — a subsequent `NPPM_DMMSHOW` reopens
    /// it where it was. Returns `false` for an unregistered HWND,
    /// which the plugin does not see: it is answered `1` either way.
    fn hide_dock_dialog(&mut self, h_client: crate::ffi::Hwnd) -> bool;

    /// Update the panel's display info from the plugin's current
    /// `tTbData`. Drives
    /// [`NPPM_DMMUPDATEDISPINFO`]. The plugin must keep the
    /// `tTbData` it last registered `h_client` with alive
    /// (re-pointing the `psz_name` / `psz_add_info` buffers without
    /// re-registering is allowed, but the host re-reads them on this
    /// call and caches owned copies). Returns `true` on success,
    /// `false` for unregistered HWND, which the plugin does not see:
    /// it is answered `1` either way.
    fn update_dock_disp_info(&mut self, h_client: crate::ffi::Hwnd) -> bool;

    /// Bring the dock panel named `name` to the front of whatever
    /// container it shares. Drives [`NPPM_DMMVIEWOTHERTAB`].
    ///
    /// "Tab" is the docking manager's sense of the word: panels
    /// dropped onto one another share a container and are switched
    /// between by a tab bar, exactly as the host's own Folder as
    /// Workspace and Document Map are. A panel that is in a container
    /// by itself is already frontmost, so the call succeeds and
    /// changes nothing.
    ///
    /// Returns `true` if a panel by that name exists and is now
    /// showing; `false` if no registered panel has that name. The
    /// answer does not reach the plugin: the message answers `1`
    /// either way, as Notepad++'s does, and the dispatcher only logs
    /// a `false`.
    fn view_other_dock_tab(&mut self, name: &str) -> bool {
        let _ = name;
        false
    }

    /// Look up a registered plugin dock dialog's `h_client` by the
    /// module that registered it and, when `window_name` is given, by
    /// its window name too. Drives [`NPPM_DMMGETPLUGINHWNDBYNAME`].
    ///
    /// `module_name` is `tTbData.pszModuleName` as the panel registered
    /// it — the plugin's file name, extension included — and is always
    /// given. `window_name` is its `pszName`; `None` asks for whichever
    /// of the module's panels is found first. An implementation walks
    /// its registrations in the order they were made, matches each with
    /// [`crate::docking::answers_hwnd_lookup`], and answers the first
    /// match; NULL if none does.
    fn dock_hwnd_by_module(&self, module_name: &str, window_name: Option<&str>)
        -> crate::ffi::Hwnd;

    /// Add a plugin-supplied icon to the host toolbar bound to the
    /// given `cmd_id`. Drives [`NPPM_ADDTOOLBARICON`]. The dispatcher
    /// passes only a plugin command id ([`is_plugin_cmd_id`]): a button
    /// sends its id as a command when clicked, and any other id would
    /// run one of Code++'s commands or nothing. On Win32 the icon is
    /// added to the toolbar's HIMAGELIST via `ImageList_ReplaceIcon`
    /// and a new `TBBUTTON` is appended to the toolbar with
    /// `idCommand = cmd_id` so a click on the new button posts
    /// `WM_COMMAND` with the plugin's id — the same path Code++'s
    /// built-in toolbar buttons use.
    ///
    /// `hicon` is the plugin's `HICON` (Win32 32-bpp icon, the
    /// modern half of the upstream `toolbarIcons` struct). The
    /// legacy `hToolbarBmp` field is logged-and-ignored; modern
    /// plugins ship the HICON. A null `hicon` returns `false`.
    /// Plugin owns the HICON lifetime; Code++ does not destroy
    /// it (the `ImageList_ReplaceIcon` call internally copies
    /// the bits, so the plugin's handle can be freed
    /// immediately after the call returns).
    ///
    /// Returns `true` on success; `false` for null `hicon`,
    /// imagelist-add failure, or `TB_ADDBUTTONS` failure.
    ///
    /// On macOS `hicon` is an `NSImage*`, which the host retains, and
    /// on GTK a `GdkPixbuf*`, which it draws a copy of; there the
    /// button is added only for a command a loaded plugin published.
    ///
    /// `dark_hicon` is the image for the dark scheme, from
    /// [`NPPM_ADDTOOLBARICON_FORDARKMODE`], or null for none, which
    /// means `hicon` in both schemes; [`NPPM_ADDTOOLBARICON`] always
    /// passes null. A host that draws a dark scheme checks it as it
    /// checks `hicon`, and refuses the whole request if it fails.
    fn add_toolbar_icon(
        &mut self,
        cmd_id: i32,
        hicon: crate::ffi::Hwnd,
        dark_hicon: crate::ffi::Hwnd,
    ) -> bool;

    /// Whether the editor is drawn in its dark scheme. Drives
    /// [`NPPM_ISDARKMODEENABLED`]. The shell answers from the scheme a
    /// backend detected: GTK follows its theme, and Win32 and Cocoa
    /// report the light scheme until they can draw a dark one (DESIGN.md
    /// §7.4, the dark-mode entry).
    fn is_dark_mode_enabled(&self) -> bool;

    /// Write the dark colours into `out`, and return whether it did.
    /// Drives [`NPPM_GETDARKMODECOLORS`]. The shell writes the colours
    /// the backend draws with while the scheme is dark, and Code++'s own
    /// dark colours otherwise, so it answers `true` in either scheme, as
    /// Notepad++ does (read in its source, not measured). The dispatcher
    /// has checked `out`'s size and pointer before this is called.
    fn dark_mode_colors(&self, out: &mut crate::ffi::NppDarkModeColors) -> bool;

    /// Code++ extension for [`CODEPPM_SETCLIPBOARD`].
    /// Place one or more abstract clipboard formats on the system
    /// clipboard in a single operation. Each entry is `(format, bytes)`
    /// where `format` is a `CLIP_FORMAT_*` constant and the backend maps
    /// it to a native clipboard type. Runs inline on the UI thread — no
    /// nested dialog pump — so it returns synchronously. Returns `true`
    /// if the clipboard now holds the payload, `false` on failure or an
    /// empty set.
    fn set_clipboard(&mut self, payloads: &[(u32, Vec<u8>)]) -> bool;

    /// Code++ extension for [`CODEPPM_EXPORTSAVEDIALOG`].
    /// Queue a *deferred* native Save-As dialog: the host shows it after
    /// the dispatch returns (an inline modal would re-enter the message
    /// pump while the host borrow is live, aliasing `WindowState`), then
    /// writes `data` to the chosen path and reports the result on the
    /// status bar. `kind` is an `EXPORT_KIND_*` constant selecting the
    /// dialog filter + default extension; `suggested_name` pre-fills the
    /// file name. Fire-and-forget — the plugin gets no path back.
    fn queue_export_save(&mut self, data: Vec<u8>, suggested_name: String, kind: u32);
}

/// Dispatch an inbound NPPM_* message. Returns `Some(lresult)` if the
/// message is in the NPPM_* numeric range, or `None` if it should
/// fall through to the host's default `wnd_proc`.
///
/// Unknown messages **inside** the NPPM_* range return `Some(0)` and
/// log a `tracing::warn!`. That's the documented contract: plugins
/// compiled against a future header version always *link*, and
/// missing coverage surfaces at runtime via the log.
///
/// # Safety
///
/// Several NPPM_* messages carry an out-pointer in `lparam` (e.g.
/// `NPPM_GETPLUGINSCONFIGDIR` writes a wide string). The dispatcher
/// trusts the plugin's pointer to be non-null and to point at a
/// buffer of the size the message's contract gives it: the capacity
/// the plugin states, the probe's answer plus one, or
/// [`MAX_PATH_TCHARS`] units where the message carries no size. A
/// buggy plugin that passes a smaller buffer or NULL invokes UB on its
/// own behalf — same as Notepad++.
///
/// The function intentionally has many lines: it's the single
/// dispatch chokepoint for the entire NPPM message family
/// (~80 messages today), and splitting it into per-message
/// helpers would only shuffle the call structure without
/// improving readability — every arm is already one branch of
/// the central match. Clippy's `too_many_lines` lint is
/// suppressed here on that basis.
#[allow(clippy::too_many_lines)]
pub unsafe fn dispatch_nppm<S: HostServices>(
    services: &mut S,
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> Option<isize> {
    // Stay inside the two ranges N++ owns: NPPMSG_RANGE for the
    // mainline NPPM_* family (NPPMSG..NPPMSG+200) and the
    // RUNCOMMAND_USER family (WM_USER+3000..+3100) for the handful of
    // host-environment queries — `NPPM_GETNPPDIRECTORY`,
    // `NPPM_GETNPPFULLFILEPATH`. Out-of-range falls back to the
    // default wnd_proc so non-plugin WM_USER+N messages from the
    // host's own UI continue to dispatch normally.
    let in_nppm = (NPPMSG..NPPMSG + NPPMSG_RANGE).contains(&msg);
    let in_runcmd = (RUNCOMMAND_USER..RUNCOMMAND_USER + RUNCOMMAND_RANGE).contains(&msg);
    // Code++'s own extension band (`WM_USER+5000..`), clear of both N++
    // ranges — the two host-service messages `cppexport` uses. Additive,
    // never collides with a real Notepad++ message. See [`crate::codepp_ext`].
    let in_codepp = (CODEPPMSG..CODEPPMSG + CODEPPMSG_RANGE).contains(&msg);
    if !in_nppm && !in_runcmd && !in_codepp {
        return None;
    }
    // The last NPPM_GETFULLPATHFROMBUFFERID probe on this thread holds
    // for this message only. The next message finds the probe this one
    // leaves when it ends, which is none unless this one is a probe, so a
    // probe sent from plugin code this message runs (a moved plugin
    // window's procedure, say) does not outlive it.
    let full_path_probe = FULL_PATH_PROBE.take();
    let mut next_probe = NextProbe(None);

    Some(match msg {
        NPPM_GETCURRENTSCINTILLA => {
            // lParam is `int*` OUT: the view in front, `MAIN_VIEW` or
            // `SUB_VIEW`. Answers TRUE, and FALSE for a NULL pointer,
            // writing nothing, as Notepad++ does (read from its source).
            // Until Phase 5 Code++ answered 0 either way. The handle is
            // `NppData`'s of that view, which the plugin got in `setInfo`;
            // the LRESULT is **not** it.
            if lparam > 0 {
                // SAFETY: plugin promises lparam is a valid `int*` it
                // owns and that lives for the duration of this call.
                // Use `write_unaligned` because a malicious or buggy
                // plugin can pass an unaligned pointer; an aligned
                // `*mut i32` store would be UB (silent corruption on
                // x86, hardware fault on ARM64 Windows).
                unsafe {
                    core::ptr::write_unaligned(lparam as *mut i32, services.current_view());
                }
            }
            isize::from(lparam > 0)
        }

        NPPM_GETCURRENTLANGTYPE => {
            // lParam is `LangType*` OUT. Notepad++ answers FALSE, and
            // writes nothing, when it is NULL. With no current buffer,
            // which Notepad++ never lacks, the language is -1: FALSE then,
            // with L_TEXT written, so a plugin that does not check the
            // answer reads a language that exists rather than an index
            // below its tables.
            if lparam == 0 {
                0
            } else {
                let id = services.current_buffer_id();
                let lang = services.buffer_lang_type(id);
                let known = lang >= 0;
                // SAFETY: plugin promises lparam is a valid LangType*
                // (sizeof == int) it owns. write_unaligned for the
                // same reason as NPPM_GETCURRENTSCINTILLA above.
                unsafe {
                    core::ptr::write_unaligned(lparam as *mut i32, if known { lang } else { 0 });
                }
                isize::from(known)
            }
        }

        NPPM_SETCURRENTLANGTYPE => {
            let lang = lparam as i32;
            let id = services.current_buffer_id();
            isize::from(services.set_buffer_lang_type(id, lang))
        }

        NPPM_GETNBOPENFILES => {
            // lparam: the selector, `ALL_OPEN_FILES`, `PRIMARY_VIEW` or
            // `SECOND_VIEW`; wparam is not used. Returns the number of
            // buffers in the views it names, an untitled one included,
            // and a hidden view's own buffer, and 0 for any
            // other selector, as Notepad++ does (measured against
            // 8.9.8.1). Until Phase 5 Code++ read the selector from
            // wparam, left untitled buffers out, and had no second-view
            // buffer. The whole lparam is compared, as Notepad++ compares
            // it (read from its source): one whose low 32 bits are a
            // selector and whose high bits are not 0 is no selector.
            let views: &[i32] = match i32::try_from(lparam) {
                Ok(ALL_OPEN_FILES) => &[0, 1],
                Ok(PRIMARY_VIEW) => &[0],
                Ok(SECOND_VIEW) => &[1],
                _ => &[],
            };
            // At most `MAX_OPEN_TABS` buffers, which fits an `isize`.
            views
                .iter()
                .map(|&view| services.view_buffer_ids(view).len())
                .sum::<usize>() as isize
        }

        NPPM_GETOPENFILENAMES | NPPM_GETOPENFILENAMESPRIMARY | NPPM_GETOPENFILENAMESSECOND => {
            // wparam: TCHAR** OUT — array of plugin-allocated wide
            // buffers, each at least MAX_PATH_TCHARS units.
            // lparam: capacity of the array (in slots, not in TCHARs).
            //
            // Each buffer is named as `NPPM_GETFULLPATHFROMBUFFERID`
            // names it, an untitled one included: the plain message
            // both views' buffers, the main view's first, and the
            // -PRIMARY / -SECOND aliases one view's each, as Notepad++
            // does (measured against 8.9.8.1). A hidden view's
            // buffer is `new 1`. Until Phase 5 Code++ left untitled
            // buffers out, and the second view's buffer with them.
            let views: &[i32] = match msg {
                NPPM_GETOPENFILENAMESPRIMARY => &[0],
                NPPM_GETOPENFILENAMESSECOND => &[1],
                _ => &[0, 1],
            };
            if wparam == 0 {
                // A NULL array answers 0, as in Notepad++; a plugin
                // counts with `NPPM_GETNBOPENFILES`. Until Phase 5 it
                // answered the count.
                return Some(0);
            }
            if (wparam as isize) < 0 {
                // A kernel-range pointer: nothing is read from it.
                return Some(0);
            }
            let cap = lparam.max(0) as usize;
            let ids: Vec<isize> = views
                .iter()
                .flat_map(|&view| services.view_buffer_ids(view))
                .collect();
            // `cap` from the plugin can be arbitrarily large, but
            // the host iterates only up to `ids.len()` — bounded
            // by host-controlled state, not by plugin input. The
            // assert documents that invariant for future maintainers
            // who might add lazy iteration / plugin-driven filters.
            let to_write = ids.len().min(cap);
            debug_assert!(to_write <= ids.len());
            // SAFETY: plugin promises wparam is a valid pointer to
            // an array of at least `cap` `*mut u16` slots, each
            // pointing to a writable wide buffer of at least
            // MAX_PATH_TCHARS units. The pointer-array is read with
            // `read_unaligned` per slot to tolerate misaligned
            // input, matching the NPPM_GETCURRENTSCINTILLA pattern.
            let arr = wparam as *const *mut u16;
            // Track slots we *actually* wrote — distinct from
            // `to_write`, which counts slots we attempted. A null
            // slot pointer is a plugin bug (the contract requires
            // every slot to point at a real wide buffer), so we
            // log it and skip rather than crash; the return value
            // reports honestly so the plugin can detect the gap by
            // comparing against `cap`.
            let mut written_slots = 0usize;
            for (i, &id) in ids.iter().take(to_write).enumerate() {
                let slot_ptr = unsafe { arr.add(i) };
                let dst = unsafe { core::ptr::read_unaligned(slot_ptr) };
                if dst.is_null() {
                    tracing::warn!(
                        slot = i,
                        "NPPM_GETOPENFILENAMES: plugin slot pointer is null; skipping",
                    );
                    continue;
                }
                // An id with no name, which cannot happen while the
                // dispatch holds the host's state, is written empty like
                // a name that does not fit, so the slot holds nothing
                // stale.
                let name = services
                    .buffer_path_name(id)
                    .as_ref()
                    .and_then(full_path_answer);
                // SAFETY: the slot points at a wide buffer of at least
                // MAX_PATH_TCHARS units, per the contract above.
                unsafe { write_text_slot(dst, name.as_deref()) };
                written_slots += 1;
            }
            written_slots as isize
        }

        NPPM_MODELESSDIALOG => {
            // wparam: MODELESSDIALOGADD (0) or
            //         MODELESSDIALOGREMOVE (1).
            // lparam: HWND of the plugin's modeless dialog.
            // Returns: lparam on success, 0 on bad args. The
            // upstream contract is "echo the HWND back" so a
            // plugin can chain calls; matches what N++ does.
            //
            // Reject NULL / negative lparam up front — same
            // kernel-mode-pointer guard the allocator pair and
            // shortcut messages already use.
            if lparam <= 0 {
                return Some(0);
            }
            let register = match wparam {
                MODELESSDIALOGADD => true,
                MODELESSDIALOGREMOVE => false,
                _ => return Some(0),
            };
            let dlg = lparam as crate::ffi::Hwnd;
            if services.register_modeless_dialog(dlg, register) {
                lparam
            } else {
                0
            }
        }

        NPPM_CREATESCINTILLAHANDLE => {
            // wparam: unused (upstream ABI). lparam: parent HWND
            // the plugin wants the new Scintilla parented to —
            // typically a dialog or container the plugin
            // created — or NULL for the host's own window, as in
            // Notepad++: its header says "otherwise the parent
            // window is Notepad++", and 8.9.8.1, measured, answers
            // a NULL lparam with a hidden child of its main window
            // (DESIGN.md §7.4). Until Phase 5 Code++ answered NULL
            // with 0. Returns: HWND of the new Scintilla control
            // as `isize`, or 0 on failure (dead parent,
            // `CreateWindowExW` failure).
            //
            // Plugin owns the new control's lifetime; it MUST
            // `DestroyWindow` the HWND before its parent goes
            // away. Win32 will tear it down with the parent if
            // the plugin forgets, but the plugin is on the hook
            // for orderly cleanup. One made in the host's own
            // window goes with that window, at exit.
            //
            // Reject a negative lparam up front — same
            // kernel-mode-pointer guard MODELESSDIALOG /
            // ADDTOOLBARICON / allocator messages use. NULL goes
            // to the host as it is: which window is the host's
            // own is the backend's to say
            // ([`HostServices::create_plugin_scintilla`]).
            if lparam < 0 {
                return Some(0);
            }
            let parent = lparam as crate::ffi::Hwnd;
            services.create_plugin_scintilla(parent) as isize
        }

        NPPM_GETCURRENTDOCINDEX => {
            // lparam: the view, `SUB_VIEW` or else the main view, the
            // whole lparam compared, as Notepad++ reads it (read from its
            // source, and measured against 8.9.8.1); wparam is not used.
            // Returns the active tab's index in that view, or -1 if the
            // view has none or is hidden.
            // Until Phase 5 Code++ read the view from wparam, so a plugin
            // asking for the second view was told the main view's index.
            // The `i as i32` cast in `HostBridge::current_doc_index` is
            // safe because the shell caps open tabs at `MAX_OPEN_TABS`
            // (1024).
            let view = if lparam == SUB_VIEW as isize {
                SUB_VIEW
            } else {
                MAIN_VIEW
            };
            services.current_doc_index(view) as isize
        }

        NPPM_SETSTATUSBAR => {
            // wParam: section index (0 = doc info, 1 = type/encoding,
            // …). lParam: const TCHAR* (null-terminated).
            if lparam == 0 {
                0
            } else {
                // SAFETY: plugin promises lparam is a valid
                // null-terminated wide string.
                let text = unsafe { wide_ptr_to_string(lparam as *const u16) };
                services.set_status_bar(wparam, text);
                1
            }
        }

        NPPM_GETMENUHANDLE => services.menu_handle(wparam as i32) as isize,

        NPPM_ACTIVATEDOC => {
            // wparam: the view, `MAIN_VIEW` or `SUB_VIEW`; any other
            // (the whole wparam compared) names the view in front.
            // lparam: the position in that view, its low 32 bits. Both as
            // Notepad++ reads them (read from its source). A hidden view
            // cannot be switched to, so the host takes the position in the
            // view in front (`HostServices::activate_doc`). Answers TRUE whether or not a
            // buffer was activated, as Notepad++ 8.9.8.1 does (measured:
            // view 1, an unknown view and a position past the last tab all
            // answer TRUE). Until Phase 5 Code++ answered FALSE for view
            // 1, an unknown view and an out-of-range position.
            let view = match wparam {
                0 => MAIN_VIEW,
                1 => SUB_VIEW,
                _ => services.current_view(),
            };
            let pos = lparam as i32;
            if !services.activate_doc(view, pos) {
                tracing::debug!(view, pos, "NPPM_ACTIVATEDOC: no buffer at that position");
            }
            1
        }

        NPPM_RELOADFILE => {
            // wParam is a BOOL: TRUE = alert the user before the reload
            // discards anything, FALSE = reload silently. Passed through
            // rather than assumed: a silent request is no licence to
            // discard unsaved work, and only the user's answer to the
            // alert is. lParam: TCHAR* the full path name of an open
            // buffer, found as NPPM_SWITCHTOFILE finds one
            // (`buffer_named`), and reloaded through the
            // NPPM_RELOADBUFFERID path; the answer is that path's.
            //
            // As Notepad++ 8.9.8.1's handler does (read from its source):
            // NULL answers FALSE, and so does a name no shown buffer has,
            // with nothing opened or reloaded. Until Phase 5 Code++
            // reloaded the current buffer for NULL, compared the path
            // exactly, and opened a path no tab held. An untitled buffer
            // is found by its name and answers FALSE: it has no file to
            // read. A name that cannot be read whole, or a kernel-range
            // pointer, answers FALSE without a lookup.
            let with_alert = wparam != 0;
            if lparam <= 0 {
                return Some(0);
            }
            // SAFETY: the plugin promises a NUL-terminated wide string; the
            // read stops at the NUL and after `MAX_PLUGIN_PATH_UNITS` units.
            let Some(name) = (unsafe { decode_whole_wide_ptr(lparam as *const u16) }) else {
                return Some(0);
            };
            if let Some((_, _, id)) = buffer_named(services, &name) {
                isize::from(services.reload_buffer_id(id, with_alert))
            } else {
                tracing::debug!("NPPM_RELOADFILE: no shown buffer has that name");
                0
            }
        }

        NPPM_SWITCHTOFILE => {
            // lparam: TCHAR* the full path name of an open buffer, as
            // NPPM_GETFULLPATHFROMBUFFERID answers it: a file's path, or an
            // untitled buffer's name. Brings that buffer to the front and
            // answers TRUE, or answers FALSE when no buffer in a shown view
            // has that name. Never opens a file, as Notepad++ 8.9.8.1 never
            // does (measured): until Phase 5 Code++ opened a name it did not
            // find, so SWITCHTOFILE("new 1") tried to open a file called
            // `new 1`. See `buffer_named` for how a name matches.
            //
            // NULL, a kernel-range pointer and a name that cannot be read
            // whole answer FALSE without a lookup. Notepad++ does not guard
            // a NULL name (read from its source, not measured).
            if lparam <= 0 {
                return Some(0);
            }
            // SAFETY: the plugin promises a NUL-terminated wide string; the
            // read stops at the NUL and after `MAX_PLUGIN_PATH_UNITS` units.
            let Some(name) = (unsafe { decode_whole_wide_ptr(lparam as *const u16) }) else {
                return Some(0);
            };
            if let Some((view, pos, id)) = buffer_named(services, &name) {
                // One that is in both views is gone to in the view in
                // front, as in Notepad++ (measured, 8.9.9.1).
                let (view, pos) = services
                    .buffer_position(id, services.current_view())
                    .unwrap_or((view, pos));
                isize::from(services.activate_doc(view, pos))
            } else {
                tracing::debug!("NPPM_SWITCHTOFILE: no shown buffer has that name");
                0
            }
        }

        NPPM_SAVECURRENTFILE => isize::from(services.save_current_file()),

        NPPM_SAVEALLFILES => {
            // No args. Saves every dirty titled buffer. Untitled
            // tabs (no on-disk path) are skipped; per-tab errors
            // are logged but don't abort the batch — same contract
            // as `Shell::save_all`. Always reports success: per-
            // file failures surface via the live error UI, not the
            // ABI return.
            services.save_all_files();
            1
        }

        NPPM_GETPOSFROMBUFFERID => {
            // wparam: buffer id. lparam: priority view selector
            // (0 = main, 1 = sub): the view whose position is answered for
            // a buffer that is in both, as in Notepad++ (measured, 8.9.9.1).
            // Returns the tab index, with the 0x40000000 bit set if the
            // buffer lives in the second view, whose own buffer while
            // it is hidden answers 0x40000000. Returns -1 if the
            // buffer doesn't exist anywhere.
            let id = wparam as isize;
            match services.buffer_position(id, lparam as i32) {
                Some((view, idx)) => {
                    // N++'s ABI: bit 0x40000000 means "secondary
                    // view"; lower bits are the tab index. Plugins
                    // mask the view bit then read the index.
                    let view_bit = if view == 1 { 0x4000_0000_isize } else { 0 };
                    (idx as isize) | view_bit
                }
                None => -1,
            }
        }

        NPPM_GETBUFFERIDFROMPOS => {
            // wparam: position in the view. lparam: the view, `MAIN_VIEW`
            // or `SUB_VIEW`. Both whole, as Notepad++ compares them (read
            // from its source): a value whose low 32 bits name a view or a
            // position, and whose high bits are not 0, names neither.
            // Returns the buffer id, or 0 for an out-of-range position or
            // an unknown view. Position 0 of a hidden second view is that
            // view's own buffer, as in Notepad++ (measured against
            // 8.9.8.1); until Phase 5 Code++ answered 0 for view 1.
            let view = match lparam {
                0 => MAIN_VIEW,
                1 => SUB_VIEW,
                _ => return Some(0),
            };
            let Ok(pos) = i32::try_from(wparam) else {
                return Some(0);
            };
            services.buffer_id_at(view, pos)
        }

        NPPM_SETMENUITEMCHECK => {
            services.set_menu_item_check(wparam as i32, lparam != 0);
            1
        }

        NPPM_ADDTOOLBARICON => {
            // wparam: cmd id the new toolbar button posts as
            //         `WM_COMMAND` on click.
            // lparam: pointer to a `ToolbarIcons` struct
            //         (`{ h_toolbar_bmp, h_toolbar_icon }`).
            // Returns: 1 on success, 0 on bad args / null
            //         icon / toolbar-add failure.
            //
            // A plugin command only. A button sends its id as a
            // command when clicked, and any other id is Code++'s or
            // Notepad++'s, or on Win32 names one of Code++'s by its
            // low 16 bits, so a button for it would run something the
            // plugin's icon does not stand for. Notepad++ adds one
            // whatever the id (DESIGN.md §7.4).
            //
            // Reject NULL / negative lparam up front — same
            // kernel-mode-pointer guard the allocator pair and
            // shortcut/modeless messages use.
            if !is_plugin_cmd_id(wparam as i32) || lparam <= 0 {
                return Some(0);
            }
            let icons = lparam as *const crate::ffi::ToolbarIcons;
            // SAFETY: plugin promises `icons` is a valid
            // ToolbarIcons it owns for the duration of the call.
            // `addr_of!` + `read_unaligned` for each field —
            // the struct may live on a packed plugin allocation.
            let h_icon =
                unsafe { core::ptr::read_unaligned(core::ptr::addr_of!((*icons).h_toolbar_icon)) };
            if h_icon.is_null() {
                tracing::trace!(
                    cmd = wparam,
                    "NPPM_ADDTOOLBARICON: null h_toolbar_icon (legacy h_toolbar_bmp ignored)"
                );
                return Some(0);
            }
            isize::from(services.add_toolbar_icon(
                wparam as i32,
                h_icon as crate::ffi::Hwnd,
                core::ptr::null_mut(),
            ))
        }

        NPPM_ADDTOOLBARICON_FORDARKMODE => {
            // `NPPM_ADDTOOLBARICON` with an image for the dark scheme as
            // well. lparam: a `toolbarIconsWithDarkMode`
            // (`{ hToolbarBmp, hToolbarIcon, hToolbarIconDarkMode }`).
            // The same refusals as `NPPM_ADDTOOLBARICON`: a plugin
            // command only, no NULL or kernel-range lparam, and no null
            // light image. A null dark image means the light one in both
            // schemes; Notepad++ instead registers nothing unless all
            // three handles are set, and answers TRUE either way (read in
            // its `ToolBar::registerDynBtnDM`, not measured). The legacy
            // bitmap is ignored, as it is for `NPPM_ADDTOOLBARICON`.
            if !is_plugin_cmd_id(wparam as i32) || lparam <= 0 {
                return Some(0);
            }
            let icons = lparam as *const crate::ffi::ToolbarIconsWithDarkMode;
            // SAFETY: the plugin promises `icons` is a valid
            // `toolbarIconsWithDarkMode` it owns for the duration of the
            // call; each field is read unaligned, as for `ToolbarIcons`.
            let (h_icon, h_dark) = unsafe {
                (
                    core::ptr::read_unaligned(core::ptr::addr_of!((*icons).h_toolbar_icon)),
                    core::ptr::read_unaligned(core::ptr::addr_of!(
                        (*icons).h_toolbar_icon_dark_mode
                    )),
                )
            };
            if h_icon.is_null() {
                tracing::trace!(
                    cmd = wparam,
                    "NPPM_ADDTOOLBARICON_FORDARKMODE: null h_toolbar_icon"
                );
                return Some(0);
            }
            isize::from(services.add_toolbar_icon(
                wparam as i32,
                h_icon as crate::ffi::Hwnd,
                h_dark as crate::ffi::Hwnd,
            ))
        }

        NPPM_GETWINDOWSVERSION => {
            // Notepad++'s `winVer` enum maps Windows release codes
            // (… `WV_WIN10 = 16`, `WV_WIN11 = 17`). The shell-side
            // impl probes the running kernel via `RtlGetVersion` and
            // returns the matching enum value; failures fall back to
            // `WV_WIN10` (16) so plugins gating on `>= WV_WIN10`
            // continue to work in environments where the version
            // probe is unavailable.
            services.windows_version() as isize
        }

        NPPM_MAKECURRENTBUFFERDIRTY => {
            services.make_current_buffer_dirty();
            1
        }

        NPPM_GETPLUGINSCONFIGDIR => {
            // wParam: capacity in TCHARs. lParam: TCHAR* OUT, or NULL
            // to ask for the length. A write that fits answers TRUE,
            // "for the retro-compatibility" in Notepad++'s words; the
            // newer directory messages answer the length.
            let dir = services.plugins_config_dir();
            // SAFETY: a positive lparam points at `wparam` TCHARs, per
            // the message's contract.
            unsafe { answer_dir(wparam, lparam, Some(&dir), DirWritten::True) }
        }

        NPPM_MSGTOPLUGIN => {
            // For a host that hands the message here. Code++'s backends
            // relay it before the dispatch takes their state
            // (`plugin_relay`), so the target's own messages are answered.
            //
            // wparam: the target plugin's file name, `NppExec.dll`.
            // lparam: a `CommunicationInfo*`, which the target reads.
            // Relayed as Notepad++ relays it (measured, 8.9.9.1): the
            // target is the plugin whose file name is exactly the one
            // given, its case included, and its `messageProc` gets
            // `NPPM_MSGTOPLUGIN` with both arguments as they came. The
            // answer is TRUE when there was such a plugin, whatever its
            // `messageProc` answered, and FALSE otherwise; a NULL
            // `lparam` is relayed to nobody. Until Phase 5 Code++ found
            // the target by its menu name and handed its `messageProc`
            // `internalMsg`, so no plugin written for Notepad++ reached
            // another.
            //
            // A negative `lparam` is a kernel-mode pointer on x64, which
            // the target would read; refused, as a NULL one is.
            if lparam <= 0 {
                return Some(0);
            }
            // SAFETY: the plugin's contract: `wparam` names a
            // NUL-terminated wide string. Read whole, so a name cut short
            // cannot match another plugin's; NULL, a kernel-range pointer
            // and the empty name are refused.
            let Some(target) = (unsafe { plugin_string(wparam.cast_signed()) }) else {
                return Some(0);
            };
            isize::from(services.forward_plugin_message(&target, wparam, lparam))
        }

        NPPM_MENUCOMMAND => {
            // For a host that hands the message here. Code++'s backends
            // carry a command out before the dispatch (`plugin_command`).
            //
            // A User Defined Language's command switches the current
            // buffer to it here, since only the shell knows the UDLs, and
            // an EOL Conversion command converts the current buffer as
            // `NPPM_SETBUFFERFORMAT` would, on every backend. Every other
            // command goes to the UI's menu.
            let cmd_id = lparam as i32;
            if let Some(index) = user_lang_menu_index(cmd_id) {
                services.set_current_user_lang(index);
            } else if let Some(format) = eol_conversion_format(cmd_id) {
                // FALSE only with no current buffer, which the message
                // cannot report: it answers TRUE whatever happens.
                let id = services.current_buffer_id();
                services.set_buffer_format(id, format);
            } else {
                services.menu_command(cmd_id);
            }
            1
        }

        // wParam is `ADD_ZERO_PADDING` — see `pack_npp_version`.
        NPPM_GETNPPVERSION => {
            let (major, minor) = NPP_COMPAT_VERSION;
            pack_npp_version(major, minor, wparam != 0)
        }

        NPPM_HIDETABBAR => {
            // lparam: BOOL — TRUE hides the tab strip, FALSE shows
            // it; wparam is not used, as in Notepad++. Returns the
            // *previous* hidden state per the N++ contract, so a plugin
            // can detect "I just changed it" (return != hidden) vs. "it
            // was already in this state" (return == hidden).
            isize::from(services.set_tabbar_hidden(lparam != 0))
        }

        NPPM_ISTABBARHIDDEN => {
            // No args. Returns BOOL — current hidden state.
            isize::from(services.is_tabbar_hidden())
        }

        NPPM_HIDETOOLBAR => {
            // lparam: BOOL — TRUE hides, FALSE shows. Returns the
            // *previous* hidden state. Same contract shape as
            // `NPPM_HIDETABBAR`.
            isize::from(services.set_toolbar_hidden(lparam != 0))
        }

        NPPM_ISTOOLBARHIDDEN => isize::from(services.is_toolbar_hidden()),

        NPPM_HIDEMENU => {
            // lparam: BOOL. Returns previous hidden state. The host
            // implementation flips between `SetMenu(main_hwnd, NULL)`
            // and `SetMenu(main_hwnd, main_menu)` + `DrawMenuBar`.
            isize::from(services.set_menu_hidden(lparam != 0))
        }

        NPPM_ISMENUHIDDEN => isize::from(services.is_menu_hidden()),

        NPPM_HIDESTATUSBAR => {
            // lparam: BOOL. Returns previous hidden state.
            isize::from(services.set_statusbar_hidden(lparam != 0))
        }

        NPPM_ISSTATUSBARHIDDEN => isize::from(services.is_statusbar_hidden()),

        NPPM_GETFULLPATHFROMBUFFERID => {
            // Notepad++'s contract, from its header and measured against
            // 8.9.8.1: the probe (a NULL lParam) and the write both answer
            // the path's length in TCHARs, the NUL not counted, and a
            // plugin allocates that plus one. The path is what the path
            // messages answer: an untitled buffer's name, a loading tab's
            // file. A negative lParam is a kernel-range pointer.
            if lparam < 0 {
                return Some(-1);
            }
            let id = wparam as isize;
            let Some(name) = services.buffer_path_name(id) else {
                return Some(-1);
            };
            let Some(path) = full_path_answer(&name) else {
                // A path that is not valid Unicode is refused rather than
                // written lossily, which would name another file.
                return Some(-1);
            };
            // A string's length in UTF-16 units is at most its length in
            // bytes, which fits an `isize`.
            let len = path.encode_utf16().count();
            if lparam == 0 {
                next_probe.0 = Some(FullPathProbe {
                    id,
                    len,
                    caller: crate::calling_plugin(),
                });
                return Some(len as isize);
            }
            // The plugin's buffer, which the message does not size: what
            // the probe told it to allocate, if the probe of this buffer
            // was the message before this one and the host took both for
            // the same plugin's, and otherwise `MAX_PATH`, the buffer a
            // plugin that skips the probe passes. Notepad++
            // writes without a bound, but never holds a path that
            // overruns `MAX_PATH`, since it opens no file whose path is
            // 259 units or more; Code++ opens such files, and writes one
            // only to a plugin that asked how long it is. Everything else
            // is refused with -1 and nothing written, not even an empty
            // string, since a buffer sized from a probe that answered
            // another length may have room for less.
            let cap = match full_path_probe {
                Some(probe) if probe.id == id && probe.caller == crate::calling_plugin() => {
                    probe.len + 1
                }
                _ => MAX_PATH_TCHARS,
            };
            // SAFETY: the plugin promises a wide buffer of the probe's
            // answer plus one, or of `MAX_PATH` when it did not just ask;
            // nothing is written past `cap`, which is that size.
            if !unsafe { write_wide_if_fits(lparam as *mut u16, cap, &path) } {
                // `debug`: a plugin that skips the probe meets this on every
                // call for a long path.
                tracing::debug!(
                    len,
                    cap,
                    "NPPM_GETFULLPATHFROMBUFFERID: path refused, longer than the plugin's buffer",
                );
                return Some(-1);
            }
            len as isize
        }

        NPPM_GETCURRENTBUFFERID => services.current_buffer_id(),

        NPPM_GETBUFFERLANGTYPE => services.buffer_lang_type(wparam as isize) as isize,

        NPPM_SETBUFFERLANGTYPE => {
            // wparam: buffer id, lparam: LangType i32 (signed). The
            // host fires NPPN_LANGCHANGED on the *change*, not on
            // every call — a no-op set (same lang already on the
            // buffer) returns success without re-styling, since
            // re-applying the same lexer would visibly flicker the
            // colours and the notification would be a false-positive.
            // The trait impl is responsible for that idempotence.
            //
            // `L_USER` names no particular User Defined Language, and
            // Notepad++'s header lists it as unsupported here: FALSE,
            // nothing asked. `NPPM_SETCURRENTLANGTYPE` passes it on. So
            // does a plugin lexer's number, from `L_EXTERNAL` up, which
            // Notepad++ refuses here too (measured, 8.9.9.1: `L_EXTERNAL`
            // and the one after it answer 0), and the numbers past them.
            let lang = lparam as i32;
            if lang == L_USER || lang >= codepp_core::lang::L_EXTERNAL.0 {
                0
            } else {
                isize::from(services.set_buffer_lang_type(wparam as isize, lang))
            }
        }

        NPPM_GETBUFFERENCODING => {
            // wparam: buffer id. Return value is a `UniMode` enum
            // numeric (see UNI_* constants above). `-1` for unknown
            // id — distinct from `UNI_8BIT` (0) so a plugin can tell
            // "no such buffer" from "8-bit buffer".
            services.buffer_encoding(wparam as isize) as isize
        }

        NPPM_GETBUFFERFORMAT => {
            // wparam: buffer id. Return value is an `EolType` numeric
            // (`WIN_FORMAT` / `MAC_FORMAT` / `UNIX_FORMAT`); `-1` for
            // unknown id, same separation rationale as
            // `NPPM_GETBUFFERENCODING`.
            services.buffer_format(wparam as isize) as isize
        }

        NPPM_SETBUFFERENCODING => {
            // wparam: buffer id. lparam: UniMode numeric. Returns
            // 1 on success (id resolved AND value accepted — same
            // value as already set is also success per the N++
            // "buffer is in the requested state" contract), 0 on
            // unknown id / unknown UniMode / UNI_7BIT (no exact
            // `Encoding` variant — see the trait doc-comment for
            // the rationale).
            isize::from(services.set_buffer_encoding(wparam as isize, lparam as i32))
        }

        NPPM_ENCODESCI => {
            // wparam: view selector (0 = primary, 1 = secondary).
            // Returns the new encoding numeric (UNI_COOKIE) on
            // success, or -1 when the view has no active buffer.
            // The pre-check rejects out-of-range wparams *before*
            // the `usize -> i32` truncation: without it, a plugin
            // passing `0x1_0000_0000` would truncate to 0 and be
            // silently accepted as "primary view".
            if wparam > 1 {
                return Some(-1);
            }
            services.encode_sci(wparam as i32) as isize
        }

        NPPM_DECODESCI => {
            // Same wparam pre-check rationale as NPPM_ENCODESCI.
            if wparam > 1 {
                return Some(-1);
            }
            services.decode_sci(wparam as i32) as isize
        }

        NPPM_SETBUFFERFORMAT => {
            // wparam: buffer id. lparam: EolType numeric. Returns
            // 1 on success (same "is in the requested state"
            // semantics as SETBUFFERENCODING), 0 on unknown id or
            // unknown EolType. The host converts the buffer's
            // bytes as well as flipping the label — see the trait
            // doc-comment.
            isize::from(services.set_buffer_format(wparam as isize, lparam as i32))
        }

        NPPM_RELOADBUFFERID => {
            // wparam: buffer id. lparam: BOOL — TRUE asks for the
            // "reload?" confirmation, FALSE for a silent reload.
            // Returns 1 on success (id resolved to a path and
            // reload was issued), 0 if the id is unknown.
            let id = wparam as isize;
            let with_alert = lparam != 0;
            isize::from(services.reload_buffer_id(id, with_alert))
        }

        NPPM_DOOPEN => {
            // lparam: TCHAR* the path to open, read whole: NULL, a
            // kernel-range pointer, the empty string and a path that cannot
            // be read whole answer FALSE and open nothing (`plugin_path`).
            // SAFETY: plugin promises lparam is a valid wide path.
            let Some(path) = (unsafe { plugin_path(lparam) }) else {
                return Some(0);
            };
            services.open_file(path);
            1
        }

        NPPM_SAVECURRENTFILEAS => {
            // wparam: BOOL — TRUE means "save a copy" (the active
            // tab keeps tracking its original path), FALSE means
            // rename the active tab to the new path.
            // lparam: TCHAR* target path.
            //
            // Read whole and refused as NPPM_DOOPEN refuses it
            // (`plugin_path`): a path cut short, or one with a
            // substituted U+FFFD, would route the write to a different
            // file than the plugin intended. Until Phase 5 a path past
            // MAX_PATH_TCHARS units was cut, and written to.
            let as_copy = wparam != 0;
            // SAFETY: plugin promises lparam is a valid wide path.
            let Some(path) = (unsafe { plugin_path(lparam) }) else {
                return Some(0);
            };
            isize::from(services.save_current_as(path, as_copy))
        }

        NPPM_LOADSESSION => {
            // wparam: unused.
            // lparam: TCHAR* path to a session file, read whole
            // (`plugin_path`).
            // SAFETY: plugin promises lparam is a valid wide path.
            let Some(path) = (unsafe { plugin_path(lparam) }) else {
                return Some(0);
            };
            isize::from(services.load_session(path))
        }

        NPPM_SAVECURRENTSESSION => {
            // wparam: unused.
            // lparam: TCHAR* destination path, read whole
            // (`plugin_path`).
            // SAFETY: plugin promises lparam is a valid wide path.
            let Some(path) = (unsafe { plugin_path(lparam) }) else {
                return Some(0);
            };
            isize::from(services.save_current_session(path))
        }

        NPPM_GETNBSESSIONFILES => {
            // wparam: unused.
            // lparam: TCHAR* path to a session file, read whole
            // (`plugin_path`).
            // Returns the number of files in the session, or 0 on read /
            // parse failure (or for an empty session).
            // SAFETY: plugin promises lparam is a valid wide path.
            let Some(path) = (unsafe { plugin_path(lparam) }) else {
                return Some(0);
            };
            services
                .read_session_file_paths(path)
                .map_or(0, |v| v.len() as isize)
        }

        NPPM_GETSESSIONFILES => {
            // wparam: TCHAR** array of plugin-allocated buffers,
            //         each at least MAX_PATH wide chars.
            // lparam: TCHAR* path to the session-XML file.
            // Returns 1 on success, 0 on bad arguments or parse
            // failure.
            //
            // **ABI gap (parity with N++):** the message contract
            // does NOT carry the slot count the plugin allocated.
            // Plugins are expected to call
            // `NPPM_GETNBSESSIONFILES` first and allocate exactly
            // that many slots. The session file the host reads
            // here can in principle have grown between the two
            // calls (race against an external session writer); if
            // it has, the host writes past the plugin's allocation
            // and corrupts plugin memory. This is an upstream-N++
            // hazard plugins inherit; closing it would require an
            // ABI-extension message that carries the count
            // explicitly (`NPPM_GETSESSIONFILES_BOUNDED` or the
            // like). Documented as a known limitation rather than
            // worked around.
            if (wparam as isize) <= 0 {
                return Some(0);
            }
            // The session file's path is read whole (`plugin_path`).
            // SAFETY: plugin promises lparam is a valid wide path.
            let Some(session) = (unsafe { plugin_path(lparam) }) else {
                return Some(0);
            };
            let Some(mut paths) = services.read_session_file_paths(session) else {
                return Some(0);
            };
            // Defence-in-depth: cap the number of slots we write
            // at `MAX_SESSION_FILES`. The plugin sized its array
            // from a prior `NPPM_GETNBSESSIONFILES` call, so the
            // session file's count at that time was already
            // bounded by whatever the host reported. The race
            // window between the count and the write call could
            // see the file change to one with more entries; the
            // cap turns "unbounded plugin-heap overwrite" into
            // "bounded write of at most 1024 slots." Plugins
            // allocating 1024 slots based on the count call would
            // already be carrying a host-side commitment to that
            // size; truncating beyond that is the host's worst-
            // case bound.
            if paths.len() > MAX_SESSION_FILES {
                tracing::warn!(
                    nb = paths.len(),
                    cap = MAX_SESSION_FILES,
                    "NPPM_GETSESSIONFILES: truncating to cap to bound plugin write",
                );
                paths.truncate(MAX_SESSION_FILES);
            }
            // SAFETY: plugin promises wparam is a TCHAR** of at
            // least `paths.len()` slots, each pointing at a buffer
            // of at least MAX_PATH wide chars. The host writes one
            // wide string per slot, capped at MAX_PATH_TCHARS.
            unsafe {
                write_path_array(wparam as *mut *mut u16, &paths);
            }
            1
        }

        NPPM_SAVESESSION => {
            // wparam: unused.
            // lparam: pointer to a `SessionInfo` struct (see
            //         `crate::ffi::SessionInfo`). Plugins fill in
            //         the path + file list before sending; the host
            //         writes that list into a session-XML at the
            //         requested path.
            // Returns: lParam (the session path pointer) on
            // success, 0 on bad arguments or write failure — that's
            // the upstream contract (`saveSession()` returns the
            // input pointer so plugins can chain the call). NULL and a
            // kernel-range pointer answer 0 without reading the struct.
            if lparam <= 0 {
                return Some(0);
            }
            let info = lparam as *const crate::ffi::SessionInfo;
            // SAFETY: plugin promises `info` points to a valid
            // SessionInfo it owns for the duration of the call.
            // Each pointer field is read via `addr_of!` +
            // `read_unaligned` so we never form an aligned
            // intermediate reference to a potentially-unaligned
            // field — the explicit form removes any ambiguity
            // about an LLVM optimisation pass interpreting
            // `&(*info).field` as a guarantee of natural
            // alignment.
            let (session_path_ptr, nb_file, files_ptr) = unsafe {
                (
                    core::ptr::read_unaligned(core::ptr::addr_of!((*info).session_file_path_name)),
                    core::ptr::read_unaligned(core::ptr::addr_of!((*info).nb_file)),
                    core::ptr::read_unaligned(core::ptr::addr_of!((*info).files)),
                )
            };
            if nb_file < 0 {
                return Some(0);
            }
            // Every path in the struct is read whole (`plugin_path`): the
            // session file's, refused with FALSE, and each file's, a file
            // whose path cannot be read whole left out of the session
            // rather than recorded as another file. Until Phase 5 a path
            // past MAX_PATH_TCHARS units was cut.
            // SAFETY: plugin promises a valid wide path.
            let Some(session_path) = (unsafe { plugin_path(session_path_ptr as isize) }) else {
                return Some(0);
            };
            let count = nb_file as usize;
            // Bound the per-call allocation. A malformed plugin
            // claiming `nb_file = i32::MAX` would otherwise force
            // the host to attempt a multi-gigabyte alloc.
            // MAX_OPEN_TABS-class bound is appropriate — the file
            // list a session can hold is the same as the editor's
            // open-tab cap.
            if count > MAX_SESSION_FILES {
                tracing::warn!(
                    nb_file = nb_file,
                    cap = MAX_SESSION_FILES,
                    "NPPM_SAVESESSION: rejecting unreasonable file count",
                );
                return Some(0);
            }
            // Reject `nb_file > 0 && files == NULL` before entering
            // the loop. `files_ptr.add(i)` on a null pointer is UB
            // even with `read_unaligned`; the prior `nb_file < 0`
            // guard does not cover this (a plugin can claim a
            // positive count and supply a null array). For
            // `count == 0` the loop body never runs, so a null
            // pointer is harmless — accept it as a degenerate
            // "save an empty session" call.
            if count > 0 && (files_ptr as isize) <= 0 {
                tracing::warn!(
                    nb_file = nb_file,
                    "NPPM_SAVESESSION: nb_file > 0 but the files pointer is NULL or kernel-range",
                );
                return Some(0);
            }
            let mut files: Vec<PathBuf> = Vec::with_capacity(count);
            // SAFETY: plugin promises `files_ptr` points to an
            // array of `count` wide-string pointers. Each entry is
            // read with `read_unaligned`; null entries are skipped
            // (same defensive shape as `NPPM_GETOPENFILENAMES`'s
            // host-side iteration).
            for i in 0..count {
                let p = unsafe { core::ptr::read_unaligned(files_ptr.add(i)) };
                // SAFETY: plugin promises each entry is NULL or a valid
                // wide path; `plugin_path` refuses NULL and kernel-range
                // entries before reading.
                if let Some(file) = unsafe { plugin_path(p as isize) } {
                    files.push(file);
                }
            }
            if services.save_session_with_files(session_path, files) {
                // Mirror N++: return lParam unchanged on success so
                // the plugin can chain the call.
                lparam
            } else {
                0
            }
        }

        NPPM_LAUNCHFINDINFILESDLG => {
            // wparam: directory (TCHAR*) — optional pre-fill.
            // lparam: filters (TCHAR*) — optional pre-fill.
            // Either / both NULL means "open the dialog with
            // whatever the controls already hold". So does an empty
            // string, a kernel-range pointer, and a string that cannot
            // be read whole: each is read whole (`plugin_string`), so a
            // field is filled with what the plugin passed or left as it
            // is, never with a cut directory or filter, and one bad
            // argument does not trash a good pre-fill on the other.
            //
            // SAFETY: plugin promises each pointer is NULL or a valid
            // wide null-terminated buffer; `plugin_path` and
            // `plugin_string` refuse NULL and kernel-range pointers
            // before reading.
            let directory = unsafe { plugin_path(wparam as isize) };
            let filters = unsafe { plugin_string(lparam) };
            services.launch_find_in_files_dialog(directory, filters);
            1
        }

        NPPM_DMMREGASDCKDLG => {
            // wparam: unused. lparam: pointer to a `tTbData`.
            // Returns: 1 when the host registered the panel or
            // refreshed its registration, 0 on bad args or when the
            // host refused it — see
            // `HostServices::register_dock_dialog`.
            //
            // Reject NULL / negative lparam up front — same
            // kernel-mode-pointer guard the rest of the
            // pointer-payload messages use.
            if lparam <= 0 {
                return Some(0);
            }
            let td = lparam as *const crate::ffi::TbData;
            // SAFETY: plugin promises the `tTbData` is valid and
            // owned for the duration of this call. Fields are
            // read with `read_unaligned` because plugin
            // allocations may live on a packed boundary; an
            // aligned read would invoke UB on the misaligned
            // case.
            let (h_client, h_icon_tab, rc_float, u_mask, dlg_id, i_prev_cont) = unsafe {
                (
                    core::ptr::read_unaligned(core::ptr::addr_of!((*td).h_client)),
                    core::ptr::read_unaligned(core::ptr::addr_of!((*td).h_icon_tab)),
                    core::ptr::read_unaligned(core::ptr::addr_of!((*td).rc_float)),
                    core::ptr::read_unaligned(core::ptr::addr_of!((*td).u_mask)),
                    core::ptr::read_unaligned(core::ptr::addr_of!((*td).dlg_id)),
                    core::ptr::read_unaligned(core::ptr::addr_of!((*td).i_prev_cont)),
                )
            };
            if h_client.is_null() {
                tracing::warn!("NPPM_DMMREGASDCKDLG: null h_client (plugin coding error)");
                return Some(0);
            }
            // Decode the wide strings host-side. `td` is non-null
            // here (guarded above), so the `None` arm is
            // unreachable; defaulting rather than bailing keeps a
            // registration with an empty name working, which the
            // caller's title fallback chain already handles.
            let disp = unsafe { read_dock_disp_info(td) }.unwrap_or_default();
            let params = DockDialogParams {
                h_client,
                name: disp.name,
                module_name: disp.module_name,
                add_info: disp.add_info,
                h_icon_tab,
                rc_float,
                u_mask,
                dlg_id,
                i_prev_cont,
                tb_data: td,
                caller: crate::caller::calling_plugin(),
            };
            isize::from(services.register_dock_dialog(params))
        }

        NPPM_DMMSHOW => {
            // wparam: unused. lparam: the h_client a plugin registered
            // with NPPM_DMMREGASDCKDLG. Returns: 1, whatever the
            // handle.
            //
            // Notepad++ 8.9.8.1 answers 1 for a window nobody
            // registered, a handle that names no window, NULL, -1
            // and a destroyed panel (each measured for this message,
            // NPPM_DMMHIDE and NPPM_DMMUPDATEDISPINFO; DESIGN.md
            // §7.4), and its header says "Return TRUE" for all three.
            // So a 0 from Code++ would send a plugin written for it
            // down a path that, for those handles, never runs there.
            // Code++ answered 0 for a handle with no standing
            // registration until the maintainer asked for Notepad++'s
            // answer. Whether a panel was found is logged, since the
            // answer no longer says.
            //
            // The handle is handed to the backend only when it could
            // be one: not NULL and not negative, which on the
            // platforms where it is a pointer is a kernel address.
            // Nothing is ever read through it here.
            if lparam <= 0 || !services.show_dock_dialog(lparam as crate::ffi::Hwnd) {
                tracing::debug!(h = lparam, "NPPM_DMMSHOW: no panel is registered for that");
            }
            1
        }

        NPPM_DMMHIDE => {
            // wparam: unused. lparam: the registered h_client.
            // Returns: 1, whatever the handle — see NPPM_DMMSHOW.
            if lparam <= 0 || !services.hide_dock_dialog(lparam as crate::ffi::Hwnd) {
                tracing::debug!(h = lparam, "NPPM_DMMHIDE: no panel is registered for that");
            }
            1
        }

        NPPM_DMMUPDATEDISPINFO => {
            // wparam: unused. lparam: the registered h_client. The
            // plugin has updated its tTbData's wide-string fields and
            // wants the host to re-read them; the host's HostServices
            // implementation walks the registration's retained
            // pointers and refreshes the names the panel is found by.
            // Returns: 1, whatever the handle — see NPPM_DMMSHOW.
            if lparam <= 0 || !services.update_dock_disp_info(lparam as crate::ffi::Hwnd) {
                tracing::debug!(
                    h = lparam,
                    "NPPM_DMMUPDATEDISPINFO: no panel is registered for that"
                );
            }
            1
        }

        NPPM_DMMVIEWOTHERTAB => {
            // wparam: unused. lparam: TCHAR* dialog name. Brings
            // that panel to the front of its container.
            // Returns: 1 for any name, one no panel is registered
            // under included; 0 only for an lparam it cannot read.
            //
            // Notepad++ answers TRUE whatever the name matched
            // (measured, for a name nobody registered and for one in
            // the wrong case), so a plugin built against it cannot
            // have learnt anything from the answer, and one that
            // checks it has only ever seen TRUE. Code++ answered 0
            // for a name it did not find until the maintainer asked
            // for Notepad++'s answer (DESIGN.md §7.4). Whether a
            // panel was found is still logged, since the answer no
            // longer says.
            //
            // `<= 0` rejects both NULL and kernel-mode-pointer
            // negatives before `wide_ptr_to_string` dereferences;
            // that is not a name at all, and keeps its 0.
            if lparam <= 0 {
                return Some(0);
            }
            let name = unsafe { wide_ptr_to_string(lparam as *const u16) };
            // An empty name — or one `wide_ptr_to_string` refused to
            // decode, which it reads as empty — names no panel the
            // backend is asked about, but it is still a name nobody
            // registered, and answers as one.
            if !name.is_empty() && !services.view_other_dock_tab(&name) {
                tracing::debug!(name = ?name, "NPPM_DMMVIEWOTHERTAB: no panel by that name");
            }
            1
        }

        NPPM_DMMGETPLUGINHWNDBYNAME => {
            // wparam: TCHAR* window name (`pszName`), or NULL for the
            //         module's first panel.
            // lparam: TCHAR* module name (`pszModuleName`), required:
            //         NULL answers NULL.
            // Returns: the matching panel's h_client, or 0 if no
            //         registration matches.
            //
            // Notepad++'s order, and it is the reverse of what a
            // reader of the message's name might guess; Code++ had it
            // the other way round until Phase 5 (DESIGN.md §7.4). Both
            // strings are compared regardless of ASCII case, and a
            // non-NULL string is compared whatever it holds, the empty
            // one included: only NULL stands for "any window".
            //
            // A negative pointer on either side is a kernel-mode one,
            // kept out of `wide_ptr_to_string` as VIEWOTHERTAB keeps
            // it. On wparam it answers 0 rather than reading as NULL,
            // which would widen a garbage window name into "any of the
            // module's panels".
            //
            // A string `wide_ptr_to_string` refuses to decode — one
            // holding an unpaired surrogate or a U+FFFD — answers 0 too,
            // rather than comparing as the empty name it would otherwise
            // read as.
            if lparam <= 0 || (wparam as isize) < 0 {
                return Some(0);
            }
            let Some(module_name) = (unsafe { decode_wide_ptr(lparam as *const u16) }) else {
                return Some(0);
            };
            let window_name = if wparam == 0 {
                None
            } else {
                let Some(name) = (unsafe { decode_wide_ptr(wparam as *const u16) }) else {
                    return Some(0);
                };
                Some(name)
            };
            services.dock_hwnd_by_module(&module_name, window_name.as_deref()) as isize
        }

        NPPM_GETLANGUAGENAME => {
            // wparam: LangType id (i32 widened to usize by Win32's
            // `WPARAM`). lparam: wide char* OUT, or 0 for size-probe.
            // Returns the count of TCHARs, without the NUL, on the probe
            // and on the write alike, as Notepad++'s header says. 0, and
            // an empty string, for a lang the host has no name for —
            // plugins that expect a valid lang already bounded their
            // wparam.
            //
            // `wparam as i32` truncates the upper 32 bits. The N++
            // ABI specifies LangType is a 32-bit signed int (the
            // `LangType_` enum), so a plugin sending a wParam whose
            // high bits are non-zero is malformed; the truncation
            // matches the ABI without an explicit guard.
            let lang = wparam as i32;
            let name = if lang == L_USER {
                Some(user_lang_label(
                    USER_LANG_NAME,
                    services.current_user_lang_name(),
                ))
            } else {
                services.language_name(lang).map(Cow::Borrowed)
            };
            write_lang_string_with_probe(name.as_deref(), lparam)
        }

        NPPM_GETLANGUAGEDESC => {
            // Same shape as NPPM_GETLANGUAGENAME above; longer
            // human-readable description, same probe contract,
            // same `wparam as i32` ABI truncation.
            let lang = wparam as i32;
            let desc = if lang == L_USER {
                Some(user_lang_label(
                    USER_LANG_DESC,
                    services.current_user_lang_name(),
                ))
            } else {
                services.language_desc(lang).map(Cow::Borrowed)
            };
            write_lang_string_with_probe(desc.as_deref(), lparam)
        }

        NPPM_ALLOCATESUPPORTED => isize::from(services.alloc_supported()),

        NPPM_ALLOCATECMDID => {
            // wparam: count of consecutive ids requested.
            // lparam: int* OUT — the host writes the starting id.
            // Returns: 1 on success, 0 on bad args or pool
            // exhaustion. The plugin then uses ids
            // `*lparam .. *lparam + wparam`.
            //
            // Reject NULL out-pointer up front: writing the start
            // id is the whole point, and a plugin that passes
            // NULL has no way to learn what it was allocated.
            //
            // `lparam <= 0` (not just `== 0`) closes the "negative
            // lparam casts to a high-address kernel-mode pointer
            // on Win64" hole — same shape as the
            // `NPPM_MSGTOPLUGIN` guard. A `write_unaligned`
            // through such a pointer would target kernel space
            // and crash the host process; the explicit guard
            // turns that into a clean reject.
            if lparam <= 0 {
                return Some(0);
            }
            // `wparam as i32` truncates the upper 32 bits — same
            // parity with N++'s `static_cast<int>(wParam)`. A
            // plugin sending a wparam outside i32's range is
            // malformed; the pool's `count <= 0` guard inside
            // `allocate_cmd_id` rejects the wrapped value
            // cleanly.
            let count = wparam as i32;
            let Some(start) = services.allocate_cmd_id(count) else {
                return Some(0);
            };
            // SAFETY: plugin promises lparam is a valid `int*` it
            // owns for the duration of this call.
            // `write_unaligned` because a malicious or buggy
            // plugin can pass an unaligned pointer; an aligned
            // store would be UB.
            unsafe {
                core::ptr::write_unaligned(lparam as *mut i32, start);
            }
            1
        }

        NPPM_ALLOCATEMARKER => {
            // Same shape as `NPPM_ALLOCATECMDID`, separate pool.
            // `wparam as i32` truncation is parity with N++ and
            // `lparam <= 0` is the same kernel-mode-pointer
            // guard the cmd-id arm above documents.
            if lparam <= 0 {
                return Some(0);
            }
            let count = wparam as i32;
            let Some(start) = services.allocate_marker(count) else {
                return Some(0);
            };
            // SAFETY: same contract as the cmd-id arm above.
            unsafe {
                core::ptr::write_unaligned(lparam as *mut i32, start);
            }
            1
        }

        NPPM_ALLOCATEINDICATOR => {
            // As `NPPM_ALLOCATEMARKER`, from a pool of its own. Nothing is
            // written on failure, as in Notepad++ (measured; its header
            // says 0 is).
            if lparam <= 0 {
                return Some(0);
            }
            let Some(start) = services.allocate_indicator(wparam as i32) else {
                return Some(0);
            };
            // SAFETY: same contract as the cmd-id arm above.
            unsafe {
                core::ptr::write_unaligned(lparam as *mut i32, start);
            }
            1
        }

        NPPM_GETTABCOLORID => services.tab_color_id(wparam as i32, lparam as i32) as isize,

        NPPM_SETUNTITLEDNAME => {
            // SAFETY: lparam is the plugin's NUL-terminated string, as
            // `plugin_string` needs it.
            let Some(name) = (unsafe { plugin_string(lparam) }) else {
                return Some(0);
            };
            isize::from(services.set_untitled_name(wparam as isize, &name))
        }

        NPPM_GETCURRENTCMDLINE => {
            let line = services.command_line();
            // The contract is the directory messages': the length to a
            // NULL lparam and for a write, 0 and nothing written for one
            // that does not fit (measured).
            // SAFETY: as for NPPM_GETPLUGINSCONFIGDIR above.
            unsafe {
                answer_dir(
                    wparam,
                    lparam,
                    Some(std::path::Path::new(&line)),
                    DirWritten::Length,
                )
            }
        }

        NPPM_CREATELEXER => {
            // SAFETY: lparam is the plugin's NUL-terminated string, as
            // `plugin_string` needs it.
            let Some(name) = (unsafe { plugin_string(lparam) }) else {
                return Some(0);
            };
            codepp_editor::create_lexer(&name).map_or(0, |lexer| lexer.as_ptr() as isize)
        }

        NPPM_GETCURRENTNATIVELANGENCODING => 65001,

        // Answered TRUE by Notepad++ whatever lparam is, with nothing done.
        NPPM_DESTROYSCINTILLAHANDLE => 1,

        NPPM_GETTOOLBARICONSETCHOICE => 4,

        // Things Code++ does not have. Each answer is Notepad++'s for
        // having none of it, and nothing is written through a pointer.
        NPPM_GETEXTERNALLEXERAUTOINDENTMODE
        | NPPM_SETEXTERNALLEXERAUTOINDENTMODE
        | NPPM_ISAUTOINDENTON
        | NPPM_GETCURRENTMACROSTATUS
        | NPPM_GETNATIVELANGFILENAME
        // A plugin's dialog is the toolkit's to theme where this is
        // reached; Windows answers the message before the dispatch.
        // See the constant.
        | NPPM_DARKMODESUBCLASSANDTHEME => 0,

        NPPM_GETAPPDATAPLUGINSALLOWED => isize::from(services.appdata_plugins_allowed()),

        NPPM_GETCURRENTVIEW => services.current_view() as isize,

        NPPM_GETPLUGINHOMEPATH => {
            // wparam: capacity in TCHARs. lparam: TCHAR* OUT, or NULL
            // to ask for the length. An unresolvable plugins directory
            // (a sandboxed runner with no config dir) answers 0.
            let dir = services.plugin_home_dir();
            // SAFETY: as for NPPM_GETPLUGINSCONFIGDIR above.
            unsafe { answer_dir(wparam, lparam, dir.as_deref(), DirWritten::Length) }
        }

        NPPM_GETSETTINGSCLOUDPATH => {
            // Same contract. No cloud directory is an empty one, as
            // Notepad++ answers it: length 0, and an empty string
            // written into a buffer that holds one.
            let dir = services.settings_cloud_dir().unwrap_or_default();
            // SAFETY: as for NPPM_GETPLUGINSCONFIGDIR above.
            unsafe { answer_dir(wparam, lparam, Some(&dir), DirWritten::Length) }
        }

        NPPM_GETNPPSETTINGSDIRPATH => {
            // Same contract, for the host's own settings directory.
            let dir = services.settings_dir();
            // SAFETY: as for NPPM_GETPLUGINSCONFIGDIR above.
            unsafe { answer_dir(wparam, lparam, dir.as_deref(), DirWritten::Length) }
        }

        NPPM_ADDSCNMODIFIEDFLAGS => {
            // The flags are an `unsigned long` in Notepad++'s header:
            // the low 32 bits of lparam.
            crate::sci_relay::add_modified_flags(lparam as i32);
            1
        }

        NPPM_GETBOOKMARKID => services.bookmark_marker_id() as isize,

        CODEPPM_GETZOOMLEVEL => services.editor_zoom_level() as isize,

        NPPM_ISDARKMODEENABLED => {
            // No args. Returns BOOL — TRUE iff the host renders
            // its own chrome in dark mode. The host answers from
            // the shell's stored colour scheme, so a plugin
            // re-reading it from `NPPN_DARKMODECHANGED` sees the
            // scheme that notification announced.
            isize::from(services.is_dark_mode_enabled())
        }

        NPPM_GETDARKMODECOLORS => {
            // wparam: size of the plugin's `NppDarkModeColors`
            //         struct (must equal `sizeof(NppDarkModeColors)`).
            // lparam: pointer to the plugin's
            //         `NppDarkModeColors` buffer.
            // Returns: TRUE if 12 COLORREFs were written, in
            //         either scheme; FALSE for bad args.
            //
            // Reject NULL / negative lparam (kernel-mode pointer
            // guard), then validate `wparam` against the
            // expected struct size before dereferencing — a
            // mismatched size means the plugin and host disagree
            // on the layout; writing fewer or more fields than
            // the plugin allocated is undefined behaviour
            // either way. The size match keeps the layout
            // contract enforced at the FFI boundary.
            if lparam <= 0 {
                return Some(0);
            }
            let expected_size = core::mem::size_of::<crate::ffi::NppDarkModeColors>();
            // Exact-size match required — both "too small" and
            // "too big" are rejected. Matches upstream N++
            // behaviour and stops a plugin compiled against a
            // future header (with a wider struct) from coaxing
            // the host into reading-past or writing-past its
            // actual buffer.
            if wparam != expected_size {
                tracing::warn!(
                    plugin_size = wparam,
                    host_size = expected_size,
                    "NPPM_GETDARKMODECOLORS: struct size mismatch — refusing to write"
                );
                return Some(0);
            }
            let out = lparam as *mut crate::ffi::NppDarkModeColors;
            // SAFETY: plugin promises `out` is a non-null
            // pointer to a writable `NppDarkModeColors`-sized
            // allocation that lives for the duration of this
            // call. Alignment is NOT required — `write_unaligned`
            // accepts any pointer valid for writes, regardless of
            // alignment. We use it specifically because plugin
            // C-struct allocations may end up packed (the
            // plugin may declare its struct inside a `#pragma
            // pack(1)` region or on a non-aligned heap), so an
            // aligned `write` would be UB. The wparam-size guard
            // above narrows "valid for writes of T-many bytes" to
            // exactly the right size.
            let mut staging = crate::ffi::NppDarkModeColors::default();
            if !services.dark_mode_colors(&mut staging) {
                return Some(0);
            }
            unsafe {
                core::ptr::write_unaligned(out, staging);
            }
            1
        }

        NPPM_GETEDITORDEFAULTFOREGROUNDCOLOR => {
            // Returns COLORREF (0x00BBGGRR) of STYLE_DEFAULT.
            services.editor_default_fg_color() as isize
        }

        NPPM_GETEDITORDEFAULTBACKGROUNDCOLOR => services.editor_default_bg_color() as isize,

        NPPM_SETSMOOTHFONT => {
            // wparam: BOOL — TRUE picks LCD-optimised, FALSE picks
            // non-antialiased. Returns previous state.
            isize::from(services.set_smooth_font(wparam != 0))
        }

        NPPM_SETEDITORBORDEREDGE => {
            // wparam: BOOL — TRUE adds `WS_EX_CLIENTEDGE`, FALSE
            // removes. Returns previous state.
            isize::from(services.set_editor_border_edge(wparam != 0))
        }

        NPPM_SAVEFILE => {
            // wparam: unused. lparam: TCHAR* path of buffer to
            // save, read whole (`plugin_path`). Returns 1 on success, 0
            // on bad args / unknown path / write failure.
            // SAFETY: plugin promises lparam is a valid wide path.
            let Some(path) = (unsafe { plugin_path(lparam) }) else {
                return Some(0);
            };
            isize::from(services.save_file(path))
        }

        NPPM_DISABLEAUTOUPDATE => {
            // wparam / lparam: unused. Plugins call this to opt
            // out of the host's auto-update prompt. Code++ has no
            // auto-update, so the call is unconditionally a
            // no-op — but we accept it cleanly so plugins
            // compiled against the latest header link and run
            // without surfacing an "unhandled NPPM_*" warning at
            // every call.
            tracing::trace!("NPPM_DISABLEAUTOUPDATE: no-op (Code++ has no auto-update)");
            0
        }

        NPPM_ISDOCSWITCHERSHOWN => isize::from(services.is_doc_switcher_shown()),

        NPPM_SHOWDOCSWITCHER => {
            // lparam: BOOL — TRUE shows, FALSE hides. Returns TRUE
            // whatever happens, as Notepad++ does (measured). Code++ has
            // no such panel, and `NPPM_ISDOCSWITCHERSHOWN` says so. Until
            // Phase 5 this read wparam and answered the state before.
            services.set_doc_switcher_shown(lparam != 0);
            1
        }

        NPPM_DOCSWITCHERDISABLECOLUMN => {
            // lparam: BOOL — TRUE hides the extension column, the first
            // of the two; the path column has a message of its own. No
            // such panel here: TRUE, as Notepad++ answers (measured).
            services.doc_switcher_disable_column(0, lparam != 0);
            1
        }

        NPPM_DOCLISTDISABLEPATHCOLUMN => {
            services.doc_switcher_disable_column(1, lparam != 0);
            1
        }

        NPPM_GETLINENUMBERWIDTHMODE => services.line_number_width_mode() as isize,

        NPPM_SETLINENUMBERWIDTHMODE => {
            // wparam: `LINENUMWIDTH_DYNAMIC` (0) or
            // `LINENUMWIDTH_CONSTANT` (1). Returns 1 on success,
            // 0 on unknown mode. The cast to i32 is safe: valid
            // values are tightly bounded.
            isize::from(services.set_line_number_width_mode(wparam as i32))
        }

        NPPM_GETNBUSERLANG => {
            // Returns the count of User Defined Languages. lParam is an
            // optional `int*` OUT for the command their menu rows count
            // from, which Notepad++ writes whenever it is not NULL.
            if lparam != 0 {
                // SAFETY: plugin promises a non-NULL lparam is a valid
                // `int*` it owns. write_unaligned for the same reason as
                // NPPM_GETCURRENTSCINTILLA above.
                unsafe {
                    core::ptr::write_unaligned(lparam as *mut i32, IDM_LANG_USER);
                }
            }
            services.user_lang_count() as isize
        }

        NPPM_TRIGGERTABBARCONTEXTMENU => {
            // wparam: view (0 = primary, 1 = secondary).
            // lparam: tab index (or `-1` for "use the active
            // tab"). Returns BOOL — TRUE if the menu opened.
            //
            // Code++ doesn't ship a tab-bar context menu yet
            // (Phase 4 polish), so this is a no-op returning
            // FALSE. The dispatcher still routes the call
            // through `services` so the host gets the chance
            // to log / record the request, and so a future
            // implementation has a single place to wire up.
            isize::from(services.trigger_tab_context_menu(wparam as i32, lparam as i32))
        }

        NPPM_REMOVESHORTCUTBYCMDID => {
            // wparam: cmd id whose binding to remove.
            // lparam: unused.
            // Returns: TRUE if a binding existed and was
            // removed, FALSE otherwise. Same `wparam as i32`
            // truncation parity with N++ — cmd ids are u16 in
            // Win32, well below i32::MAX.
            //
            // A plugin command only. Notepad++ acts on plugin commands
            // only too, though it answers TRUE for any id but 0,
            // whether or not anything was removed. Any other id is one
            // of Code++'s own commands, or names one by its low 16 bits
            // on Win32, and a plugin could strip Code++'s own shortcuts
            // with it — as it could until Phase 5 (DESIGN.md §7.4).
            let cmd_id = wparam as i32;
            if !is_plugin_cmd_id(cmd_id) {
                return Some(0);
            }
            isize::from(services.remove_shortcut_for_cmd_id(cmd_id))
        }

        NPPM_GETSHORTCUTBYCMDID => {
            // wparam: cmd id whose binding the plugin wants.
            // lparam: ShortcutKey* OUT (4 bytes — see ffi.rs).
            // Returns: TRUE if a binding exists, FALSE
            // otherwise. The out-buffer is left untouched on
            // FALSE so a plugin can't read a misleading value
            // from a partial write.
            //
            // Reject NULL / negative lparam up front — a
            // negative isize would cast to a high-address
            // kernel-mode pointer on Win64 and crash the host
            // on `write_unaligned`. Same kernel-mode-pointer
            // guard the cmd-id allocator and `NPPM_MSGTOPLUGIN`
            // already use.
            //
            // A plugin command only, as in Notepad++: until Phase 5
            // any other id was looked up in Win32's accelerator table,
            // where a number of Code++'s own answered with one of its
            // shortcuts (DESIGN.md §7.4).
            let cmd_id = wparam as i32;
            if !is_plugin_cmd_id(cmd_id) || lparam <= 0 {
                return Some(0);
            }
            let Some(shortcut) = services.shortcut_for_cmd_id(cmd_id) else {
                return Some(0);
            };
            // SAFETY: plugin promises lparam is a valid
            // `ShortcutKey*` it owns for the duration of the
            // call. `ShortcutKey` is `#[repr(C)]` with four
            // 1-byte fields — total 4 bytes, no alignment
            // concerns. `write_unaligned` defends against a
            // buggy plugin's misaligned pointer.
            unsafe {
                core::ptr::write_unaligned(lparam as *mut crate::ffi::ShortcutKey, shortcut);
            }
            1
        }

        // RUNCOMMAND_USER family: the active buffer's path, in five
        // parts. Notepad++'s contract, measured: TRUE and the answer if
        // it fits the plugin's buffer, NUL included; FALSE and nothing
        // written if not. A capacity is taken as stated, so a path of
        // any length reaches a buffer that holds it. Notepad++ takes a
        // capacity of 0 as "large enough" and writes without a bound;
        // 0 here is `MAX_PATH`, the buffer the plugins that pass 0 were
        // written for, which no path Notepad++ holds overruns.
        NPPM_GETFULLCURRENTPATH
        | NPPM_GETCURRENTDIRECTORY
        | NPPM_GETFILENAME
        | NPPM_GETNAMEPART
        | NPPM_GETEXTPART => {
            // Notepad++ answers TRUE for a NULL lparam and writes
            // nothing; FALSE says the same thing more plainly, and a
            // negative one is a kernel-range pointer.
            if lparam <= 0 {
                return Some(0);
            }
            let Some(name) = services.buffer_path_name(services.current_buffer_id()) else {
                return Some(0);
            };
            let Some(answer) = path_message_answer(msg, &name) else {
                return Some(0);
            };
            // SAFETY: the plugin promises lparam points to a wide
            // buffer of `wparam` TCHARs, or of `MAX_PATH` when it
            // passes 0; nothing is written past that.
            let cap = path_capacity(wparam);
            isize::from(unsafe { write_wide_if_fits(lparam as *mut u16, cap, &answer) })
        }

        // RUNCOMMAND_USER family: the text at the caret. The path
        // messages' contract, measured for these too, except that
        // NPPM_GETFILENAMEATCURSOR refuses a capacity of 0, as Notepad++
        // does. Both checks come before the host is asked, so a request
        // refused by either selects nothing. One refused because the
        // answer does not fit has had the word selected already, as in
        // Notepad++: the answer's length is known only once it is read.
        NPPM_GETCURRENTWORD | NPPM_GETCURRENTLINESTR | NPPM_GETFILENAMEATCURSOR => {
            if lparam <= 0 || (msg == NPPM_GETFILENAMEATCURSOR && wparam == 0) {
                return Some(0);
            }
            let which = match msg {
                NPPM_GETCURRENTWORD => CursorText::Word,
                NPPM_GETCURRENTLINESTR => CursorText::Line,
                _ => CursorText::FileName,
            };
            let answer = services.cursor_text(which);
            // Not `path_capacity`: a capacity up to the 2048 units an
            // answer and its NUL can need is the plugin's to state here.
            // The editor bounds the answer; the clamp bounds the write
            // whatever a host answers.
            let cap =
                if wparam == 0 { MAX_PATH_TCHARS } else { wparam }.min(CURSOR_TEXT_MAX_UNITS + 1);
            // SAFETY: the plugin promises lparam points to a wide buffer
            // of `wparam` TCHARs, or of `MAX_PATH` when it passes 0;
            // nothing is written unless the answer and its NUL fit.
            isize::from(unsafe { write_wide_if_fits(lparam as *mut u16, cap, &answer) })
        }
        NPPM_GETCURRENTLINE => services.caret_line_column().0,
        NPPM_GETCURRENTCOLUMN => services.caret_line_column().1,

        // RUNCOMMAND_USER family: the two host-environment queries,
        // with the path messages' contract above, measured for these
        // two as well. Until Phase 5 they cut a path too long for the
        // buffer short and answered TRUE, so a plugin was handed a
        // different directory as if it were the right one, and they
        // refused a capacity of 0. Notepad++ reads its own path into a
        // `MAX_PATH` buffer, which cuts a longer one short (read from
        // its source); Code++ answers it whole to a buffer that holds it.
        NPPM_GETNPPDIRECTORY | NPPM_GETNPPFULLFILEPATH => {
            if lparam <= 0 {
                return Some(0);
            }
            let resolved = if msg == NPPM_GETNPPDIRECTORY {
                services.program_dir()
            } else {
                services.program_path()
            };
            let Some(path) = resolved else {
                // No configuration folder, or `current_exe()` can't
                // be probed (sandboxed runner, denied
                // `/proc/self/exe`, …). Report failure rather than
                // handing back a guessed path.
                return Some(0);
            };
            // As for the path messages: no answer for a path that is
            // not valid Unicode, rather than another path.
            let Some(path) = path.to_str() else {
                return Some(0);
            };
            // SAFETY: as for the path messages above.
            let cap = path_capacity(wparam);
            isize::from(unsafe { write_wide_if_fits(lparam as *mut u16, cap, path) })
        }

        // Known NPPM_* range, but no v1 implementation. Plugins that
        // depend on the real semantics of these messages will see
        // sensible defaults (zero) and a log entry.
        CODEPPM_SETCLIPBOARD => {
            // Code++ extension. wparam: unused. lparam: pointer to a
            // `ClipboardSetRequest`. Returns 1 if the clipboard now
            // holds the payload, 0 on bad arguments / empty set /
            // backend failure. Runs inline — `set_clipboard` does no
            // nested modal pump, so returning a synchronous result is
            // safe under the live host borrow.
            if lparam == 0 {
                return Some(0);
            }
            let req = lparam as *const crate::codepp_ext::ClipboardSetRequest;
            // SAFETY: plugin promises `req` points to a valid
            // `ClipboardSetRequest` it owns for the call. Fields are read
            // via `addr_of!` + `read_unaligned` so no aligned reference
            // to a possibly-unaligned plugin field is ever formed.
            let (count, entries_ptr) = unsafe {
                (
                    core::ptr::read_unaligned(core::ptr::addr_of!((*req).count)),
                    core::ptr::read_unaligned(core::ptr::addr_of!((*req).entries)),
                )
            };
            if count > MAX_CLIP_ENTRIES {
                tracing::warn!(
                    count = count,
                    cap = MAX_CLIP_ENTRIES,
                    "CODEPPM_SETCLIPBOARD: rejecting unreasonable entry count",
                );
                return Some(0);
            }
            // `entries_ptr.add(i)` on a null pointer is UB even for a
            // read; reject a positive count with a null array. `count==0`
            // never enters the loop, so a null array is a harmless
            // degenerate "set nothing".
            if count > 0 && entries_ptr.is_null() {
                return Some(0);
            }
            let mut payloads: Vec<(u32, Vec<u8>)> = Vec::with_capacity(count);
            // Aggregate byte budget across the whole request, not just
            // per-entry: with a 16-entry cap and a 256 MiB per-entry cap
            // an unchecked call could still force ~4 GiB of copies. Bound
            // the *sum* at one per-entry cap so a single call can't be
            // used to pressure host memory.
            let mut total_bytes: usize = 0;
            for i in 0..count {
                // SAFETY: `entries_ptr` points to `count` `ClipEntry`
                // records per the plugin contract; each field read
                // unaligned. `data`'s bytes are copied into an owned
                // buffer here so the plugin may free its allocation the
                // moment `SendMessage` returns.
                let entry = unsafe { entries_ptr.add(i) };
                let (format, data_ptr, data_len) = unsafe {
                    (
                        core::ptr::read_unaligned(core::ptr::addr_of!((*entry).format)),
                        core::ptr::read_unaligned(core::ptr::addr_of!((*entry).data)),
                        core::ptr::read_unaligned(core::ptr::addr_of!((*entry).data_len)),
                    )
                };
                if data_ptr.is_null() || data_len == 0 {
                    // Degenerate entry — skip rather than reject the
                    // whole set (a caller may leave a format empty).
                    continue;
                }
                // Per-entry and running-total caps (the running total
                // also subsumes the per-entry check, but keep both for a
                // clear log at the point each limit trips).
                total_bytes = total_bytes.saturating_add(data_len);
                if data_len > MAX_PLUGIN_PAYLOAD_BYTES || total_bytes > MAX_PLUGIN_PAYLOAD_BYTES {
                    tracing::warn!(
                        data_len = data_len,
                        total_bytes = total_bytes,
                        cap = MAX_PLUGIN_PAYLOAD_BYTES,
                        "CODEPPM_SETCLIPBOARD: rejecting oversized payload",
                    );
                    return Some(0);
                }
                let bytes = unsafe { core::slice::from_raw_parts(data_ptr, data_len) }.to_vec();
                payloads.push((format, bytes));
            }
            if payloads.is_empty() {
                return Some(0);
            }
            isize::from(services.set_clipboard(&payloads))
        }
        CODEPPM_EXPORTSAVEDIALOG => {
            // Code++ extension. wparam: unused. lparam: pointer to an
            // `ExportSaveRequest`. Returns 1 = accepted (the host will
            // pop a Save-As dialog after this dispatch returns), 0 = bad
            // arguments. Fire-and-forget: the chosen path is never
            // returned to the plugin — an inline modal that could return
            // it would re-enter the pump under the live host borrow.
            if lparam == 0 {
                return Some(0);
            }
            let req = lparam as *const crate::codepp_ext::ExportSaveRequest;
            // SAFETY: same contract as the SETCLIPBOARD arm above.
            let (data_ptr, data_len, name_ptr, kind) = unsafe {
                (
                    core::ptr::read_unaligned(core::ptr::addr_of!((*req).data)),
                    core::ptr::read_unaligned(core::ptr::addr_of!((*req).data_len)),
                    core::ptr::read_unaligned(core::ptr::addr_of!((*req).suggested_name)),
                    core::ptr::read_unaligned(core::ptr::addr_of!((*req).kind)),
                )
            };
            if data_ptr.is_null() || data_len == 0 {
                return Some(0);
            }
            if data_len > MAX_PLUGIN_PAYLOAD_BYTES {
                tracing::warn!(
                    data_len = data_len,
                    cap = MAX_PLUGIN_PAYLOAD_BYTES,
                    "CODEPPM_EXPORTSAVEDIALOG: rejecting oversized payload",
                );
                return Some(0);
            }
            // Copy the bytes out before returning — the plugin owns the
            // buffer only for the duration of the call.
            let data = unsafe { core::slice::from_raw_parts(data_ptr, data_len) }.to_vec();
            let suggested_name = if name_ptr.is_null() {
                String::new()
            } else {
                // SAFETY: plugin promises a null-terminated wide string.
                unsafe { wide_ptr_to_string(name_ptr) }
            };
            services.queue_export_save(data, suggested_name, kind);
            1
        }
        _ => {
            tracing::warn!(msg = msg, "unhandled NPPM_*");
            0
        }
    })
}

/// Decode a null-terminated wide-char string at `p` into an owned
/// `String`. Bounded to `MAX_PATH_TCHARS` units to keep a missing
/// terminator from running off into arbitrary memory; truncation is
/// preferable to a buffer over-read.
///
/// Returns the empty string if the wide payload contains unpaired
/// surrogates: `from_utf16_lossy` would silently substitute U+FFFD
/// for each bad surrogate, which on a path-typed payload would
/// reroute the open to a *different* valid path that shares the
/// non-surrogate prefix. Empty-string return makes the caller's
/// error path hit (it null-checks the result before forwarding).
/// A caller to which `""` is a value like any other uses
/// [`decode_wide_ptr`], which tells the two apart.
///
/// # Safety
///
/// `p` must be either NULL or a valid pointer to a null-terminated
/// (or at-least-`MAX_PATH_TCHARS`-long) sequence of `u16` values.
unsafe fn wide_ptr_to_string(p: *const u16) -> String {
    unsafe { decode_wide_ptr(p) }.unwrap_or_default()
}

/// [`wide_ptr_to_string`], answering `None` for a string it refuses to
/// decode — one holding an unpaired surrogate, or a U+FFFD, which it
/// cannot tell from one — where `wide_ptr_to_string` answers `""`. A
/// NULL `p` reads as `Some("")`, as it does there. For a lookup, where
/// `""` is a name like any other and must not stand in for "could not
/// read it".
///
/// # Safety
///
/// As for [`wide_ptr_to_string`].
unsafe fn decode_wide_ptr(p: *const u16) -> Option<String> {
    if p.is_null() {
        return Some(String::new());
    }
    // SAFETY: the caller's contract; the read stops at the first NUL and
    // after MAX_PATH_TCHARS units, keeping those units when it finds none.
    let units = match unsafe { wide_units(p, MAX_PATH_TCHARS - 1) } {
        Ok(units) | Err(units) => units,
    };
    strict_utf16(&units)
}

/// The NUL-terminated wide string a plugin passed at `p`, read whole: up
/// to [`MAX_PLUGIN_PATH_UNITS`] units, the NUL not counted, so a path as
/// long as any Windows takes is read in full. `None` for NULL, for a
/// string with no NUL within that bound, and for one [`strict_utf16`]
/// refuses to decode. For a value acted on whole, a path above all: the
/// reader [`wide_ptr_to_string`] uses stops at `MAX_PATH_TCHARS` units and
/// hands back what it read, and a path cut short names another file,
/// which `NPPM_SAVECURRENTFILEAS` would have written to. Until Phase 5
/// every path message read its path that way.
///
/// # Safety
///
/// `p` must be NULL, or valid to read up to and including its first NUL
/// or for `MAX_PLUGIN_PATH_UNITS + 1` units, whichever comes first.
unsafe fn decode_whole_wide_ptr(p: *const u16) -> Option<String> {
    if p.is_null() {
        return None;
    }
    // SAFETY: the caller's contract; the read stops at the first NUL and
    // after MAX_PLUGIN_PATH_UNITS + 1 units.
    let Ok(units) = (unsafe { wide_units(p, MAX_PLUGIN_PATH_UNITS) }) else {
        tracing::debug!(
            max = MAX_PLUGIN_PATH_UNITS,
            "plugin-supplied wide string has no NUL within the bound; rejecting",
        );
        return None;
    };
    strict_utf16(&units)
}

/// The string a message's pointer argument names, read whole
/// ([`decode_whole_wide_ptr`]). `None` for NULL, a kernel-range pointer,
/// an empty string, and a string the reader refuses. A negative pointer
/// is a kernel-range one in a 64-bit process, which every such guard in
/// the dispatcher assumes.
///
/// # Safety
///
/// As for [`decode_whole_wide_ptr`], for a positive `raw`.
unsafe fn plugin_string(raw: isize) -> Option<String> {
    if raw <= 0 {
        return None;
    }
    // SAFETY: the caller's contract, for the positive `raw` this is.
    unsafe { decode_whole_wide_ptr(raw as *const u16) }.filter(|s| !s.is_empty())
}

/// The path a path message's pointer argument names: [`plugin_string`],
/// as a path. A path message answers FALSE for each `None` and acts on
/// nothing.
///
/// # Safety
///
/// As for [`plugin_string`].
unsafe fn plugin_path(raw: isize) -> Option<PathBuf> {
    // SAFETY: the caller's contract, which is `plugin_string`'s.
    unsafe { plugin_string(raw) }.map(PathBuf::from)
}

/// The units of the NUL-terminated wide string at `p`, the NUL not
/// included, reading at most `max_len + 1` of them: `Ok` when the NUL is
/// among them, and `Err` with all `max_len + 1` when it is not.
///
/// # Safety
///
/// `p` must be valid to read up to and including its first NUL or for
/// `max_len + 1` units, whichever comes first.
unsafe fn wide_units(p: *const u16, max_len: usize) -> Result<Vec<u16>, Vec<u16>> {
    let mut units = Vec::with_capacity(64);
    for i in 0..=max_len {
        // SAFETY: the caller's contract: `i` is at most `max_len`, and no
        // unit is read past the first NUL.
        let c = unsafe { *p.add(i) };
        if c == 0 {
            return Ok(units);
        }
        units.push(c);
    }
    Err(units)
}

/// `units` as a `String`, or `None` if they hold an unpaired surrogate,
/// or a U+FFFD, which the decode cannot tell from one.
fn strict_utf16(units: &[u16]) -> Option<String> {
    let s = String::from_utf16_lossy(units);
    if s.contains('\u{FFFD}') {
        // Reject rather than mangle: a path with a substituted
        // U+FFFD might resolve to a different file than the plugin
        // intended, and the dispatcher routes path-typed payloads
        // straight into open_file/save_current_as and the like.
        tracing::warn!(
            len = units.len(),
            "plugin-supplied wide string contained invalid surrogates; rejecting",
        );
        return None;
    }
    Some(s)
}

/// The command id `NPPM_MENUCOMMAND` uses for the `index`-th User
/// Defined Language, inverted: `Some(index)` for an id strictly between
/// [`IDM_LANG_USER`] and [`IDM_LANG_USER_LIMIT`], as Notepad++'s own
/// command handler takes them, and `None` for any other id.
/// `IDM_LANG_USER` itself is Notepad++'s unnamed User Defined Language,
/// which Code++ does not have, and goes to the menu with the rest.
fn user_lang_menu_index(cmd_id: i32) -> Option<usize> {
    if cmd_id > IDM_LANG_USER && cmd_id < IDM_LANG_USER_LIMIT {
        usize::try_from(cmd_id - IDM_LANG_USER - 1).ok()
    } else {
        None
    }
}

/// The `NPPM_SETBUFFERFORMAT` format an Edit → EOL Conversion command
/// converts to: [`WIN_FORMAT`] for [`IDM_FORMAT_TODOS`], [`UNIX_FORMAT`]
/// for [`IDM_FORMAT_TOUNIX`], [`MAC_FORMAT`] for [`IDM_FORMAT_TOMAC`], and
/// `None` for any other command. Notepad++ converts the current buffer for
/// these whatever its format already is (its `NppCommands.cpp`), and so
/// does the conversion they reach here.
const fn eol_conversion_format(cmd_id: i32) -> Option<i32> {
    match cmd_id {
        IDM_FORMAT_TODOS => Some(WIN_FORMAT),
        IDM_FORMAT_TOUNIX => Some(UNIX_FORMAT),
        IDM_FORMAT_TOMAC => Some(MAC_FORMAT),
        _ => None,
    }
}

/// [`L_USER`]'s name or description: `base`, followed by ` - ` and the
/// current buffer's User Defined Language when it is in one, Notepad++'s
/// rule. The suffix names the *current* buffer's UDL whichever buffer the
/// plugin has in mind, since the message carries only a language.
fn user_lang_label(base: &'static str, udl: Option<String>) -> Cow<'static, str> {
    match udl {
        Some(name) => Cow::Owned(format!("{base} - {name}")),
        None => Cow::Borrowed(base),
    }
}

/// Shared body for `NPPM_GETLANGUAGENAME` / `NPPM_GETLANGUAGEDESC`.
/// Implements the N++ contract: `lparam == 0` means "probe — return
/// the number of TCHARs the host will write, not counting the NUL";
/// otherwise write up to `MAX_PATH_TCHARS` units, the NUL included,
/// into the plugin's buffer and return the count written, again not
/// counting the NUL. A plugin allocates the probe plus one, as the
/// header tells it to. `None` (unknown lang) counts as an empty name:
/// zero on both, and a lone NUL written, so the plugin's buffer holds
/// a string rather than whatever was in it.
///
/// Until Phase 5 both counts included the NUL, one more than
/// Notepad++'s header says, so a plugin that kept the count as the
/// string's length kept the NUL with it.
///
/// Probe and write must agree on the same number for the protocol
/// to hold: a plugin that allocates `probe + 1` units expects the
/// write to fit in them. So both report the name as [`lang_label_cut`]
/// leaves it: cut to `MAX_PATH_TCHARS - 1` units, which a User Defined
/// Language's name, taken from its file, can exceed.
fn write_lang_string_with_probe(name: Option<&str>, lparam: isize) -> isize {
    let name = lang_label_cut(name.unwrap_or(""));
    if lparam == 0 {
        name.encode_utf16().count() as isize
    } else {
        // SAFETY: per the documented ABI, plugin promises `lparam`
        // points to a wide buffer of at least `MAX_PATH_TCHARS`
        // (260) units. `lang_label_cut` left the name short enough
        // for it and its NUL, so the write always happens.
        unsafe { write_wide_if_fits(lparam as *mut u16, MAX_PATH_TCHARS, name) };
        name.encode_utf16().count() as isize
    }
}

/// `name` as [`write_lang_string_with_probe`] hands it over: up to its
/// first NUL, which ends the string a plugin reads, and then the longest
/// run of whole characters that fits in `MAX_PATH_TCHARS - 1` UTF-16
/// units, leaving the last for the NUL. Cutting between characters keeps
/// a surrogate pair whole, where a cut by unit could leave its first
/// half at the end.
fn lang_label_cut(name: &str) -> &str {
    let name = name.split('\0').next().unwrap_or_default();
    let mut units = 0;
    for (at, c) in name.char_indices() {
        units += c.len_utf16();
        if units > MAX_PATH_TCHARS - 1 {
            return &name[..at];
        }
    }
    name
}

/// The capacity the `RUNCOMMAND_USER` path messages write within, from
/// the plugin's `wparam`: `MAX_PATH` for 0, as above, and otherwise the
/// capacity as the plugin states it, as Notepad++ takes it. A path of
/// any length reaches a buffer that holds it. A plugin that states a
/// byte count for a `MAX_PATH` buffer is overrun by a path longer than
/// its buffer, which no file Notepad++ opens has; that is the plugin's
/// bug (DESIGN.md §6.5).
fn path_capacity(wparam: usize) -> usize {
    if wparam == 0 {
        MAX_PATH_TCHARS
    } else {
        wparam
    }
}

/// The answer of an `NPPM_GETFULLPATHFROMBUFFERID` probe, a NULL
/// lParam: the buffer it named, the length it answered, the NUL not
/// counted, and the plugin the host took the probe for
/// ([`crate::calling_plugin`]).
#[derive(Clone, Copy)]
struct FullPathProbe {
    id: isize,
    len: usize,
    caller: Option<usize>,
}

std::thread_local! {
    /// The last [`NPPM_GETFULLPATHFROMBUFFERID`] probe on this thread,
    /// for the message after it alone: [`dispatch_nppm`] takes it as
    /// every NPPM message arrives, and leaves one only when that message
    /// is a probe. A write of the same buffer straight after its probe,
    /// taken for the same plugin's, writes up to the length the probe
    /// answered, the buffer the plugin was told to allocate; any other
    /// write, `MAX_PATH`. Per thread, since a probe on one thread says
    /// nothing about a buffer passed on another.
    ///
    /// The host cannot tell who sent a message it does not see, so a
    /// probe still reaches past what the host does between messages: a
    /// `SCI_*` message, a command posted to the main window. The caller
    /// keeps another plugin's code from taking it there whenever the host
    /// knows whose code is running: off Windows for the first 128 plugins
    /// found, whose every message comes by a route that names its plugin,
    /// and on Windows while the host is calling into a plugin.
    static FULL_PATH_PROBE: Cell<Option<FullPathProbe>> = const { Cell::new(None) };
}

/// A save a plugin asks for with one of the four `NPPM_SAVE*` messages,
/// as [`plugin_save`] reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginSave {
    /// `NPPM_SAVECURRENTFILE`: the current buffer, to its own file.
    Current,
    /// `NPPM_SAVECURRENTFILEAS` with `asCopy` FALSE: the current buffer,
    /// to this path, which becomes its file.
    CurrentAs(PathBuf),
    /// `NPPM_SAVEFILE`: the open buffer whose file this path names,
    /// wherever it is in the tab order.
    File(PathBuf),
    /// `NPPM_SAVEALLFILES`: every buffer that has a file.
    All,
}

/// The save `(msg, wparam, lparam)` asks for, when it is one a host makes
/// itself, before [`dispatch_nppm`] and outside the borrow of its state
/// that a dispatch holds.
///
/// A save tells plugins `NPPN_FILEBEFORESAVE` before it reads the buffer,
/// and their handlers call back into the host, so it cannot be made from
/// inside a dispatch: the host's state is borrowed there for the whole of
/// it. A host asks this first and, for `Some`, makes the save through its
/// announced save path and answers the message itself, as Notepad++ does
/// inside the plugin's `SendMessage` (measured, 8.9.8.1). Handed to
/// [`dispatch_nppm`] instead, the four messages still save, through
/// [`HostServices`], with both notifications queued for after the write.
///
/// `None` for every other message, and for what the dispatcher answers
/// itself: `NPPM_SAVECURRENTFILEAS` with `asCopy` TRUE, which is a copy
/// and is not announced (in Notepad++ neither, measured), and a path that
/// cannot be read whole ([`plugin_path`]), which answers 0.
///
/// The host holds what this returns until it has answered the message
/// ([`PluginSaveMessage`]).
///
/// # Safety
///
/// As for [`dispatch_nppm`]: `lparam` is the plugin's pointer for the
/// message `msg`.
#[must_use]
pub unsafe fn plugin_save(msg: u32, wparam: usize, lparam: isize) -> Option<PluginSaveMessage> {
    let save = match msg {
        NPPM_SAVECURRENTFILE => PluginSave::Current,
        NPPM_SAVEALLFILES => PluginSave::All,
        // SAFETY: the caller's contract: lparam is the message's path.
        NPPM_SAVECURRENTFILEAS if wparam == 0 => {
            PluginSave::CurrentAs(unsafe { plugin_path(lparam) }?)
        }
        // SAFETY: as above.
        NPPM_SAVEFILE => PluginSave::File(unsafe { plugin_path(lparam) }?),
        _ => return None,
    };
    // As `dispatch_nppm` does for the messages it is handed: the probe
    // before this message does not hold through it, and none is left
    // when it ends.
    FULL_PATH_PROBE.set(None);
    Some(PluginSaveMessage {
        save,
        _ends_the_probe: NextProbe(None),
    })
}

/// A plugin's save message while its host answers it: the save it asks
/// for ([`plugin_save`]).
///
/// A save ends the `NPPM_GETFULLPATHFROMBUFFERID` probe on its thread, as
/// every NPPM message does: a Save As can give the probed buffer another
/// path. The probe is ended as the message arrives and again when this is
/// dropped, however the save ends, since the save runs plugin code, and
/// a probe sent from a notification handler there must not outlive the
/// message. So a host keeps this until it has its answer.
#[must_use = "hold it until the message is answered"]
pub struct PluginSaveMessage {
    save: PluginSave,
    _ends_the_probe: NextProbe,
}

impl PluginSaveMessage {
    /// The save the message asks for.
    #[must_use]
    pub fn save(&self) -> &PluginSave {
        &self.save
    }
}

/// `NPPM_DARKMODESUBCLASSANDTHEME`, read before [`dispatch_nppm`] by a
/// host that styles a plugin's dialog itself: on Windows, where styling a
/// control sends it messages its plugin may answer with messages of its
/// own to the host, so it cannot run inside a dispatch. `None` for every
/// other message.
///
/// As for a save ([`plugin_save`]), the `NPPM_GETFULLPATHFROMBUFFERID`
/// probe before this message does not hold through it, and one a plugin's
/// handler sends while its controls are styled ends with it. The host
/// holds what this returns until it has answered the message.
#[must_use]
pub fn plugin_dark_mode_theme(
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> Option<PluginDarkModeMessage> {
    if msg != NPPM_DARKMODESUBCLASSANDTHEME {
        return None;
    }
    FULL_PATH_PROBE.set(None);
    Some(PluginDarkModeMessage {
        // The flags are a `ULONG`; a wider value names no flags.
        flags: u32::try_from(wparam).unwrap_or(0),
        window: lparam,
        _ends_the_probe: NextProbe(None),
    })
}

/// An `NPPM_DARKMODESUBCLASSANDTHEME` a host answers itself, as
/// [`plugin_dark_mode_theme`] reads it.
pub struct PluginDarkModeMessage {
    flags: u32,
    window: isize,
    _ends_the_probe: NextProbe,
}

impl PluginDarkModeMessage {
    /// What the plugin asks for, `wParam`.
    #[must_use]
    pub fn flags(&self) -> u32 {
        self.flags
    }

    /// The dialog, `lParam`, as the plugin passed it: a handle the host
    /// has yet to check.
    #[must_use]
    pub fn window(&self) -> isize {
        self.window
    }
}

/// The menu command `(msg, wparam, lparam)` asks for, when it is a message
/// a host carries out itself, before [`dispatch_nppm`] and outside the
/// borrow of its state that a dispatch holds.
///
/// Two messages ask for one, and Notepad++ treats them alike:
/// `NPPM_MENUCOMMAND`, whose `lParam` is the id, and a `WM_COMMAND` sent
/// to the main window, whose `wParam` holds it in the low word. Both run
/// the command before the plugin's `SendMessage` returns (measured,
/// 8.9.9.1): a plugin asks for a new tab and writes into it on the next
/// line. A command runs plugin code, the notifications of what it changed,
/// and can put up a dialog, so it cannot be run from inside a dispatch.
/// Handed to [`dispatch_nppm`] instead, `NPPM_MENUCOMMAND` still reaches
/// [`HostServices::menu_command`].
///
/// `None` for every other message. On Windows a `WM_COMMAND` reaches the
/// main window's own procedure, which reads it without this.
///
/// The host holds what this returns until the command has run
/// ([`PluginCommandMessage`]).
#[must_use]
pub fn plugin_command(msg: u32, wparam: usize, lparam: isize) -> Option<PluginCommandMessage> {
    match msg {
        NPPM_MENUCOMMAND => {
            // As `dispatch_nppm` does for the messages it is handed.
            FULL_PATH_PROBE.set(None);
            Some(PluginCommandMessage {
                // The whole `int`, as Notepad++ reads it.
                id: lparam as i32,
                _ends_the_probe: Some(NextProbe(None)),
            })
        }
        // Not an NPPM message, so it leaves the probe alone, as on
        // Windows, where the dispatcher never sees it.
        crate::ffi::WM_COMMAND => Some(PluginCommandMessage {
            id: (wparam & 0xFFFF) as i32,
            _ends_the_probe: None,
        }),
        _ => None,
    }
}

/// The most `NPPM_MSGTOPLUGIN` relays inside one another on a thread.
///
/// Two plugins that answer each other's message with one of their own
/// would otherwise recurse until the stack ran out, which ends the
/// process, as it does in Notepad++, where nothing bounds it (read from
/// its source).
pub const MAX_RELAY_DEPTH: usize = 8;

thread_local! {
    /// The relays under way on this thread ([`PluginRelayMessage::deliver`]).
    static RELAY_DEPTH: Cell<usize> = const { Cell::new(0) };
}

/// The inter-plugin message `(msg, wparam, lparam)` is, when it is
/// `NPPM_MSGTOPLUGIN`: one a host relays itself, before [`dispatch_nppm`]
/// and outside the borrow of its state that a dispatch holds.
///
/// The target's `messageProc` runs inside the relay, and a plugin
/// written for Notepad++ answers it by sending the host messages of its
/// own; inside a dispatch, those would find the host's state borrowed.
/// So a host asks this first and, for `Some`, finds the target by
/// [`PluginRelayMessage::target_module`] under a borrow that has ended
/// by the time it calls [`PluginRelayMessage::deliver`]. Handed to
/// [`dispatch_nppm`] instead, the message still reaches
/// [`HostServices::forward_plugin_message`].
///
/// `None` for every other message.
///
/// # Safety
///
/// As for [`dispatch_nppm`]: `wparam` is the plugin's pointer for the
/// message `msg`.
#[must_use]
pub unsafe fn plugin_relay(msg: u32, wparam: usize, lparam: isize) -> Option<PluginRelayMessage> {
    if msg != NPPM_MSGTOPLUGIN {
        return None;
    }
    // As `dispatch_nppm` does for the messages it is handed: the probe
    // before this message does not hold through it.
    FULL_PATH_PROBE.set(None);
    // A NULL or negative `lparam` names no struct the target could read,
    // and is relayed to nobody, as `dispatch_nppm` refuses it.
    let target = if lparam <= 0 {
        None
    } else {
        // SAFETY: the caller's contract: `wparam` names a NUL-terminated
        // wide string, read whole.
        unsafe { plugin_string(wparam.cast_signed()) }
    };
    Some(PluginRelayMessage {
        target,
        wparam,
        lparam,
        _ends_the_probe: NextProbe(None),
    })
}

/// A plugin's `NPPM_MSGTOPLUGIN` while its host relays it
/// ([`plugin_relay`]).
///
/// It ends the `NPPM_GETFULLPATHFROMBUFFERID` probe on its thread as
/// every NPPM message does, for the reason [`PluginSaveMessage`] gives:
/// once as it arrives, and again when this is dropped, since the target
/// is plugin code.
#[must_use = "relay it with deliver"]
pub struct PluginRelayMessage {
    target: Option<String>,
    wparam: usize,
    lparam: isize,
    _ends_the_probe: NextProbe,
}

impl PluginRelayMessage {
    /// The file name of the plugin the message is for, to be compared
    /// exactly with each loaded plugin's: `None` when it names none, or
    /// carries no struct to relay.
    #[must_use]
    pub fn target_module(&self) -> Option<&str> {
        self.target.as_deref()
    }

    /// Relay the message to `target`, the loaded plugin the host found
    /// by [`Self::target_module`], and answer it as Notepad++ does
    /// (measured, 8.9.9.1): 1 when it was relayed, whatever the target's
    /// `messageProc` answered, and 0 when there was no target. Past
    /// [`MAX_RELAY_DEPTH`] relays inside one another on the thread it is
    /// not relayed, and answers 0.
    ///
    /// # Safety
    ///
    /// The host holds no borrow of its state that the target's messages
    /// would take again; the sender keeps both arguments live for its
    /// `SendMessage`, which is the plugins' contract with each other.
    ///
    /// `target` is what the host found for [`Self::target_module`], and
    /// `None` when it found nothing, or could not look, its state being
    /// out of reach where the message was sent; the message then reaches
    /// nobody, with a line in the log.
    #[must_use = "the answer to the plugin's message"]
    pub unsafe fn deliver(&self, target: Option<crate::PluginMessageProc>) -> isize {
        match (target, &self.target) {
            // SAFETY: the caller's contract.
            (Some(target), Some(_)) => {
                isize::from(unsafe { relay_to(target, self.wparam, self.lparam) })
            }
            (None, Some(module)) => {
                // Debug-escaped: the name is the plugin's.
                tracing::debug!(
                    target = ?module,
                    "NPPM_MSGTOPLUGIN reached nobody: no such plugin loaded, or the host's \
                     state out of reach where it was sent",
                );
                0
            }
            _ => 0,
        }
    }
}

/// Call `target`'s `messageProc` with `NPPM_MSGTOPLUGIN` and the sender's
/// two arguments, as Notepad++ relays the message, unless
/// [`MAX_RELAY_DEPTH`] relays are already under way inside one another on
/// this thread. `true` when it was called; the target's own answer is not
/// passed on, as Notepad++ answers TRUE whatever it is.
///
/// Every relay goes through here, [`PluginRelayMessage::deliver`] and a
/// host's [`HostServices::forward_plugin_message`] alike, so one depth
/// bounds them all.
///
/// # Safety
///
/// The sender keeps both arguments live for its `SendMessage`, which is
/// the plugins' contract with each other; and the caller holds no borrow
/// of its state that the target's messages would take again.
#[must_use = "whether the target was called"]
pub unsafe fn relay_to(target: crate::PluginMessageProc, wparam: usize, lparam: isize) -> bool {
    struct Depth;
    impl Drop for Depth {
        fn drop(&mut self) {
            RELAY_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        }
    }
    if RELAY_DEPTH.with(Cell::get) >= MAX_RELAY_DEPTH {
        tracing::warn!("NPPM_MSGTOPLUGIN not relayed: {MAX_RELAY_DEPTH} relays inside one another");
        return false;
    }
    RELAY_DEPTH.with(|d| d.set(d.get() + 1));
    let _depth = Depth;
    // SAFETY: the caller's contract; `send` runs the target marked as
    // itself, behind the crash guard.
    let _ = unsafe { target.send(NPPM_MSGTOPLUGIN, wparam, lparam) };
    true
}

/// A plugin's command message while its host carries the command out: the
/// id it asks for ([`plugin_command`]).
///
/// An `NPPM_MENUCOMMAND` ends the `NPPM_GETFULLPATHFROMBUFFERID` probe on
/// its thread as every NPPM message does, for the reason
/// [`PluginSaveMessage`] gives: once as it arrives, and again when this is
/// dropped.
#[must_use = "hold it until the command has run"]
pub struct PluginCommandMessage {
    id: i32,
    _ends_the_probe: Option<NextProbe>,
}

impl PluginCommandMessage {
    /// The menu command id the message names.
    #[must_use]
    pub fn id(&self) -> i32 {
        self.id
    }
}

/// The probe [`dispatch_nppm`] leaves for the next message, set as the
/// message ends however it ends: none, unless the message is an
/// `NPPM_GETFULLPATHFROMBUFFERID` probe. Setting it on the way out, rather
/// than when the probe is answered, overwrites whatever a probe sent from
/// plugin code the message ran left behind.
struct NextProbe(Option<FullPathProbe>);

impl Drop for NextProbe {
    fn drop(&mut self) {
        FULL_PATH_PROBE.set(self.0);
    }
}

/// Write `text` as a NUL-terminated wide string into the buffer at
/// `dst` if it fits in `cap` TCHARs, the NUL included, and say whether
/// it did. A string that does not fit writes nothing: the contract of
/// the `RUNCOMMAND_USER` path messages, where a truncated path would be
/// a different path.
///
/// # Safety
///
/// `dst` must point to a writable buffer of at least `cap` `u16`
/// units.
unsafe fn write_wide_if_fits(dst: *mut u16, cap: usize, text: &str) -> bool {
    if dst.is_null() {
        return false;
    }
    let mut units: Vec<u16> = text.encode_utf16().collect();
    // The NUL needs a unit of its own: a string as long as the
    // buffer does not fit, which is where Notepad++ draws the line.
    if units.len() >= cap {
        return false;
    }
    units.push(0);
    // SAFETY: caller promises `dst` has `cap` writable u16 units, and
    // `units.len() <= cap` was just checked.
    unsafe {
        core::ptr::copy_nonoverlapping(units.as_ptr(), dst, units.len());
    }
    true
}

/// What a directory message answers for a directory it wrote.
#[derive(Clone, Copy)]
enum DirWritten {
    /// TRUE, as [`NPPM_GETPLUGINSCONFIGDIR`] answers.
    True,
    /// The directory's length, the NUL not counted, as the newer
    /// directory messages answer.
    Length,
}

/// Answer a directory message, [`NPPM_GETPLUGINSCONFIGDIR`] and its
/// siblings, as Notepad++ answers it (measured against 8.9.8.1):
///
/// - A NULL `lparam` asks for the directory's length in TCHARs, the NUL
///   not counted, for the plugin to allocate that plus one.
/// - Otherwise the directory is written if it fits `wparam` TCHARs with
///   its NUL, whatever its length, and answered with `written`. A
///   capacity equal to the length is too small, and answers 0, with
///   nothing written. So an empty directory, the unset cloud path,
///   answers 0 whether it was written or not, as in Notepad++, under
///   [`DirWritten::Length`].
///
/// Where Code++ differs, deliberately:
///
/// - A directory that is not valid Unicode is refused from the probe
///   and the write alike, with 0 and nothing written, rather than
///   approximated, which would name another directory. A missing
///   directory (`None`) is refused the same way.
/// - A negative `lparam`, a kernel-range pointer, answers 0 and nothing
///   is written through it.
///
/// # Safety
///
/// A positive `lparam` must point at a writable buffer of at least
/// `wparam` `u16` units.
unsafe fn answer_dir(
    wparam: usize,
    lparam: isize,
    dir: Option<&std::path::Path>,
    written: DirWritten,
) -> isize {
    if lparam < 0 {
        return 0;
    }
    // The directory and its length in UTF-16 units, if it can be
    // answered at all.
    let answer = dir
        .and_then(std::path::Path::to_str)
        .map(|d| (d, d.encode_utf16().count()));
    // A string's length in UTF-16 units is at most its length in bytes,
    // which fits an `isize`.
    let len = answer.map_or(0, |(_, len)| len);
    if lparam == 0 {
        return len as isize;
    }
    // SAFETY: `lparam` holds `wparam` units, the plugin promises.
    if answer.is_some_and(|(d, _)| unsafe { write_wide_if_fits(lparam as *mut u16, wparam, d) }) {
        return match written {
            DirWritten::True => 1,
            DirWritten::Length => len as isize,
        };
    }
    tracing::warn!(
        len,
        cap = wparam,
        "directory refused: it does not fit the plugin's buffer, is not valid Unicode, or is unknown",
    );
    0
}

/// Write `path` into one slot of a plugin's array of `MAX_PATH`
/// buffers, as `NPPM_GETSESSIONFILES` fills them: [`write_text_slot`]
/// for a path, which has no text when it is not valid Unicode.
///
/// # Safety
///
/// As for [`write_text_slot`].
unsafe fn write_path_slot(dst: *mut u16, path: &std::path::Path) {
    // SAFETY: passed through.
    unsafe { write_text_slot(dst, path.to_str()) };
}

/// Write `text` into one slot of a plugin's array of `MAX_PATH`
/// buffers, as `NPPM_GETOPENFILENAMES` and `NPPM_GETSESSIONFILES` fill
/// them: the whole text, or an empty string for text that does not fit
/// or for none, a path that is not valid Unicode, where a cut or
/// approximated path would name another file. The slot is written either
/// way, since the message's answer tells the plugin it was filled, and so
/// it reads no stale text from it.
///
/// These messages say nothing of a slot's size, so `MAX_PATH` it stays,
/// the size their contract gives a slot. Every path Notepad++ has open
/// fits one, since it opens no file whose path is 259 units or more; a
/// longer path, which Code++ does open and a session file may name, is
/// left out here rather than written past the slot.
///
/// # Safety
///
/// `dst` must point to a writable buffer of at least `MAX_PATH_TCHARS`
/// `u16` units.
unsafe fn write_text_slot(dst: *mut u16, text: Option<&str>) {
    let written = text.is_some_and(|t| unsafe { write_wide_if_fits(dst, MAX_PATH_TCHARS, t) });
    if !written {
        tracing::warn!("path written as empty: it is too long for MAX_PATH or not valid Unicode");
        // SAFETY: the empty string's NUL is one unit.
        unsafe { write_wide_if_fits(dst, MAX_PATH_TCHARS, "") };
    }
}

/// Write each path in `paths` into the corresponding slot of a
/// plugin-allocated TCHAR** array. Each slot is assumed to point at
/// a buffer of at least `MAX_PATH_TCHARS` wide chars — the documented
/// contract for `NPPM_GETSESSIONFILES` (and its peer
/// `NPPM_GETOPENFILENAMES`). Slots whose pointer is null are skipped
/// without aborting the iteration; null is a plugin bug we keep
/// non-fatal because there is no way to signal partial success
/// through this message's return type.
///
/// # Safety
///
/// `array` must point to at least `paths.len()` `*mut u16` slots.
/// Each non-null slot must point to a writable buffer of at least
/// `MAX_PATH_TCHARS` wide chars.
unsafe fn write_path_array(array: *mut *mut u16, paths: &[std::path::PathBuf]) {
    if array.is_null() {
        return;
    }
    for (i, path) in paths.iter().enumerate() {
        // SAFETY: caller promises `array` has at least `paths.len()`
        // slots. `read_unaligned` because the plugin's TCHAR** is
        // not guaranteed to be aligned (rare, but defensible).
        let slot = unsafe { core::ptr::read_unaligned(array.add(i)) };
        if slot.is_null() {
            tracing::warn!(
                slot = i,
                "NPPM_GETSESSIONFILES: plugin slot is null; skipping",
            );
            continue;
        }
        // SAFETY: per the message ABI, each slot points at a wide
        // buffer of at least MAX_PATH_TCHARS units.
        unsafe { write_path_slot(slot, path) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::path::Path;

    /// In-memory `HostServices` that records mutations and returns
    /// configured query values. Lets us exercise every dispatcher
    /// branch without a real shell or window.
    ///
    /// The mock has more than three boolean fields by design —
    /// each one represents a discrete dispatcher branch that
    /// tests configure independently. Refactoring them into a
    /// bitset or enum would obscure the test scaffolding's
    /// intent; clippy's `struct_excessive_bools` is allowed
    /// here on that basis.
    #[derive(Default)]
    #[allow(clippy::struct_excessive_bools)]
    struct MockServices {
        active_scintilla: usize,
        secondary_scintilla: usize,
        current_buffer: isize,
        buffer_paths: Vec<(isize, PathBuf)>,
        /// Untitled buffers' names, for `buffer_path_name`: a buffer
        /// here and not in `buffer_paths` is untitled.
        untitled_names: Vec<(isize, String)>,
        buffer_lang: i32,
        plugins_dir: PathBuf,
        plugin_menu: usize,
        main_menu: usize,
        /// Open file paths in the primary view, in tab order.
        /// Empty means "no open files". Drives the
        /// `NPPM_GETPOSFROMBUFFERID` / `NPPM_GETBUFFERIDFROMPOS` tests.
        open_files_primary: Vec<PathBuf>,
        /// Buffer ids of each view's tabs, in tab order, for
        /// `view_buffer_ids`; their names come from `buffer_paths` and
        /// `untitled_names`. Drives the `NPPM_GETNBOPENFILES` /
        /// `NPPM_GETOPENFILENAMES` tests, and the second view's half the
        /// position messages too.
        view_ids: [Vec<isize>; 2],
        /// Active tab index in the primary view (used for
        /// `NPPM_GETCURRENTDOCINDEX`). `-1` means no active tab.
        active_tab_primary: i32,
        /// The second view shows a buffer, so its current index is 0
        /// rather than the hidden view's -1.
        second_view_shown: bool,
        /// The view `current_view` answers: the view in front.
        view_in_front: i32,
        /// `activate_doc` answers `false`, as for a position past the
        /// last tab.
        activate_fails: bool,
        /// Tab-strip visibility for `NPPM_HIDETABBAR` /
        /// `NPPM_ISTABBARHIDDEN`. `false` (visible) by default,
        /// matching the host's startup state.
        tabbar_hidden: bool,
        /// Toolbar / main-menu / status-bar visibility flags for
        /// `NPPM_HIDETOOLBAR` / `NPPM_HIDEMENU` /
        /// `NPPM_HIDESTATUSBAR` and their `IS*HIDDEN` peers. All
        /// `false` (visible) by default — matches the host's
        /// startup chrome.
        toolbar_hidden: bool,
        menu_hidden: bool,
        statusbar_hidden: bool,
        /// Per-buffer encoding (`UniMode` integer). Looked up by
        /// buffer id; missing entries return `-1` matching the
        /// dispatcher's "unknown id" contract.
        buffer_encodings: Vec<(isize, i32)>,
        /// Per-buffer EOL format (`EolType` integer). Same lookup
        /// shape as `buffer_encodings`.
        buffer_formats: Vec<(isize, i32)>,
        /// Where the host program reports its install dir from. Set
        /// to a known path so the dispatcher tests can assert against
        /// the wide-string write without needing a real
        /// `current_exe()` resolution.
        program_dir: Option<PathBuf>,
        program_path: Option<PathBuf>,
        /// `winVer` enum value to report from `windows_version`.
        /// Defaults to `0` so a test that doesn't care about the
        /// upgraded WV path gets a deterministic, distinct-from-
        /// production-default value.
        windows_version: i32,
        /// Plugin-home / cloud-settings dirs returned by the
        /// long-tail accessors. `None` for the unhappy-path tests.
        plugin_home_dir: Option<PathBuf>,
        settings_cloud_dir: Option<PathBuf>,
        /// What `settings_dir` answers.
        settings_dir: Option<PathBuf>,
        /// What `read_session_file_paths` answers for any file when
        /// set, for paths the semicolon list below cannot carry: a slot
        /// takes at most `MAX_PATH` units.
        session_paths: Option<Vec<PathBuf>>,
        /// Every session file `read_session_file_paths` was asked for.
        session_reads: RefCell<Vec<PathBuf>>,
        /// Reported zoom level for `CODEPPM_GETZOOMLEVEL`. Real
        /// Scintilla zoom range is approximately `[-10, 20]`;
        /// tests pin specific values.
        zoom_level: i32,
        /// Whether `forward_plugin_message` finds its target.
        forward_plugin_found: bool,
        /// Run inside `forward_plugin_message`, as the target plugin's
        /// `messageProc` runs inside `NPPM_MSGTOPLUGIN`, with the mock to
        /// send messages of its own through.
        forward_hook: Option<fn(&mut MockServices)>,
        /// What `forward_hook` reports back, for a test to check once the
        /// outer message has returned.
        hook_answer: Option<(Option<isize>, bool)>,
        /// Editor default fg/bg colours for the editor-color
        /// queries. `0x00BBGGRR` (Win32 / Scintilla `COLORREF`).
        editor_default_fg_color: i32,
        editor_default_bg_color: i32,
        /// Smooth-font / border-edge / line-number-width-mode
        /// shadow state. The setters report the previous value
        /// and update; getters read the shadow.
        smooth_font: bool,
        editor_border_edge: bool,
        line_number_width_mode: i32,
        /// Allocator state for the `NPPM_ALLOCATECMDID` /
        /// `NPPM_ALLOCATEMARKER` mock branches. The defaults
        /// match the production constants
        /// (`PLUGIN_ALLOC_CMD_BASE` / `PLUGIN_ALLOC_MARKER_BASE`
        /// for the bases, `PLUGIN_ALLOC_CMD_LIMIT` /
        /// `PLUGIN_ALLOC_MARKER_LIMIT` for the caps); tests set
        /// `next_alloc_*` and `alloc_*_limit` directly to
        /// exercise the boundary cases.
        alloc_supported: bool,
        next_alloc_cmd_id: i32,
        alloc_cmd_id_limit: i32,
        next_alloc_marker: i32,
        alloc_marker_limit: i32,
        /// What `allocate_indicator` hands out next, up to 21.
        next_alloc_indicator: i32,
        /// What `command_line` answers.
        command_line: String,
        /// What `current_user_lang_name` answers: the User Defined
        /// Language the current buffer is in, if any.
        current_udl: Option<String>,
        /// Static count for `NPPM_GETNBUSERLANG`.
        user_lang_count: i32,
        /// Lookup table for `NPPM_GETSHORTCUTBYCMDID`. Pairs
        /// `(cmd_id, ShortcutKey)`.
        shortcuts: Vec<(i32, crate::ffi::ShortcutKey)>,
        /// Return value the mock reports from
        /// `trigger_tab_context_menu`. Defaults to `false` (the
        /// "no menu opened" path), matching the production
        /// `HostBridge` today.
        tab_context_menu_opens: bool,
        /// Plugin-registered modeless-dialog HWNDs. Stored as
        /// `usize` to keep the mock free of `windows`-crate
        /// types — the production `HostBridge` translates back to
        /// `HWND` at the trait boundary.
        modeless_dialogs: Vec<usize>,
        /// `(cmd_id, hicon)` pairs the mock has accepted via
        /// `NPPM_ADDTOOLBARICON`. `hicon` stored as `usize` for
        /// the same reason as `modeless_dialogs`.
        toolbar_icons: Vec<(i32, usize, usize)>,
        /// Whether `add_toolbar_icon` reports success. Defaults
        /// to `true`; tests that exercise the failure path flip
        /// it to simulate `ImageList_ReplaceIcon` returning -1.
        toolbar_icon_succeeds: bool,
        /// Whether `save_current_file` reports a refused or failed
        /// save. Defaults to `false`, a save that went through.
        save_fails: bool,
        /// Parent HWNDs the mock has been asked to create a
        /// plugin-owned Scintilla under, in call order. Stored
        /// as `usize` for the same reason as `modeless_dialogs`
        /// — the production `HostBridge` translates back to
        /// `HWND` at the trait boundary.
        plugin_scintilla_parents: Vec<usize>,
        /// HWND the mock returns from `create_plugin_scintilla`.
        /// `0` (the default) simulates a `CreateWindowExW`
        /// failure; tests that exercise the success path set
        /// this to a non-zero sentinel and assert it lands in
        /// the dispatcher's return value.
        plugin_scintilla_return: usize,
        /// `NPPM_ISDARKMODEENABLED` mock state. Defaults to
        /// `false` (matches production: Code++ Phase 4 has no
        /// dark mode); tests that exercise the TRUE branch
        /// flip it.
        dark_mode_enabled: bool,
        /// Palette `NPPM_GETDARKMODECOLORS` writes when the
        /// `dark_mode_colors_succeeds` flag is set. Defaults
        /// to all zeros; tests that need to verify the write
        /// path set distinct values per field.
        dark_mode_palette: crate::ffi::NppDarkModeColors,
        /// Whether the mock's `dark_mode_colors` reports
        /// success (writes the palette) or failure (no write).
        /// Defaults to `false` matching production's
        /// "FALSE because no dark mode active" path.
        dark_mode_colors_succeeds: bool,
        /// Registered dock-dialog entries from
        /// `NPPM_DMMREGASDCKDLG`. Each tuple is
        /// `(h_client_usize, name, module_name, visible)`. The
        /// visible flag flips on SHOW / HIDE. The host's real
        /// implementation also caches `h_icon_tab` and
        /// `psz_add_info`; the mock keeps the schema minimal —
        /// tests only need to verify the handler-side
        /// bookkeeping shape, not the per-field round-trip.
        dock_dialogs: Vec<(usize, String, String, bool)>,
        /// [`DockDialogParams::caller`] of every registration, in
        /// order — failed ones included.
        dock_callers: Vec<Option<usize>>,
        /// Whether `register_dock_dialog` reports success.
        /// Defaults to `true`; tests that exercise the
        /// frame-creation-failure path flip it to false.
        dock_register_succeeds: bool,
        /// What `cursor_text` answers, whichever text is asked for.
        cursor_answer: String,
        /// What `caret_line_column` answers.
        caret: (isize, isize),
        // recorded mutations
        log: RefCell<Vec<String>>,
    }

    impl MockServices {
        fn record(&self, s: impl Into<String>) {
            self.log.borrow_mut().push(s.into());
        }
        fn calls(&self) -> Vec<String> {
            self.log.borrow().clone()
        }
    }

    impl HostServices for MockServices {
        fn scintilla_hwnd_for_view(&self, view: i32) -> Hwnd {
            match view {
                0 => self.active_scintilla as Hwnd,
                1 => self.secondary_scintilla as Hwnd,
                _ => core::ptr::null_mut(),
            }
        }
        fn current_buffer_id(&self) -> isize {
            self.current_buffer
        }
        fn buffer_path(&self, id: isize) -> Option<PathBuf> {
            self.buffer_paths
                .iter()
                .find(|(i, _)| *i == id)
                .map(|(_, p)| p.clone())
        }
        fn buffer_path_name(&self, id: isize) -> Option<BufferPathName> {
            self.buffer_path(id).map(BufferPathName::File).or_else(|| {
                self.untitled_names
                    .iter()
                    .find(|(i, _)| *i == id)
                    .map(|(_, n)| BufferPathName::Untitled(n.clone()))
            })
        }
        fn cursor_text(&mut self, which: CursorText) -> String {
            self.record(format!("cursor_text {which:?}"));
            self.cursor_answer.clone()
        }
        fn caret_line_column(&self) -> (isize, isize) {
            self.caret
        }
        fn buffer_lang_type(&self, _id: isize) -> i32 {
            self.buffer_lang
        }
        fn language_name(&self, lang: i32) -> Option<&'static str> {
            match lang {
                0 => Some("Normal Text"),
                3 => Some("C++"),
                81 => Some("Rust"),
                _ => None,
            }
        }
        fn language_desc(&self, lang: i32) -> Option<&'static str> {
            match lang {
                0 => Some("Normal text file"),
                3 => Some("C++ source file"),
                81 => Some("Rust source file"),
                _ => None,
            }
        }
        fn current_user_lang_name(&self) -> Option<String> {
            self.current_udl.clone()
        }
        fn plugins_config_dir(&self) -> PathBuf {
            self.plugins_dir.clone()
        }
        fn menu_handle(&self, which: i32) -> Hwnd {
            match which {
                NPPPLUGINMENU => self.plugin_menu as Hwnd,
                NPPMAINMENU => self.main_menu as Hwnd,
                _ => core::ptr::null_mut(),
            }
        }
        fn set_status_bar(&mut self, section: usize, text: String) {
            self.record(format!("status[{section}]={text}"));
        }
        fn open_file(&mut self, path: PathBuf) {
            self.record(format!("open={}", path.display()));
        }
        fn save_current_file(&mut self) -> bool {
            self.record("save");
            !self.save_fails
        }
        fn menu_command(&mut self, cmd_id: i32) {
            self.record(format!("menu_cmd={cmd_id}"));
        }
        fn set_current_user_lang(&mut self, index: usize) {
            self.record(format!("set_udl={index}"));
        }
        fn make_current_buffer_dirty(&mut self) {
            self.record("dirty");
        }
        fn set_buffer_lang_type(&mut self, id: isize, lang: i32) -> bool {
            self.record(format!("set_lang[{id}]={lang}"));
            true
        }
        fn set_menu_item_check(&mut self, cmd_id: i32, checked: bool) {
            self.record(format!("check[{cmd_id}]={checked}"));
        }
        fn activate_doc(&mut self, view: i32, pos: i32) -> bool {
            self.record(format!("activate[{view},{pos}]"));
            !self.activate_fails
        }
        fn launch_find_in_files_dialog(
            &mut self,
            directory: Option<PathBuf>,
            filters: Option<String>,
        ) {
            self.record(format!(
                "fif_launch[dir={},filters={}]",
                directory.map_or_else(|| "<none>".into(), |p| p.display().to_string()),
                filters.unwrap_or_else(|| "<none>".into())
            ));
        }
        fn view_buffer_ids(&self, view: i32) -> Vec<isize> {
            usize::try_from(view)
                .ok()
                .and_then(|v| self.view_ids.get(v))
                .cloned()
                .unwrap_or_default()
        }
        fn current_doc_index(&self, view: i32) -> i32 {
            match view {
                0 => self.active_tab_primary,
                1 if self.second_view_shown => 0,
                _ => -1,
            }
        }
        fn buffer_encoding(&self, id: isize) -> i32 {
            self.buffer_encodings
                .iter()
                .find(|(i, _)| *i == id)
                .map_or(-1, |(_, e)| *e)
        }
        fn buffer_format(&self, id: isize) -> i32 {
            self.buffer_formats
                .iter()
                .find(|(i, _)| *i == id)
                .map_or(-1, |(_, f)| *f)
        }
        fn reload_buffer_id(&mut self, id: isize, with_alert: bool) -> bool {
            // Look up the path from the same `buffer_paths` map the
            // production HostBridge uses, so the dispatcher's
            // unknown-id branch is exercised the same way.
            let Some(path) = self
                .buffer_paths
                .iter()
                .find(|(i, _)| *i == id)
                .map(|(_, p)| p.clone())
            else {
                // An untitled buffer is known but has no file to read:
                // refused, and recorded so a test can tell it was asked
                // about from one that was never found.
                if self.untitled_names.iter().any(|(i, _)| *i == id) {
                    self.record(format!("reload_id[{id}] untitled refused"));
                }
                return false;
            };
            self.record(format!(
                "reload_id[{id}]={} alert={with_alert}",
                path.display()
            ));
            true
        }
        fn set_buffer_encoding(&mut self, id: isize, unimode: i32) -> bool {
            // Match the production HostBridge's "unknown id → false"
            // contract: only buffers we know about (via the
            // `buffer_paths` map, the canonical "is this id real?"
            // signal in the mock) accept a set. UniMode validation
            // mirrors the production mapping below.
            if !self.buffer_paths.iter().any(|(i, _)| *i == id) {
                return false;
            }
            // Reject unknown UniMode and UNI_7BIT (no exact Encoding).
            if !matches!(
                unimode,
                UNI_8BIT
                    | UNI_UTF8
                    | UNI_UTF16BE
                    | UNI_UTF16LE
                    | UNI_COOKIE
                    | UNI_UTF16BE_NO_BOM
                    | UNI_UTF16LE_NO_BOM
            ) {
                return false;
            }
            self.record(format!("set_encoding[{id}]={unimode}"));
            true
        }
        fn set_buffer_format(&mut self, id: isize, eoltype: i32) -> bool {
            if !self.buffer_paths.iter().any(|(i, _)| *i == id) {
                return false;
            }
            if !matches!(eoltype, WIN_FORMAT | MAC_FORMAT | UNIX_FORMAT) {
                return false;
            }
            self.record(format!("set_format[{id}]={eoltype}"));
            true
        }
        fn encode_sci(&mut self, view: i32) -> i32 {
            // Only view 0 has an active buffer (when one is configured),
            // as in the production host while its second view is hidden.
            if view != 0 || self.current_buffer == 0 {
                return -1;
            }
            self.record(format!("encode_sci[view={view}]"));
            UNI_COOKIE
        }
        fn decode_sci(&mut self, view: i32) -> i32 {
            if view != 0 || self.current_buffer == 0 {
                return -1;
            }
            self.record(format!("decode_sci[view={view}]"));
            UNI_8BIT
        }
        fn is_tabbar_hidden(&self) -> bool {
            self.tabbar_hidden
        }
        fn set_tabbar_hidden(&mut self, hidden: bool) -> bool {
            let prev = self.tabbar_hidden;
            self.tabbar_hidden = hidden;
            self.record(format!("set_tabbar_hidden({hidden})"));
            prev
        }
        fn is_toolbar_hidden(&self) -> bool {
            self.toolbar_hidden
        }
        fn set_toolbar_hidden(&mut self, hidden: bool) -> bool {
            let prev = self.toolbar_hidden;
            self.toolbar_hidden = hidden;
            self.record(format!("set_toolbar_hidden({hidden})"));
            prev
        }
        fn is_menu_hidden(&self) -> bool {
            self.menu_hidden
        }
        fn set_menu_hidden(&mut self, hidden: bool) -> bool {
            let prev = self.menu_hidden;
            self.menu_hidden = hidden;
            self.record(format!("set_menu_hidden({hidden})"));
            prev
        }
        fn is_statusbar_hidden(&self) -> bool {
            self.statusbar_hidden
        }
        fn set_statusbar_hidden(&mut self, hidden: bool) -> bool {
            let prev = self.statusbar_hidden;
            self.statusbar_hidden = hidden;
            self.record(format!("set_statusbar_hidden({hidden})"));
            prev
        }
        fn save_all_files(&mut self) {
            self.record("save_all");
        }
        fn program_dir(&self) -> Option<PathBuf> {
            self.program_dir.clone()
        }
        fn program_path(&self) -> Option<PathBuf> {
            self.program_path.clone()
        }
        fn windows_version(&self) -> i32 {
            self.windows_version
        }
        fn buffer_position(&self, id: isize, view: i32) -> Option<(i32, i32)> {
            // The second view's buffers by their place in `view_ids[1]`.
            let second = self.view_ids[1].iter().position(|&i| i == id);
            // The main view's: the index in `open_files_primary` of the
            // path bound to `id` via `buffer_paths`.
            let path = self.buffer_paths.iter().find(|(i, _)| *i == id);
            let main =
                path.and_then(|(_, path)| self.open_files_primary.iter().position(|p| p == path));
            let (main, second) = (
                main.map(|idx| (0, idx as i32)),
                second.map(|idx| (1, idx as i32)),
            );
            if view == SUB_VIEW {
                second.or(main)
            } else {
                main.or(second)
            }
        }
        fn buffer_id_at(&self, view: i32, pos: i32) -> isize {
            // Out-of-range index returns 0 (N++'s "no buffer"
            // sentinel). The second view's buffers come from
            // `view_ids[1]`, the main view's from `open_files_primary`.
            let Ok(pos) = usize::try_from(pos) else {
                return 0;
            };
            if view == 1 {
                return self.view_ids[1].get(pos).copied().unwrap_or(0);
            }
            if view != 0 {
                return 0;
            }
            let Some(path) = self.open_files_primary.get(pos) else {
                return 0;
            };
            self.buffer_paths
                .iter()
                .find(|(_, p)| p == path)
                .map_or(0, |(i, _)| *i)
        }
        fn save_current_as(&mut self, path: PathBuf, as_copy: bool) -> bool {
            self.record(format!("save_as={} copy={as_copy}", path.display()));
            true
        }
        fn load_session(&mut self, path: PathBuf) -> bool {
            self.record(format!("load_session={}", path.display()));
            true
        }
        fn save_current_session(&mut self, path: PathBuf) -> bool {
            self.record(format!("save_current_session={}", path.display()));
            true
        }
        fn save_session_with_files(&self, path: PathBuf, files: Vec<PathBuf>) -> bool {
            let files_str = files
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join("|");
            self.record(format!(
                "save_session_with_files={} files=[{files_str}]",
                path.display()
            ));
            true
        }
        fn read_session_file_paths(&self, path: PathBuf) -> Option<Vec<PathBuf>> {
            self.session_reads.borrow_mut().push(path.clone());
            if let Some(paths) = &self.session_paths {
                return Some(paths.clone());
            }
            // Test surface: the path's filename is read as a
            // semicolon-separated list of "fake" paths the test
            // wants to pretend the session file contains. Lets us
            // exercise the dispatcher's array-write logic without
            // touching the filesystem. An empty filename means
            // "no session file there" and returns None.
            let fname = path.file_name()?.to_string_lossy().to_string();
            if fname.is_empty() || fname == "MISSING" {
                return None;
            }
            Some(
                fname
                    .split(';')
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .collect(),
            )
        }
        fn alloc_supported(&self) -> bool {
            self.alloc_supported
        }
        fn allocate_cmd_id(&mut self, count: i32) -> Option<i32> {
            // Mock surface: same monotonic counter shape as
            // production. Pool exhaustion uses the same upper
            // bound (`u32::MAX as i32`)-style cap; tests pin
            // specific values via the `next_alloc_cmd_id` field.
            if count <= 0 {
                return None;
            }
            let start = self.next_alloc_cmd_id;
            let end = start.checked_add(count)?;
            if end > self.alloc_cmd_id_limit {
                return None;
            }
            self.next_alloc_cmd_id = end;
            self.record(format!("alloc_cmd_id[count={count}]={start}"));
            Some(start)
        }
        fn allocate_marker(&mut self, count: i32) -> Option<i32> {
            if count <= 0 {
                return None;
            }
            let start = self.next_alloc_marker;
            let end = start.checked_add(count)?;
            if end > self.alloc_marker_limit {
                return None;
            }
            self.next_alloc_marker = end;
            self.record(format!("alloc_marker[count={count}]={start}"));
            Some(start)
        }
        fn allocate_indicator(&mut self, count: i32) -> Option<i32> {
            let start = self.next_alloc_indicator;
            if count <= 0 || start + count > 21 {
                return None;
            }
            self.next_alloc_indicator = start + count;
            Some(start)
        }
        fn tab_color_id(&self, view: i32, index: i32) -> i32 {
            self.record(format!("tab_color[{view},{index}]"));
            2
        }
        fn set_untitled_name(&mut self, id: isize, name: &str) -> bool {
            self.record(format!("set_untitled_name[{id}]={name}"));
            name != "refused"
        }
        fn command_line(&self) -> std::ffi::OsString {
            self.command_line.clone().into()
        }
        fn appdata_plugins_allowed(&self) -> bool {
            true
        }
        fn current_view(&self) -> i32 {
            self.view_in_front
        }
        fn plugin_home_dir(&self) -> Option<PathBuf> {
            self.plugin_home_dir.clone()
        }
        fn settings_cloud_dir(&self) -> Option<PathBuf> {
            self.settings_cloud_dir.clone()
        }
        fn settings_dir(&self) -> Option<PathBuf> {
            self.settings_dir.clone()
        }
        fn bookmark_marker_id(&self) -> i32 {
            24
        }
        fn editor_zoom_level(&self) -> i32 {
            self.zoom_level
        }
        fn forward_plugin_message(
            &mut self,
            target_module: &str,
            wparam: usize,
            lparam: isize,
        ) -> bool {
            self.record(format!(
                "forward_plugin_message[module={target_module},wparam=0x{wparam:x},lparam=0x{lparam:x}]"
            ));
            if let Some(hook) = self.forward_hook {
                hook(self);
            }
            self.forward_plugin_found
        }
        fn editor_default_fg_color(&self) -> i32 {
            self.editor_default_fg_color
        }
        fn editor_default_bg_color(&self) -> i32 {
            self.editor_default_bg_color
        }
        fn set_smooth_font(&mut self, smooth: bool) -> bool {
            let prev = self.smooth_font;
            self.smooth_font = smooth;
            self.record(format!("set_smooth_font({smooth})"));
            prev
        }
        fn set_editor_border_edge(&mut self, enable: bool) -> bool {
            let prev = self.editor_border_edge;
            self.editor_border_edge = enable;
            self.record(format!("set_editor_border_edge({enable})"));
            prev
        }
        fn save_file(&mut self, path: PathBuf) -> bool {
            // Mock: a path equal to one of `buffer_paths` saves
            // successfully; anything else fails. Mirrors the
            // production HostBridge's "active-tab-only" rule
            // without modelling the active-vs-background distinction.
            let known = self.buffer_paths.iter().any(|(_, p)| p == &path);
            self.record(format!("save_file[{}={known}]", path.display()));
            known
        }
        fn is_doc_switcher_shown(&self) -> bool {
            false
        }
        fn set_doc_switcher_shown(&mut self, shown: bool) -> bool {
            self.record(format!("set_doc_switcher_shown({shown})"));
            // Always reports "previously not shown".
            false
        }
        fn doc_switcher_disable_column(&mut self, column_idx: i32, disable: bool) {
            self.record(format!(
                "doc_switcher_disable_column({column_idx},{disable})"
            ));
        }
        fn line_number_width_mode(&self) -> i32 {
            self.line_number_width_mode
        }
        fn set_line_number_width_mode(&mut self, mode: i32) -> bool {
            if !matches!(mode, LINENUMWIDTH_DYNAMIC | LINENUMWIDTH_CONSTANT) {
                return false;
            }
            self.line_number_width_mode = mode;
            self.record(format!("set_line_number_width_mode({mode})"));
            true
        }
        fn user_lang_count(&self) -> i32 {
            self.user_lang_count
        }
        fn shortcut_for_cmd_id(&self, cmd_id: i32) -> Option<crate::ffi::ShortcutKey> {
            self.shortcuts
                .iter()
                .find(|(c, _)| *c == cmd_id)
                .map(|(_, k)| *k)
        }
        fn remove_shortcut_for_cmd_id(&mut self, cmd_id: i32) -> bool {
            // Same lookup as the read path; if a binding exists,
            // drop it and report success. The recreate dance the
            // production HostBridge performs is invisible at
            // this layer — the mock just mutates its `shortcuts`
            // Vec directly, which is the abstract operation the
            // dispatcher contract observes.
            let before = self.shortcuts.len();
            self.shortcuts.retain(|(c, _)| *c != cmd_id);
            let removed = self.shortcuts.len() != before;
            self.record(format!("remove_shortcut_for_cmd_id({cmd_id})={removed}"));
            removed
        }
        fn trigger_tab_context_menu(&mut self, view: i32, tab_idx: i32) -> bool {
            self.record(format!("trigger_tab_context_menu({view},{tab_idx})"));
            self.tab_context_menu_opens
        }
        fn register_modeless_dialog(&mut self, dlg: crate::ffi::Hwnd, register: bool) -> bool {
            self.record(format!(
                "register_modeless_dialog(0x{:x},{register})",
                dlg as usize
            ));
            if register {
                self.modeless_dialogs.push(dlg as usize);
            } else {
                self.modeless_dialogs.retain(|&h| h != dlg as usize);
            }
            true
        }
        fn add_toolbar_icon(
            &mut self,
            cmd_id: i32,
            hicon: crate::ffi::Hwnd,
            dark_hicon: crate::ffi::Hwnd,
        ) -> bool {
            self.record(format!(
                "add_toolbar_icon(cmd={cmd_id},hicon=0x{:x},dark=0x{:x})",
                hicon as usize, dark_hicon as usize
            ));
            self.toolbar_icons
                .push((cmd_id, hicon as usize, dark_hicon as usize));
            self.toolbar_icon_succeeds
        }
        fn is_dark_mode_enabled(&self) -> bool {
            self.dark_mode_enabled
        }
        fn dark_mode_colors(&self, out: &mut crate::ffi::NppDarkModeColors) -> bool {
            if self.dark_mode_colors_succeeds {
                *out = self.dark_mode_palette;
                true
            } else {
                false
            }
        }
        fn set_clipboard(&mut self, payloads: &[(u32, Vec<u8>)]) -> bool {
            // Record one line per format so tests can assert both the
            // count and each payload's (format, byte-length).
            let summary: Vec<String> = payloads
                .iter()
                .map(|(f, b)| format!("{f}:{}", b.len()))
                .collect();
            self.record(format!("set_clipboard([{}])", summary.join(",")));
            true
        }
        fn queue_export_save(&mut self, data: Vec<u8>, suggested_name: String, kind: u32) {
            self.record(format!(
                "queue_export_save(len={}, name={suggested_name:?}, kind={kind})",
                data.len()
            ));
        }
        fn create_plugin_scintilla(&mut self, parent: crate::ffi::Hwnd) -> crate::ffi::Hwnd {
            self.record(format!(
                "create_plugin_scintilla(parent=0x{:x})",
                parent as usize
            ));
            self.plugin_scintilla_parents.push(parent as usize);
            self.plugin_scintilla_return as crate::ffi::Hwnd
        }
        fn register_dock_dialog(&mut self, params: DockDialogParams) -> bool {
            self.record(format!(
                "register_dock_dialog(h=0x{:x},name={:?},mod={:?})",
                params.h_client as usize, params.name, params.module_name
            ));
            self.dock_callers.push(params.caller);
            if !self.dock_register_succeeds {
                return false;
            }
            // Reject duplicate h_client registrations the way
            // the production impl will — same h_client can't be
            // registered twice.
            if self
                .dock_dialogs
                .iter()
                .any(|(h, _, _, _)| *h == params.h_client as usize)
            {
                return false;
            }
            self.dock_dialogs.push((
                params.h_client as usize,
                params.name,
                params.module_name,
                false, // not visible until SHOW
            ));
            true
        }
        fn show_dock_dialog(&mut self, h_client: crate::ffi::Hwnd) -> bool {
            self.record(format!("show_dock_dialog(h=0x{:x})", h_client as usize));
            for entry in &mut self.dock_dialogs {
                if entry.0 == h_client as usize {
                    entry.3 = true;
                    return true;
                }
            }
            false
        }
        fn hide_dock_dialog(&mut self, h_client: crate::ffi::Hwnd) -> bool {
            self.record(format!("hide_dock_dialog(h=0x{:x})", h_client as usize));
            for entry in &mut self.dock_dialogs {
                if entry.0 == h_client as usize {
                    entry.3 = false;
                    return true;
                }
            }
            false
        }
        fn update_dock_disp_info(&mut self, h_client: crate::ffi::Hwnd) -> bool {
            self.record(format!(
                "update_dock_disp_info(h=0x{:x})",
                h_client as usize
            ));
            self.dock_dialogs
                .iter()
                .any(|(h, _, _, _)| *h == h_client as usize)
        }
        fn view_other_dock_tab(&mut self, name: &str) -> bool {
            self.record(format!("view_other_dock_tab({name:?})"));
            // Exact match, case included, as the real backends compare.
            for entry in &mut self.dock_dialogs {
                if entry.1 == name {
                    entry.3 = true;
                    return true;
                }
            }
            false
        }
        fn dock_hwnd_by_module(
            &self,
            module_name: &str,
            window_name: Option<&str>,
        ) -> crate::ffi::Hwnd {
            self.dock_dialogs
                .iter()
                .find(|(_, n, m, _)| {
                    crate::docking::answers_hwnd_lookup(m, n, module_name, window_name)
                })
                .map_or(core::ptr::null_mut(), |(h, ..)| *h as crate::ffi::Hwnd)
        }
    }

    fn make_wide(s: &str) -> Vec<u16> {
        let mut v: Vec<u16> = s.encode_utf16().collect();
        v.push(0);
        v
    }

    #[test]
    fn out_of_range_msg_returns_none() {
        let mut s = MockServices::default();
        assert!(unsafe { dispatch_nppm(&mut s, WM_USER + 5, 0, 0) }.is_none());
        assert!(unsafe { dispatch_nppm(&mut s, NPPMSG - 1, 0, 0) }.is_none());
        assert!(unsafe { dispatch_nppm(&mut s, NPPMSG + 1000, 0, 0) }.is_none());
    }

    /// `NPPM_ADDSCNMODIFIEDFLAGS` reads its flags from lParam, adds them
    /// to what `SCN_MODIFIED` is passed on for, and answers TRUE, as
    /// Notepad++ 8.9.9.1 does (measured). The flags only ever grow.
    #[test]
    fn add_scn_modified_flags_widens_what_is_passed_on() {
        use crate::sci_relay::{modified_mask, DEFAULT_MODIFIED_MASK};
        const SC_MOD_BEFOREINSERT: i32 = 0x400;
        const SC_MOD_BEFOREDELETE: i32 = 0x800;
        let mut s = MockServices::default();
        assert_eq!(modified_mask(), DEFAULT_MODIFIED_MASK);
        // wParam is not read.
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_ADDSCNMODIFIEDFLAGS,
                0xFFFF,
                SC_MOD_BEFOREINSERT as isize,
            )
        };
        assert_eq!(r, Some(1));
        assert_eq!(modified_mask(), DEFAULT_MODIFIED_MASK | SC_MOD_BEFOREINSERT);
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_ADDSCNMODIFIEDFLAGS,
                0,
                SC_MOD_BEFOREDELETE as isize,
            )
        };
        assert_eq!(r, Some(1));
        // Nothing takes a flag away again, zero included.
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_ADDSCNMODIFIEDFLAGS, 0, 0) },
            Some(1)
        );
        assert_eq!(
            modified_mask(),
            DEFAULT_MODIFIED_MASK | SC_MOD_BEFOREINSERT | SC_MOD_BEFOREDELETE
        );
    }

    #[test]
    fn unknown_in_range_returns_zero_and_logs() {
        let mut s = MockServices::default();
        // (NPPMSG + 199) is in the dispatcher's range but unmapped.
        let r = unsafe { dispatch_nppm(&mut s, NPPMSG + 199, 0, 0) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn get_current_scintilla_writes_view_index() {
        let mut s = MockServices {
            active_scintilla: 0xABCD,
            ..Default::default()
        };
        for in_front in [MAIN_VIEW, SUB_VIEW] {
            s.view_in_front = in_front;
            let mut view: i32 = -1;
            let out = &raw mut view as isize;
            let r = unsafe { dispatch_nppm(&mut s, NPPM_GETCURRENTSCINTILLA, 0, out) };
            // TRUE, not the HWND: plugins read that from NppData.
            assert_eq!(r, Some(1));
            assert_eq!(view, in_front);
        }
        for nowhere in [0, -8] {
            let r = unsafe { dispatch_nppm(&mut s, NPPM_GETCURRENTSCINTILLA, 0, nowhere) };
            assert_eq!(r, Some(0));
        }
    }

    #[test]
    fn get_current_lang_type_with_no_pointer_answers_false() {
        // Notepad++ answers FALSE, and writes nothing, for a NULL lParam.
        let mut s = MockServices {
            current_buffer: 7,
            buffer_lang: 5,
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETCURRENTLANGTYPE, 0, 0) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn get_current_lang_type_with_no_current_buffer_answers_false() {
        // The services' -1 for no such buffer: FALSE, and L_TEXT written
        // for a plugin that reads the value without checking.
        let mut s = MockServices {
            buffer_lang: -1,
            ..Default::default()
        };
        let mut lang: i32 = -77;
        let r =
            unsafe { dispatch_nppm(&mut s, NPPM_GETCURRENTLANGTYPE, 0, &raw mut lang as isize) };
        assert_eq!((r, lang), (Some(0), 0));
    }

    #[test]
    fn get_current_lang_type_answers_true_for_normal_text() {
        // L_TEXT is 0, every untitled buffer's language: a real answer.
        let mut s = MockServices {
            current_buffer: 7,
            buffer_lang: 0,
            ..Default::default()
        };
        let mut lang: i32 = -77;
        let r =
            unsafe { dispatch_nppm(&mut s, NPPM_GETCURRENTLANGTYPE, 0, &raw mut lang as isize) };
        assert_eq!((r, lang), (Some(1), 0));
    }

    #[test]
    fn get_current_lang_type_writes_out() {
        let mut s = MockServices {
            current_buffer: 7,
            buffer_lang: 5,
            ..Default::default()
        };
        let mut lang: i32 = -1;
        let r =
            unsafe { dispatch_nppm(&mut s, NPPM_GETCURRENTLANGTYPE, 0, &raw mut lang as isize) };
        assert_eq!(r, Some(1));
        assert_eq!(lang, 5);
    }

    #[test]
    fn set_status_bar_decodes_and_records() {
        let mut s = MockServices::default();
        let text = make_wide("Ready.");
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SETSTATUSBAR, 2, text.as_ptr() as isize) };
        assert_eq!(r, Some(1));
        assert_eq!(s.calls(), vec!["status[2]=Ready."]);
    }

    #[test]
    fn set_status_bar_null_lparam_returns_zero() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SETSTATUSBAR, 0, 0) };
        assert_eq!(r, Some(0));
        assert!(s.calls().is_empty());
    }

    #[test]
    fn save_current_dispatches() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SAVECURRENTFILE, 0, 0) };
        assert_eq!(r, Some(1));
        assert_eq!(s.calls(), vec!["save"]);
    }

    /// A save the host refused or could not write answers FALSE, as in
    /// Notepad++, so a plugin can tell it did not happen.
    #[test]
    fn save_current_answers_false_when_nothing_was_saved() {
        let mut s = MockServices {
            save_fails: true,
            ..MockServices::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SAVECURRENTFILE, 0, 0) };
        assert_eq!(r, Some(0));
        assert_eq!(s.calls(), vec!["save"]);
    }

    #[test]
    fn doopen_decodes_path() {
        let mut s = MockServices::default();
        let p = make_wide("C:/work/foo.txt");
        let r = unsafe { dispatch_nppm(&mut s, NPPM_DOOPEN, 0, p.as_ptr() as isize) };
        assert_eq!(r, Some(1));
        assert_eq!(s.calls(), vec!["open=C:/work/foo.txt"]);
    }

    #[test]
    fn doopen_null_lparam_is_zero() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_DOOPEN, 0, 0) };
        assert_eq!(r, Some(0));
        assert!(s.calls().is_empty());
    }

    #[test]
    fn fif_launch_decodes_dir_and_filters() {
        let mut s = MockServices::default();
        let dir = make_wide(r"C:\src");
        let filters = make_wide("*.rs *.toml");
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_LAUNCHFINDINFILESDLG,
                dir.as_ptr() as usize,
                filters.as_ptr() as isize,
            )
        };
        assert_eq!(r, Some(1));
        assert_eq!(
            s.calls(),
            vec![r"fif_launch[dir=C:\src,filters=*.rs *.toml]"]
        );
    }

    #[test]
    fn fif_launch_null_args_passes_none() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_LAUNCHFINDINFILESDLG, 0, 0) };
        assert_eq!(r, Some(1));
        assert_eq!(s.calls(), vec!["fif_launch[dir=<none>,filters=<none>]"]);
    }

    #[test]
    fn fif_launch_partial_prefill_dir_only() {
        let mut s = MockServices::default();
        let dir = make_wide(r"C:\proj");
        let r =
            unsafe { dispatch_nppm(&mut s, NPPM_LAUNCHFINDINFILESDLG, dir.as_ptr() as usize, 0) };
        assert_eq!(r, Some(1));
        assert_eq!(s.calls(), vec![r"fif_launch[dir=C:\proj,filters=<none>]"]);
    }

    #[test]
    fn fif_launch_bad_surrogate_dir_falls_back_to_none() {
        // Lone high surrogate followed by NUL: not a valid UTF-16
        // sequence. The reader refuses it rather than substituting
        // U+FFFD, and the dispatcher arm reads the refusal as `None`,
        // so a bad surrogate in `wparam` doesn't trash a good `lparam`
        // prefill (and vice versa).
        let bad: [u16; 2] = [0xD800, 0x0000];
        let filters = make_wide("*.txt");
        let mut s = MockServices::default();
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_LAUNCHFINDINFILESDLG,
                bad.as_ptr() as usize,
                filters.as_ptr() as isize,
            )
        };
        assert_eq!(r, Some(1));
        assert_eq!(s.calls(), vec!["fif_launch[dir=<none>,filters=*.txt]"]);
    }

    /// The version must clear a plugin's *minimum-version floor*, which
    /// is the shape that actually bites: `NppExec` refuses to initialise
    /// below 5.1, and Code++ used to answer 0.1 and be locked out.
    #[test]
    fn get_npp_version_reports_a_notepad_plus_plus_compatible_version() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETNPPVERSION, 0, 0) }.unwrap();
        let (major, minor) = ((r >> 16) as u16, (r & 0xFFFF) as u16);
        assert_eq!((major, minor), (8, 991), "8.9.9.1, unpadded");
        // The floor NppExec checks, and a couple of others plugins use.
        for (floor_major, floor_minor) in [(5u16, 1u16), (7, 0), (8, 0)] {
            let floor = pack_npp_version(floor_major, floor_minor, false);
            assert!(
                r >= floor,
                "reported version {r:#x} fails a >= {floor_major}.{floor_minor} floor"
            );
        }
    }

    /// `wParam` is `ADD_ZERO_PADDING`. A version of three minor digits
    /// reads the same either way, as 8.9.9.1's does in Notepad++
    /// (measured); `pack_npp_version_matches_the_documented_examples`
    /// covers the shorter ones.
    #[test]
    fn get_npp_version_honours_the_zero_padding_flag() {
        let mut s = MockServices::default();
        let plain = unsafe { dispatch_nppm(&mut s, NPPM_GETNPPVERSION, 0, 0) }.unwrap();
        let padded = unsafe { dispatch_nppm(&mut s, NPPM_GETNPPVERSION, 1, 0) }.unwrap();
        assert_eq!((plain, padded), (0x803DF, 0x803DF));
    }

    /// Upstream's own documented examples, which are the only
    /// authority on how the minor digits pack.
    #[test]
    fn pack_npp_version_matches_the_documented_examples() {
        // v8.9.6.4 -> 964 either way; v9 -> 0 either way.
        assert_eq!(pack_npp_version(8, 964, false) & 0xFFFF, 964);
        assert_eq!(pack_npp_version(8, 964, true) & 0xFFFF, 964);
        assert_eq!(pack_npp_version(9, 0, false) & 0xFFFF, 0);
        assert_eq!(pack_npp_version(9, 0, true) & 0xFFFF, 0);
        // v6.9 -> 9 unpadded, 900 padded. v6.6.6 -> 66 / 660.
        assert_eq!(pack_npp_version(6, 9, false) & 0xFFFF, 9);
        assert_eq!(pack_npp_version(6, 9, true) & 0xFFFF, 900);
        assert_eq!(pack_npp_version(6, 66, false) & 0xFFFF, 66);
        assert_eq!(pack_npp_version(6, 66, true) & 0xFFFF, 660);
        // The major lands in the high word in every case.
        assert_eq!(pack_npp_version(8, 41, true) >> 16, 8);
    }

    #[test]
    fn get_current_buffer_id_returns_active() {
        let mut s = MockServices {
            current_buffer: 42,
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETCURRENTBUFFERID, 0, 0) };
        assert_eq!(r, Some(42));
    }

    #[test]
    fn get_full_path_writes_the_path_and_answers_its_length() {
        // Notepad++'s contract: the length in TCHARs, the NUL not
        // counted, from the write as from the probe.
        let mut s = MockServices {
            buffer_paths: vec![(7, PathBuf::from("D:/notes.txt"))],
            ..Default::default()
        };
        let mut buf = vec![0xFFFFu16; MAX_PATH_TCHARS];
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_GETFULLPATHFROMBUFFERID,
                7,
                buf.as_mut_ptr() as isize,
            )
        };
        assert_eq!(r, Some(12));
        assert_eq!(wide_answer(&buf), "D:/notes.txt");
        assert_eq!(buf[13], 0xFFFF, "nothing past the NUL");
    }

    #[test]
    fn get_full_path_unknown_id_returns_minus_one() {
        // Notepad++'s header and source say -1; 8.9.8.1 was measured
        // answering 0. Code++ keeps the documented -1.
        let mut s = MockServices::default();
        let mut buf = vec![0xFFFFu16; MAX_PATH_TCHARS];
        for lparam in [buf.as_mut_ptr() as isize, 0] {
            let r = unsafe { dispatch_nppm(&mut s, NPPM_GETFULLPATHFROMBUFFERID, 999, lparam) };
            assert_eq!(r, Some(-1));
        }
        assert!(buf.iter().all(|&u| u == 0xFFFF));
    }

    #[test]
    fn get_full_path_probe_returns_the_length() {
        // A plugin allocates the probe's answer plus one, which the
        // write fills exactly. Until Phase 5 the probe answered
        // MAX_PATH whatever the path.
        let mut s = MockServices {
            buffer_paths: vec![(7, PathBuf::from("D:/short.txt"))],
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETFULLPATHFROMBUFFERID, 7, 0) };
        assert_eq!(r, Some(12));
        let mut buf = vec![0xFFFFu16; 13];
        let w = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_GETFULLPATHFROMBUFFERID,
                7,
                buf.as_mut_ptr() as isize,
            )
        };
        assert_eq!(w, r);
        assert_eq!(wide_answer(&buf), "D:/short.txt");
    }

    #[test]
    fn get_full_path_answers_an_untitled_buffer_with_its_name() {
        // Measured: Notepad++ answers "new 1" with 5 from the probe and
        // the write. Until Phase 5 Code++ answered -1.
        let mut s = MockServices {
            untitled_names: vec![(7, "new 1".to_string())],
            ..Default::default()
        };
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_GETFULLPATHFROMBUFFERID, 7, 0) },
            Some(5)
        );
        let mut buf = vec![0xFFFFu16; 6];
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_GETFULLPATHFROMBUFFERID,
                7,
                buf.as_mut_ptr() as isize,
            )
        };
        assert_eq!(r, Some(5));
        assert_eq!(wide_answer(&buf), "new 1");
    }

    /// Write buffer `id`'s full path into `buf` through
    /// `NPPM_GETFULLPATHFROMBUFFERID`.
    fn full_path_into(s: &mut MockServices, id: usize, buf: &mut [u16]) -> Option<isize> {
        unsafe {
            dispatch_nppm(
                s,
                NPPM_GETFULLPATHFROMBUFFERID,
                id,
                buf.as_mut_ptr() as isize,
            )
        }
    }

    #[test]
    fn get_full_path_refuses_a_path_that_is_not_unicode() {
        // -1 from the probe and the write, where the path used to be
        // written lossily, naming another file. Nothing is written: a
        // plugin that sizes its buffer from the probe's -1 has room for
        // nothing.
        let mut s = MockServices {
            buffer_paths: vec![(7, non_unicode_path())],
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETFULLPATHFROMBUFFERID, 7, 0) };
        assert_eq!(r, Some(-1));
        let mut buf = vec![0xFFFFu16; MAX_PATH_TCHARS + 1];
        assert_eq!(full_path_into(&mut s, 7, &mut buf), Some(-1));
        assert!(buf.iter().all(|&u| u == 0xFFFF));
    }

    #[test]
    fn get_full_path_writes_a_long_path_to_a_plugin_that_asked_its_length() {
        // Notepad++ opens no file whose path is 259 units or more, so a
        // plugin written for it may pass a `MAX_PATH` buffer without
        // asking. Code++ opens such files, and writes one only straight
        // after the probe that told the plugin how long it is. Until
        // Phase 5 it was refused with -1 from the probe and the write.
        for units in [MAX_PATH_TCHARS, 1000] {
            let long = "z".repeat(units);
            let mut s = MockServices {
                buffer_paths: vec![(7, PathBuf::from(&long))],
                ..Default::default()
            };
            let probe = unsafe { dispatch_nppm(&mut s, NPPM_GETFULLPATHFROMBUFFERID, 7, 0) };
            assert_eq!(probe, Some(units as isize), "{units}: the probe");
            // The buffer the probe says to allocate, one unit of sentinel
            // past it.
            let mut buf = vec![0xFFFFu16; units + 2];
            assert_eq!(full_path_into(&mut s, 7, &mut buf), probe, "{units}");
            assert_eq!(wide_answer(&buf), long, "{units}");
            assert_eq!(buf[units + 1], 0xFFFF, "{units}: nothing past the buffer");

            // Without the probe, refused, whatever the buffer: the
            // plugin may have a `MAX_PATH` one. The probe held for the
            // one write after it.
            let mut buf = vec![0xFFFFu16; 2 * units];
            assert_eq!(full_path_into(&mut s, 7, &mut buf), Some(-1), "{units}");
            assert!(buf.iter().all(|&u| u == 0xFFFF), "{units}: nothing written");
        }
    }

    #[test]
    fn a_full_path_probe_holds_for_the_next_message_on_its_buffer_alone() {
        let long = "z".repeat(MAX_PATH_TCHARS);
        let mut s = MockServices {
            buffer_paths: vec![(7, PathBuf::from(&long)), (8, PathBuf::from(&long))],
            ..Default::default()
        };
        let probe = |s: &mut MockServices, id: usize| unsafe {
            dispatch_nppm(s, NPPM_GETFULLPATHFROMBUFFERID, id, 0)
        };
        let mut buf = vec![0xFFFFu16; 2 * MAX_PATH_TCHARS];
        // A probe of another buffer says nothing of this one's.
        probe(&mut s, 8);
        assert_eq!(full_path_into(&mut s, 7, &mut buf), Some(-1));
        // Nor does a probe with another message after it, of any kind.
        probe(&mut s, 7);
        unsafe { dispatch_nppm(&mut s, NPPM_GETCURRENTBUFFERID, 0, 0) };
        assert_eq!(full_path_into(&mut s, 7, &mut buf), Some(-1));
        // Nor one on another thread.
        probe(&mut s, 7);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut s = MockServices {
                    buffer_paths: vec![(7, PathBuf::from(&long))],
                    ..Default::default()
                };
                let mut buf = vec![0xFFFFu16; 2 * MAX_PATH_TCHARS];
                assert_eq!(full_path_into(&mut s, 7, &mut buf), Some(-1));
            });
        });
        assert!(buf.iter().all(|&u| u == 0xFFFF), "nothing written");
        // The probe on this thread still holds for its own write.
        assert_eq!(
            full_path_into(&mut s, 7, &mut buf),
            Some(MAX_PATH_TCHARS as isize)
        );
        assert_eq!(wide_answer(&buf), long);
    }

    #[test]
    fn plugin_save_reads_the_four_save_messages_and_nothing_else() {
        let path = make_wide("D:/dir/a.txt");
        let lparam = path.as_ptr() as isize;
        let save = |msg, wparam, lparam| {
            unsafe { plugin_save(msg, wparam, lparam) }.map(|message| message.save().clone())
        };
        assert_eq!(save(NPPM_SAVECURRENTFILE, 0, 0), Some(PluginSave::Current));
        assert_eq!(save(NPPM_SAVEALLFILES, 0, 0), Some(PluginSave::All));
        assert_eq!(
            save(NPPM_SAVECURRENTFILEAS, 0, lparam),
            Some(PluginSave::CurrentAs(PathBuf::from("D:/dir/a.txt")))
        );
        assert_eq!(
            save(NPPM_SAVEFILE, 0, lparam),
            Some(PluginSave::File(PathBuf::from("D:/dir/a.txt")))
        );
        // A copy is not announced, so the dispatcher makes it.
        assert_eq!(save(NPPM_SAVECURRENTFILEAS, 1, lparam), None);
        // A path that cannot be read is the dispatcher's to answer 0 for:
        // NULL, a kernel-range pointer, the empty string, a string that
        // does not decode.
        let empty = make_wide("");
        let surrogate: Vec<u16> = vec![0xD800, 0];
        for msg in [NPPM_SAVECURRENTFILEAS, NPPM_SAVEFILE] {
            for bad in [0, -8, empty.as_ptr() as isize, surrogate.as_ptr() as isize] {
                assert_eq!(save(msg, 0, bad), None, "{msg} {bad}");
            }
        }
        // And no other message is a save, whatever it carries.
        for msg in [
            NPPM_DOOPEN,
            NPPM_RELOADFILE,
            NPPM_MENUCOMMAND,
            NPPM_SAVECURRENTSESSION,
            NPPM_GETCURRENTBUFFERID,
        ] {
            assert_eq!(save(msg, 0, lparam), None, "{msg}");
        }
    }

    #[test]
    fn a_save_a_host_makes_itself_ends_the_full_path_probe() {
        // A host that makes a plugin's save itself never hands the message
        // to the dispatcher, which is where a probe is taken. A Save As
        // can give the probed buffer another path, so the probe ends with
        // the save as with any other message.
        let long = "z".repeat(MAX_PATH_TCHARS);
        let mut s = MockServices {
            buffer_paths: vec![(7, PathBuf::from(&long))],
            ..Default::default()
        };
        let probe =
            |s: &mut MockServices| unsafe { dispatch_nppm(s, NPPM_GETFULLPATHFROMBUFFERID, 7, 0) };
        let mut buf = vec![0xFFFFu16; 2 * MAX_PATH_TCHARS];
        let path = make_wide("D:/dir/a.txt");
        for (msg, lparam) in [
            (NPPM_SAVECURRENTFILE, 0),
            (NPPM_SAVEALLFILES, 0),
            (NPPM_SAVECURRENTFILEAS, path.as_ptr() as isize),
            (NPPM_SAVEFILE, path.as_ptr() as isize),
        ] {
            probe(&mut s);
            // The probe from before the save does not hold inside it,
            // where a notification handler may write, nor after it.
            let message = unsafe { plugin_save(msg, 0, lparam) }.expect("a save");
            assert_eq!(full_path_into(&mut s, 7, &mut buf), Some(-1), "{msg}");
            drop(message);
            assert_eq!(full_path_into(&mut s, 7, &mut buf), Some(-1), "{msg}");
            assert!(buf.iter().all(|&u| u == 0xFFFF), "{msg}: nothing written");
        }
        // A probe sent from inside the save, by a notification handler,
        // does not outlive the message either.
        let message = unsafe { plugin_save(NPPM_SAVECURRENTFILE, 0, 0) }.expect("a save");
        probe(&mut s);
        drop(message);
        assert_eq!(full_path_into(&mut s, 7, &mut buf), Some(-1));
        assert!(buf.iter().all(|&u| u == 0xFFFF), "nothing written");
        // A message that is no save leaves the probe to the dispatcher.
        probe(&mut s);
        assert!(unsafe { plugin_save(NPPM_GETCURRENTBUFFERID, 0, 0) }.is_none());
        assert_eq!(
            full_path_into(&mut s, 7, &mut buf),
            Some(MAX_PATH_TCHARS as isize)
        );
    }

    #[test]
    fn a_dark_mode_theming_ends_the_full_path_probe() {
        let long = "z".repeat(MAX_PATH_TCHARS);
        let mut s = MockServices {
            buffer_paths: vec![(7, PathBuf::from(&long))],
            ..Default::default()
        };
        let probe =
            |s: &mut MockServices| unsafe { dispatch_nppm(s, NPPM_GETFULLPATHFROMBUFFERID, 7, 0) };
        let mut buf = vec![0xFFFFu16; 2 * MAX_PATH_TCHARS];
        probe(&mut s);
        let message =
            plugin_dark_mode_theme(NPPM_DARKMODESUBCLASSANDTHEME, 0x0B, 0x1234).expect("it");
        assert_eq!((message.flags(), message.window()), (0x0B, 0x1234));
        assert_eq!(
            full_path_into(&mut s, 7, &mut buf),
            Some(-1),
            "ended on arrival"
        );
        // A probe a control's handler sends while it is styled.
        probe(&mut s);
        drop(message);
        assert_eq!(
            full_path_into(&mut s, 7, &mut buf),
            Some(-1),
            "ended with it"
        );
        assert!(buf.iter().all(|&u| u == 0xFFFF), "nothing written");
        #[cfg(target_pointer_width = "64")]
        assert_eq!(
            plugin_dark_mode_theme(NPPM_DARKMODESUBCLASSANDTHEME, 1 << 32 | 0x0B, 0)
                .map(|m| m.flags()),
            Some(0),
            "a wider value names no flags"
        );
        probe(&mut s);
        assert!(plugin_dark_mode_theme(NPPM_GETCURRENTBUFFERID, 0x0B, 0).is_none());
        assert_eq!(
            full_path_into(&mut s, 7, &mut buf),
            Some(MAX_PATH_TCHARS as isize),
            "another message leaves the probe to the dispatcher"
        );
    }

    /// Which messages ask for a menu command, and which id each names: the
    /// whole `lParam` of `NPPM_MENUCOMMAND`, the low word of a
    /// `WM_COMMAND`'s `wParam`.
    #[test]
    fn a_menu_command_is_read_from_the_two_messages_that_ask_for_one() {
        let id = |msg, wparam, lparam| plugin_command(msg, wparam, lparam).map(|m| m.id());
        let wm_command = crate::ffi::WM_COMMAND;
        assert_eq!(id(NPPM_MENUCOMMAND, 7, 41_001), Some(41_001));
        assert_eq!(id(NPPM_MENUCOMMAND, 0, 65_536 + 41_001), Some(106_537));
        assert_eq!(id(NPPM_MENUCOMMAND, 0, -1), Some(-1));
        assert_eq!(id(wm_command, 41_001, 7), Some(41_001));
        assert_eq!(id(wm_command, 5 * 0x1_0000 + 41_001, 0), Some(41_001));
        for msg in [NPPM_SETMENUITEMCHECK, NPPM_SAVECURRENTFILE, 0x0112, 0] {
            assert_eq!(id(msg, 41_001, 41_001), None, "{msg}");
        }
    }

    /// `NPPM_MENUCOMMAND` ends a full-path probe, as it arrives and again
    /// when the command is done, as a save does; a `WM_COMMAND`, which is
    /// no NPPM message, leaves it.
    #[test]
    fn a_menu_command_a_host_runs_itself_ends_the_full_path_probe() {
        let long = "z".repeat(MAX_PATH_TCHARS);
        let mut s = MockServices {
            buffer_paths: vec![(7, PathBuf::from(&long))],
            ..Default::default()
        };
        let probe =
            |s: &mut MockServices| unsafe { dispatch_nppm(s, NPPM_GETFULLPATHFROMBUFFERID, 7, 0) };
        let mut buf = vec![0xFFFFu16; 2 * MAX_PATH_TCHARS];
        probe(&mut s);
        let message = plugin_command(NPPM_MENUCOMMAND, 0, 41_001).expect("a command");
        assert_eq!(full_path_into(&mut s, 7, &mut buf), Some(-1));
        probe(&mut s);
        drop(message);
        assert_eq!(full_path_into(&mut s, 7, &mut buf), Some(-1));
        assert!(buf.iter().all(|&u| u == 0xFFFF), "nothing written");

        probe(&mut s);
        drop(plugin_command(crate::ffi::WM_COMMAND, 41_001, 0).expect("a command"));
        assert_eq!(
            full_path_into(&mut s, 7, &mut buf),
            Some(MAX_PATH_TCHARS as isize)
        );
    }

    #[test]
    fn a_full_path_probe_holds_for_the_plugin_it_was_taken_for_alone() {
        // Another plugin's code can run between a plugin's probe and its
        // write without a message of the host's own in between, a command
        // posted to the main window, say. Its write does not take the
        // probe when the host knows whose code is running.
        use crate::caller::CallingPlugin;
        let long = "z".repeat(MAX_PATH_TCHARS);
        let mut s = MockServices {
            buffer_paths: vec![(7, PathBuf::from(&long))],
            ..Default::default()
        };
        let mut buf = vec![0xFFFFu16; 2 * MAX_PATH_TCHARS];
        let probe_as = |s: &mut MockServices, plugin: Option<usize>| {
            let _mark = plugin.map(CallingPlugin::enter);
            unsafe { dispatch_nppm(s, NPPM_GETFULLPATHFROMBUFFERID, 7, 0) }
        };
        for (probed_by, written_by) in [(Some(0), Some(1)), (Some(0), None), (None, Some(1))] {
            probe_as(&mut s, probed_by);
            let _mark = written_by.map(CallingPlugin::enter);
            assert_eq!(
                full_path_into(&mut s, 7, &mut buf),
                Some(-1),
                "probed by {probed_by:?}, written by {written_by:?}"
            );
        }
        assert!(buf.iter().all(|&u| u == 0xFFFF), "nothing written");
        // The plugin that probed gets it.
        probe_as(&mut s, Some(0));
        let _mark = CallingPlugin::enter(0);
        assert_eq!(
            full_path_into(&mut s, 7, &mut buf),
            Some(MAX_PATH_TCHARS as isize)
        );
        assert_eq!(wide_answer(&buf), long);
    }

    #[test]
    fn a_probe_sent_from_plugin_code_a_message_runs_ends_with_that_message() {
        // A plugin sends NPPM_MSGTOPLUGIN; the target's messageProc, which
        // runs inside it, probes buffer 7. The probe does not outlive the
        // outer message: the outer plugin's next message, a write of
        // buffer 7 into a `MAX_PATH` buffer, is refused, not overrun.
        use crate::ffi::CommunicationInfo;
        let long = "z".repeat(1000);
        let mut s = MockServices {
            buffer_paths: vec![(7, PathBuf::from(&long))],
            forward_plugin_found: true,
            forward_hook: Some(|s| {
                let r = unsafe { dispatch_nppm(s, NPPM_GETFULLPATHFROMBUFFERID, 7, 0) };
                assert_eq!(r, Some(1000), "the target's probe");
            }),
            ..Default::default()
        };
        let target = make_wide("Target");
        let mut src = make_wide("Source");
        let info = CommunicationInfo {
            internal_msg: 1,
            src_module_name: src.as_mut_ptr(),
            info: core::ptr::null_mut(),
        };
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_MSGTOPLUGIN,
                target.as_ptr() as usize,
                &raw const info as isize,
            )
        };
        assert_eq!(r, Some(1));
        assert!(s
            .calls()
            .iter()
            .any(|c| c.starts_with("forward_plugin_message")));
        // Room past `MAX_PATH` for the whole path, so a host that took the
        // probe shows it by writing here rather than past the buffer.
        let mut buf = vec![0xFFFFu16; 2 * 1000];
        assert_eq!(full_path_into(&mut s, 7, &mut buf), Some(-1));
        assert!(buf.iter().all(|&u| u == 0xFFFF), "nothing written");
    }

    #[test]
    fn a_probe_is_not_handed_to_a_write_sent_from_plugin_code_the_next_message_runs() {
        // A plugin probes buffer 7, then sends NPPM_MSGTOPLUGIN; the
        // target's messageProc, which runs inside it, writes buffer 7 into
        // a buffer of its own. The probe ended with the message after it,
        // the NPPM_MSGTOPLUGIN, so the target's write is refused, not
        // handed the outer plugin's length.
        use crate::ffi::CommunicationInfo;
        let long = "z".repeat(1000);
        let mut s = MockServices {
            buffer_paths: vec![(7, PathBuf::from(&long))],
            forward_plugin_found: true,
            forward_hook: Some(|s| {
                // Room past `MAX_PATH` for the whole path, so a host that
                // handed over the probe shows it by writing here.
                let mut buf = vec![0xFFFFu16; 2 * 1000];
                let r = full_path_into(s, 7, &mut buf);
                s.hook_answer = Some((r, buf.iter().all(|&u| u == 0xFFFF)));
            }),
            ..Default::default()
        };
        let probe = unsafe { dispatch_nppm(&mut s, NPPM_GETFULLPATHFROMBUFFERID, 7, 0) };
        assert_eq!(probe, Some(1000));
        let target = make_wide("Target");
        let mut src = make_wide("Source");
        let info = CommunicationInfo {
            internal_msg: 1,
            src_module_name: src.as_mut_ptr(),
            info: core::ptr::null_mut(),
        };
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_MSGTOPLUGIN,
                target.as_ptr() as usize,
                &raw const info as isize,
            )
        };
        assert_eq!(r, Some(1));
        assert_eq!(
            s.hook_answer,
            Some((Some(-1), true)),
            "the target's write: refused, nothing written"
        );
    }

    #[test]
    fn a_path_that_grew_since_its_probe_is_refused() {
        // The plugin allocated what the probe told it to: a path renamed
        // in between to a longer one does not fit that, short or long,
        // where until Phase 5 a short one was written up to `MAX_PATH`.
        let mut s = MockServices {
            buffer_paths: vec![(7, PathBuf::from("D:/a.txt"))],
            ..Default::default()
        };
        let probe = unsafe { dispatch_nppm(&mut s, NPPM_GETFULLPATHFROMBUFFERID, 7, 0) };
        assert_eq!(probe, Some(8));
        s.buffer_paths = vec![(7, PathBuf::from("D:/ab.txt"))];
        let mut buf = vec![0xFFFFu16; MAX_PATH_TCHARS];
        assert_eq!(full_path_into(&mut s, 7, &mut buf), Some(-1));
        assert!(buf.iter().all(|&u| u == 0xFFFF));
        // One that shrank still fits.
        unsafe { dispatch_nppm(&mut s, NPPM_GETFULLPATHFROMBUFFERID, 7, 0) };
        s.buffer_paths = vec![(7, PathBuf::from("D:/b"))];
        assert_eq!(full_path_into(&mut s, 7, &mut buf), Some(4));
        assert_eq!(wide_answer(&buf), "D:/b");
    }

    #[test]
    fn get_full_path_writes_up_to_max_path_without_a_probe() {
        // A plugin that skips the probe gets a path one unit shorter
        // than `MAX_PATH` whole, its NUL in the last unit.
        let fits = "z".repeat(MAX_PATH_TCHARS - 1);
        let mut s = MockServices {
            buffer_paths: vec![(7, PathBuf::from(&fits))],
            ..Default::default()
        };
        let mut buf = vec![0xFFFFu16; MAX_PATH_TCHARS + 1];
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_GETFULLPATHFROMBUFFERID,
                7,
                buf.as_mut_ptr() as isize,
            )
        };
        assert_eq!(r, Some(MAX_PATH_TCHARS as isize - 1));
        assert_eq!(wide_answer(&buf), fits);
        assert_eq!(buf[MAX_PATH_TCHARS], 0xFFFF);
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETFULLPATHFROMBUFFERID, 7, -8) };
        assert_eq!(r, Some(-1));
    }

    #[test]
    fn get_full_path_ends_an_untitled_name_at_a_nul() {
        // The plugin's string ends at the first NUL, so its length
        // does: a name that holds one is answered up to it, from the
        // probe and the write alike.
        let mut s = MockServices {
            untitled_names: vec![(7, "new\u{0}1".to_string())],
            ..Default::default()
        };
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_GETFULLPATHFROMBUFFERID, 7, 0) },
            Some(3)
        );
        let mut buf = vec![0xFFFFu16; MAX_PATH_TCHARS];
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_GETFULLPATHFROMBUFFERID,
                7,
                buf.as_mut_ptr() as isize,
            )
        };
        assert_eq!(r, Some(3));
        assert_eq!(wide_answer(&buf), "new");
        assert_eq!(buf[4], 0xFFFF, "nothing past the NUL");
    }

    #[test]
    fn get_full_path_unknown_id_and_kernel_range_lparam_write_nothing() {
        // An unknown id, and a kernel-range lParam, answer -1 and write
        // nothing, whatever the path: nothing is written through a
        // negative pointer.
        let mut s = MockServices {
            buffer_paths: vec![(7, PathBuf::from("z".repeat(MAX_PATH_TCHARS)))],
            ..Default::default()
        };
        let mut buf = vec![0xFFFFu16; MAX_PATH_TCHARS];
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_GETFULLPATHFROMBUFFERID,
                8,
                buf.as_mut_ptr() as isize,
            )
        };
        assert_eq!(r, Some(-1));
        assert!(buf.iter().all(|&u| u == 0xFFFF));
        // A path the host would write, but a negative pointer.
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETFULLPATHFROMBUFFERID, 7, -8) };
        assert_eq!(r, Some(-1));
    }

    #[test]
    fn the_slot_messages_write_a_path_whole_or_as_an_empty_string() {
        // Through the dispatcher: a path too long for its `MAX_PATH`
        // slot is written as an empty string, and the paths beside it
        // are written whole.
        let long = "x".repeat(MAX_PATH_TCHARS);
        let mut s = open_tabs(&["C:/a.txt", &long, "C:/c.txt"], &[]);
        let mut bufs = vec![vec![0xFFFFu16; MAX_PATH_TCHARS]; 3];
        let mut slots: Vec<*mut u16> = bufs.iter_mut().map(Vec::as_mut_ptr).collect();
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_GETOPENFILENAMES,
                slots.as_mut_ptr() as usize,
                3,
            )
        };
        assert_eq!(r, Some(3));
        assert_eq!(wide_answer(&bufs[0]), "C:/a.txt");
        assert_eq!(bufs[1][0], 0, "the long path is written as nothing");
        assert!(bufs[1][1..].iter().all(|&u| u == 0xFFFF));
        assert_eq!(wide_answer(&bufs[2]), "C:/c.txt");

        // The session file's paths go through the same slot writer.
        s.session_paths = Some(vec![
            PathBuf::from("C:/a.txt"),
            PathBuf::from(&long),
            PathBuf::from("C:/c.txt"),
        ]);
        let session = make_wide("C:/sessions/s.xml");
        let mut bufs = vec![vec![0xFFFFu16; MAX_PATH_TCHARS]; 3];
        let mut slots: Vec<*mut u16> = bufs.iter_mut().map(Vec::as_mut_ptr).collect();
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_GETSESSIONFILES,
                slots.as_mut_ptr() as usize,
                session.as_ptr() as isize,
            )
        };
        assert_eq!(r, Some(1));
        assert_eq!(wide_answer(&bufs[0]), "C:/a.txt");
        assert_eq!(bufs[1][0], 0, "the long path is written as nothing");
        assert!(bufs[1][1..].iter().all(|&u| u == 0xFFFF));
        assert_eq!(wide_answer(&bufs[2]), "C:/c.txt");
    }

    #[test]
    fn the_slot_messages_refuse_a_kernel_range_array() {
        // A negative wParam is a kernel-range pointer to the array of
        // slots: nothing is read from it or written through it.
        let mut s = open_tabs(&["C:/a.txt"], &[]);
        let session = make_wide("C:/sessions/a.txt");
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETOPENFILENAMES, usize::MAX - 7, 1) };
        assert_eq!(r, Some(0));
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_GETSESSIONFILES,
                usize::MAX - 7,
                session.as_ptr() as isize,
            )
        };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn get_plugins_config_dir_writes_buffer() {
        let mut s = MockServices {
            plugins_dir: PathBuf::from("E:/codepp/plugins/config"),
            ..Default::default()
        };
        let mut buf = vec![0u16; MAX_PATH_TCHARS];
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_GETPLUGINSCONFIGDIR,
                buf.len(),
                buf.as_mut_ptr() as isize,
            )
        };
        assert_eq!(r, Some(1));
        let nul = buf.iter().position(|&u| u == 0).unwrap_or(buf.len());
        assert_eq!(
            String::from_utf16_lossy(&buf[..nul]),
            "E:/codepp/plugins/config"
        );
    }

    #[test]
    fn a_directory_message_with_no_capacity_writes_nothing() {
        // A plugin passes `wparam == 0` with a buffer: a broken caller,
        // or a probe that forgot to pass NULL. Notepad++ answers 0 and
        // writes nothing, and so does Code++, as for any refusal. The
        // unset cloud path, whose length is 0 too, included.
        for (msg, _) in DIR_MESSAGES {
            let mut s = dirs_all(Path::new("E:/codepp/plugins/config"));
            s.settings_cloud_dir = None;
            let mut buf = vec![0xFFFFu16; MAX_PATH_TCHARS];
            let r = unsafe { dispatch_nppm(&mut s, msg, 0, buf.as_mut_ptr() as isize) };
            assert_eq!(r, Some(0), "{msg}");
            assert!(buf.iter().all(|&u| u == 0xFFFF), "{msg}: nothing written");
        }
    }

    #[test]
    fn a_path_slot_holds_the_whole_path_or_nothing() {
        // A path too long for `MAX_PATH`, or not valid Unicode, is
        // written as an empty string, never cut or approximated, and
        // nothing is written past the slot.
        for path in [
            PathBuf::from("x".repeat(MAX_PATH_TCHARS)),
            non_unicode_path(),
        ] {
            let mut buf = vec![0xFFFFu16; MAX_PATH_TCHARS + 1];
            unsafe { write_path_slot(buf.as_mut_ptr(), &path) };
            assert_eq!(buf[0], 0, "{path:?}");
            assert!(buf[1..].iter().all(|&u| u == 0xFFFF), "{path:?}");
        }
        // One unit short of `MAX_PATH` fits, its NUL in the last unit.
        let mut buf = vec![0xFFFFu16; MAX_PATH_TCHARS + 1];
        let fits = "y".repeat(MAX_PATH_TCHARS - 1);
        unsafe { write_path_slot(buf.as_mut_ptr(), Path::new(&fits)) };
        assert_eq!(wide_answer(&buf), fits);
        assert_eq!(buf[MAX_PATH_TCHARS], 0xFFFF);
    }

    #[test]
    fn a_kernel_range_lparam_is_refused_by_the_directory_and_session_messages() {
        // A negative lParam is a kernel-range pointer: refused, as the
        // path messages refuse it, where until Phase 5 only NULL was.
        let mut s = MockServices {
            plugins_dir: PathBuf::from("E:/c"),
            plugin_home_dir: Some(PathBuf::from("E:/c")),
            settings_cloud_dir: Some(PathBuf::from("E:/c")),
            settings_dir: Some(PathBuf::from("E:/c")),
            ..Default::default()
        };
        for msg in [
            NPPM_GETPLUGINSCONFIGDIR,
            NPPM_GETPLUGINHOMEPATH,
            NPPM_GETSETTINGSCLOUDPATH,
            NPPM_GETNPPSETTINGSDIRPATH,
            NPPM_GETSESSIONFILES,
        ] {
            assert_eq!(
                unsafe { dispatch_nppm(&mut s, msg, MAX_PATH_TCHARS, -8) },
                Some(0),
                "{msg}"
            );
        }
    }

    /// The four directory messages, with what each answers for a
    /// directory it wrote: TRUE for the config dir, the length for the
    /// rest.
    const DIR_MESSAGES: [(u32, bool); 4] = [
        (NPPM_GETPLUGINSCONFIGDIR, false),
        (NPPM_GETPLUGINHOMEPATH, true),
        (NPPM_GETSETTINGSCLOUDPATH, true),
        (NPPM_GETNPPSETTINGSDIRPATH, true),
    ];

    /// A mock whose every directory message answers `dir`.
    fn dirs_all(dir: &Path) -> MockServices {
        MockServices {
            plugins_dir: dir.to_path_buf(),
            plugin_home_dir: Some(dir.to_path_buf()),
            settings_cloud_dir: Some(dir.to_path_buf()),
            settings_dir: Some(dir.to_path_buf()),
            ..Default::default()
        }
    }

    #[test]
    fn a_directory_that_does_not_fit_is_refused_not_cut() {
        // Until Phase 5 the three directory messages cut a directory
        // short and answered 1, naming another directory.
        let dir = PathBuf::from("E:/codepp/plugins/config");
        let len = dir.to_str().unwrap().len();
        for (msg, answers_length) in DIR_MESSAGES {
            let mut s = dirs_all(&dir);
            let mut buf = vec![0xFFFFu16; MAX_PATH_TCHARS];
            let r = unsafe { dispatch_nppm(&mut s, msg, len, buf.as_mut_ptr() as isize) };
            assert_eq!(r, Some(0), "{msg}");
            // Nothing written, as Notepad++ writes nothing, where until
            // Phase 5 Code++ left an empty string.
            assert!(buf.iter().all(|&u| u == 0xFFFF), "{msg}: nothing written");
            let r = unsafe { dispatch_nppm(&mut s, msg, len + 1, buf.as_mut_ptr() as isize) };
            let expected = if answers_length { len as isize } else { 1 };
            assert_eq!(r, Some(expected), "{msg}");
            assert_eq!(wide_answer(&buf), dir.to_str().unwrap(), "{msg}");
        }
        // One that is not valid Unicode is refused too, by each, from
        // the probe and the write alike.
        for (msg, _) in DIR_MESSAGES {
            let mut s = dirs_all(&non_unicode_path());
            let r = unsafe { dispatch_nppm(&mut s, msg, 0, 0) };
            assert_eq!(r, Some(0), "{msg}: the probe");
            let mut buf = vec![0xFFFFu16; MAX_PATH_TCHARS];
            let r =
                unsafe { dispatch_nppm(&mut s, msg, MAX_PATH_TCHARS, buf.as_mut_ptr() as isize) };
            assert_eq!(r, Some(0), "{msg}");
            assert!(buf.iter().all(|&u| u == 0xFFFF), "{msg}: nothing written");
        }
    }

    #[test]
    fn a_directory_message_answers_a_probe_with_the_length() {
        // Notepad++ answers a NULL lParam with the directory's length,
        // whatever wParam says, for the plugin to allocate that plus
        // one (measured against 8.9.8.1). Until Phase 5 Code++ answered
        // 0, so a plugin following that protocol allocated one unit
        // and was then refused.
        let dir = PathBuf::from("E:/codepp/plugins/config");
        let len = dir.to_str().unwrap().len() as isize;
        for (msg, answers_length) in DIR_MESSAGES {
            let mut s = dirs_all(&dir);
            for wparam in [0, 1000] {
                let r = unsafe { dispatch_nppm(&mut s, msg, wparam, 0) };
                assert_eq!(r, Some(len), "{msg}, wparam {wparam}");
            }
            // The protocol end to end: allocate the probe plus one.
            let probe = unsafe { dispatch_nppm(&mut s, msg, 0, 0) }.unwrap();
            let size = usize::try_from(probe).unwrap() + 1;
            let mut buf = vec![0xFFFFu16; size + 1];
            let r = unsafe { dispatch_nppm(&mut s, msg, size, buf.as_mut_ptr() as isize) };
            assert_eq!(r, Some(if answers_length { len } else { 1 }), "{msg}");
            assert_eq!(wide_answer(&buf), dir.to_str().unwrap(), "{msg}");
            assert_eq!(buf[size], 0xFFFF, "{msg}: nothing past the buffer");
        }
    }

    #[test]
    fn a_directory_message_counts_utf16_units() {
        // A TCHAR is a UTF-16 unit: `ä` is one, `𝔸` two, and either is
        // more than one byte of UTF-8.
        let dir = PathBuf::from("E:/ä/𝔸");
        let units = dir.to_str().unwrap().encode_utf16().count();
        assert_eq!(units, 7);
        for (msg, answers_length) in DIR_MESSAGES {
            let mut s = dirs_all(&dir);
            let r = unsafe { dispatch_nppm(&mut s, msg, 0, 0) };
            assert_eq!(r, Some(units as isize), "{msg}: the probe");
            let mut buf = vec![0xFFFFu16; units + 2];
            let r = unsafe { dispatch_nppm(&mut s, msg, units, buf.as_mut_ptr() as isize) };
            assert_eq!(r, Some(0), "{msg}: no room for the NUL");
            let r = unsafe { dispatch_nppm(&mut s, msg, units + 1, buf.as_mut_ptr() as isize) };
            let expected = if answers_length { units as isize } else { 1 };
            assert_eq!(r, Some(expected), "{msg}");
            assert_eq!(wide_answer(&buf), dir.to_str().unwrap(), "{msg}");
            assert_eq!(buf[units + 1], 0xFFFF, "{msg}: nothing past the buffer");
        }
    }

    #[test]
    fn a_directory_message_writes_a_directory_of_any_length_to_a_buffer_that_holds_it() {
        // As Notepad++ does: the probe answers the length, and the write
        // goes to a buffer as large as the plugin says it has, past
        // `MAX_PATH` too. Until Phase 5 a directory of `MAX_PATH` units
        // or more was refused from the probe and the write.
        for units in [MAX_PATH_TCHARS - 1, MAX_PATH_TCHARS, 1000] {
            let dir = PathBuf::from("d".repeat(units));
            for (msg, answers_length) in DIR_MESSAGES {
                let mut s = dirs_all(&dir);
                let r = unsafe { dispatch_nppm(&mut s, msg, 0, 0) };
                assert_eq!(r, Some(units as isize), "{msg} {units}: the probe");
                let expected = if answers_length { units as isize } else { 1 };
                for cap in [units + 1, usize::MAX] {
                    let mut buf = vec![0xFFFFu16; units + 2];
                    let r = unsafe { dispatch_nppm(&mut s, msg, cap, buf.as_mut_ptr() as isize) };
                    assert_eq!(r, Some(expected), "{msg} {units}, capacity {cap}");
                    assert_eq!(wide_answer(&buf), dir.to_str().unwrap(), "{msg} {units}");
                    assert_eq!(buf[units + 1], 0xFFFF, "{msg} {units}: nothing past it");
                }
                // One unit short of that, refused, with nothing written.
                let mut buf = vec![0xFFFFu16; units + 2];
                let r = unsafe { dispatch_nppm(&mut s, msg, units, buf.as_mut_ptr() as isize) };
                assert_eq!(r, Some(0), "{msg} {units}");
                assert!(buf.iter().all(|&u| u == 0xFFFF), "{msg} {units}");
            }
        }
    }

    #[test]
    fn a_missing_directory_answers_zero() {
        // An unresolvable plugins or settings directory answers 0 from
        // the probe and the write, the write writing nothing.
        for msg in [NPPM_GETPLUGINHOMEPATH, NPPM_GETNPPSETTINGSDIRPATH] {
            let mut s = MockServices::default();
            assert_eq!(
                unsafe { dispatch_nppm(&mut s, msg, 0, 0) },
                Some(0),
                "{msg}"
            );
            let mut buf = vec![0xFFFFu16; MAX_PATH_TCHARS];
            let r =
                unsafe { dispatch_nppm(&mut s, msg, MAX_PATH_TCHARS, buf.as_mut_ptr() as isize) };
            assert_eq!(r, Some(0), "{msg}");
            assert!(buf.iter().all(|&u| u == 0xFFFF), "{msg}: nothing written");
        }
    }

    #[test]
    fn the_settings_dir_answers_the_host_settings_directory() {
        let dir = PathBuf::from("C:/Users/me/AppData/Roaming/Code++");
        let mut s = MockServices {
            settings_dir: Some(dir.clone()),
            ..Default::default()
        };
        let mut buf = vec![0u16; MAX_PATH_TCHARS];
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_GETNPPSETTINGSDIRPATH,
                MAX_PATH_TCHARS,
                buf.as_mut_ptr() as isize,
            )
        };
        assert_eq!(r, Some(dir.to_str().unwrap().len() as isize));
        assert_eq!(wide_answer(&buf), dir.to_str().unwrap());
    }

    #[test]
    fn menucommand_routes_cmd_id() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_MENUCOMMAND, 0, 41006) };
        assert_eq!(r, Some(1));
        assert_eq!(s.calls(), vec!["menu_cmd=41006"]);
    }

    /// `NPPM_RELOADFILE` with `name` and `wparam`, answering what it
    /// returned.
    fn reload_named(s: &mut MockServices, wparam: usize, name: &str) -> isize {
        let p = make_wide(name);
        unsafe { dispatch_nppm(s, NPPM_RELOADFILE, wparam, p.as_ptr() as isize) }.unwrap()
    }

    #[test]
    fn reload_file_reloads_the_open_buffer_with_that_name() {
        // Found as NPPM_SWITCHTOFILE finds a buffer, and reloaded through
        // the NPPM_RELOADBUFFERID path. The alert flag reaches the host as
        // sent: it decides whether unsaved work may be discarded, so it
        // cannot be assumed.
        let mut s = open_tabs(&["D:/a.txt", "D:/b.txt"], &[]);
        assert_eq!(reload_named(&mut s, 1, "D:/b.txt"), 1);
        assert_eq!(reload_named(&mut s, 0, "d:/A.TXT"), 1);
        assert_eq!(
            s.calls(),
            vec![
                "reload_id[2]=D:/b.txt alert=true",
                "reload_id[1]=D:/a.txt alert=false",
            ]
        );
    }

    #[test]
    fn reload_file_never_opens_or_reloads_another_buffer() {
        // Notepad++ 8.9.8.1 answers FALSE for NULL and for a name no shown
        // buffer has, and acts on nothing (read from its source). Until
        // Phase 5 Code++ reloaded the current buffer for NULL, compared
        // the path exactly, and opened a path no tab held.
        let mut s = MockServices {
            current_buffer: 1,
            ..open_tabs(&["D:\\work\\a.txt"], &["new 1"])
        };
        // NULL, with the current buffer a file that could be reloaded.
        for wparam in [0, 1] {
            assert_eq!(
                unsafe { dispatch_nppm(&mut s, NPPM_RELOADFILE, wparam, 0) },
                Some(0)
            );
        }
        for other in [
            "D:/c.txt",
            "D:/work/a.txt",
            "a.txt",
            "D:\\work\\a.txt ",
            "D:\\work\\\u{E4}.txt",
            "",
        ] {
            assert_eq!(reload_named(&mut s, 0, other), 0, "{other:?}");
        }
        assert!(s.calls().is_empty(), "{:?}", s.calls());
    }

    #[test]
    fn reload_file_prefers_the_exact_name() {
        // As NPPM_SWITCHTOFILE: of two files whose paths differ in ASCII
        // case alone, the one named exactly is reloaded, not the first in
        // tab order; a name neither matches exactly takes the first.
        let mut s = open_tabs(&["/x/a.txt", "/x/A.txt"], &[]);
        assert_eq!(reload_named(&mut s, 0, "/x/A.txt"), 1);
        assert_eq!(reload_named(&mut s, 0, "/X/A.TXT"), 1);
        assert_eq!(
            s.calls(),
            vec![
                "reload_id[2]=/x/A.txt alert=false",
                "reload_id[1]=/x/a.txt alert=false",
            ]
        );
    }

    #[test]
    fn reload_file_answers_false_for_an_untitled_buffer() {
        // Found by its name, but with no file to read: the reload path's
        // FALSE, and nothing opened.
        let mut s = open_tabs(&[], &["new 1"]);
        assert_eq!(reload_named(&mut s, 0, "NEW 1"), 0);
        assert_eq!(s.calls(), vec!["reload_id[1] untitled refused"]);
    }

    #[test]
    fn reload_file_searches_only_a_shown_second_view() {
        // A name only a hidden second view holds is
        // no buffer to reload. Shown, it is searched after the main view.
        let mut s = MockServices::default();
        s.buffer_paths.push((9, PathBuf::from("D:/side.txt")));
        s.view_ids[1].push(9);
        assert_eq!(reload_named(&mut s, 0, "D:/side.txt"), 0);
        assert!(s.calls().is_empty(), "{:?}", s.calls());
        s.second_view_shown = true;
        assert_eq!(reload_named(&mut s, 0, "D:/side.txt"), 1);
        assert_eq!(s.calls(), vec!["reload_id[9]=D:/side.txt alert=false"]);
    }

    /// `NPPM_SWITCHTOFILE` with `name`, answering what it returned.
    fn switch_to(s: &mut MockServices, name: &str) -> isize {
        let p = make_wide(name);
        unsafe { dispatch_nppm(s, NPPM_SWITCHTOFILE, 0, p.as_ptr() as isize) }.unwrap()
    }

    #[test]
    fn switch_to_file_activates_the_buffer_with_that_name() {
        // A file by its path and an untitled buffer by its name, each at
        // its own position in the main view.
        let mut s = open_tabs(&["D:/a.txt", "D:/b.txt"], &["new 1"]);
        assert_eq!(switch_to(&mut s, "D:/b.txt"), 1);
        assert_eq!(switch_to(&mut s, "new 1"), 1);
        assert_eq!(s.calls(), vec!["activate[0,1]", "activate[0,2]"]);
    }

    #[test]
    fn switch_to_file_never_opens_a_file() {
        // Notepad++ 8.9.8.1 answers FALSE for a name no shown buffer
        // has, and opens nothing (measured). Until Phase 5 Code++ opened
        // the name as a file.
        let mut s = open_tabs(&["D:/a.txt"], &[]);
        assert_eq!(switch_to(&mut s, "D:/c.txt"), 0);
        assert!(s.calls().is_empty(), "{:?}", s.calls());
    }

    #[test]
    fn switch_to_file_folds_ascii_case_only() {
        // Measured against Notepad++ 8.9.8.1: ASCII letters match in
        // either case, and no other letter does.
        let mut s = open_tabs(&["D:/\u{D6}lfeld.txt"], &["new 1"]);
        assert_eq!(switch_to(&mut s, "NEW 1"), 1);
        assert_eq!(switch_to(&mut s, "d:/\u{D6}LFELD.TXT"), 1);
        assert_eq!(switch_to(&mut s, "D:/\u{F6}lfeld.txt"), 0);
        assert_eq!(s.calls(), vec!["activate[0,1]", "activate[0,0]"]);
    }

    #[test]
    fn switch_to_file_takes_no_other_spelling() {
        // The name is compared whole, as a string: another spelling of the
        // same path, a relative one, or one with a space before or after,
        // names no buffer (measured against Notepad++ 8.9.8.1).
        let mut s = open_tabs(&["D:\\work\\a.txt"], &["new 1"]);
        for other in ["D:/work/a.txt", "a.txt", "D:\\work\\a.txt ", " new 1", ""] {
            assert_eq!(switch_to(&mut s, other), 0, "{other:?}");
        }
        assert!(s.calls().is_empty(), "{:?}", s.calls());
    }

    #[test]
    fn switch_to_file_searches_only_a_shown_second_view() {
        // A hidden view's buffer is not switched to, as in Notepad++
        // (measured): the second view starts hidden, with a
        // `new 1` of its own. A second view that shows a buffer is
        // searched, after the main view.
        let mut s = open_tabs(&["D:/a.txt"], &[]);
        s.untitled_names.push((9, "new 1".to_string()));
        s.view_ids[1].push(9);
        assert_eq!(switch_to(&mut s, "new 1"), 0);
        assert!(s.calls().is_empty(), "{:?}", s.calls());
        s.second_view_shown = true;
        assert_eq!(switch_to(&mut s, "new 1"), 1);
        assert_eq!(s.calls(), vec!["activate[1,0]"]);
    }

    #[test]
    fn switch_to_file_takes_the_first_match_in_tab_order() {
        // Two shown buffers whose names match: the main view's first.
        let mut s = open_tabs(&["D:/b.txt", "D:/B.TXT"], &[]);
        s.untitled_names.push((9, "d:/b.txt".to_string()));
        s.view_ids[1].push(9);
        s.second_view_shown = true;
        assert_eq!(switch_to(&mut s, "D:/B.txt"), 1);
        assert_eq!(s.calls(), vec!["activate[0,0]"]);
    }

    #[test]
    fn switch_to_file_prefers_the_exact_name() {
        // Two files whose paths differ in ASCII case alone, which a
        // case-sensitive file system holds as two: the one named exactly
        // wins wherever it is, the second view's included, and a name
        // neither matches exactly takes the first in tab order.
        let mut s = open_tabs(&["/x/a.txt", "/x/A.txt"], &[]);
        assert_eq!(switch_to(&mut s, "/x/A.txt"), 1);
        assert_eq!(switch_to(&mut s, "/x/a.txt"), 1);
        assert_eq!(switch_to(&mut s, "/X/A.TXT"), 1);
        s.buffer_paths.push((9, PathBuf::from("/x/a.TXT")));
        s.view_ids[1].push(9);
        s.second_view_shown = true;
        assert_eq!(switch_to(&mut s, "/x/a.TXT"), 1);
        assert_eq!(
            s.calls(),
            vec![
                "activate[0,1]",
                "activate[0,0]",
                "activate[0,0]",
                "activate[1,0]"
            ]
        );
    }

    #[test]
    fn switch_to_file_answers_what_the_activation_answers() {
        let mut s = MockServices {
            activate_fails: true,
            ..open_tabs(&["D:/a.txt"], &[])
        };
        assert_eq!(switch_to(&mut s, "D:/a.txt"), 0);
        assert_eq!(s.calls(), vec!["activate[0,0]"]);
    }

    #[test]
    fn switch_to_file_refuses_what_it_cannot_read_whole() {
        let mut s = open_tabs(&["D:/a.txt"], &[]);
        // NULL and a kernel-range pointer: never read.
        for lparam in [0, -8] {
            assert_eq!(
                unsafe { dispatch_nppm(&mut s, NPPM_SWITCHTOFILE, 0, lparam) },
                Some(0)
            );
        }
        // An unpaired surrogate.
        let bad: Vec<u16> = vec![u16::from(b'D'), 0xD800, 0];
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_SWITCHTOFILE, 0, bad.as_ptr() as isize) },
            Some(0)
        );
        // A name read whole is not cut to match a buffer named by its
        // first MAX_PATH_TCHARS units, as the reader the other messages
        // used until Phase 5 would have cut it.
        let cut = "z".repeat(MAX_PATH_TCHARS);
        s.buffer_paths.push((2, PathBuf::from(&cut)));
        s.view_ids[0].push(2);
        assert_eq!(switch_to(&mut s, &format!("{cut}.bak")), 0);
        assert!(s.calls().is_empty(), "{:?}", s.calls());
        // ...and so finds a buffer whose path is that long, which Code++
        // opens and Notepad++ does not.
        s.buffer_paths
            .push((3, PathBuf::from(format!("{cut}.bak"))));
        s.view_ids[0].push(3);
        assert_eq!(switch_to(&mut s, &format!("{cut}.bak")), 1);
        assert_eq!(s.calls(), vec!["activate[0,2]"]);
        // A name with no NUL within MAX_PLUGIN_PATH_UNITS units is longer
        // than any path, and is refused, not cut to match a buffer named
        // by its first MAX_PLUGIN_PATH_UNITS units.
        let longest = "y".repeat(MAX_PLUGIN_PATH_UNITS);
        s.buffer_paths.push((4, PathBuf::from(&longest)));
        s.view_ids[0].push(4);
        let over = unterminated(MAX_PLUGIN_PATH_UNITS + 1, b'y');
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_SWITCHTOFILE, 0, over.as_ptr() as isize) },
            Some(0)
        );
        assert_eq!(switch_to(&mut s, &longest), 1);
        assert_eq!(s.calls(), vec!["activate[0,2]", "activate[0,3]"]);
    }

    #[test]
    fn notification_codes_match_header() {
        // Sanity check: the NPPN_* constants we expose match the
        // header values plugins compile against.
        assert_eq!(Notification::Ready.code(), 1001);
        assert_eq!(Notification::TbModification.code(), 1002);
        assert_eq!(Notification::FileOpened { buffer_id: 0 }.code(), 1004);
        assert_eq!(Notification::FileClosed { buffer_id: 0 }.code(), 1005);
        assert_eq!(Notification::FileSaved { buffer_id: 0 }.code(), 1008);
        assert_eq!(Notification::Shutdown.code(), 1009);
        assert_eq!(Notification::BufferActivated { buffer_id: 0 }.code(), 1010);
        assert_eq!(Notification::LangChanged { buffer_id: 0 }.code(), 1011);
        assert_eq!(Notification::ShortcutRemapped { cmd_id: 0 }.code(), 1013);
        assert_eq!(Notification::BeforeShutdown.code(), 1019);
        assert_eq!(Notification::FileDeleted { buffer_id: 0 }.code(), 1026);
        assert_eq!(Notification::DarkModeChanged.code(), 1027);
    }

    #[test]
    fn dark_mode_changed_carries_no_buffer_id() {
        // DARKMODECHANGED is a global UI signal — `nmhdr.idFrom`
        // is 0 (no per-buffer payload) and `nmhdr.hwndFrom` stays
        // at the default (npp_hwnd, so plugins identify the host).
        let n = Notification::DarkModeChanged;
        assert_eq!(n.buffer_id(), 0);
        let default = 0xDEAD_BEEF_usize as Hwnd;
        assert_eq!(n.hwnd_from(default), default);
    }

    #[test]
    fn file_deleted_carries_buffer_id() {
        // FILEDELETED's nmhdr.idFrom is the buffer id of the
        // tab whose on-disk file was removed externally —
        // standard buffer-id slot use, no override.
        let n = Notification::FileDeleted { buffer_id: 42 };
        assert_eq!(n.buffer_id(), 42);
        let default = 0xDEAD_BEEF_usize as Hwnd;
        // Default hwndFrom (no override) — same shape as the
        // other lifecycle notifications.
        assert_eq!(n.hwnd_from(default), default);
    }

    #[test]
    fn shortcut_remapped_carries_cmd_id_in_id_from() {
        // `nmhdr.idFrom` is repurposed to carry the cmd id for
        // SHORTCUTREMAPPED — the upstream contract.
        let n = Notification::ShortcutRemapped { cmd_id: 41_006 };
        assert_eq!(n.buffer_id(), 41_006);
    }

    #[test]
    fn shortcut_remapped_zeros_hwnd_from() {
        // Upstream's REMOVE contract: nmhdr.hwndFrom = NULL.
        // Code++'s only ShortcutRemapped path is removal, so
        // every dispatch zeros hwndFrom — we never hand a
        // ShortcutKey* the plugin shouldn't dereference.
        let n = Notification::ShortcutRemapped { cmd_id: 1 };
        let default = 0xDEAD_BEEF_usize as Hwnd;
        assert!(n.hwnd_from(default).is_null());
    }

    #[test]
    fn before_shutdown_keeps_default_hwnd_from() {
        // BEFORESHUTDOWN doesn't repurpose hwndFrom; default
        // (npp_hwnd) reaches plugins so they identify the host.
        let n = Notification::BeforeShutdown;
        let default = 0xDEAD_BEEF_usize as Hwnd;
        assert_eq!(n.hwnd_from(default), default);
    }

    // --- NPPM_ISDARKMODEENABLED / NPPM_GETDARKMODECOLORS ---------

    #[test]
    fn is_dark_mode_enabled_returns_zero_when_disabled() {
        // Production default: Code++ has no host-side dark-mode
        // rendering on any backend, so the trait reports false
        // and the dispatcher echoes 0.
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ISDARKMODEENABLED, 0, 0) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn is_dark_mode_enabled_returns_one_when_enabled() {
        // Future path (once a backend renders dark chrome):
        // host-side dark mode active. Trait reports true;
        // dispatcher echoes 1.
        let mut s = MockServices {
            dark_mode_enabled: true,
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ISDARKMODEENABLED, 0, 0) };
        assert_eq!(r, Some(1));
    }

    #[test]
    fn get_dark_mode_colors_writes_palette_on_success() {
        use crate::ffi::NppDarkModeColors;
        // Phase-5 path: dark mode active and a palette is
        // available. Distinct values per field so we can
        // assert the dispatcher wrote each through to the
        // plugin's buffer.
        let palette = NppDarkModeColors {
            background: 0x0011_1111,
            ctrl_background: 0x0022_2222,
            hot_background: 0x0033_3333,
            dlg_background: 0x0044_4444,
            error_background: 0x0055_5555,
            text: 0x0066_6666,
            darker_text: 0x0077_7777,
            disabled_text: 0x0088_8888,
            link_text: 0x0099_9999,
            edge: 0x00AA_AAAA,
            hot_edge: 0x00BB_BBBB,
            disabled_edge: 0x00CC_CCCC,
        };
        let mut s = MockServices {
            dark_mode_colors_succeeds: true,
            dark_mode_palette: palette,
            ..Default::default()
        };
        let mut out = NppDarkModeColors::default();
        let size = core::mem::size_of::<NppDarkModeColors>();
        let r =
            unsafe { dispatch_nppm(&mut s, NPPM_GETDARKMODECOLORS, size, &raw mut out as isize) };
        assert_eq!(r, Some(1));
        assert_eq!(out, palette);
    }

    #[test]
    fn get_dark_mode_colors_returns_zero_on_disabled() {
        // Code++ Phase 4 default: no dark mode → trait reports
        // false → dispatcher echoes 0 and the plugin's buffer
        // is left untouched.
        use crate::ffi::NppDarkModeColors;
        let mut s = MockServices::default();
        let mut out = NppDarkModeColors {
            background: 0xDEAD_BEEF,
            ..NppDarkModeColors::default()
        };
        let pre = out;
        let size = core::mem::size_of::<NppDarkModeColors>();
        let r =
            unsafe { dispatch_nppm(&mut s, NPPM_GETDARKMODECOLORS, size, &raw mut out as isize) };
        assert_eq!(r, Some(0));
        // The buffer must not have been touched on the
        // failure path — proves the dispatcher gates the
        // write on the trait's return value.
        assert_eq!(out, pre);
    }

    #[test]
    fn get_dark_mode_colors_null_lparam_returns_zero() {
        let mut s = MockServices::default();
        let size = core::mem::size_of::<crate::ffi::NppDarkModeColors>();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETDARKMODECOLORS, size, 0) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn get_dark_mode_colors_negative_lparam_returns_zero() {
        // Same kernel-mode-pointer guard as the rest of the
        // pointer-payload messages.
        let mut s = MockServices::default();
        let size = core::mem::size_of::<crate::ffi::NppDarkModeColors>();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETDARKMODECOLORS, size, -1isize) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn get_dark_mode_colors_size_mismatch_returns_zero() {
        // wparam-size disagreement → dispatcher refuses to
        // write. Defends against plugin/host layout drift.
        // Both "too small" and "too big" hit the `!=` branch
        // — exact-match is the contract. The buffer must NOT
        // have been touched on either path; the sentinel
        // assertion below proves the early-return runs before
        // any write.
        use crate::ffi::NppDarkModeColors;
        let mut s = MockServices {
            dark_mode_colors_succeeds: true,
            ..Default::default()
        };
        let correct = core::mem::size_of::<NppDarkModeColors>();
        let sentinel = NppDarkModeColors {
            background: 0xDEAD_BEEF,
            ..NppDarkModeColors::default()
        };
        for bad_size in [correct - 4, correct + 4] {
            let mut out = sentinel;
            let r = unsafe {
                dispatch_nppm(
                    &mut s,
                    NPPM_GETDARKMODECOLORS,
                    bad_size,
                    &raw mut out as isize,
                )
            };
            assert_eq!(r, Some(0), "bad_size = {bad_size}");
            assert_eq!(
                out, sentinel,
                "size-mismatch path must leave the buffer untouched (bad_size = {bad_size})"
            );
        }
    }

    #[test]
    fn notify_all_with_no_plugins_is_noop() {
        // PluginHost in default state has zero plugins; notify_all
        // must not panic or attempt to call any function.
        let host = PluginHost::new();
        notify_all(&host, &Notification::Ready, core::ptr::null_mut());
    }

    #[test]
    fn notify_targets_snapshot_of_an_empty_host_delivers_to_nobody() {
        let host = PluginHost::new();
        let targets = NotifyTargets::snapshot(&host);
        assert!(targets.is_empty());
        assert_eq!(targets.len(), 0);
        // The snapshot owns no borrow on `host`, which is the property
        // the UI relies on: `host` can be mutated between the snapshot
        // and the delivery.
        drop(host);
        targets.deliver(
            &Notification::FileBeforeClose { buffer_id: 7 },
            core::ptr::null_mut(),
        );
    }

    std::thread_local! {
        /// `(the plugin a handler ran as, code)` per delivery.
        static DELIVERED_AS: std::cell::RefCell<Vec<Option<usize>>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    unsafe extern "C" fn record_calling_plugin(_sci: *const SCNotification) {
        DELIVERED_AS.with(|d| d.borrow_mut().push(crate::calling_plugin()));
    }

    /// Each plugin's `beNotified` runs marked as that plugin, so a panel
    /// it registers from a notification is known to be its own, and the
    /// mark ends with the delivery.
    #[test]
    fn notify_targets_deliver_to_each_plugin_as_itself() {
        let targets = NotifyTargets {
            targets: vec![
                (3, "three".into(), record_calling_plugin),
                (8, "eight".into(), record_calling_plugin),
            ],
        };
        DELIVERED_AS.with(|d| d.borrow_mut().clear());
        targets.deliver(&Notification::Ready, core::ptr::null_mut());
        assert_eq!(
            DELIVERED_AS.with(|d| d.borrow().clone()),
            vec![Some(3), Some(8)]
        );
        assert_eq!(crate::calling_plugin(), None);
    }

    #[test]
    fn nppmsg_constants_match_header() {
        // Lock the values in: changing any of these silently is an
        // ABI break against existing plugin DLLs.
        assert_eq!(NPPMSG, WM_USER + 1000);
        assert_eq!(NPPM_GETCURRENTSCINTILLA, NPPMSG + 4);
        assert_eq!(NPPM_GETCURRENTBUFFERID, NPPMSG + 60);
        assert_eq!(NPPM_SETBUFFERLANGTYPE, NPPMSG + 65);
        assert_eq!(NPPM_DOOPEN, NPPMSG + 77);
        assert_eq!(NPPM_GETLANGUAGENAME, NPPMSG + 83);
        assert_eq!(NPPM_GETLANGUAGEDESC, NPPMSG + 84);
        assert_eq!(NPPM_GETPLUGINSCONFIGDIR, NPPMSG + 46);
        assert_eq!(NPPM_GETNPPVERSION, NPPMSG + 50);
        // The six that were wrong. Every one of them was transcribed
        // by hand and pinned by nothing, and the resulting numbers
        // collided with real upstream messages — `NPPM_GETBOOKMARKID`
        // sat on `NPPM_ADDTOOLBARICON_FORDARKMODE`, our
        // `NPPM_GETDARKMODECOLORS` on the real `NPPM_GETBOOKMARKID`,
        // and `NPPM_ISDARKMODEENABLED` on `NPPM_CREATELEXER`. Verify
        // any change here against upstream's published header — see
        // `tools/npp-abi-check/`, which does it mechanically.
        assert_eq!(NPPM_ISDARKMODEENABLED, NPPMSG + 107);
        assert_eq!(NPPM_GETDARKMODECOLORS, NPPMSG + 108);
        assert_eq!(NPPM_GETBOOKMARKID, NPPMSG + 111);
        assert_eq!(NPPM_GETNPPSETTINGSDIRPATH, NPPMSG + 119);
        assert_eq!(NPPM_ADDSCNMODIFIEDFLAGS, NPPMSG + 117);
        for (ours, offset) in [
            (NPPM_DESTROYSCINTILLAHANDLE, 21),
            (NPPM_GETCURRENTNATIVELANGENCODING, 79),
            (NPPM_DOCLISTDISABLEPATHCOLUMN, 102),
            (NPPM_GETEXTERNALLEXERAUTOINDENTMODE, 103),
            (NPPM_SETEXTERNALLEXERAUTOINDENTMODE, 104),
            (NPPM_ISAUTOINDENTON, 105),
            (NPPM_GETCURRENTMACROSTATUS, 106),
            (NPPM_GETCURRENTCMDLINE, 109),
            (NPPM_CREATELEXER, 110),
            (NPPM_ALLOCATEINDICATOR, 113),
            (NPPM_GETTABCOLORID, 114),
            (NPPM_SETUNTITLEDNAME, 115),
            (NPPM_GETNATIVELANGFILENAME, 116),
            (NPPM_GETTOOLBARICONSETCHOICE, 118),
        ] {
            assert_eq!(ours, NPPMSG + offset);
        }
        assert_eq!(NPPM_GETNPPDIRECTORY, RUNCOMMAND_USER + 7);
        assert_eq!(NPPM_GETNPPFULLFILEPATH, RUNCOMMAND_USER + 10);
        // The cursor messages, added in Phase 5 and checked against
        // upstream's header with `tools/npp-abi-check/`.
        assert_eq!(NPPM_GETCURRENTWORD, RUNCOMMAND_USER + 6);
        assert_eq!(NPPM_GETCURRENTLINE, RUNCOMMAND_USER + 8);
        assert_eq!(NPPM_GETCURRENTCOLUMN, RUNCOMMAND_USER + 9);
        assert_eq!(NPPM_GETFILENAMEATCURSOR, RUNCOMMAND_USER + 11);
        assert_eq!(NPPM_GETCURRENTLINESTR, RUNCOMMAND_USER + 12);
        // Not an NPPM message at all: Notepad++ has no zoom-level
        // query, and NPPMSG + 102 is its NPPM_DOCLISTDISABLEPATHCOLUMN.
        assert_eq!(CODEPPM_GETZOOMLEVEL, CODEPPMSG + 2);
        // ...and clear of both Notepad++ bands, which the value
        // above already guarantees: CODEPPMSG is WM_USER + 5000,
        // above NPPMSG + 200 and RUNCOMMAND_USER + 100.
        assert_eq!(NPPN_FIRST, 1000);
        // `L_USER`, from upstream's `enum LangType`, which the checker in
        // `tools/npp-abi-check/` does not read yet, so it was compared by
        // hand (DESIGN.md §7.4). The menu ids are pinned in `crate::idm`.
        assert_eq!(L_USER, 15);
    }

    #[test]
    fn set_buffer_lang_type_dispatches() {
        let mut s = MockServices::default();
        // wparam = buffer id, lparam = LangType id (3 = L_CPP).
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SETBUFFERLANGTYPE, 7, 3) };
        assert_eq!(r, Some(1));
        assert_eq!(s.calls(), vec!["set_lang[7]=3"]);
    }

    #[test]
    fn set_buffer_lang_type_refuses_l_user_without_asking() {
        // Notepad++'s header: "L_USER and L_EXTERNAL are not supported".
        // L_USER names no particular User Defined Language.
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SETBUFFERLANGTYPE, 7, L_USER as isize) };
        assert_eq!(r, Some(0));
        assert!(s.calls().is_empty(), "{:?}", s.calls());
    }

    #[test]
    fn set_buffer_lang_type_refuses_a_plugin_lexer_as_notepad_plus_plus_does() {
        let external = codepp_core::lang::L_EXTERNAL.0;
        for lang in [external, external + 1, external + 14, 1024] {
            let mut s = MockServices::default();
            let r = unsafe { dispatch_nppm(&mut s, NPPM_SETBUFFERLANGTYPE, 7, lang as isize) };
            assert_eq!(r, Some(0), "{lang}");
            assert!(s.calls().is_empty(), "{lang}: {:?}", s.calls());
        }
        // The one before it is a language.
        let mut s = MockServices::default();
        let r =
            unsafe { dispatch_nppm(&mut s, NPPM_SETBUFFERLANGTYPE, 7, (external - 1) as isize) };
        assert_eq!(r, Some(1));
    }

    #[test]
    fn set_current_lang_type_passes_l_user_on() {
        // NPPM_SETCURRENTLANGTYPE takes L_USER in Notepad++, so the host
        // decides: it keeps a buffer's UDL, and refuses otherwise.
        let mut s = MockServices {
            current_buffer: 7,
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SETCURRENTLANGTYPE, 0, L_USER as isize) };
        assert_eq!(r, Some(1));
        assert_eq!(s.calls(), vec![format!("set_lang[7]={L_USER}")]);
    }

    #[test]
    fn user_lang_menu_index_takes_the_ids_strictly_inside_the_range() {
        assert_eq!(user_lang_menu_index(IDM_LANG_USER), None);
        assert_eq!(user_lang_menu_index(IDM_LANG_USER + 1), Some(0));
        assert_eq!(user_lang_menu_index(IDM_LANG_USER_LIMIT - 1), Some(28));
        assert_eq!(user_lang_menu_index(IDM_LANG_USER_LIMIT), None);
        assert_eq!(user_lang_menu_index(0), None);
        assert_eq!(user_lang_menu_index(-1), None);
    }

    #[test]
    fn a_user_defined_language_command_switches_the_current_buffer() {
        // NPPM_MENUCOMMAND with IDM_LANG_USER + 1 + i asks for the i-th
        // UDL; it answers TRUE whether or not there is one, as Notepad++
        // does, and never reaches the UI's menu.
        let mut s = MockServices::default();
        for cmd in [IDM_LANG_USER + 2, IDM_LANG_USER + 9] {
            let r = unsafe { dispatch_nppm(&mut s, NPPM_MENUCOMMAND, 0, cmd as isize) };
            assert_eq!(r, Some(1));
        }
        assert_eq!(s.calls(), vec!["set_udl=1", "set_udl=8"]);
    }

    #[test]
    fn an_eol_conversion_command_converts_the_current_buffer() {
        // NPPM_MENUCOMMAND with Notepad++'s IDM_FORMAT_TODOS and its two
        // siblings converts the current buffer, as NPPM_SETBUFFERFORMAT
        // would, and never reaches the UI's menu. TRUE whatever happens,
        // as for every NPPM_MENUCOMMAND.
        let mut s = MockServices {
            current_buffer: 7,
            buffer_paths: vec![(7, PathBuf::from("C:/x.txt"))],
            ..Default::default()
        };
        for cmd in [IDM_FORMAT_TODOS, IDM_FORMAT_TOUNIX, IDM_FORMAT_TOMAC] {
            let r = unsafe { dispatch_nppm(&mut s, NPPM_MENUCOMMAND, 0, cmd as isize) };
            assert_eq!(r, Some(1));
        }
        assert_eq!(
            s.calls(),
            vec![
                format!("set_format[7]={WIN_FORMAT}"),
                format!("set_format[7]={UNIX_FORMAT}"),
                format!("set_format[7]={MAC_FORMAT}"),
            ]
        );
    }

    #[test]
    fn the_commands_around_the_eol_conversions_go_to_the_menu() {
        // IDM_FORMAT itself and Encode in ANSI, either side of the three.
        let mut s = MockServices {
            current_buffer: 7,
            buffer_paths: vec![(7, PathBuf::from("C:/x.txt"))],
            ..Default::default()
        };
        for cmd in [IDM_FORMAT_TODOS - 1, IDM_FORMAT_TOMAC + 1] {
            let r = unsafe { dispatch_nppm(&mut s, NPPM_MENUCOMMAND, 0, cmd as isize) };
            assert_eq!(r, Some(1));
        }
        assert_eq!(
            s.calls(),
            vec![
                format!("menu_cmd={}", IDM_FORMAT_TODOS - 1),
                format!("menu_cmd={}", IDM_FORMAT_TOMAC + 1),
            ]
        );
    }

    #[test]
    fn the_commands_around_the_user_defined_languages_go_to_the_menu() {
        let mut s = MockServices::default();
        for cmd in [IDM_LANG_USER, IDM_LANG_USER_LIMIT] {
            let r = unsafe { dispatch_nppm(&mut s, NPPM_MENUCOMMAND, 0, cmd as isize) };
            assert_eq!(r, Some(1));
        }
        assert_eq!(
            s.calls(),
            vec![
                format!("menu_cmd={IDM_LANG_USER}"),
                format!("menu_cmd={IDM_LANG_USER_LIMIT}"),
            ]
        );
    }

    #[test]
    fn get_language_name_probe_returns_the_length_without_the_nul() {
        // wparam = LangType (81 = L_RUST in our compat header), lparam = 0
        // → probe. Notepad++'s header: "\0 is not included", so "Rust"
        // is 4; the plugin allocates 5.
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETLANGUAGENAME, 81, 0) };
        assert_eq!(r, Some(4));
    }

    #[test]
    fn get_language_name_unknown_lang_is_an_empty_name() {
        // Unknown LangType id — host has no name for it. The probe says
        // 0, and the write leaves an empty string, not whatever the
        // plugin's buffer held.
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETLANGUAGENAME, 9999, 0) };
        assert_eq!(r, Some(0));
        let mut buf = [0xAAAAu16; 4];
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_GETLANGUAGENAME,
                9999,
                buf.as_mut_ptr() as isize,
            )
        };
        assert_eq!(r, Some(0));
        assert_eq!(buf, [0, 0xAAAA, 0xAAAA, 0xAAAA]);
    }

    #[test]
    fn get_language_name_writes_wide_string() {
        let mut s = MockServices::default();
        let mut buf = [0xAAAAu16; 16];
        let r =
            unsafe { dispatch_nppm(&mut s, NPPM_GETLANGUAGENAME, 81, buf.as_mut_ptr() as isize) };
        // Wrote "Rust\0" and reports the 4 characters, without the NUL.
        assert_eq!(r, Some(4));
        assert_eq!(read_wide(&buf), "Rust");
        assert_eq!(buf[5], 0xAAAA, "nothing written past the NUL");
    }

    #[test]
    fn get_language_desc_returns_long_form() {
        // L_CPP description is "C++ source file", 15 characters.
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETLANGUAGEDESC, 3, 0) };
        assert_eq!(r, Some(15));
    }

    /// The string a wide buffer holds up to its first NUL.
    fn read_wide(buf: &[u16]) -> String {
        let end = buf.iter().position(|&c| c == 0).expect("no NUL written");
        String::from_utf16(&buf[..end]).unwrap()
    }

    /// Ask for `msg` (`NPPM_GETLANGUAGENAME` or `NPPM_GETLANGUAGEDESC`)
    /// about `lang` the way the header says to: probe, then write into a
    /// buffer the plugin would allocate as the probe plus one. Returns the
    /// string and both counts. The buffer is larger than any write the
    /// host makes and filled with a sentinel, so a write that does not fit
    /// the probe fails the assertion instead of running past the end.
    fn probe_then_write(s: &mut MockServices, msg: u32, lang: i32) -> (String, isize, isize) {
        let probe = unsafe { dispatch_nppm(s, msg, lang as usize, 0) }.unwrap();
        let mut buf = vec![0xAAAAu16; MAX_PATH_TCHARS + 8];
        let written =
            unsafe { dispatch_nppm(s, msg, lang as usize, buf.as_mut_ptr() as isize) }.unwrap();
        let fits = usize::try_from(probe).unwrap();
        assert_eq!(buf[fits], 0, "the write does not end where the probe said");
        assert!(
            buf[fits + 1..].iter().all(|&c| c == 0xAAAA),
            "the write went past the probe plus one"
        );
        (read_wide(&buf), probe, written)
    }

    #[test]
    fn l_user_is_named_after_the_current_user_defined_language() {
        // Notepad++'s rule: L_USER's name and description, then " - " and
        // the current buffer's UDL. The only place a plugin learns which
        // UDL a buffer is in.
        let mut s = MockServices {
            current_udl: Some("Markdown (preinstalled)".into()),
            ..Default::default()
        };
        let (name, probe, written) = probe_then_write(&mut s, NPPM_GETLANGUAGENAME, L_USER);
        assert_eq!(name, "udf - Markdown (preinstalled)");
        assert_eq!((probe, written), (29, 29));
        let (desc, probe, written) = probe_then_write(&mut s, NPPM_GETLANGUAGEDESC, L_USER);
        assert_eq!(desc, "User Defined language file - Markdown (preinstalled)");
        assert_eq!((probe, written), (52, 52));
    }

    #[test]
    fn l_user_with_no_user_defined_language_in_front_is_plain() {
        let mut s = MockServices::default();
        let (name, probe, _) = probe_then_write(&mut s, NPPM_GETLANGUAGENAME, L_USER);
        assert_eq!((name.as_str(), probe), (USER_LANG_NAME, 3));
        let (desc, _, _) = probe_then_write(&mut s, NPPM_GETLANGUAGEDESC, L_USER);
        assert_eq!(desc, USER_LANG_DESC);
    }

    #[test]
    fn a_long_user_defined_language_name_is_cut_alike_on_probe_and_write() {
        // A UDL's name comes from its file and has no length limit; the
        // write stops at MAX_PATH_TCHARS with the NUL, and the probe
        // promises no more.
        let mut s = MockServices {
            current_udl: Some("x".repeat(400)),
            ..Default::default()
        };
        let (name, probe, written) = probe_then_write(&mut s, NPPM_GETLANGUAGENAME, L_USER);
        let cap = (MAX_PATH_TCHARS - 1) as isize;
        assert_eq!((probe, written), (cap, cap));
        assert!(name.starts_with("udf - xxx"));
        assert_eq!(name.len(), MAX_PATH_TCHARS - 1);
    }

    #[test]
    fn a_cut_name_keeps_its_characters_whole() {
        // U+1D11E takes two UTF-16 units. "udf - " is six, so 126 of
        // them fill 258 and a 127th would need 260: the cut stops at 258
        // rather than leave half a pair in the 259th unit.
        let mut s = MockServices {
            current_udl: Some("\u{1D11E}".repeat(200)),
            ..Default::default()
        };
        let (name, probe, written) = probe_then_write(&mut s, NPPM_GETLANGUAGENAME, L_USER);
        assert_eq!((probe, written), (258, 258));
        assert_eq!(name, format!("udf - {}", "\u{1D11E}".repeat(126)));
    }

    #[test]
    fn a_name_ends_at_its_first_nul() {
        // The plugin reads a C string, so the count stops where it does.
        let mut s = MockServices {
            current_udl: Some("Mark\0down".into()),
            ..Default::default()
        };
        let (name, probe, written) = probe_then_write(&mut s, NPPM_GETLANGUAGENAME, L_USER);
        assert_eq!((name.as_str(), probe, written), ("udf - Mark", 10, 10));
    }

    /// A mock whose main view holds `files` as buffers 1, 2, …, and
    /// then the untitled buffers `untitled`, numbered on.
    fn open_tabs(files: &[&str], untitled: &[&str]) -> MockServices {
        let mut s = MockServices::default();
        let mut id = 0;
        for file in files {
            id += 1;
            s.buffer_paths.push((id, PathBuf::from(file)));
            s.view_ids[0].push(id);
        }
        for name in untitled {
            id += 1;
            s.untitled_names.push((id, (*name).to_string()));
            s.view_ids[0].push(id);
        }
        s
    }

    /// Ask `msg` to fill `n` slots, each prefilled with 0xFFFF, and
    /// answer what it returned with what each slot holds.
    fn open_filenames(s: &mut MockServices, msg: u32, n: usize) -> (isize, Vec<String>) {
        let mut slots = vec![vec![0xFFFFu16; MAX_PATH_TCHARS]; n];
        let arr: Vec<*mut u16> = slots.iter_mut().map(Vec::as_mut_ptr).collect();
        let r = unsafe { dispatch_nppm(s, msg, arr.as_ptr() as usize, n as isize) }.unwrap();
        let text = slots
            .iter()
            .map(|slot| {
                if slot[0] == 0xFFFF {
                    "<unwritten>".to_string()
                } else {
                    wide_answer(slot)
                }
            })
            .collect();
        (r, text)
    }

    #[test]
    fn nb_open_files_reads_its_selector_from_lparam() {
        // Measured against Notepad++ 8.9.8.1: lParam is the selector and
        // wParam is ignored. Until Phase 5 Code++ read wParam, so a
        // plugin asking for the second view was told the count of all
        // files.
        let mut s = open_tabs(&["D:/a.txt", "D:/b.txt"], &[]);
        for wparam in [0, 1, 2, 3] {
            let ask = |s: &mut MockServices, sel: isize| unsafe {
                dispatch_nppm(s, NPPM_GETNBOPENFILES, wparam, sel)
            };
            assert_eq!(
                ask(&mut s, ALL_OPEN_FILES as isize),
                Some(2),
                "wparam {wparam}"
            );
            assert_eq!(
                ask(&mut s, PRIMARY_VIEW as isize),
                Some(2),
                "wparam {wparam}"
            );
            assert_eq!(
                ask(&mut s, SECOND_VIEW as isize),
                Some(0),
                "wparam {wparam}"
            );
            // Any other selector counts nothing, as in Notepad++, which
            // compares the whole lParam: high bits set over a selector
            // included.
            for other in [3, -1, isize::MAX, isize::MIN, isize::MIN + 1] {
                assert_eq!(ask(&mut s, other), Some(0), "{other}");
            }
        }
    }

    #[test]
    fn nb_open_files_counts_untitled_buffers_and_both_views() {
        // Notepad++ counts every buffer, an untitled one included. Until
        // Phase 5 Code++ left untitled ones out, so the count disagreed
        // with the positions `NPPM_GETBUFFERIDFROMPOS` takes.
        let mut s = open_tabs(&["D:/a.txt"], &["new 1", "new 2"]);
        let nb = |s: &mut MockServices, sel: i32| unsafe {
            dispatch_nppm(s, NPPM_GETNBOPENFILES, 0, sel as isize)
        };
        assert_eq!(nb(&mut s, PRIMARY_VIEW), Some(3));
        assert_eq!(nb(&mut s, ALL_OPEN_FILES), Some(3));
        // A host with a second view: ALL counts both.
        s.view_ids[1] = vec![9];
        assert_eq!(nb(&mut s, ALL_OPEN_FILES), Some(4));
        assert_eq!(nb(&mut s, SECOND_VIEW), Some(1));
    }

    #[test]
    fn open_filenames_names_every_buffer_untitled_ones_included() {
        // Each slot holds what `NPPM_GETFULLPATHFROMBUFFERID` answers
        // for the buffer: an untitled one's name, as Notepad++ writes
        // it, where until Phase 5 Code++ left the buffer out.
        let mut s = open_tabs(&["D:/a.txt", "D:/b.txt"], &["new 1"]);
        let (r, text) = open_filenames(&mut s, NPPM_GETOPENFILENAMES, 4);
        assert_eq!(r, 3);
        assert_eq!(text, ["D:/a.txt", "D:/b.txt", "new 1", "<unwritten>"]);
        // An untitled name ends at its first NUL, as the full path does:
        // nothing is written past it.
        let mut s = open_tabs(&[], &["new\u{0}1"]);
        let mut slot = vec![0xFFFFu16; MAX_PATH_TCHARS];
        let arr = [slot.as_mut_ptr()];
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETOPENFILENAMES, arr.as_ptr() as usize, 1) };
        assert_eq!(r, Some(1));
        assert_eq!(wide_answer(&slot), "new");
        assert_eq!(slot[4], 0xFFFF, "nothing after the NUL");
    }

    #[test]
    fn open_filenames_writes_the_main_view_then_the_second() {
        let mut s = open_tabs(&["D:/a.txt"], &["new 1"]);
        s.buffer_paths.push((9, PathBuf::from("D:/z.txt")));
        s.view_ids[1] = vec![9];
        let (r, text) = open_filenames(&mut s, NPPM_GETOPENFILENAMES, 3);
        assert_eq!(
            (r, text),
            (
                3,
                vec!["D:/a.txt".into(), "new 1".into(), "D:/z.txt".into()]
            )
        );
        let (r, text) = open_filenames(&mut s, NPPM_GETOPENFILENAMESPRIMARY, 3);
        assert_eq!(r, 2);
        assert_eq!(text, ["D:/a.txt", "new 1", "<unwritten>"]);
        let (r, text) = open_filenames(&mut s, NPPM_GETOPENFILENAMESSECOND, 3);
        assert_eq!(r, 1);
        assert_eq!(text, ["D:/z.txt", "<unwritten>", "<unwritten>"]);
    }

    #[test]
    fn open_filenames_stops_at_the_callers_capacity() {
        // Three buffers but only two slots: write the first two and
        // report 2 so the plugin can detect under-allocation.
        let mut s = open_tabs(&["/x.txt", "/y.txt", "/z.txt"], &[]);
        let (r, text) = open_filenames(&mut s, NPPM_GETOPENFILENAMES, 2);
        assert_eq!((r, text), (2, vec!["/x.txt".into(), "/y.txt".into()]));
        // A capacity of 0, or a negative one, writes nothing.
        for cap in [0, -1] {
            let mut slot = vec![0xFFFFu16; MAX_PATH_TCHARS];
            let arr = [slot.as_mut_ptr()];
            let r =
                unsafe { dispatch_nppm(&mut s, NPPM_GETOPENFILENAMES, arr.as_ptr() as usize, cap) };
            assert_eq!(r, Some(0), "{cap}");
            assert!(slot.iter().all(|&u| u == 0xFFFF), "{cap}");
        }
    }

    #[test]
    fn open_filenames_answers_a_null_array_with_zero() {
        // Notepad++ answers a NULL array with 0, the -PRIMARY and
        // -SECOND aliases too (measured against 8.9.8.1); a plugin
        // counts with `NPPM_GETNBOPENFILES`. Until Phase 5 Code++
        // answered the count.
        let mut s = open_tabs(&["/a.txt", "/b.txt"], &["new 1"]);
        for msg in [
            NPPM_GETOPENFILENAMES,
            NPPM_GETOPENFILENAMESPRIMARY,
            NPPM_GETOPENFILENAMESSECOND,
        ] {
            assert_eq!(
                unsafe { dispatch_nppm(&mut s, msg, 0, 8) },
                Some(0),
                "{msg}"
            );
        }
    }

    #[test]
    fn open_filenames_second_writes_nothing_for_an_empty_second_view() {
        // A host whose second view holds nothing: the -SECOND alias
        // writes nothing, however many buffers the main view holds.
        // Code++'s holds its hidden `new 1`, the shell's tests check.
        let mut s = open_tabs(&["/p.txt"], &["new 1"]);
        let (r, text) = open_filenames(&mut s, NPPM_GETOPENFILENAMESSECOND, 1);
        assert_eq!((r, text[0].as_str()), (0, "<unwritten>"));
    }

    #[test]
    fn open_filenames_skips_null_slot_and_undercounts() {
        // Plugin programming bug: array slot pointer is NULL. Host
        // must not crash, must skip the null slot, and the return
        // value must reflect the actual write count — NOT the
        // attempted count — so the plugin can detect the gap.
        let mut s = open_tabs(&["/a.txt", "/b.txt"], &[]);
        let mut slot_b = vec![0u16; MAX_PATH_TCHARS];
        // First slot pointer is NULL; second is real.
        let arr: [*mut u16; 2] = [core::ptr::null_mut(), slot_b.as_mut_ptr()];
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_GETOPENFILENAMES,
                arr.as_ptr() as usize,
                arr.len() as isize,
            )
        };
        // 2 files attempted, 1 written (the null slot was skipped).
        assert_eq!(r, Some(1));
        // The second slot did receive its path.
        assert_eq!(wide_answer(&slot_b), "/b.txt");
    }

    #[test]
    fn current_doc_index_returns_active_tab_in_primary() {
        let mut s = MockServices {
            active_tab_primary: 2,
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETCURRENTDOCINDEX, 0, 0) };
        assert_eq!(r, Some(2));
    }

    #[test]
    fn current_doc_index_reads_its_view_from_lparam() {
        // `int NPPM_GETCURRENTDOCINDEX(0, int inView)`: lParam names the
        // view, `SUB_VIEW` or else the main view, and wParam is not used,
        // as in Notepad++ 8.9.8.1 (measured). Until Phase 5 Code++ read
        // the view from wParam.
        let mut s = MockServices {
            active_tab_primary: 2,
            ..Default::default()
        };
        let mut ask =
            |w: usize, l: isize| unsafe { dispatch_nppm(&mut s, NPPM_GETCURRENTDOCINDEX, w, l) };
        assert_eq!(ask(0, SUB_VIEW as isize), Some(-1));
        assert_eq!(ask(1, MAIN_VIEW as isize), Some(2));
        assert_eq!(ask(1, SUB_VIEW as isize), Some(-1));
        // Any lParam but `SUB_VIEW` is the main view, the whole lParam
        // compared: on a 64-bit target, low 32 bits of 1 with a high bit
        // set is not `SUB_VIEW`.
        assert_eq!(ask(0, 7), Some(2));
        if let Ok(high) = isize::try_from((1i64 << 40) | 1) {
            assert_eq!(ask(0, high), Some(2));
        }
    }

    #[test]
    fn current_doc_index_when_no_tabs_returns_minus_one() {
        // Default: active_tab_primary = 0 in MockServices::default(),
        // but with no open files. We deliberately seed -1 here to
        // cover the "no active tab" branch.
        let mut s = MockServices {
            active_tab_primary: -1,
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETCURRENTDOCINDEX, 0, 0) };
        assert_eq!(r, Some(-1));
    }

    #[test]
    fn get_buffer_encoding_returns_unimode() {
        let mut s = MockServices {
            buffer_encodings: vec![(7, UNI_UTF8), (8, UNI_8BIT), (9, UNI_COOKIE)],
            ..Default::default()
        };
        // Cover all three populated ids, including the UNI_8BIT
        // path — this is the value that `Encoding::Other(_)`
        // collapses to in the production HostBridge mapping, and
        // should be observable through the dispatcher unchanged.
        for (id, expected) in [(7, UNI_UTF8), (8, UNI_8BIT), (9, UNI_COOKIE)] {
            let r = unsafe { dispatch_nppm(&mut s, NPPM_GETBUFFERENCODING, id, 0) };
            assert_eq!(r, Some(expected as isize), "id={id}");
        }
    }

    #[test]
    fn get_buffer_encoding_unknown_id_returns_minus_one() {
        // Distinct from UNI_8BIT (0) so plugins can tell "no such
        // buffer" from "valid 8-bit buffer".
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETBUFFERENCODING, 999, 0) };
        assert_eq!(r, Some(-1));
    }

    #[test]
    fn get_buffer_format_returns_eol_type() {
        let mut s = MockServices {
            buffer_formats: vec![(7, WIN_FORMAT), (8, UNIX_FORMAT), (9, MAC_FORMAT)],
            ..Default::default()
        };
        for (id, expected) in [(7, WIN_FORMAT), (8, UNIX_FORMAT), (9, MAC_FORMAT)] {
            let r = unsafe { dispatch_nppm(&mut s, NPPM_GETBUFFERFORMAT, id, 0) };
            assert_eq!(r, Some(expected as isize));
        }
    }

    #[test]
    fn get_buffer_format_unknown_id_returns_minus_one() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETBUFFERFORMAT, 999, 0) };
        assert_eq!(r, Some(-1));
    }

    #[test]
    fn reload_buffer_id_known_id_returns_one_and_records_call() {
        let mut s = MockServices {
            buffer_paths: vec![(7, PathBuf::from("D:/notes.txt"))],
            ..Default::default()
        };
        // with_alert = 0 (FALSE) — silent reload.
        let r = unsafe { dispatch_nppm(&mut s, NPPM_RELOADBUFFERID, 7, 0) };
        assert_eq!(r, Some(1));
        assert_eq!(s.calls(), vec!["reload_id[7]=D:/notes.txt alert=false"]);
    }

    #[test]
    fn reload_buffer_id_with_alert_records_alert_true() {
        let mut s = MockServices {
            buffer_paths: vec![(7, PathBuf::from("D:/notes.txt"))],
            ..Default::default()
        };
        // with_alert = 1 (TRUE) — caller wants the "modified
        // externally" prompt. Phase 4 silently reloads either
        // way; this test pins the alert flag is forwarded
        // through the dispatcher boundary so the eventual
        // dialog-routing wiring observes it.
        let r = unsafe { dispatch_nppm(&mut s, NPPM_RELOADBUFFERID, 7, 1) };
        assert_eq!(r, Some(1));
        assert_eq!(s.calls(), vec!["reload_id[7]=D:/notes.txt alert=true"]);
    }

    #[test]
    fn reload_buffer_id_unknown_id_returns_zero() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_RELOADBUFFERID, 999, 0) };
        assert_eq!(r, Some(0));
        assert!(s.calls().is_empty());
    }

    #[test]
    fn set_buffer_encoding_dispatches_unimode_to_services() {
        let mut s = MockServices {
            buffer_paths: vec![(7, PathBuf::from("D:/x.txt"))],
            ..Default::default()
        };
        for unimode in [UNI_8BIT, UNI_UTF8, UNI_UTF16LE, UNI_COOKIE] {
            let r = unsafe { dispatch_nppm(&mut s, NPPM_SETBUFFERENCODING, 7, unimode as isize) };
            assert_eq!(r, Some(1), "unimode={unimode}");
        }
    }

    #[test]
    fn set_buffer_encoding_rejects_unknown_unimode() {
        let mut s = MockServices {
            buffer_paths: vec![(7, PathBuf::from("D:/x.txt"))],
            ..Default::default()
        };
        // 99 is outside the UniMode range; the mock and the
        // production mapping both reject it.
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SETBUFFERENCODING, 7, 99) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn set_buffer_encoding_rejects_uni_7bit() {
        // UNI_7BIT has no exact `Encoding` variant — pure ASCII is
        // reported as `UNI_COOKIE` on the way out, and a plugin
        // setting it would imply "save as 7-bit ASCII" which Code++
        // does not model. Reject explicitly so a plugin sees 0
        // rather than a silent fallback.
        let mut s = MockServices {
            buffer_paths: vec![(7, PathBuf::from("D:/x.txt"))],
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SETBUFFERENCODING, 7, UNI_7BIT as isize) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn set_buffer_encoding_unknown_id_returns_zero() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SETBUFFERENCODING, 999, UNI_UTF8 as isize) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn set_buffer_format_dispatches_eoltype_to_services() {
        let mut s = MockServices {
            buffer_paths: vec![(7, PathBuf::from("D:/x.txt"))],
            ..Default::default()
        };
        for eol in [WIN_FORMAT, MAC_FORMAT, UNIX_FORMAT] {
            let r = unsafe { dispatch_nppm(&mut s, NPPM_SETBUFFERFORMAT, 7, eol as isize) };
            assert_eq!(r, Some(1), "eoltype={eol}");
        }
    }

    #[test]
    fn set_buffer_format_rejects_unknown_eoltype() {
        let mut s = MockServices {
            buffer_paths: vec![(7, PathBuf::from("D:/x.txt"))],
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SETBUFFERFORMAT, 7, 99) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn set_buffer_format_unknown_id_returns_zero() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SETBUFFERFORMAT, 999, WIN_FORMAT as isize) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn encode_sci_primary_view_returns_uni_cookie() {
        let mut s = MockServices {
            current_buffer: 7,
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ENCODESCI, 0, 0) };
        assert_eq!(r, Some(UNI_COOKIE as isize));
        assert_eq!(s.calls(), vec!["encode_sci[view=0]"]);
    }

    #[test]
    fn encode_sci_secondary_view_returns_minus_one() {
        // View 1 is the second view, which a host with no Scintilla
        // view there answers -1 for, N++'s "view has no buffer"
        // return value.
        let mut s = MockServices {
            current_buffer: 7,
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ENCODESCI, 1, 0) };
        assert_eq!(r, Some(-1));
    }

    #[test]
    fn encode_sci_no_active_buffer_returns_minus_one() {
        // Empty session — no tabs, no active buffer. View 0
        // exists but has nothing to encode.
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ENCODESCI, 0, 0) };
        assert_eq!(r, Some(-1));
    }

    #[test]
    fn decode_sci_primary_view_returns_uni_8bit() {
        let mut s = MockServices {
            current_buffer: 7,
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_DECODESCI, 0, 0) };
        assert_eq!(r, Some(UNI_8BIT as isize));
        assert_eq!(s.calls(), vec!["decode_sci[view=0]"]);
    }

    #[test]
    fn decode_sci_secondary_view_returns_minus_one() {
        let mut s = MockServices {
            current_buffer: 7,
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_DECODESCI, 1, 0) };
        assert_eq!(r, Some(-1));
    }

    #[test]
    fn decode_sci_no_active_buffer_returns_minus_one() {
        // Symmetric to `encode_sci_no_active_buffer_returns_minus_one`:
        // primary view with no current buffer (empty session)
        // returns -1 from `decode_sci`.
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_DECODESCI, 0, 0) };
        assert_eq!(r, Some(-1));
    }

    #[test]
    fn encode_sci_out_of_range_view_returns_minus_one() {
        // Pre-cast guard: a wparam outside [0, 1] is rejected
        // before the `usize -> i32` truncation. Without the guard,
        // 0x1_0000_0000 would truncate to 0 and be accepted as
        // "primary view".
        let mut s = MockServices {
            current_buffer: 7,
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ENCODESCI, 2, 0) };
        assert_eq!(r, Some(-1));
        // Mock should not have been called — the dispatcher arm
        // short-circuited before reaching it.
        assert!(s.calls().is_empty());
    }

    #[test]
    fn is_tabbar_hidden_reports_current_state() {
        let mut s = MockServices::default();
        // Default: visible.
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ISTABBARHIDDEN, 0, 0) };
        assert_eq!(r, Some(0));

        // Flip to hidden.
        s.tabbar_hidden = true;
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ISTABBARHIDDEN, 0, 0) };
        assert_eq!(r, Some(1));
    }

    #[test]
    fn hide_tabbar_returns_previous_state_and_flips() {
        let mut s = MockServices::default();
        // Hide for the first time — previous state was visible (0).
        let r = unsafe { dispatch_nppm(&mut s, NPPM_HIDETABBAR, 0, 1) };
        assert_eq!(r, Some(0));
        assert!(s.tabbar_hidden);

        // Hide again — previous state was hidden (1), no real change.
        let r = unsafe { dispatch_nppm(&mut s, NPPM_HIDETABBAR, 0, 1) };
        assert_eq!(r, Some(1));
        assert!(s.tabbar_hidden);

        // Show — previous state was hidden (1), flips to visible.
        let r = unsafe { dispatch_nppm(&mut s, NPPM_HIDETABBAR, 0, 0) };
        assert_eq!(r, Some(1));
        assert!(!s.tabbar_hidden);
    }

    /// The four hide messages take their BOOL in lParam. Notepad++ does
    /// not use wParam, so whatever a plugin leaves there changes nothing.
    #[test]
    fn the_hide_messages_read_lparam_and_ignore_wparam() {
        for msg in [
            NPPM_HIDETABBAR,
            NPPM_HIDETOOLBAR,
            NPPM_HIDEMENU,
            NPPM_HIDESTATUSBAR,
        ] {
            let mut s = MockServices::default();
            let hidden = |s: &MockServices| {
                [
                    (NPPM_HIDETABBAR, s.tabbar_hidden),
                    (NPPM_HIDETOOLBAR, s.toolbar_hidden),
                    (NPPM_HIDEMENU, s.menu_hidden),
                    (NPPM_HIDESTATUSBAR, s.statusbar_hidden),
                ]
                .map(|(of, is_hidden)| (of == msg, is_hidden))
            };
            unsafe { dispatch_nppm(&mut s, msg, 1, 0) };
            assert!(hidden(&s).iter().all(|(_, is)| !is), "{msg}: wParam hid");
            unsafe { dispatch_nppm(&mut s, msg, 0, 1) };
            assert!(hidden(&s).iter().all(|(own, is)| own == is), "{msg}");
            unsafe { dispatch_nppm(&mut s, msg, 1, 0) };
            assert!(hidden(&s).iter().all(|(_, is)| !is), "{msg}: not shown");
        }
    }

    // --- NPPM_SAVEALLFILES, NPPM_GETPOSFROMBUFFERID,
    //     NPPM_GETBUFFERIDFROMPOS, NPPM_GETWINDOWSVERSION,
    //     NPPM_GETNPPDIRECTORY, NPPM_GETNPPFULLFILEPATH ---

    #[test]
    fn save_all_files_dispatches_to_services() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SAVEALLFILES, 0, 0) };
        assert_eq!(r, Some(1));
        assert_eq!(s.calls(), vec!["save_all"]);
    }

    #[test]
    fn pos_from_buffer_id_returns_index_when_known() {
        let mut s = MockServices {
            buffer_paths: vec![
                (7, PathBuf::from("D:/a.txt")),
                (8, PathBuf::from("D:/b.txt")),
            ],
            open_files_primary: vec![PathBuf::from("D:/a.txt"), PathBuf::from("D:/b.txt")],
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETPOSFROMBUFFERID, 7, 0) };
        assert_eq!(r, Some(0));
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETPOSFROMBUFFERID, 8, 0) };
        assert_eq!(r, Some(1));
    }

    #[test]
    fn pos_from_buffer_id_unknown_returns_minus_one() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETPOSFROMBUFFERID, 999, 0) };
        assert_eq!(r, Some(-1));
    }

    #[test]
    fn buffer_id_from_pos_returns_id_when_in_range() {
        let mut s = MockServices {
            buffer_paths: vec![
                (7, PathBuf::from("D:/a.txt")),
                (8, PathBuf::from("D:/b.txt")),
            ],
            open_files_primary: vec![PathBuf::from("D:/a.txt"), PathBuf::from("D:/b.txt")],
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETBUFFERIDFROMPOS, 0, 0) };
        assert_eq!(r, Some(7));
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETBUFFERIDFROMPOS, 1, 0) };
        assert_eq!(r, Some(8));
    }

    #[test]
    fn buffer_id_from_pos_out_of_range_returns_zero() {
        let mut s = MockServices {
            buffer_paths: vec![(7, PathBuf::from("D:/a.txt"))],
            open_files_primary: vec![PathBuf::from("D:/a.txt")],
            ..Default::default()
        };
        // pos beyond the open count.
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETBUFFERIDFROMPOS, 99, 0) };
        assert_eq!(r, Some(0));
        // A second view with no buffers.
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETBUFFERIDFROMPOS, 0, 1) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn buffer_id_from_pos_finds_the_second_views_buffer() {
        // The second view's buffers by their position in it, and the
        // second view's buffer's position from its id: 0x40000000 marks
        // the second view, whichever view the plugin asks to search
        // first.
        let mut s = MockServices {
            view_ids: [vec![], vec![9]],
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETBUFFERIDFROMPOS, 0, SUB_VIEW as isize) };
        assert_eq!(r, Some(9));
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETBUFFERIDFROMPOS, 1, SUB_VIEW as isize) };
        assert_eq!(r, Some(0));
        for priority in [MAIN_VIEW, SUB_VIEW] {
            let r = unsafe { dispatch_nppm(&mut s, NPPM_GETPOSFROMBUFFERID, 9, priority as isize) };
            assert_eq!(r, Some(0x4000_0000), "priority view {priority}");
        }
    }

    #[test]
    fn a_buffer_in_both_views_is_found_in_the_one_asked_for() {
        let mut s = MockServices {
            buffer_paths: vec![
                (7, PathBuf::from("D:/a.txt")),
                (8, PathBuf::from("D:/b.txt")),
            ],
            open_files_primary: vec![PathBuf::from("D:/a.txt"), PathBuf::from("D:/b.txt")],
            view_ids: [vec![], vec![8]],
            ..Default::default()
        };
        for (priority, at) in [(MAIN_VIEW, 1), (SUB_VIEW, 0x4000_0000)] {
            let r = unsafe { dispatch_nppm(&mut s, NPPM_GETPOSFROMBUFFERID, 8, priority as isize) };
            assert_eq!(r, Some(at), "priority view {priority}");
        }
    }

    #[test]
    fn buffer_id_from_pos_compares_its_whole_parameters() {
        // As Notepad++ compares them (read from its source): a view that
        // is neither `MAIN_VIEW` nor `SUB_VIEW`, a whole lParam included,
        // names no view, and a position whose low 32 bits are in range
        // and whose high bits are not 0 is past the last buffer.
        let mut s = MockServices {
            buffer_paths: vec![(7, PathBuf::from("D:/a.txt"))],
            open_files_primary: vec![PathBuf::from("D:/a.txt")],
            view_ids: [vec![7], vec![9]],
            ..Default::default()
        };
        let mut ask =
            |w: usize, l: isize| unsafe { dispatch_nppm(&mut s, NPPM_GETBUFFERIDFROMPOS, w, l) };
        assert_eq!(ask(0, MAIN_VIEW as isize), Some(7));
        assert_eq!(ask(0, 2), Some(0));
        assert_eq!(ask(0, -1), Some(0));
        assert_eq!(ask(0, isize::MIN + 1), Some(0));
        assert_eq!(ask(usize::MAX, MAIN_VIEW as isize), Some(0));
        if let Ok(high) = usize::try_from(1u64 << 32) {
            assert_eq!(ask(high, MAIN_VIEW as isize), Some(0));
            assert_eq!(ask(high, SUB_VIEW as isize), Some(0));
        }
    }

    #[test]
    fn windows_version_passes_through() {
        // 17 is N++'s `WV_WIN11`; the dispatcher returns whatever the
        // impl reports without re-mapping.
        let mut s = MockServices {
            windows_version: 17,
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETWINDOWSVERSION, 0, 0) };
        assert_eq!(r, Some(17));
    }

    #[test]
    fn npp_directory_writes_wide_path_and_returns_one() {
        let mut s = MockServices {
            program_dir: Some(PathBuf::from("C:/Program Files/Code++")),
            ..Default::default()
        };
        let mut buf = vec![0u16; MAX_PATH_TCHARS];
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_GETNPPDIRECTORY,
                MAX_PATH_TCHARS,
                buf.as_mut_ptr() as isize,
            )
        };
        assert_eq!(r, Some(1));
        // Find the NUL and decode the prefix.
        let nul = buf.iter().position(|&u| u == 0).unwrap();
        let s = String::from_utf16(&buf[..nul]).unwrap();
        assert_eq!(s, "C:/Program Files/Code++");
    }

    #[test]
    fn npp_directory_refuses_a_buffer_too_small_and_takes_zero_as_max_path() {
        // Measured against Notepad++ 8.9.8.1: a buffer too small is
        // refused with nothing written, as the path messages refuse it,
        // and a capacity of 0 is written to.
        let mut s = MockServices {
            program_dir: Some(PathBuf::from("C:/Program Files/Code++")),
            ..Default::default()
        };
        for msg in [NPPM_GETNPPDIRECTORY, NPPM_GETNPPFULLFILEPATH] {
            s.program_path = Some(PathBuf::from("C:/Program Files/Code++"));
            let (r, buf) = send_path_message(&mut s, msg, 8);
            assert_eq!(r, Some(0));
            assert!(buf.iter().all(|&u| u == 0xFFFF), "nothing written");
            let (r, buf) = send_path_message(&mut s, msg, 0);
            assert_eq!(
                (r, wide_answer(&buf)),
                (Some(1), "C:/Program Files/Code++".to_string())
            );
        }
    }

    /// A program path of exactly `units` UTF-16 units.
    fn program_path_of(units: usize) -> PathBuf {
        PathBuf::from(format!("C:/{}", "p".repeat(units - 3)))
    }

    #[test]
    fn npp_directory_writes_a_path_of_any_length_to_a_buffer_that_holds_it() {
        let mut s = MockServices::default();
        for msg in [NPPM_GETNPPDIRECTORY, NPPM_GETNPPFULLFILEPATH] {
            for wparam in [0, MAX_PATH_TCHARS, 4 * MAX_PATH_TCHARS] {
                // The longest answer that fits MAX_PATH with its NUL is
                // written to every buffer...
                s.program_dir = Some(program_path_of(MAX_PATH_TCHARS - 1));
                s.program_path = s.program_dir.clone();
                let (r, buf) = send_path_message(&mut s, msg, wparam);
                assert_eq!(r, Some(1), "wparam {wparam}");
                assert_eq!(buf[MAX_PATH_TCHARS - 1], 0);
                // ...and one unit more only to a buffer said to hold it:
                // 0 is `MAX_PATH`. Until Phase 5 it was refused to any.
                s.program_dir = Some(program_path_of(MAX_PATH_TCHARS));
                s.program_path = s.program_dir.clone();
                let (r, buf) = send_path_message(&mut s, msg, wparam);
                if wparam > MAX_PATH_TCHARS {
                    assert_eq!(r, Some(1), "wparam {wparam}");
                    assert_eq!(buf[MAX_PATH_TCHARS], 0);
                    assert_eq!(buf[MAX_PATH_TCHARS + 1], 0xFFFF, "nothing past the NUL");
                } else {
                    assert_eq!(r, Some(0), "wparam {wparam}");
                    assert!(buf.iter().all(|&u| u == 0xFFFF));
                }
            }
        }
    }

    #[test]
    fn npp_directory_refuses_a_null_or_kernel_range_pointer() {
        let mut s = MockServices {
            program_dir: Some(PathBuf::from("C:/x")),
            program_path: Some(PathBuf::from("C:/x/codepp.exe")),
            ..Default::default()
        };
        for msg in [NPPM_GETNPPDIRECTORY, NPPM_GETNPPFULLFILEPATH] {
            for lparam in [0, -8] {
                let r = unsafe { dispatch_nppm(&mut s, msg, MAX_PATH_TCHARS, lparam) };
                assert_eq!(r, Some(0));
            }
        }
    }

    /// A path that is not valid Unicode on this platform.
    fn non_unicode_path() -> PathBuf {
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt;
            // An unpaired surrogate.
            let units = [u16::from(b'C'), u16::from(b':'), u16::from(b'/'), 0xD800];
            PathBuf::from(std::ffi::OsString::from_wide(&units))
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            PathBuf::from(std::ffi::OsStr::from_bytes(b"/tmp/\xff.txt"))
        }
    }

    #[test]
    fn a_path_that_is_not_unicode_gets_no_answer() {
        // A lossy answer would name another file.
        let path = non_unicode_path();
        assert!(path.to_str().is_none());
        assert_eq!(
            path_message_answer(NPPM_GETFULLCURRENTPATH, &BufferPathName::File(path.clone())),
            None
        );
        let mut s = MockServices {
            current_buffer: 7,
            buffer_paths: vec![(7, path.clone())],
            program_dir: Some(path),
            ..Default::default()
        };
        for msg in [NPPM_GETFILENAME, NPPM_GETNPPDIRECTORY] {
            let (r, buf) = send_path_message(&mut s, msg, 64);
            assert_eq!(r, Some(0));
            assert!(buf.iter().all(|&u| u == 0xFFFF));
        }
    }

    #[test]
    fn npp_directory_null_pointer_returns_zero() {
        let mut s = MockServices {
            program_dir: Some(PathBuf::from("C:/Program Files/Code++")),
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETNPPDIRECTORY, MAX_PATH_TCHARS, 0) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn npp_directory_unresolvable_returns_zero() {
        // Sandboxed runner: program_dir is None.
        let mut s = MockServices::default();
        let mut buf = vec![0u16; MAX_PATH_TCHARS];
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_GETNPPDIRECTORY,
                MAX_PATH_TCHARS,
                buf.as_mut_ptr() as isize,
            )
        };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn npp_full_file_path_writes_wide_path_and_returns_one() {
        let mut s = MockServices {
            program_path: Some(PathBuf::from("C:/Program Files/Code++/codepp.exe")),
            ..Default::default()
        };
        let mut buf = vec![0u16; MAX_PATH_TCHARS];
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_GETNPPFULLFILEPATH,
                MAX_PATH_TCHARS,
                buf.as_mut_ptr() as isize,
            )
        };
        assert_eq!(r, Some(1));
        let nul = buf.iter().position(|&u| u == 0).unwrap();
        let s = String::from_utf16(&buf[..nul]).unwrap();
        assert_eq!(s, "C:/Program Files/Code++/codepp.exe");
    }

    #[test]
    fn runcmd_range_falls_through_for_unknown_offset() {
        // The range's last offset is in range but unmapped — the
        // dispatcher's match-arm fallthrough hits the catch-all and
        // returns Some(0). (The catch-all branch is shared with the
        // NPPMSG family's "unhandled" arm.)
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, RUNCOMMAND_USER + RUNCOMMAND_RANGE - 1, 0, 0) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn runcmd_out_of_range_returns_none() {
        // Outside both ranges — falls through to the default
        // wnd_proc per the dispatcher's contract.
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, RUNCOMMAND_USER + RUNCOMMAND_RANGE + 1, 0, 0) };
        assert!(r.is_none());
    }

    /// The five path messages' answers for `name`, in message order.
    fn path_answers(name: &BufferPathName) -> [String; 5] {
        [
            NPPM_GETFULLCURRENTPATH,
            NPPM_GETCURRENTDIRECTORY,
            NPPM_GETFILENAME,
            NPPM_GETNAMEPART,
            NPPM_GETEXTPART,
        ]
        .map(|msg| path_message_answer(msg, name).expect("a path message"))
    }

    #[test]
    fn path_messages_split_a_file_as_notepad_plus_plus_does() {
        // Each answer below was measured in Notepad++ 8.9.8.1 against a
        // file of that name, through a probe plugin.
        let file = |n: &str| BufferPathName::File(PathBuf::from(format!("C:/dir/{n}")));
        assert_eq!(
            path_answers(&file("Probe File.tar.txt")),
            [
                "C:/dir/Probe File.tar.txt",
                "C:/dir",
                "Probe File.tar.txt",
                "Probe File.tar",
                ".txt"
            ]
        );
        let name_and_ext = |n: &str| {
            let [_, _, _, name, ext] = path_answers(&file(n));
            (name, ext)
        };
        assert_eq!(
            name_and_ext(".gitignore"),
            (String::new(), ".gitignore".into())
        );
        assert_eq!(
            name_and_ext("name.my ext"),
            ("name.my ext".into(), String::new())
        );
        assert_eq!(name_and_ext("noext"), ("noext".into(), String::new()));
        assert_eq!(
            name_and_ext("a.b.longextension"),
            ("a.b".into(), ".longextension".into())
        );
        // Not measured, by the same rule: a space before the dot is no
        // obstacle, only one after it.
        assert_eq!(
            name_and_ext("my file.txt"),
            ("my file".into(), ".txt".into())
        );
    }

    #[test]
    fn path_messages_answer_an_untitled_buffer_with_its_name() {
        // Measured: `new 1` is its own full path, file name and name
        // part, with an empty directory and extension.
        assert_eq!(
            path_answers(&BufferPathName::Untitled("new 1".into())),
            ["new 1", "", "new 1", "new 1", ""]
        );
        // A name the user chose is split as a file name, and a
        // separator in it stays part of the name.
        assert_eq!(
            path_answers(&BufferPathName::Untitled("draft/notes.md".into())),
            ["draft/notes.md", "", "draft/notes.md", "draft/notes", ".md"]
        );
        assert_eq!(
            path_message_answer(NPPM_GETNPPDIRECTORY, &BufferPathName::Untitled("x".into())),
            None
        );
    }

    /// Send `msg` with a `cap`-unit buffer of `0xFFFF`s, one unit longer
    /// than `cap` so a write past it would show, and return the answer
    /// and the buffer.
    fn send_path_message(s: &mut MockServices, msg: u32, cap: usize) -> (Option<isize>, Vec<u16>) {
        let mut buf = vec![0xFFFFu16; cap.max(MAX_PATH_TCHARS) + 1];
        let r = unsafe { dispatch_nppm(s, msg, cap, buf.as_mut_ptr() as isize) };
        (r, buf)
    }

    fn wide_answer(buf: &[u16]) -> String {
        let nul = buf.iter().position(|&u| u == 0).expect("NUL-terminated");
        String::from_utf16(&buf[..nul]).unwrap()
    }

    #[test]
    fn the_cursor_messages_ask_for_the_text_they_name() {
        for (msg, which) in [
            (NPPM_GETCURRENTWORD, "Word"),
            (NPPM_GETCURRENTLINESTR, "Line"),
            (NPPM_GETFILENAMEATCURSOR, "FileName"),
        ] {
            let mut s = MockServices {
                cursor_answer: "foo.txt".into(),
                ..Default::default()
            };
            let (r, buf) = send_path_message(&mut s, msg, 64);
            assert_eq!(r, Some(1), "{which}");
            assert_eq!(wide_answer(&buf), "foo.txt", "{which}");
            assert_eq!(s.calls(), [format!("cursor_text {which}")]);
        }
    }

    #[test]
    fn the_cursor_messages_write_only_an_answer_that_fits() {
        // Measured against Notepad++ 8.9.8.1: TRUE when the answer is
        // shorter than the capacity, FALSE and nothing written when it
        // is not. A capacity equal to its length leaves no room for the
        // NUL.
        for msg in [
            NPPM_GETCURRENTWORD,
            NPPM_GETCURRENTLINESTR,
            NPPM_GETFILENAMEATCURSOR,
        ] {
            let mut s = MockServices {
                cursor_answer: "hello".into(),
                ..Default::default()
            };
            let (r, buf) = send_path_message(&mut s, msg, 6);
            assert_eq!(r, Some(1));
            assert_eq!(wide_answer(&buf), "hello");
            assert_eq!(buf[6], 0xFFFF, "nothing past the capacity");
            let (r, buf) = send_path_message(&mut s, msg, 5);
            assert_eq!(r, Some(0));
            assert!(buf.iter().all(|&u| u == 0xFFFF), "nothing written");
            // An empty answer fits a capacity of 1.
            s.cursor_answer.clear();
            let (r, buf) = send_path_message(&mut s, msg, 1);
            assert_eq!(r, Some(1));
            assert_eq!(buf[0], 0);
        }
    }

    #[test]
    fn a_capacity_of_0_is_max_path_except_for_the_file_name() {
        // For the word and the line, 0 is `MAX_PATH`, as for the path
        // messages: a 259-unit answer fits, a 260-unit one does not.
        for msg in [NPPM_GETCURRENTWORD, NPPM_GETCURRENTLINESTR] {
            let mut s = MockServices {
                cursor_answer: "a".repeat(MAX_PATH_TCHARS - 1),
                ..Default::default()
            };
            let (r, buf) = send_path_message(&mut s, msg, 0);
            assert_eq!(r, Some(1));
            assert_eq!(wide_answer(&buf).len(), MAX_PATH_TCHARS - 1);
            s.cursor_answer.push('a');
            assert_eq!(send_path_message(&mut s, msg, 0).0, Some(0));
        }
        // The file name refuses 0, as Notepad++ does, and asks nothing,
        // so nothing is selected.
        let mut s = MockServices {
            cursor_answer: "a".into(),
            ..Default::default()
        };
        let (r, buf) = send_path_message(&mut s, NPPM_GETFILENAMEATCURSOR, 0);
        assert_eq!(r, Some(0));
        assert!(buf.iter().all(|&u| u == 0xFFFF), "nothing written");
        assert!(s.calls().is_empty(), "{:?}", s.calls());
    }

    #[test]
    fn a_capacity_past_max_path_is_the_plugins_to_state() {
        // As for the path messages, a capacity over `MAX_PATH` is taken
        // as given: the answer is at most 2047 units.
        let mut s = MockServices {
            cursor_answer: "a".repeat(2047),
            ..Default::default()
        };
        let mut buf = vec![0xFFFFu16; 2049];
        let r =
            unsafe { dispatch_nppm(&mut s, NPPM_GETCURRENTWORD, 2048, buf.as_mut_ptr() as isize) };
        assert_eq!(r, Some(1));
        assert_eq!(wide_answer(&buf).len(), 2047);
        assert_eq!(buf[2048], 0xFFFF, "nothing past the capacity");
        // A host that answered more than the editor ever does is refused,
        // whatever capacity the plugin states: the write stays within
        // 2048 units.
        s.cursor_answer = "a".repeat(2048);
        let mut buf = vec![0xFFFFu16; 4097];
        let r =
            unsafe { dispatch_nppm(&mut s, NPPM_GETCURRENTWORD, 4096, buf.as_mut_ptr() as isize) };
        assert_eq!(r, Some(0));
        assert!(buf.iter().all(|&u| u == 0xFFFF), "nothing written");
    }

    #[test]
    fn a_null_buffer_refuses_the_cursor_messages_before_asking() {
        // Notepad++ answers TRUE for the word and the line with a NULL
        // lparam, after selecting the word; Code++ refuses first, so a
        // refused request changes nothing in the editor.
        for msg in [
            NPPM_GETCURRENTWORD,
            NPPM_GETCURRENTLINESTR,
            NPPM_GETFILENAMEATCURSOR,
        ] {
            let mut s = MockServices {
                cursor_answer: "a".into(),
                ..Default::default()
            };
            assert_eq!(unsafe { dispatch_nppm(&mut s, msg, 64, 0) }, Some(0));
            assert_eq!(unsafe { dispatch_nppm(&mut s, msg, 64, -8) }, Some(0));
            assert!(s.calls().is_empty(), "{:?}", s.calls());
        }
    }

    #[test]
    fn the_caret_messages_answer_the_line_and_column() {
        let mut s = MockServices {
            caret: (41, 7),
            ..Default::default()
        };
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_GETCURRENTLINE, 0, 0) },
            Some(41)
        );
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_GETCURRENTCOLUMN, 0, 0) },
            Some(7)
        );
    }

    #[test]
    fn path_messages_write_only_an_answer_that_fits() {
        let mut s = MockServices {
            current_buffer: 7,
            buffer_paths: vec![(7, PathBuf::from("D:/work/notes.txt"))],
            ..Default::default()
        };
        // "notes.txt" is 9 units: 10 fits it and its NUL, 9 does not,
        // and a refusal leaves the buffer as it was.
        let (r, buf) = send_path_message(&mut s, NPPM_GETFILENAME, 10);
        assert_eq!(r, Some(1));
        assert_eq!(wide_answer(&buf), "notes.txt");
        assert_eq!(buf[10], 0xFFFF, "nothing past the capacity");
        let (r, buf) = send_path_message(&mut s, NPPM_GETFILENAME, 9);
        assert_eq!(r, Some(0));
        assert!(buf.iter().all(|&u| u == 0xFFFF), "a refusal writes nothing");
        // Every message answers through the same gate.
        for (msg, answer) in [
            (NPPM_GETFULLCURRENTPATH, "D:/work/notes.txt"),
            (NPPM_GETCURRENTDIRECTORY, "D:/work"),
            (NPPM_GETNAMEPART, "notes"),
            (NPPM_GETEXTPART, ".txt"),
        ] {
            let (r, buf) = send_path_message(&mut s, msg, 64);
            assert_eq!((r, wide_answer(&buf)), (Some(1), answer.to_string()));
        }
        // An empty answer needs only its NUL.
        s.buffer_paths = vec![(7, PathBuf::from("D:/work/noext"))];
        let (r, buf) = send_path_message(&mut s, NPPM_GETEXTPART, 1);
        assert_eq!((r, buf[0], buf[1]), (Some(1), 0, 0xFFFF));
    }

    #[test]
    fn path_messages_take_a_zero_capacity_as_max_path() {
        // Notepad++ writes without a bound for a capacity of 0, and holds
        // no path long enough to overrun the `MAX_PATH` buffer such a
        // plugin passes; Code++ takes 0 as MAX_PATH, so a longer path is
        // refused.
        let fits = format!("D:/{}", "a".repeat(MAX_PATH_TCHARS - 4));
        let mut s = MockServices {
            current_buffer: 7,
            buffer_paths: vec![(7, PathBuf::from(&fits))],
            ..Default::default()
        };
        let (r, buf) = send_path_message(&mut s, NPPM_GETFULLCURRENTPATH, 0);
        assert_eq!((r, wide_answer(&buf)), (Some(1), fits.clone()));
        let long = format!("{fits}b");
        s.buffer_paths = vec![(7, PathBuf::from(&long))];
        let (r, buf) = send_path_message(&mut s, NPPM_GETFULLCURRENTPATH, 0);
        assert_eq!(r, Some(0));
        assert!(buf.iter().all(|&u| u == 0xFFFF));
    }

    #[test]
    fn path_messages_write_a_path_of_any_length_to_a_buffer_that_holds_it() {
        // A stated capacity is taken as stated, as Notepad++ takes it.
        // Until Phase 5 Code++ took any capacity as at most `MAX_PATH`,
        // so a path of that length or more was refused to every plugin.
        let dir = format!("D:/{}", "d".repeat(1000));
        let full = format!("{dir}/notes.txt");
        assert!(full.encode_utf16().count() > MAX_PATH_TCHARS);
        let mut s = MockServices {
            current_buffer: 7,
            buffer_paths: vec![(7, PathBuf::from(&full))],
            ..Default::default()
        };
        for (msg, answer) in [
            (NPPM_GETFULLCURRENTPATH, full.as_str()),
            (NPPM_GETCURRENTDIRECTORY, dir.as_str()),
        ] {
            let len = answer.encode_utf16().count();
            let (r, buf) = send_path_message(&mut s, msg, len + 1);
            assert_eq!((r, wide_answer(&buf)), (Some(1), answer.to_string()));
            assert_eq!(buf[len + 1], 0xFFFF, "nothing past the capacity");
            let (r, buf) = send_path_message(&mut s, msg, len);
            assert_eq!(r, Some(0));
            assert!(buf.iter().all(|&u| u == 0xFFFF), "nothing written");
        }
        // The parts that are short fit a `MAX_PATH` buffer as before.
        let (r, buf) = send_path_message(&mut s, NPPM_GETFILENAME, 0);
        assert_eq!((r, wide_answer(&buf)), (Some(1), "notes.txt".to_string()));
    }

    #[test]
    fn path_messages_refuse_without_a_buffer_or_a_pointer() {
        let mut s = MockServices {
            current_buffer: 7,
            untitled_names: vec![(7, "new 1".to_string())],
            ..Default::default()
        };
        let (r, buf) = send_path_message(&mut s, NPPM_GETFILENAME, 64);
        assert_eq!((r, wide_answer(&buf)), (Some(1), "new 1".to_string()));
        for lparam in [0, -8] {
            let r = unsafe { dispatch_nppm(&mut s, NPPM_GETFILENAME, 64, lparam) };
            assert_eq!(r, Some(0));
        }
        s.current_buffer = 8;
        let (r, buf) = send_path_message(&mut s, NPPM_GETFILENAME, 64);
        assert_eq!(r, Some(0));
        assert!(buf.iter().all(|&u| u == 0xFFFF));
    }

    #[test]
    fn dark_mode_subclass_and_theme_applies_nothing() {
        let mut s = MockServices::default();
        for (flags, hwnd) in [(0x0B, 0x1234), (0x0C, 0x1234), (0x0B, 0)] {
            let r = unsafe { dispatch_nppm(&mut s, NPPM_DARKMODESUBCLASSANDTHEME, flags, hwnd) };
            assert_eq!(r, Some(0));
        }
        assert!(s.calls().is_empty(), "the host is asked nothing");
    }

    // --- Session messages + Save As ---

    #[test]
    fn save_current_file_as_routes_path_and_copy_flag() {
        let mut s = MockServices::default();
        let target = make_wide("D:/copy.txt");
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_SAVECURRENTFILEAS,
                1, // asCopy = TRUE
                target.as_ptr() as isize,
            )
        };
        assert_eq!(r, Some(1));
        assert_eq!(s.calls(), vec!["save_as=D:/copy.txt copy=true"]);
    }

    #[test]
    fn save_current_file_as_rename_clears_copy_flag() {
        let mut s = MockServices::default();
        let target = make_wide("D:/renamed.txt");
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_SAVECURRENTFILEAS,
                0, // asCopy = FALSE — rename
                target.as_ptr() as isize,
            )
        };
        assert_eq!(r, Some(1));
        assert_eq!(s.calls(), vec!["save_as=D:/renamed.txt copy=false"]);
    }

    #[test]
    fn save_current_file_as_null_lparam_returns_zero() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SAVECURRENTFILEAS, 0, 0) };
        assert_eq!(r, Some(0));
        assert!(s.calls().is_empty());
    }

    #[test]
    fn load_session_routes_path_to_services() {
        let mut s = MockServices::default();
        let p = make_wide("D:/sess.xml");
        let r = unsafe { dispatch_nppm(&mut s, NPPM_LOADSESSION, 0, p.as_ptr() as isize) };
        assert_eq!(r, Some(1));
        assert_eq!(s.calls(), vec!["load_session=D:/sess.xml"]);
    }

    #[test]
    fn load_session_null_returns_zero() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_LOADSESSION, 0, 0) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn save_current_session_routes_path_to_services() {
        let mut s = MockServices::default();
        let p = make_wide("D:/save.xml");
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SAVECURRENTSESSION, 0, p.as_ptr() as isize) };
        assert_eq!(r, Some(1));
        assert_eq!(s.calls(), vec!["save_current_session=D:/save.xml"]);
    }

    #[test]
    fn get_nb_session_files_returns_count() {
        let mut s = MockServices::default();
        // The mock parses the path's filename as a `;`-separated
        // file list — see `read_session_file_paths` impl above.
        let p = make_wide("D:/a.txt;b.txt;c.txt");
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETNBSESSIONFILES, 0, p.as_ptr() as isize) };
        assert_eq!(r, Some(3));
    }

    #[test]
    fn get_nb_session_files_missing_returns_zero() {
        let mut s = MockServices::default();
        let p = make_wide("D:/MISSING");
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETNBSESSIONFILES, 0, p.as_ptr() as isize) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn get_session_files_writes_paths_into_array() {
        let mut s = MockServices::default();
        // 2 slots, each MAX_PATH_TCHARS u16 wide.
        let mut slot_a: Vec<u16> = vec![0; MAX_PATH_TCHARS];
        let mut slot_b: Vec<u16> = vec![0; MAX_PATH_TCHARS];
        let mut array: Vec<*mut u16> = vec![slot_a.as_mut_ptr(), slot_b.as_mut_ptr()];
        let session_path = make_wide("D:/x.txt;y.txt");

        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_GETSESSIONFILES,
                array.as_mut_ptr() as usize,
                session_path.as_ptr() as isize,
            )
        };
        assert_eq!(r, Some(1));

        let nul_a = slot_a.iter().position(|&u| u == 0).unwrap();
        let nul_b = slot_b.iter().position(|&u| u == 0).unwrap();
        assert_eq!(String::from_utf16(&slot_a[..nul_a]).unwrap(), "x.txt");
        assert_eq!(String::from_utf16(&slot_b[..nul_b]).unwrap(), "y.txt");
    }

    #[test]
    fn get_session_files_null_array_returns_zero() {
        let mut s = MockServices::default();
        let p = make_wide("D:/x.txt;y.txt");
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETSESSIONFILES, 0, p.as_ptr() as isize) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn save_session_with_struct_writes_file_list() {
        use crate::ffi::SessionInfo;
        let mut s = MockServices::default();
        let mut path = make_wide("D:/out.xml");
        let mut f0 = make_wide("D:/foo.txt");
        let mut f1 = make_wide("D:/bar.txt");
        let mut files_arr: Vec<*mut u16> = vec![f0.as_mut_ptr(), f1.as_mut_ptr()];
        let info = SessionInfo {
            session_file_path_name: path.as_mut_ptr(),
            nb_file: 2,
            files: files_arr.as_mut_ptr(),
        };
        let info_ptr = &raw const info as isize;
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SAVESESSION, 0, info_ptr) };
        // Success returns lParam unchanged so the plugin can chain.
        assert_eq!(r, Some(info_ptr));
        assert_eq!(
            s.calls(),
            vec!["save_session_with_files=D:/out.xml files=[D:/foo.txt|D:/bar.txt]"]
        );
    }

    #[test]
    fn save_session_with_null_lparam_returns_zero() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SAVESESSION, 0, 0) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn save_session_with_negative_count_returns_zero() {
        use crate::ffi::SessionInfo;
        let mut s = MockServices::default();
        let mut path = make_wide("D:/out.xml");
        let info = SessionInfo {
            session_file_path_name: path.as_mut_ptr(),
            nb_file: -1,
            files: core::ptr::null_mut(),
        };
        let info_ptr = &raw const info as isize;
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SAVESESSION, 0, info_ptr) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn save_session_with_positive_count_and_null_files_returns_zero() {
        // The dispatcher must reject `nb_file > 0 && files == NULL`
        // before entering the loop — `read_unaligned(files.add(i))`
        // is UB on a null pointer regardless of the unaligned
        // form. Without this guard, a plugin sending the malformed
        // pair would crash the host.
        use crate::ffi::SessionInfo;
        let mut s = MockServices::default();
        let mut path = make_wide("D:/out.xml");
        let info = SessionInfo {
            session_file_path_name: path.as_mut_ptr(),
            nb_file: 5,
            files: core::ptr::null_mut(),
        };
        let info_ptr = &raw const info as isize;
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SAVESESSION, 0, info_ptr) };
        assert_eq!(r, Some(0));
        // No `save_session_with_files` call recorded — the
        // dispatcher rejected before reaching the trait method.
        assert!(s.calls().is_empty());
    }

    #[test]
    fn save_session_with_zero_count_and_null_files_succeeds() {
        // `count == 0` makes the loop a no-op, so a null `files`
        // pointer is harmless — accept it as a degenerate "save an
        // empty session" call.
        use crate::ffi::SessionInfo;
        let mut s = MockServices::default();
        let mut path = make_wide("D:/empty.xml");
        let info = SessionInfo {
            session_file_path_name: path.as_mut_ptr(),
            nb_file: 0,
            files: core::ptr::null_mut(),
        };
        let info_ptr = &raw const info as isize;
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SAVESESSION, 0, info_ptr) };
        assert_eq!(r, Some(info_ptr));
        assert_eq!(
            s.calls(),
            vec!["save_session_with_files=D:/empty.xml files=[]"]
        );
    }

    #[test]
    fn save_session_with_count_above_cap_returns_zero() {
        // A plugin claiming `nb_file = i32::MAX` would otherwise
        // force the host into a multi-GB allocation. The cap
        // (`MAX_SESSION_FILES`) turns that into a clean rejection.
        use crate::ffi::SessionInfo;
        let mut s = MockServices::default();
        let mut path = make_wide("D:/huge.xml");
        let info = SessionInfo {
            session_file_path_name: path.as_mut_ptr(),
            nb_file: i32::MAX,
            files: core::ptr::null_mut(),
        };
        let info_ptr = &raw const info as isize;
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SAVESESSION, 0, info_ptr) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn save_session_skips_null_file_entries() {
        use crate::ffi::SessionInfo;
        let mut s = MockServices::default();
        let mut path = make_wide("D:/out.xml");
        let mut f0 = make_wide("D:/foo.txt");
        // Middle slot is NULL; the dispatcher skips it without
        // aborting iteration.
        let mut files_arr: Vec<*mut u16> = vec![f0.as_mut_ptr(), core::ptr::null_mut()];
        let info = SessionInfo {
            session_file_path_name: path.as_mut_ptr(),
            nb_file: 2,
            files: files_arr.as_mut_ptr(),
        };
        let info_ptr = &raw const info as isize;
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SAVESESSION, 0, info_ptr) };
        assert_eq!(r, Some(info_ptr));
        // Only the one real path made it into the recorded list.
        assert_eq!(
            s.calls(),
            vec!["save_session_with_files=D:/out.xml files=[D:/foo.txt]"]
        );
    }

    // --- Paths read whole ---

    /// A path of `len` UTF-16 units: `D:/` and then `x`s.
    fn long_path(len: usize) -> String {
        format!("D:/{}", "x".repeat(len - 3))
    }

    /// `len` units of `unit` and then a NUL: with `len` past
    /// `MAX_PLUGIN_PATH_UNITS`, a string longer than any path, whose NUL
    /// the whole-path reader never reaches.
    fn unterminated(len: usize, unit: u8) -> Vec<u16> {
        let mut units = vec![u16::from(unit); len];
        units.push(0);
        units
    }

    /// The messages that take a path in lparam and act on it, with the
    /// wparam each is sent with and the call each makes for `path`.
    fn path_message_calls(path: &str) -> [(u32, usize, String); 6] {
        [
            (NPPM_DOOPEN, 0, format!("open={path}")),
            (
                NPPM_SAVECURRENTFILEAS,
                1,
                format!("save_as={path} copy=true"),
            ),
            (NPPM_SAVEFILE, 0, format!("save_file[{path}=true]")),
            // Buffer 7, which `path_messages_read_a_long_path_whole`
            // opens at `path`: NPPM_RELOADFILE reloads only an open one.
            (
                NPPM_RELOADFILE,
                0,
                format!("reload_id[7]={path} alert=false"),
            ),
            (NPPM_LOADSESSION, 0, format!("load_session={path}")),
            (
                NPPM_SAVECURRENTSESSION,
                0,
                format!("save_current_session={path}"),
            ),
        ]
    }

    /// Every path message reads its path whole: one past `MAX_PATH`, and
    /// one as long as any Windows takes. Until Phase 5 each read it
    /// through a reader that stopped at `MAX_PATH_TCHARS` units and handed
    /// back what it had read, so `NPPM_SAVECURRENTFILEAS` would have
    /// written the buffer to the file the cut named.
    #[test]
    fn path_messages_read_a_long_path_whole() {
        for len in [MAX_PATH_TCHARS + 40, MAX_PLUGIN_PATH_UNITS] {
            let path = long_path(len);
            let wide = make_wide(&path);
            let mut s = MockServices {
                buffer_paths: vec![(7, PathBuf::from(&path))],
                ..Default::default()
            };
            s.view_ids[0].push(7);
            for (msg, w, call) in path_message_calls(&path) {
                let r = unsafe { dispatch_nppm(&mut s, msg, w, wide.as_ptr() as isize) };
                assert_eq!(r, Some(1), "message {msg}, {len} units");
                assert_eq!(s.calls().last(), Some(&call), "message {msg}, {len} units");
            }
            for msg in [NPPM_GETNBSESSIONFILES, NPPM_GETSESSIONFILES] {
                let mut slot = vec![0u16; MAX_PATH_TCHARS];
                let slots = [slot.as_mut_ptr()];
                let r = unsafe {
                    dispatch_nppm(&mut s, msg, slots.as_ptr() as usize, wide.as_ptr() as isize)
                };
                assert_eq!(r, Some(1), "message {msg}, {len} units");
            }
            assert_eq!(
                *s.session_reads.borrow(),
                vec![PathBuf::from(&path); 2],
                "{len} units"
            );
        }
    }

    /// A path that cannot be read whole is refused, by every path message,
    /// and nothing is acted on: one longer than any path, one holding an
    /// unpaired surrogate, the empty string, and a kernel-range pointer,
    /// which is never read. Until Phase 5 the first was cut short and
    /// acted on, the last read, and `NPPM_RELOADFILE` reloaded the current
    /// buffer for every one but the first.
    #[test]
    fn path_messages_refuse_a_path_they_cannot_read_whole() {
        let over = unterminated(MAX_PLUGIN_PATH_UNITS + 1, b'x');
        let surrogate: Vec<u16> = vec![u16::from(b'D'), 0xD800, 0];
        let empty: Vec<u16> = vec![0];
        let inputs = [
            ("too long", over.as_ptr() as isize),
            ("an unpaired surrogate", surrogate.as_ptr() as isize),
            ("empty", empty.as_ptr() as isize),
            ("a kernel-range pointer", -8),
        ];
        let mut slot = vec![0u16; MAX_PATH_TCHARS];
        let slots = [slot.as_mut_ptr()];
        for (what, lparam) in inputs {
            let mut s = MockServices::default();
            for (msg, w, _) in path_message_calls("") {
                let r = unsafe { dispatch_nppm(&mut s, msg, w, lparam) };
                assert_eq!(r, Some(0), "message {msg}, {what}");
            }
            for msg in [NPPM_GETNBSESSIONFILES, NPPM_GETSESSIONFILES] {
                let r = unsafe { dispatch_nppm(&mut s, msg, slots.as_ptr() as usize, lparam) };
                assert_eq!(r, Some(0), "message {msg}, {what}");
            }
            assert!(s.calls().is_empty(), "{what}: {:?}", s.calls());
            assert!(s.session_reads.borrow().is_empty(), "{what}");
        }
    }

    /// `NPPM_SAVESESSION` reads every path in its struct whole: a long
    /// session path and a long file path are taken whole, a file whose
    /// path is longer than any path is left out of the session rather than
    /// recorded as another file, and a session path longer than any path
    /// refuses the save.
    #[test]
    fn save_session_reads_its_paths_whole() {
        use crate::ffi::SessionInfo;
        let session = long_path(MAX_PATH_TCHARS + 40);
        let file = long_path(MAX_PATH_TCHARS + 10);
        let mut session_wide = make_wide(&session);
        let mut file_wide = make_wide(&file);
        let mut over = unterminated(MAX_PLUGIN_PATH_UNITS + 1, b'x');
        let mut files = [file_wide.as_mut_ptr(), over.as_mut_ptr()];
        let mut info = SessionInfo {
            session_file_path_name: session_wide.as_mut_ptr(),
            nb_file: 2,
            files: files.as_mut_ptr(),
        };
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SAVESESSION, 0, &raw const info as isize) };
        assert_eq!(r, Some(&raw const info as isize));
        assert_eq!(
            s.calls(),
            vec![format!("save_session_with_files={session} files=[{file}]")]
        );

        info.session_file_path_name = over.as_mut_ptr();
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SAVESESSION, 0, &raw const info as isize) };
        assert_eq!(r, Some(0));
        // A kernel-range pointer to the struct, or to its array of
        // files, is never read.
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SAVESESSION, 0, -8) };
        assert_eq!(r, Some(0));
        info.session_file_path_name = session_wide.as_mut_ptr();
        info.files = (usize::MAX - 7) as *mut *mut u16;
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SAVESESSION, 0, &raw const info as isize) };
        assert_eq!(r, Some(0));
        assert!(s.calls().is_empty(), "{:?}", s.calls());
    }

    /// The Find in Files prefill reads its directory and filters whole: a
    /// long directory or filter fills its field whole, and one that cannot
    /// be read whole, or a kernel-range pointer, leaves the field as it is
    /// rather than filling it with a cut directory or filter, without
    /// costing the other field.
    #[test]
    fn fif_launch_reads_its_prefill_whole() {
        let dir = long_path(MAX_PATH_TCHARS + 40);
        let dir_wide = make_wide(&dir);
        let filters = format!("*.rs {}", "x".repeat(MAX_PATH_TCHARS));
        let filters_wide = make_wide(&filters);
        let short = make_wide("*.rs");
        let over = unterminated(MAX_PLUGIN_PATH_UNITS + 1, b'x');
        let kernel = usize::MAX - 7; // -8 as an isize: a kernel-range pointer
        let mut s = MockServices::default();
        for (wparam, lparam, call) in [
            (
                dir_wide.as_ptr() as usize,
                filters_wide.as_ptr() as usize,
                format!("fif_launch[dir={dir},filters={filters}]"),
            ),
            (
                over.as_ptr() as usize,
                short.as_ptr() as usize,
                "fif_launch[dir=<none>,filters=*.rs]".to_string(),
            ),
            (
                kernel,
                short.as_ptr() as usize,
                "fif_launch[dir=<none>,filters=*.rs]".to_string(),
            ),
            (
                dir_wide.as_ptr() as usize,
                over.as_ptr() as usize,
                format!("fif_launch[dir={dir},filters=<none>]"),
            ),
            (
                dir_wide.as_ptr() as usize,
                kernel,
                format!("fif_launch[dir={dir},filters=<none>]"),
            ),
        ] {
            let r = unsafe {
                dispatch_nppm(&mut s, NPPM_LAUNCHFINDINFILESDLG, wparam, lparam as isize)
            };
            assert_eq!(r, Some(1));
            assert_eq!(s.calls().last(), Some(&call));
        }
    }

    /// The reader the other strings a plugin passes still go through —
    /// status-bar text, a plugin's or a panel's name — stops at
    /// `MAX_PATH_TCHARS` units and keeps what it read, as it always has;
    /// the whole-path reader reads to the NUL and refuses a string with
    /// none within `MAX_PLUGIN_PATH_UNITS + 1` units.
    #[test]
    fn the_two_readers_keep_their_bounds() {
        let long = unterminated(MAX_PATH_TCHARS + 40, b'x');
        let cut = unsafe { wide_ptr_to_string(long.as_ptr()) };
        assert_eq!(cut, "x".repeat(MAX_PATH_TCHARS));
        let whole = unsafe { decode_whole_wide_ptr(long.as_ptr()) };
        assert_eq!(whole, Some("x".repeat(MAX_PATH_TCHARS + 40)));
        let longest = unterminated(MAX_PLUGIN_PATH_UNITS, b'x');
        let whole = unsafe { decode_whole_wide_ptr(longest.as_ptr()) };
        assert_eq!(whole.map(|s| s.len()), Some(MAX_PLUGIN_PATH_UNITS));
        let over = unterminated(MAX_PLUGIN_PATH_UNITS + 1, b'x');
        assert_eq!(unsafe { decode_whole_wide_ptr(over.as_ptr()) }, None);
        assert_eq!(unsafe { decode_whole_wide_ptr(core::ptr::null()) }, None);
    }

    // --- Code++ extension messages: CODEPPM_SETCLIPBOARD / EXPORTSAVEDIALOG ---
    use crate::codepp_ext::{CLIP_FORMAT_HTML, CLIP_FORMAT_PLAIN, EXPORT_KIND_HTML};

    #[test]
    fn set_clipboard_dispatches_each_nonempty_format() {
        use crate::codepp_ext::{ClipEntry, ClipboardSetRequest};
        let mut s = MockServices::default();
        let plain = b"hello".to_vec();
        let html = b"<b>hi</b>".to_vec();
        let entries = [
            ClipEntry {
                format: CLIP_FORMAT_PLAIN,
                data: plain.as_ptr(),
                data_len: plain.len(),
            },
            ClipEntry {
                format: CLIP_FORMAT_HTML,
                data: html.as_ptr(),
                data_len: html.len(),
            },
        ];
        let req = ClipboardSetRequest {
            count: entries.len(),
            entries: entries.as_ptr(),
        };
        let r = unsafe { dispatch_nppm(&mut s, CODEPPM_SETCLIPBOARD, 0, &raw const req as isize) };
        assert_eq!(r, Some(1));
        assert_eq!(
            s.calls(),
            vec![format!(
                "set_clipboard([{CLIP_FORMAT_PLAIN}:5,{CLIP_FORMAT_HTML}:9])"
            )]
        );
    }

    #[test]
    fn set_clipboard_null_lparam_returns_zero() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, CODEPPM_SETCLIPBOARD, 0, 0) };
        assert_eq!(r, Some(0));
        assert!(s.calls().is_empty());
    }

    #[test]
    fn set_clipboard_all_empty_entries_reject_without_calling() {
        use crate::codepp_ext::{ClipEntry, ClipboardSetRequest};
        let mut s = MockServices::default();
        // Single entry with null data → nothing survives → reject, no call.
        let entries = [ClipEntry {
            format: CLIP_FORMAT_PLAIN,
            data: core::ptr::null(),
            data_len: 0,
        }];
        let req = ClipboardSetRequest {
            count: entries.len(),
            entries: entries.as_ptr(),
        };
        let r = unsafe { dispatch_nppm(&mut s, CODEPPM_SETCLIPBOARD, 0, &raw const req as isize) };
        assert_eq!(r, Some(0));
        assert!(s.calls().is_empty());
    }

    #[test]
    fn set_clipboard_rejects_unreasonable_count() {
        use crate::codepp_ext::ClipboardSetRequest;
        let mut s = MockServices::default();
        let req = ClipboardSetRequest {
            count: MAX_CLIP_ENTRIES + 1,
            entries: core::ptr::null(),
        };
        let r = unsafe { dispatch_nppm(&mut s, CODEPPM_SETCLIPBOARD, 0, &raw const req as isize) };
        assert_eq!(r, Some(0));
        assert!(s.calls().is_empty());
    }

    #[test]
    fn export_save_dialog_queues_bytes_and_metadata() {
        use crate::codepp_ext::ExportSaveRequest;
        let mut s = MockServices::default();
        let data = b"<html/>".to_vec();
        let name = make_wide("report.html");
        let req = ExportSaveRequest {
            data: data.as_ptr(),
            data_len: data.len(),
            suggested_name: name.as_ptr(),
            kind: EXPORT_KIND_HTML,
        };
        let r =
            unsafe { dispatch_nppm(&mut s, CODEPPM_EXPORTSAVEDIALOG, 0, &raw const req as isize) };
        assert_eq!(r, Some(1));
        assert_eq!(
            s.calls(),
            vec![format!(
                "queue_export_save(len=7, name=\"report.html\", kind={EXPORT_KIND_HTML})"
            )]
        );
    }

    #[test]
    fn export_save_dialog_null_data_returns_zero() {
        use crate::codepp_ext::ExportSaveRequest;
        let mut s = MockServices::default();
        let req = ExportSaveRequest {
            data: core::ptr::null(),
            data_len: 0,
            suggested_name: core::ptr::null(),
            kind: EXPORT_KIND_HTML,
        };
        let r =
            unsafe { dispatch_nppm(&mut s, CODEPPM_EXPORTSAVEDIALOG, 0, &raw const req as isize) };
        assert_eq!(r, Some(0));
        assert!(s.calls().is_empty());
    }

    // --- Chrome toggles: HIDETOOLBAR / HIDEMENU / HIDESTATUSBAR ---

    #[test]
    fn is_toolbar_hidden_reports_state() {
        let mut s = MockServices::default();
        // Default visible.
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_ISTOOLBARHIDDEN, 0, 0) },
            Some(0)
        );
        s.toolbar_hidden = true;
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_ISTOOLBARHIDDEN, 0, 0) },
            Some(1)
        );
    }

    #[test]
    fn hide_toolbar_returns_previous_and_flips() {
        let mut s = MockServices::default();
        // First hide: previous was visible (0). Same return-value
        // contract as `NPPM_HIDETABBAR` — the *previous* state.
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_HIDETOOLBAR, 0, 1) },
            Some(0)
        );
        assert!(s.toolbar_hidden);
        // Second hide: previous was hidden (1) — confirms the
        // contract reports prior state, not the new state.
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_HIDETOOLBAR, 0, 1) },
            Some(1)
        );
        // Show: prior was hidden (1), flips to visible.
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_HIDETOOLBAR, 0, 0) },
            Some(1)
        );
        assert!(!s.toolbar_hidden);
    }

    #[test]
    fn is_menu_hidden_reports_state() {
        let mut s = MockServices::default();
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_ISMENUHIDDEN, 0, 0) },
            Some(0)
        );
        s.menu_hidden = true;
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_ISMENUHIDDEN, 0, 0) },
            Some(1)
        );
    }

    #[test]
    fn hide_menu_returns_previous_and_flips() {
        let mut s = MockServices::default();
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_HIDEMENU, 0, 1) },
            Some(0)
        );
        assert!(s.menu_hidden);
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_HIDEMENU, 0, 0) },
            Some(1)
        );
        assert!(!s.menu_hidden);
    }

    #[test]
    fn is_statusbar_hidden_reports_state() {
        let mut s = MockServices::default();
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_ISSTATUSBARHIDDEN, 0, 0) },
            Some(0)
        );
        s.statusbar_hidden = true;
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_ISSTATUSBARHIDDEN, 0, 0) },
            Some(1)
        );
    }

    #[test]
    fn hide_statusbar_returns_previous_and_flips() {
        let mut s = MockServices::default();
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_HIDESTATUSBAR, 0, 1) },
            Some(0)
        );
        assert!(s.statusbar_hidden);
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_HIDESTATUSBAR, 0, 0) },
            Some(1)
        );
        assert!(!s.statusbar_hidden);
    }

    // --- ACTIVATEDOC: real per-index activation ---

    #[test]
    fn activate_doc_routes_view_and_pos_to_services() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ACTIVATEDOC, 0, 3) };
        assert_eq!(r, Some(1));
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ACTIVATEDOC, 1, 4) };
        assert_eq!(r, Some(1));
        assert_eq!(s.calls(), vec!["activate[0,3]", "activate[1,4]"]);
    }

    #[test]
    fn activate_doc_takes_any_other_view_as_the_view_in_front() {
        // Notepad++ resolves a wParam that is neither `MAIN_VIEW` nor
        // `SUB_VIEW`, the whole wParam compared, to the view in front
        // (read from its source; measured against 8.9.8.1 with view 7).
        // Until Phase 5 Code++ refused it.
        let mut s = MockServices {
            view_in_front: 1,
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ACTIVATEDOC, 7, 0) };
        assert_eq!(r, Some(1));
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ACTIVATEDOC, usize::MAX, 2) };
        assert_eq!(r, Some(1));
        let mut expected = vec!["activate[1,0]", "activate[1,2]"];
        if let Ok(high) = usize::try_from(1u64 << 32) {
            let r = unsafe { dispatch_nppm(&mut s, NPPM_ACTIVATEDOC, high, 5) };
            assert_eq!(r, Some(1));
            expected.push("activate[1,5]");
        }
        assert_eq!(s.calls(), expected);
    }

    #[test]
    fn activate_doc_answers_true_when_nothing_is_activated() {
        // Notepad++ 8.9.8.1 answers TRUE for a position past the last tab
        // (measured), as for every other request. Until Phase 5 Code++
        // answered FALSE.
        let mut s = MockServices {
            activate_fails: true,
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ACTIVATEDOC, 0, 99) };
        assert_eq!(r, Some(1));
        assert_eq!(s.calls(), vec!["activate[0,99]"]);
    }

    // --- Long-tail accessors ---

    #[test]
    fn alloc_supported_passes_through() {
        // Default mock has alloc_supported=false → relayed as 0.
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ALLOCATESUPPORTED, 0, 0) };
        assert_eq!(r, Some(0));

        // Plugins that gate on `if (NPPM_ALLOCATESUPPORTED)` see
        // the right TRUE answer once the host opts in.
        s.alloc_supported = true;
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ALLOCATESUPPORTED, 0, 0) };
        assert_eq!(r, Some(1));
    }

    #[test]
    fn allocate_cmd_id_writes_start_and_returns_one() {
        let mut s = MockServices {
            next_alloc_cmd_id: 61_000,
            alloc_cmd_id_limit: 65_500,
            ..Default::default()
        };
        let mut start: i32 = -1;
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_ALLOCATECMDID,
                4, // request 4 ids
                &raw mut start as isize,
            )
        };
        assert_eq!(r, Some(1));
        assert_eq!(start, 61_000);
        // Mock counter advanced by the requested count.
        assert_eq!(s.next_alloc_cmd_id, 61_004);
    }

    #[test]
    fn allocate_cmd_id_consecutive_calls_advance_counter() {
        // Two back-to-back allocations must hand out
        // non-overlapping ranges so two plugins don't collide on
        // the same id.
        let mut s = MockServices {
            next_alloc_cmd_id: 61_000,
            alloc_cmd_id_limit: 65_500,
            ..Default::default()
        };
        let mut a: i32 = -1;
        let mut b: i32 = -1;
        unsafe {
            dispatch_nppm(&mut s, NPPM_ALLOCATECMDID, 3, &raw mut a as isize);
            dispatch_nppm(&mut s, NPPM_ALLOCATECMDID, 5, &raw mut b as isize);
        }
        assert_eq!(a, 61_000);
        assert_eq!(b, 61_003);
        assert_eq!(s.next_alloc_cmd_id, 61_008);
    }

    #[test]
    fn allocate_cmd_id_pool_exhausted_returns_zero() {
        // Pool one short of fitting the request — the host
        // returns 0 without advancing the counter.
        let mut s = MockServices {
            next_alloc_cmd_id: 65_499,
            alloc_cmd_id_limit: 65_500,
            ..Default::default()
        };
        let mut start: i32 = -1;
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ALLOCATECMDID, 2, &raw mut start as isize) };
        assert_eq!(r, Some(0));
        assert_eq!(start, -1, "out-pointer must not be touched on failure");
        assert_eq!(s.next_alloc_cmd_id, 65_499, "counter unchanged on failure");
    }

    #[test]
    fn allocate_cmd_id_zero_count_returns_zero() {
        let mut s = MockServices {
            next_alloc_cmd_id: 61_000,
            alloc_cmd_id_limit: 65_500,
            ..Default::default()
        };
        let mut start: i32 = -1;
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ALLOCATECMDID, 0, &raw mut start as isize) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn allocate_cmd_id_null_lparam_returns_zero() {
        let mut s = MockServices {
            next_alloc_cmd_id: 61_000,
            alloc_cmd_id_limit: 65_500,
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ALLOCATECMDID, 4, 0) };
        assert_eq!(r, Some(0));
        // Counter must not advance — the dispatcher rejects
        // before reaching the trait method.
        assert_eq!(s.next_alloc_cmd_id, 61_000);
    }

    #[test]
    fn allocate_cmd_id_negative_lparam_returns_zero() {
        // A negative `lparam` casts to a high-address kernel-mode
        // pointer on Win64. `write_unaligned` through that
        // address would crash the host. The dispatcher's
        // `lparam <= 0` guard rejects up front.
        let mut s = MockServices {
            next_alloc_cmd_id: 61_000,
            alloc_cmd_id_limit: 65_500,
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ALLOCATECMDID, 4, -1isize) };
        assert_eq!(r, Some(0));
        assert_eq!(s.next_alloc_cmd_id, 61_000);
    }

    #[test]
    fn allocate_marker_negative_lparam_returns_zero() {
        // Same kernel-mode-pointer guard as the cmd-id peer.
        let mut s = MockServices {
            next_alloc_marker: 25,
            next_alloc_indicator: 9,
            alloc_marker_limit: 32,
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ALLOCATEMARKER, 1, -1isize) };
        assert_eq!(r, Some(0));
        assert_eq!(s.next_alloc_marker, 25);
    }

    // --- NPPM_GETNBUSERLANG / TRIGGERTABBARCONTEXTMENU / GETSHORTCUTBYCMDID ---

    #[test]
    fn user_lang_count_passes_through() {
        let mut s = MockServices::default();
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_GETNBUSERLANG, 0, 0) },
            Some(0)
        );
        s.user_lang_count = 7;
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_GETNBUSERLANG, 0, 0) },
            Some(7)
        );
    }

    #[test]
    fn user_lang_count_names_the_command_the_rows_count_from() {
        // Notepad++ writes IDM_LANG_USER through a non-NULL lParam, the
        // base NPPM_MENUCOMMAND's UDL commands count from.
        let mut s = MockServices {
            user_lang_count: 3,
            ..Default::default()
        };
        let mut base: i32 = 0;
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETNBUSERLANG, 0, &raw mut base as isize) };
        assert_eq!(r, Some(3));
        assert_eq!(base, IDM_LANG_USER);
    }

    #[test]
    fn trigger_tab_context_menu_routes_args() {
        let mut s = MockServices::default();
        // Default mock returns false (menu didn't open) — the
        // honest "Code++ doesn't have a tab context menu yet"
        // answer.
        let r = unsafe { dispatch_nppm(&mut s, NPPM_TRIGGERTABBARCONTEXTMENU, 0, 5) };
        assert_eq!(r, Some(0));
        assert_eq!(s.calls(), vec!["trigger_tab_context_menu(0,5)"]);

        // When the host *does* open a menu (future Phase 4
        // polish), the dispatcher relays the TRUE return.
        s.tab_context_menu_opens = true;
        let r = unsafe { dispatch_nppm(&mut s, NPPM_TRIGGERTABBARCONTEXTMENU, 1, -1) };
        assert_eq!(r, Some(1));
    }

    #[test]
    fn get_shortcut_by_cmd_id_writes_struct_on_hit() {
        use crate::ffi::ShortcutKey;
        let mut s = MockServices {
            shortcuts: vec![
                (
                    51_003,
                    ShortcutKey {
                        is_ctrl: 1,
                        is_alt: 0,
                        is_shift: 0,
                        key: b'N',
                    },
                ),
                (
                    51_005,
                    ShortcutKey {
                        is_ctrl: 1,
                        is_alt: 0,
                        is_shift: 1,
                        key: b'S',
                    },
                ),
            ],
            ..Default::default()
        };
        let mut out = ShortcutKey {
            is_ctrl: 0xFF,
            is_alt: 0xFF,
            is_shift: 0xFF,
            key: 0xFF,
        };
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_GETSHORTCUTBYCMDID,
                51_003,
                &raw mut out as isize,
            )
        };
        assert_eq!(r, Some(1));
        assert_eq!(out.is_ctrl, 1);
        assert_eq!(out.is_alt, 0);
        assert_eq!(out.is_shift, 0);
        assert_eq!(out.key, b'N');
    }

    #[test]
    fn get_shortcut_by_cmd_id_unknown_returns_zero_without_writing() {
        use crate::ffi::ShortcutKey;
        let mut s = MockServices::default();
        // Sentinel out-buffer so we can verify it's untouched.
        let mut out = ShortcutKey {
            is_ctrl: 0xAA,
            is_alt: 0xAA,
            is_shift: 0xAA,
            key: 0xAA,
        };
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_GETSHORTCUTBYCMDID,
                51_999, // a plugin command id with no binding
                &raw mut out as isize,
            )
        };
        assert_eq!(r, Some(0));
        // Out-buffer must not be partially overwritten on miss.
        assert_eq!(out.is_ctrl, 0xAA);
        assert_eq!(out.is_alt, 0xAA);
        assert_eq!(out.is_shift, 0xAA);
        assert_eq!(out.key, 0xAA);
    }

    /// A mock with a binding for 51 003, so a dispatcher without the
    /// pointer guard would write through the pointer, and a test of the
    /// guard is not passed by a missing binding.
    fn services_with_one_shortcut() -> MockServices {
        let key = crate::ffi::ShortcutKey {
            is_ctrl: 1,
            is_alt: 0,
            is_shift: 0,
            key: b'N',
        };
        MockServices {
            shortcuts: vec![(51_003, key)],
            ..Default::default()
        }
    }

    #[test]
    fn get_shortcut_by_cmd_id_negative_lparam_returns_zero() {
        // Same kernel-mode-pointer guard the allocator pair and
        // MSGTOPLUGIN already use.
        let mut s = services_with_one_shortcut();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETSHORTCUTBYCMDID, 51_003, -1isize) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn get_shortcut_by_cmd_id_null_lparam_returns_zero() {
        let mut s = services_with_one_shortcut();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETSHORTCUTBYCMDID, 51_003, 0) };
        assert_eq!(r, Some(0));
    }

    // --- NPPM_REMOVESHORTCUTBYCMDID ---

    #[test]
    fn remove_shortcut_by_cmd_id_drops_existing_binding() {
        use crate::ffi::ShortcutKey;
        let mut s = MockServices {
            shortcuts: vec![
                (
                    51_003,
                    ShortcutKey {
                        is_ctrl: 1,
                        is_alt: 0,
                        is_shift: 0,
                        key: b'N',
                    },
                ),
                (
                    51_004,
                    ShortcutKey {
                        is_ctrl: 1,
                        is_alt: 0,
                        is_shift: 0,
                        key: b'O',
                    },
                ),
            ],
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_REMOVESHORTCUTBYCMDID, 51_003, 0) };
        assert_eq!(r, Some(1));
        // The other binding stays intact — REMOVE only filters
        // out the matching cmd id.
        assert_eq!(s.shortcuts.len(), 1);
        assert_eq!(s.shortcuts[0].0, 51_004);
    }

    #[test]
    fn remove_shortcut_by_cmd_id_unknown_returns_zero_and_leaves_table_intact() {
        use crate::ffi::ShortcutKey;
        let mut s = MockServices {
            shortcuts: vec![(
                51_003,
                ShortcutKey {
                    is_ctrl: 1,
                    is_alt: 0,
                    is_shift: 0,
                    key: b'N',
                },
            )],
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_REMOVESHORTCUTBYCMDID, 51_999, 0) };
        assert_eq!(r, Some(0));
        // The existing binding is untouched on a no-match
        // request.
        assert_eq!(s.shortcuts.len(), 1);
    }

    /// The shortcut and toolbar messages refuse an id that is not a
    /// plugin command before the host is asked, as Notepad++'s shortcut
    /// messages do: the mock has a binding for every id tried, and
    /// would add any button, so only the dispatcher can refuse. An id
    /// below the plugin ranges is one of Code++'s own commands, and one
    /// past 65 535 names one by its low 16 bits on Win32.
    #[test]
    fn shortcut_and_toolbar_messages_refuse_ids_that_are_not_plugin_commands() {
        use crate::ffi::{ShortcutKey, ToolbarIcons};
        use crate::host::{PLUGIN_ALLOC_CMD_LIMIT, PLUGIN_CMD_ID_BASE, PLUGIN_CMD_ID_LIMIT};
        use crate::idm::{IDM_EDIT_AUTOCOMPLETE, IDM_FILE_NEW};
        let key = ShortcutKey {
            is_ctrl: 1,
            is_alt: 0,
            is_shift: 0,
            key: b'N',
        };
        let refused = [
            1003,
            65_536 + 1003,
            IDM_FILE_NEW,
            IDM_EDIT_AUTOCOMPLETE,
            PLUGIN_CMD_ID_BASE - 1,
            PLUGIN_CMD_ID_LIMIT,
            PLUGIN_ALLOC_CMD_LIMIT,
            -1,
        ];
        let mut s = MockServices {
            shortcuts: refused.iter().map(|&id| (id, key)).collect(),
            toolbar_icon_succeeds: true,
            ..Default::default()
        };
        let mut icon = 0u8;
        let icons = ToolbarIcons {
            h_toolbar_bmp: std::ptr::null_mut(),
            h_toolbar_icon: (&raw mut icon).cast(),
        };
        for id in refused {
            // `-1` as a `WPARAM`, as a plugin would pass it.
            let wparam = id as isize as usize;
            let mut out = ShortcutKey {
                is_ctrl: 0xAA,
                is_alt: 0xAA,
                is_shift: 0xAA,
                key: 0xAA,
            };
            let got = unsafe {
                dispatch_nppm(
                    &mut s,
                    NPPM_GETSHORTCUTBYCMDID,
                    wparam,
                    &raw mut out as isize,
                )
            };
            assert_eq!(got, Some(0), "{id}");
            assert_eq!(out.key, 0xAA, "{id}: a shortcut was written");
            let removed = unsafe { dispatch_nppm(&mut s, NPPM_REMOVESHORTCUTBYCMDID, wparam, 0) };
            assert_eq!(removed, Some(0), "{id}");
            let added = unsafe {
                dispatch_nppm(
                    &mut s,
                    NPPM_ADDTOOLBARICON,
                    wparam,
                    &raw const icons as isize,
                )
            };
            assert_eq!(added, Some(0), "{id}");
        }
        assert_eq!(s.shortcuts.len(), refused.len(), "a binding was removed");
        assert!(s.calls().is_empty(), "the host was asked: {:?}", s.calls());
    }

    // --- NPPM_MODELESSDIALOG ---

    #[test]
    fn modeless_dialog_add_registers_hwnd() {
        let mut s = MockServices::default();
        let dummy_hwnd: usize = 0xDEAD_BEEF;
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_MODELESSDIALOG,
                MODELESSDIALOGADD,
                dummy_hwnd as isize,
            )
        };
        // Returns lparam (the HWND) on success — same "echo
        // back" idiom N++ uses for chainable calls.
        assert_eq!(r, Some(dummy_hwnd as isize));
        assert_eq!(s.modeless_dialogs, vec![dummy_hwnd]);
    }

    #[test]
    fn modeless_dialog_remove_unregisters_hwnd() {
        let mut s = MockServices {
            modeless_dialogs: vec![0xCAFE, 0xBEEF],
            ..Default::default()
        };
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_MODELESSDIALOG,
                MODELESSDIALOGREMOVE,
                0xCAFE_isize,
            )
        };
        assert_eq!(r, Some(0xCAFE_isize));
        assert_eq!(s.modeless_dialogs, vec![0xBEEF]);
    }

    #[test]
    fn modeless_dialog_unknown_selector_returns_zero() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_MODELESSDIALOG, 99, 0xDEAD_BEEF_isize) };
        assert_eq!(r, Some(0));
        assert!(s.modeless_dialogs.is_empty());
    }

    #[test]
    fn modeless_dialog_null_lparam_returns_zero() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_MODELESSDIALOG, MODELESSDIALOGADD, 0) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn modeless_dialog_negative_lparam_returns_zero() {
        // Same kernel-mode-pointer guard the allocator pair
        // and shortcut messages use.
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_MODELESSDIALOG, MODELESSDIALOGADD, -1isize) };
        assert_eq!(r, Some(0));
    }

    // --- NPPM_ADDTOOLBARICON ---

    #[test]
    fn add_toolbar_icon_routes_cmd_and_icon_when_both_present() {
        use crate::ffi::ToolbarIcons;
        let mut s = MockServices {
            toolbar_icon_succeeds: true,
            ..Default::default()
        };
        let icons = ToolbarIcons {
            h_toolbar_bmp: core::ptr::null_mut(),
            h_toolbar_icon: 0xCAFE_BABE_usize as *mut core::ffi::c_void,
        };
        let icons_ptr = &raw const icons as isize;
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ADDTOOLBARICON, 61_001, icons_ptr) };
        assert_eq!(r, Some(1));
        assert_eq!(s.toolbar_icons, vec![(61_001, 0xCAFE_BABE_usize, 0)]);
    }

    #[test]
    fn add_toolbar_icon_null_icon_returns_zero() {
        // Plugin supplied only the legacy `h_toolbar_bmp`. Code++
        // ignores the legacy field; the dispatcher rejects
        // before calling the trait so the toolbar never sees a
        // null HICON.
        use crate::ffi::ToolbarIcons;
        let mut s = MockServices {
            toolbar_icon_succeeds: true,
            ..Default::default()
        };
        let icons = ToolbarIcons {
            h_toolbar_bmp: 0xDEAD_BEEF_usize as *mut core::ffi::c_void,
            h_toolbar_icon: core::ptr::null_mut(),
        };
        let icons_ptr = &raw const icons as isize;
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ADDTOOLBARICON, 61_001, icons_ptr) };
        assert_eq!(r, Some(0));
        // Mock should not have been called — the dispatcher
        // short-circuited on the null-icon check.
        assert!(s.toolbar_icons.is_empty());
    }

    #[test]
    fn add_toolbar_icon_relays_failure_from_host() {
        // The host can fail (ImageList_ReplaceIcon → -1, or
        // TB_ADDBUTTONS rejection). Mock returns false →
        // dispatcher returns 0.
        use crate::ffi::ToolbarIcons;
        let mut s = MockServices {
            toolbar_icon_succeeds: false,
            ..Default::default()
        };
        let icons = ToolbarIcons {
            h_toolbar_bmp: core::ptr::null_mut(),
            h_toolbar_icon: 0xBEEF_usize as *mut core::ffi::c_void,
        };
        let icons_ptr = &raw const icons as isize;
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ADDTOOLBARICON, 61_002, icons_ptr) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn add_toolbar_icon_null_lparam_returns_zero() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ADDTOOLBARICON, 61_001, 0) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn add_toolbar_icon_negative_lparam_returns_zero() {
        // Same kernel-mode-pointer guard as MODELESSDIALOG /
        // allocators / shortcut messages.
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ADDTOOLBARICON, 61_001, -1isize) };
        assert_eq!(r, Some(0));
    }

    // --- NPPM_ADDTOOLBARICON_FORDARKMODE ---

    fn dark_icons(light: usize, dark: usize) -> crate::ffi::ToolbarIconsWithDarkMode {
        crate::ffi::ToolbarIconsWithDarkMode {
            h_toolbar_bmp: 0xB0B0_usize as *mut core::ffi::c_void,
            h_toolbar_icon: light as *mut core::ffi::c_void,
            h_toolbar_icon_dark_mode: dark as *mut core::ffi::c_void,
        }
    }

    #[test]
    fn add_toolbar_icon_for_dark_mode_hands_over_both_images() {
        let mut s = MockServices {
            toolbar_icon_succeeds: true,
            ..Default::default()
        };
        let icons = dark_icons(0xCAFE, 0xD00D);
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_ADDTOOLBARICON_FORDARKMODE,
                61_001,
                &raw const icons as isize,
            )
        };
        assert_eq!(r, Some(1));
        assert_eq!(s.toolbar_icons, vec![(61_001, 0xCAFE, 0xD00D)]);
    }

    #[test]
    fn add_toolbar_icon_for_dark_mode_takes_a_null_dark_image() {
        let mut s = MockServices {
            toolbar_icon_succeeds: true,
            ..Default::default()
        };
        let icons = dark_icons(0xCAFE, 0);
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_ADDTOOLBARICON_FORDARKMODE,
                61_001,
                &raw const icons as isize,
            )
        };
        assert_eq!(r, Some(1));
        assert_eq!(s.toolbar_icons, vec![(61_001, 0xCAFE, 0)]);
    }

    #[test]
    fn add_toolbar_icon_for_dark_mode_refuses_what_add_toolbar_icon_refuses() {
        let mut s = MockServices {
            toolbar_icon_succeeds: true,
            ..Default::default()
        };
        // No light image.
        let icons = dark_icons(0, 0xD00D);
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_ADDTOOLBARICON_FORDARKMODE,
                61_001,
                &raw const icons as isize,
            )
        };
        assert_eq!(r, Some(0));
        // NULL and kernel-range lparam.
        for lparam in [0, -1isize] {
            let r =
                unsafe { dispatch_nppm(&mut s, NPPM_ADDTOOLBARICON_FORDARKMODE, 61_001, lparam) };
            assert_eq!(r, Some(0));
        }
        // A command id that is not a plugin's.
        let icons = dark_icons(0xCAFE, 0xD00D);
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_ADDTOOLBARICON_FORDARKMODE,
                1000,
                &raw const icons as isize,
            )
        };
        assert_eq!(r, Some(0));
        assert!(
            s.toolbar_icons.is_empty(),
            "the host was asked: {:?}",
            s.toolbar_icons
        );
        // The host's refusal is passed on.
        s.toolbar_icon_succeeds = false;
        let icons = dark_icons(0xCAFE, 0xD00D);
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_ADDTOOLBARICON_FORDARKMODE,
                61_001,
                &raw const icons as isize,
            )
        };
        assert_eq!(r, Some(0));
    }

    // --- NPPM_CREATESCINTILLAHANDLE ---

    #[test]
    fn create_scintilla_handle_returns_host_hwnd_on_success() {
        // Plugin sends a non-null parent HWND; host returns a
        // freshly created Scintilla HWND. Dispatcher echoes the
        // host's HWND back as `isize`.
        let mut s = MockServices {
            plugin_scintilla_return: 0xDEAD_BEEF_usize,
            ..Default::default()
        };
        let parent = 0x1234_5678_isize;
        let r = unsafe { dispatch_nppm(&mut s, NPPM_CREATESCINTILLAHANDLE, 0, parent) };
        assert_eq!(r, Some(0xDEAD_BEEF_isize));
        assert_eq!(s.plugin_scintilla_parents, vec![0x1234_5678_usize]);
    }

    #[test]
    fn create_scintilla_handle_relays_host_failure_as_zero() {
        // Host failure (CreateWindowExW returned NULL) ->
        // mock's default `plugin_scintilla_return = 0` ->
        // dispatcher returns 0. Trait was still called.
        let mut s = MockServices::default();
        let parent = 0xCAFE_isize;
        let r = unsafe { dispatch_nppm(&mut s, NPPM_CREATESCINTILLAHANDLE, 0, parent) };
        assert_eq!(r, Some(0));
        assert_eq!(s.plugin_scintilla_parents, vec![0xCAFE_usize]);
    }

    #[test]
    fn create_scintilla_handle_null_lparam_asks_the_host_for_its_own_window() {
        // A NULL parent is the host's own window, as in Notepad++
        // (measured against 8.9.8.1: a hidden child of its main
        // window). The dispatcher hands the null on, the host says
        // which window that is, and its answer comes back, whatever
        // wparam holds. Until Phase 5 this answered 0 unasked.
        for wparam in [0usize, 7] {
            let mut s = MockServices {
                plugin_scintilla_return: 0xDEAD_BEEF_usize,
                ..Default::default()
            };
            let r = unsafe { dispatch_nppm(&mut s, NPPM_CREATESCINTILLAHANDLE, wparam, 0) };
            assert_eq!(r, Some(0xDEAD_BEEF_isize));
            assert_eq!(s.plugin_scintilla_parents, vec![0usize]);
        }
        // And a host that makes none for it is relayed as 0.
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_CREATESCINTILLAHANDLE, 0, 0) };
        assert_eq!(r, Some(0));
        assert_eq!(s.plugin_scintilla_parents, vec![0usize]);
    }

    #[test]
    fn create_scintilla_handle_negative_lparam_returns_zero() {
        // Same kernel-mode-pointer guard as MODELESSDIALOG /
        // ADDTOOLBARICON / allocators / shortcut messages. A
        // negative `lparam` on Win64 is a kernel-mode pointer;
        // we never let it reach the host.
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_CREATESCINTILLAHANDLE, 0, -1isize) };
        assert_eq!(r, Some(0));
        assert!(s.plugin_scintilla_parents.is_empty());
    }

    // --- NPPM_DMM* (docking-manager) --------------------------

    fn build_tb_data(
        h_client: usize,
        name: &[u16],
        module: &[u16],
        u_mask: u32,
    ) -> crate::ffi::TbData {
        crate::ffi::TbData {
            h_client: h_client as crate::ffi::Hwnd,
            psz_name: name.as_ptr(),
            dlg_id: 0,
            u_mask,
            h_icon_tab: core::ptr::null_mut(),
            psz_add_info: core::ptr::null(),
            rc_float: crate::ffi::TbRect::default(),
            i_prev_cont: 0,
            psz_module_name: module.as_ptr(),
        }
    }

    #[test]
    fn dmm_register_records_h_client_and_name() {
        let mut s = MockServices {
            dock_register_succeeds: true,
            ..Default::default()
        };
        let name = make_wide("Console");
        let module = make_wide("NppExec");
        let td = build_tb_data(0xCAFE_F00D, &name, &module, crate::ffi::DWS_DF_FLOATING);
        let td_ptr = &raw const td as isize;
        let r = unsafe { dispatch_nppm(&mut s, NPPM_DMMREGASDCKDLG, 0, td_ptr) };
        assert_eq!(r, Some(1));
        assert_eq!(s.dock_dialogs.len(), 1);
        assert_eq!(s.dock_dialogs[0].0, 0xCAFE_F00D);
        assert_eq!(s.dock_dialogs[0].1, "Console");
        assert_eq!(s.dock_dialogs[0].2, "NppExec");
        assert!(!s.dock_dialogs[0].3); // not visible until SHOW
    }

    /// A registration carries the plugin marked when it arrived — what
    /// the panel's startup command is signed on — and none when it
    /// arrived with no mark set.
    #[test]
    fn dmm_register_carries_the_calling_plugin() {
        let mut s = MockServices {
            dock_register_succeeds: true,
            ..Default::default()
        };
        let name = make_wide("Console");
        let module = make_wide("NppExec");
        let inside = build_tb_data(0xA1, &name, &module, 0);
        let outside = build_tb_data(0xA2, &name, &module, 0);
        {
            let _calling = crate::CallingPlugin::enter(9);
            let r = unsafe {
                dispatch_nppm(&mut s, NPPM_DMMREGASDCKDLG, 0, &raw const inside as isize)
            };
            assert_eq!(r, Some(1));
        }
        let r =
            unsafe { dispatch_nppm(&mut s, NPPM_DMMREGASDCKDLG, 0, &raw const outside as isize) };
        assert_eq!(r, Some(1));
        assert_eq!(s.dock_callers, vec![Some(9), None]);
    }

    #[test]
    fn dmm_register_null_h_client_returns_zero() {
        let mut s = MockServices {
            dock_register_succeeds: true,
            ..Default::default()
        };
        let name = make_wide("Console");
        let module = make_wide("NppExec");
        let td = build_tb_data(0, &name, &module, 0);
        let td_ptr = &raw const td as isize;
        let r = unsafe { dispatch_nppm(&mut s, NPPM_DMMREGASDCKDLG, 0, td_ptr) };
        assert_eq!(r, Some(0));
        assert!(s.dock_dialogs.is_empty());
    }

    #[test]
    fn dmm_register_null_lparam_returns_zero() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_DMMREGASDCKDLG, 0, 0) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn dmm_register_negative_lparam_returns_zero() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_DMMREGASDCKDLG, 0, -1isize) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn dmm_register_relays_host_failure() {
        // Mock simulates a frame-creation failure; dispatcher
        // returns 0.
        let mut s = MockServices {
            dock_register_succeeds: false,
            ..Default::default()
        };
        let name = make_wide("Console");
        let module = make_wide("NppExec");
        let td = build_tb_data(0xBEEF, &name, &module, 0);
        let td_ptr = &raw const td as isize;
        let r = unsafe { dispatch_nppm(&mut s, NPPM_DMMREGASDCKDLG, 0, td_ptr) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn dmm_show_then_hide_flips_visibility() {
        let mut s = MockServices {
            dock_register_succeeds: true,
            dock_dialogs: vec![(0xCAFE, "Console".into(), "NppExec".into(), false)],
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_DMMSHOW, 0, 0xCAFE_isize) };
        assert_eq!(r, Some(1));
        assert!(s.dock_dialogs[0].3);
        let r = unsafe { dispatch_nppm(&mut s, NPPM_DMMHIDE, 0, 0xCAFE_isize) };
        assert_eq!(r, Some(1));
        assert!(!s.dock_dialogs[0].3);
    }

    /// The three messages that take a panel's `h_client` answer 1
    /// whatever it is, as Notepad++ does (measured in 8.9.8.1), and
    /// change nothing for a handle no panel is registered for. The
    /// backend is still asked about any handle that could be one.
    #[test]
    fn dmm_show_hide_and_update_answer_one_for_a_handle_nobody_registered() {
        for (message, call) in [
            (NPPM_DMMSHOW, "show_dock_dialog(h=0xdead)"),
            (NPPM_DMMHIDE, "hide_dock_dialog(h=0xdead)"),
            (NPPM_DMMUPDATEDISPINFO, "update_dock_disp_info(h=0xdead)"),
        ] {
            let mut s = MockServices {
                dock_dialogs: vec![(0xCAFE, "Console".into(), "NppExec".into(), true)],
                ..Default::default()
            };
            let r = unsafe { dispatch_nppm(&mut s, message, 0, 0xDEAD_isize) };
            assert_eq!(r, Some(1), "message {message:#x}");
            assert_eq!(s.calls(), vec![call], "message {message:#x}");
            assert_eq!(
                s.dock_dialogs,
                vec![(0xCAFE, "Console".into(), "NppExec".into(), true)],
                "message {message:#x} changed a panel it was not sent for"
            );
        }
    }

    /// NULL answers 1 too, and so does a negative value, as measured
    /// for NULL and -1; neither is a handle, so the backend is not
    /// asked about it.
    #[test]
    fn dmm_show_hide_and_update_answer_one_for_what_is_no_handle() {
        for message in [NPPM_DMMSHOW, NPPM_DMMHIDE, NPPM_DMMUPDATEDISPINFO] {
            for lparam in [0, -1isize, isize::MIN] {
                let mut s = MockServices::default();
                let r = unsafe { dispatch_nppm(&mut s, message, 0, lparam) };
                assert_eq!(r, Some(1), "message {message:#x}, lparam {lparam}");
                assert!(
                    s.calls().is_empty(),
                    "message {message:#x} asked the backend about lparam {lparam}"
                );
            }
        }
    }

    #[test]
    fn dmm_update_disp_info_registered_returns_one() {
        let mut s = MockServices {
            dock_dialogs: vec![(0xCAFE, "Console".into(), "NppExec".into(), true)],
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_DMMUPDATEDISPINFO, 0, 0xCAFE_isize) };
        assert_eq!(r, Some(1));
        assert_eq!(s.calls(), vec!["update_dock_disp_info(h=0xcafe)"]);
    }

    /// Sends `NPPM_DMMVIEWOTHERTAB` with `units` — a NUL-terminated
    /// wide string — in lParam.
    fn view_other_tab(s: &mut MockServices, units: &[u16]) -> Option<isize> {
        unsafe { dispatch_nppm(s, NPPM_DMMVIEWOTHERTAB, 0, units.as_ptr() as isize) }
    }

    #[test]
    fn dmm_view_other_tab_shows_a_registered_panel_and_answers_one() {
        let mut s = MockServices {
            dock_dialogs: vec![(0xCAFE, "Console".into(), "NppExec".into(), false)],
            ..Default::default()
        };
        assert_eq!(view_other_tab(&mut s, &make_wide("Console")), Some(1));
        assert_eq!(s.calls(), vec![r#"view_other_dock_tab("Console")"#]);
        assert!(s.dock_dialogs[0].3, "the backend was asked and showed it");
    }

    #[test]
    fn dmm_view_other_tab_answers_one_for_a_name_nobody_registered() {
        // Notepad++'s answer, measured: TRUE whatever the name
        // matched, for a name nobody registered and for one in the
        // wrong case. The backend is still asked, and still says no.
        let mut s = MockServices {
            dock_dialogs: vec![(0xCAFE, "Console".into(), "NppExec".into(), false)],
            ..Default::default()
        };
        assert_eq!(view_other_tab(&mut s, &make_wide("Nobody")), Some(1));
        assert_eq!(view_other_tab(&mut s, &make_wide("console")), Some(1));
        assert_eq!(
            s.calls(),
            vec![
                r#"view_other_dock_tab("Nobody")"#,
                r#"view_other_dock_tab("console")"#,
            ]
        );
        assert!(!s.dock_dialogs[0].3, "neither name shows the panel");
    }

    #[test]
    fn dmm_view_other_tab_answers_one_for_an_empty_or_undecodable_name_without_asking() {
        // Neither names a panel the backend could find, so it is not
        // asked; both are still names nobody registered, and answer
        // as one. An unpaired surrogate is a string
        // `wide_ptr_to_string` refuses to decode.
        let mut s = MockServices::default();
        assert_eq!(view_other_tab(&mut s, &[0]), Some(1));
        assert_eq!(
            view_other_tab(&mut s, &[u16::from(b'A'), 0xD800, 0]),
            Some(1)
        );
        assert!(s.calls().is_empty(), "{:?}", s.calls());
    }

    #[test]
    fn dmm_view_other_tab_null_or_negative_lparam_returns_zero() {
        // Same kernel-mode-pointer guard the rest of the DMM
        // family uses. A negative `lparam` on Win64 is a
        // kernel-mode pointer; we never let it reach
        // `wide_ptr_to_string`. Neither it nor NULL is a name, so
        // neither takes the answer a name nobody registered gets.
        let mut s = MockServices::default();
        for lparam in [0, -1isize] {
            let r = unsafe { dispatch_nppm(&mut s, NPPM_DMMVIEWOTHERTAB, 0, lparam) };
            assert_eq!(r, Some(0), "lparam {lparam}");
        }
        assert!(s.calls().is_empty(), "{:?}", s.calls());
    }

    /// Sends `NPPM_DMMGETPLUGINHWNDBYNAME` with Notepad++'s argument
    /// order: the window name in wParam, NULL for none, and the module
    /// name in lParam.
    fn hwnd_by_name(s: &mut MockServices, window: Option<&str>, module: &str) -> Option<isize> {
        let window = window.map(make_wide);
        let module = make_wide(module);
        let wparam = window.as_ref().map_or(0, |w| w.as_ptr() as usize);
        unsafe {
            dispatch_nppm(
                s,
                NPPM_DMMGETPLUGINHWNDBYNAME,
                wparam,
                module.as_ptr() as isize,
            )
        }
    }

    fn two_plugins_three_panels() -> MockServices {
        MockServices {
            dock_dialogs: vec![
                (0xCAFE, "Console".into(), "NppExec.dll".into(), true),
                (0xBEEF, "Output".into(), "NppFTP.dll".into(), true),
                (0xF00D, "Console".into(), "NppFTP.dll".into(), true),
            ],
            ..Default::default()
        }
    }

    #[test]
    fn dmm_get_hwnd_by_name_negative_lparam_returns_zero() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_DMMGETPLUGINHWNDBYNAME, 0, -1isize) };
        assert_eq!(r, Some(0));
    }

    /// A negative wParam is a kernel-mode pointer, not a NULL: it must
    /// not widen the lookup to the module's first panel. Without the
    /// guard this test does not fail an assertion: the dispatcher reads
    /// through `usize::MAX` and the test process dies of it, which
    /// catches the regression as surely.
    #[test]
    fn dmm_get_hwnd_by_name_negative_wparam_returns_zero() {
        let mut s = two_plugins_three_panels();
        let module = make_wide("NppExec.dll");
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_DMMGETPLUGINHWNDBYNAME,
                usize::MAX,
                module.as_ptr() as isize,
            )
        };
        assert_eq!(r, Some(0));
    }

    /// The module is lParam and is required: a NULL lParam answers 0
    /// even with a window name every registration would match.
    #[test]
    fn dmm_get_hwnd_by_name_null_lparam_returns_zero() {
        let mut s = two_plugins_three_panels();
        let window = make_wide("Console");
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_DMMGETPLUGINHWNDBYNAME,
                window.as_ptr() as usize,
                0,
            )
        };
        assert_eq!(r, Some(0));
    }

    /// Both names given: the module's panel of that window name, not
    /// another module's panel of the same name.
    #[test]
    fn dmm_get_hwnd_by_name_finds_the_modules_window() {
        let mut s = two_plugins_three_panels();
        assert_eq!(
            hwnd_by_name(&mut s, Some("Console"), "NppFTP.dll"),
            Some(0xF00D_isize)
        );
        assert_eq!(
            hwnd_by_name(&mut s, Some("Console"), "NppExec.dll"),
            Some(0xCAFE_isize)
        );
    }

    /// A NULL wParam asks for the module's first panel, in the order
    /// the panels were registered.
    #[test]
    fn dmm_get_hwnd_by_name_null_wparam_returns_the_modules_first_panel() {
        let mut s = two_plugins_three_panels();
        assert_eq!(hwnd_by_name(&mut s, None, "NppFTP.dll"), Some(0xBEEF_isize));
        assert_eq!(
            hwnd_by_name(&mut s, None, "NppExec.dll"),
            Some(0xCAFE_isize)
        );
    }

    /// The order Code++ used to read the message in — window name in
    /// lParam, module in wParam — must not find anything: that is the
    /// order no plugin built against Notepad++'s header sends.
    #[test]
    fn dmm_get_hwnd_by_name_does_not_read_the_window_as_the_module() {
        let mut s = two_plugins_three_panels();
        assert_eq!(hwnd_by_name(&mut s, Some("NppFTP.dll"), "Output"), Some(0));
        assert_eq!(hwnd_by_name(&mut s, None, "Console"), Some(0));
    }

    /// Both names compare regardless of ASCII case, as Notepad++'s
    /// `_wcsicmp` compares them.
    #[test]
    fn dmm_get_hwnd_by_name_ignores_ascii_case() {
        let mut s = two_plugins_three_panels();
        assert_eq!(
            hwnd_by_name(&mut s, Some("OUTPUT"), "nppftp.DLL"),
            Some(0xBEEF_isize)
        );
        assert_eq!(
            hwnd_by_name(&mut s, None, "NPPEXEC.dll"),
            Some(0xCAFE_isize)
        );
    }

    /// An empty window name is compared like any other, so it finds no
    /// panel here; only NULL stands for "the first".
    #[test]
    fn dmm_get_hwnd_by_name_empty_window_is_not_null() {
        let mut s = two_plugins_three_panels();
        assert_eq!(hwnd_by_name(&mut s, Some(""), "NppExec.dll"), Some(0));
    }

    /// A name the host cannot decode answers 0, on either side, rather
    /// than reading as `""` and finding a panel registered with an empty
    /// name or module — which a real `""` does find.
    #[test]
    fn dmm_get_hwnd_by_name_undecodable_names_find_nothing() {
        let mut s = MockServices {
            dock_dialogs: vec![
                (0x1111, String::new(), "NppExec.dll".into(), true),
                (0x2222, "Console".into(), String::new(), true),
            ],
            ..Default::default()
        };
        // The control: a real empty string is a name.
        assert_eq!(
            hwnd_by_name(&mut s, Some(""), "NppExec.dll"),
            Some(0x1111_isize)
        );
        assert_eq!(
            hwnd_by_name(&mut s, Some("Console"), ""),
            Some(0x2222_isize)
        );

        let module = make_wide("NppExec.dll");
        let window = make_wide("Console");
        // A lone surrogate, a good prefix with a bad tail, and a literal
        // U+FFFD, which the decoder cannot tell from a substituted one.
        let undecodable: [Vec<u16>; 3] = [
            vec![0xD800, 0],
            vec![u16::from(b'C'), u16::from(b'o'), 0xDC00, 0],
            vec![u16::from(b'C'), 0xFFFD, 0],
        ];
        for bad in &undecodable {
            let undecodable_window = unsafe {
                dispatch_nppm(
                    &mut s,
                    NPPM_DMMGETPLUGINHWNDBYNAME,
                    bad.as_ptr() as usize,
                    module.as_ptr() as isize,
                )
            };
            assert_eq!(undecodable_window, Some(0), "window {bad:04X?}");
            let undecodable_module = unsafe {
                dispatch_nppm(
                    &mut s,
                    NPPM_DMMGETPLUGINHWNDBYNAME,
                    window.as_ptr() as usize,
                    bad.as_ptr() as isize,
                )
            };
            assert_eq!(undecodable_module, Some(0), "module {bad:04X?}");
        }
    }

    #[test]
    fn dmm_get_hwnd_by_name_no_match_returns_zero() {
        let mut s = two_plugins_three_panels();
        assert_eq!(
            hwnd_by_name(&mut s, Some("DoesNotExist"), "NppExec.dll"),
            Some(0)
        );
        assert_eq!(hwnd_by_name(&mut s, None, "Missing.dll"), Some(0));
    }

    #[test]
    fn remove_then_get_shortcut_returns_zero() {
        // End-to-end consistency check: after a successful
        // REMOVE, a subsequent GETSHORTCUTBYCMDID for the same
        // cmd id must report "no binding."
        use crate::ffi::ShortcutKey;
        let mut s = MockServices {
            shortcuts: vec![(
                51_003,
                ShortcutKey {
                    is_ctrl: 1,
                    is_alt: 0,
                    is_shift: 0,
                    key: b'N',
                },
            )],
            ..Default::default()
        };
        unsafe {
            dispatch_nppm(&mut s, NPPM_REMOVESHORTCUTBYCMDID, 51_003, 0);
        }
        let mut out = ShortcutKey {
            is_ctrl: 0xFF,
            is_alt: 0xFF,
            is_shift: 0xFF,
            key: 0xFF,
        };
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_GETSHORTCUTBYCMDID,
                51_003,
                &raw mut out as isize,
            )
        };
        assert_eq!(r, Some(0));
        // Out-buffer untouched on miss (same invariant the
        // GETSHORTCUTBYCMDID-only test pinned).
        assert_eq!(out.key, 0xFF);
    }

    /// Indicators are given out from 9 to 20, as Notepad++ gives them
    /// out, and a request that fails writes nothing.
    #[test]
    fn allocate_indicator_is_notepad_plus_plus_pool() {
        let mut host = crate::PluginHost::default();
        assert_eq!(host.allocate_indicator(1), Some(9));
        assert_eq!(host.allocate_indicator(3), Some(10));
        for refused in [0, -1, 9, i32::MAX] {
            assert_eq!(host.allocate_indicator(refused), None, "{refused}");
        }
        assert_eq!(host.allocate_indicator(8), Some(13));
        assert_eq!(host.allocate_indicator(1), None);

        let mut s = MockServices {
            next_alloc_indicator: 9,
            ..Default::default()
        };
        let mut start: i32 = 777;
        let at = &raw mut start as isize;
        let mut ask = |count: i32, at: isize| {
            unsafe { dispatch_nppm(&mut s, NPPM_ALLOCATEINDICATOR, count as usize, at) }.unwrap()
        };
        assert_eq!(ask(0, at), 0);
        assert_eq!(ask(13, at), 0);
        assert_eq!(unsafe { *(at as *const i32) }, 777, "written on failure");
        assert_eq!(ask(1, 0), 0);
        assert_eq!(ask(1, -8), 0);
        assert_eq!(ask(2, at), 1);
        assert_eq!(start, 9);
    }

    /// The messages whose answer is a fact about Code++: each is
    /// Notepad++'s answer for having none of it, or for its own English.
    /// None reads or writes through its pointers, which here name nothing.
    #[test]
    fn messages_about_what_code_plus_plus_does_not_have() {
        let mut s = MockServices::default();
        for (msg, answer) in [
            (NPPM_DESTROYSCINTILLAHANDLE, 1),
            (NPPM_GETCURRENTNATIVELANGENCODING, 65001),
            (NPPM_GETEXTERNALLEXERAUTOINDENTMODE, 0),
            (NPPM_SETEXTERNALLEXERAUTOINDENTMODE, 0),
            (NPPM_ISAUTOINDENTON, 0),
            (NPPM_GETCURRENTMACROSTATUS, 0),
            (NPPM_GETNATIVELANGFILENAME, 0),
            (NPPM_GETTOOLBARICONSETCHOICE, 4),
        ] {
            let r = unsafe { dispatch_nppm(&mut s, msg, 8, 0x10) };
            assert_eq!(r, Some(answer), "NPPMSG + {}", msg - NPPMSG);
        }
        assert!(s.calls().is_empty(), "{:?}", s.calls());
    }

    /// The command line follows the path messages' protocol: ask with
    /// NULL, allocate one more, ask again; 0 and nothing written for a
    /// buffer too small.
    #[test]
    fn the_command_line_is_probed_and_written() {
        let mut s = MockServices {
            command_line: "-x \"a b.txt\"".to_string(),
            ..Default::default()
        };
        let mut ask = |cap: usize, at: isize| {
            unsafe { dispatch_nppm(&mut s, NPPM_GETCURRENTCMDLINE, cap, at) }.unwrap()
        };
        assert_eq!(ask(0, 0), 12);
        let mut buf = [0x7777u16; 14];
        assert_eq!(ask(12, buf.as_mut_ptr() as isize), 0);
        assert_eq!(buf, [0x7777; 14]);
        assert_eq!(ask(13, buf.as_mut_ptr() as isize), 12);
        assert_eq!(
            String::from_utf16_lossy(&buf[..12]),
            "-x \"a b.txt\"",
            "{buf:?}"
        );
        assert_eq!(buf[12..], [0, 0x7777]);
    }

    /// A lexer by its Lexilla name, and NULL for what is none.
    #[test]
    fn create_lexer_answers_a_lexer_or_null() {
        let mut s = MockServices::default();
        let mut ask = |name: &str| {
            let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
            unsafe { dispatch_nppm(&mut s, NPPM_CREATELEXER, 0, wide.as_ptr() as isize) }.unwrap()
        };
        let first = ask("cpp");
        assert_ne!(first, 0);
        assert_ne!(ask("cpp"), first, "one lexer handed out twice");
        assert_eq!(ask("nosuch"), 0);
        assert_eq!(ask(""), 0);
        assert_eq!(ask(&"x".repeat(64)), 0);
        for at in [0, -8] {
            assert_eq!(
                unsafe { dispatch_nppm(&mut s, NPPM_CREATELEXER, 0, at) },
                Some(0)
            );
        }
    }

    /// The colour and name messages hand their parameters on as sent, and
    /// the host's answer back.
    #[test]
    fn tab_color_and_untitled_name_reach_the_host() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETTABCOLORID, usize::MAX, -1) };
        assert_eq!(r, Some(2));
        for (id, name, answer) in [(7usize, "notes", 1), (usize::MAX, "refused", 0)] {
            let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
            let r =
                unsafe { dispatch_nppm(&mut s, NPPM_SETUNTITLEDNAME, id, wide.as_ptr() as isize) };
            assert_eq!(r, Some(answer), "{name}");
        }
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SETUNTITLEDNAME, 7, 0) };
        assert_eq!(r, Some(0));
        assert_eq!(
            s.calls(),
            [
                "tab_color[-1,-1]",
                "set_untitled_name[7]=notes",
                "set_untitled_name[-1]=refused"
            ]
        );
    }

    /// Two notifications carry a number where others carry the host's
    /// handle, and which of the two fields holds the buffer differs.
    #[test]
    fn notifications_that_carry_a_number_in_hwnd_from() {
        let npp = 0x1000 as Hwnd;
        let fields = |n: &Notification| (n.code(), n.hwnd_from(npp) as isize, n.buffer_id());
        assert_eq!(
            fields(&Notification::DocOrderChanged {
                buffer_id: 5,
                index: 2
            }),
            (NPPN_DOCORDERCHANGED, 2, 5)
        );
        assert_eq!(
            fields(&Notification::GlobalModified { buffer_id: 5 }),
            (NPPN_GLOBALMODIFIED, 5, 0)
        );
        let buffer_id = 5;
        for (n, code, id) in [
            (Notification::WordStylesUpdated { buffer_id }, 12, 5),
            (Notification::FileBeforeLoad, 14, 0),
            (Notification::FileBeforeOpen { buffer_id }, 6, 5),
            (Notification::FileBeforeRename { buffer_id }, 21, 5),
            (Notification::FileRenamed { buffer_id }, 23, 5),
            (Notification::FileBeforeDelete { buffer_id }, 24, 5),
            (Notification::FileDeleteFailed { buffer_id }, 25, 5),
        ] {
            assert_eq!(fields(&n), (NPPN_FIRST + code, 0x1000, id), "{n:?}");
        }
    }

    #[test]
    fn allocate_marker_writes_start_and_advances() {
        let mut s = MockServices {
            next_alloc_marker: 25,
            next_alloc_indicator: 9,
            alloc_marker_limit: 32,
            ..Default::default()
        };
        let mut start: i32 = -1;
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ALLOCATEMARKER, 3, &raw mut start as isize) };
        assert_eq!(r, Some(1));
        assert_eq!(start, 25);
        assert_eq!(s.next_alloc_marker, 28);
    }

    #[test]
    fn allocate_marker_pool_exhausted_returns_zero() {
        // Marker pool is small (25..=31 = 7 markers). A request
        // that wouldn't fit fails cleanly.
        let mut s = MockServices {
            next_alloc_marker: 25,
            next_alloc_indicator: 9,
            alloc_marker_limit: 32,
            ..Default::default()
        };
        let mut start: i32 = -1;
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_ALLOCATEMARKER,
                10, // way more than the 7 available
                &raw mut start as isize,
            )
        };
        assert_eq!(r, Some(0));
        assert_eq!(start, -1);
        assert_eq!(s.next_alloc_marker, 25);
    }

    #[test]
    fn appdata_plugins_allowed_returns_true() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETAPPDATAPLUGINSALLOWED, 0, 0) };
        // Mock returns true; relayed as 1.
        assert_eq!(r, Some(1));
    }

    #[test]
    fn current_view_returns_zero() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETCURRENTVIEW, 0, 0) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn plugin_home_path_writes_wide_path() {
        let home = "C:/Users/me/AppData/Roaming/Code++/plugins";
        let mut s = MockServices {
            plugin_home_dir: Some(PathBuf::from(home)),
            ..Default::default()
        };
        let mut buf = vec![0u16; MAX_PATH_TCHARS];
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_GETPLUGINHOMEPATH,
                MAX_PATH_TCHARS,
                buf.as_mut_ptr() as isize,
            )
        };
        // The length, as Notepad++ answers, where until Phase 5 it
        // answered 1.
        assert_eq!(r, Some(home.len() as isize));
        let nul = buf.iter().position(|&u| u == 0).unwrap();
        let s = String::from_utf16(&buf[..nul]).unwrap();
        assert_eq!(s, "C:/Users/me/AppData/Roaming/Code++/plugins");
    }

    #[test]
    fn plugin_home_path_unresolvable_returns_zero() {
        let mut s = MockServices::default();
        let mut buf = vec![0u16; MAX_PATH_TCHARS];
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_GETPLUGINHOMEPATH,
                MAX_PATH_TCHARS,
                buf.as_mut_ptr() as isize,
            )
        };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn settings_cloud_path_writes_empty_string_when_none() {
        let mut s = MockServices::default();
        let mut buf = vec![0xFFFFu16; MAX_PATH_TCHARS];
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_GETSETTINGSCLOUDPATH,
                MAX_PATH_TCHARS,
                buf.as_mut_ptr() as isize,
            )
        };
        // An empty path, "no cloud sync configured", answers its
        // length, 0, as Notepad++ answers an unset cloud path, where
        // until Phase 5 it answered 1. The dispatcher writes a NUL
        // terminator so plugins read length 0.
        assert_eq!(r, Some(0));
        assert_eq!(buf[0], 0, "empty path should be just a NUL terminator");
        assert!(buf[1..].iter().all(|&u| u == 0xFFFF));
        // The probe answers 0 too.
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETSETTINGSCLOUDPATH, 0, 0) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn bookmark_marker_id_returns_24() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETBOOKMARKID, 0, 0) };
        assert_eq!(r, Some(24));
    }

    #[test]
    fn zoom_level_passes_through() {
        let mut s = MockServices {
            zoom_level: 5,
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, CODEPPM_GETZOOMLEVEL, 0, 0) };
        assert_eq!(r, Some(5));
    }

    #[test]
    fn zoom_level_negative_passes_through() {
        let mut s = MockServices {
            zoom_level: -3,
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, CODEPPM_GETZOOMLEVEL, 0, 0) };
        // The signed cast survives — `i32` widens to `isize` with
        // sign extension, so -3 stays -3 (not 4_294_967_293).
        assert_eq!(r, Some(-3));
    }

    // --- NPPM_MSGTOPLUGIN ---

    /// Relayed as Notepad++ relays it (measured, 8.9.9.1): the target's
    /// file name and both arguments as they came, answered TRUE when
    /// there was such a plugin, whatever its `messageProc` answered, and
    /// FALSE when there was none.
    #[test]
    fn msgtoplugin_relays_both_arguments_to_the_named_module() {
        use crate::ffi::CommunicationInfo;
        let target = make_wide("NppExec.dll");
        let mut src = make_wide("Source.dll");
        let info = CommunicationInfo {
            internal_msg: 1234,
            src_module_name: src.as_mut_ptr(),
            info: core::ptr::null_mut(),
        };
        let wparam = target.as_ptr() as usize;
        let lparam = &raw const info as isize;
        let mut s = MockServices {
            forward_plugin_found: true,
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_MSGTOPLUGIN, wparam, lparam) };
        assert_eq!(r, Some(1));
        assert_eq!(
            s.calls(),
            [format!(
                "forward_plugin_message[module=NppExec.dll,wparam=0x{wparam:x},lparam=0x{lparam:x}]"
            )]
        );
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_MSGTOPLUGIN, wparam, lparam) };
        assert_eq!(r, Some(0), "no such plugin");
        assert_eq!(s.calls().len(), 1, "asked, and not found");
    }

    /// A host's own relay ([`plugin_relay`]): delivered and answered 1
    /// whatever the target answered, 0 with no target or no struct, and a
    /// target that answers each relay with another is stopped
    /// [`MAX_RELAY_DEPTH`] deep, the innermost answered 0.
    #[test]
    fn a_relay_is_answered_as_notepad_plus_plus_answers_and_bounded() {
        use crate::ffi::CommunicationInfo;
        thread_local! {
            static CALLS: Cell<usize> = const { Cell::new(0) };
            static ANSWERS: std::cell::RefCell<Vec<isize>> =
                const { std::cell::RefCell::new(Vec::new()) };
        }
        extern "C" fn target(msg: u32, wparam: usize, lparam: isize) -> isize {
            assert_eq!(msg, NPPM_MSGTOPLUGIN);
            assert_eq!(crate::calling_plugin(), Some(3), "run marked as the target");
            CALLS.with(|c| c.set(c.get() + 1));
            // SAFETY: the test's own name and struct, passed on as they came.
            let again = unsafe { plugin_relay(msg, wparam, lparam) }.expect("a relay");
            let answer = unsafe {
                again.deliver(Some(crate::PluginMessageProc {
                    owner: 3,
                    func: target,
                }))
            };
            ANSWERS.with(|a| a.borrow_mut().push(answer));
            0
        }
        let name = make_wide("Target.dll");
        let mut src = make_wide("Source.dll");
        let info = CommunicationInfo {
            internal_msg: 1,
            src_module_name: src.as_mut_ptr(),
            info: core::ptr::null_mut(),
        };
        let lparam = &raw const info as isize;
        // SAFETY: a live name and struct.
        let relay = unsafe { plugin_relay(NPPM_MSGTOPLUGIN, name.as_ptr() as usize, lparam) }
            .expect("NPPM_MSGTOPLUGIN is relayed by its host");
        assert_eq!(relay.target_module(), Some("Target.dll"));
        // SAFETY: as above; no state is borrowed in a test.
        assert_eq!(unsafe { relay.deliver(None) }, 0, "no such plugin");
        let target_proc = crate::PluginMessageProc {
            owner: 3,
            func: target,
        };
        // SAFETY: as above.
        assert_eq!(unsafe { relay.deliver(Some(target_proc)) }, 1);
        assert_eq!(CALLS.with(Cell::get), MAX_RELAY_DEPTH);
        let answers = ANSWERS.with(std::cell::RefCell::take);
        assert_eq!(answers.len(), MAX_RELAY_DEPTH);
        assert_eq!(answers[0], 0, "the innermost is refused");
        assert!(answers[1..].iter().all(|&a| a == 1), "{answers:?}");
        // The depth is given back as each relay returns: the next one goes
        // as deep again.
        CALLS.with(|c| c.set(0));
        // SAFETY: as above.
        assert_eq!(unsafe { relay.deliver(Some(target_proc)) }, 1);
        assert_eq!(
            CALLS.with(Cell::get),
            MAX_RELAY_DEPTH,
            "the depth was given back"
        );
        ANSWERS.with(std::cell::RefCell::take);
        // Nothing is relayed without a struct, and other messages are not
        // the relay's.
        // SAFETY: as above.
        let bare = unsafe { plugin_relay(NPPM_MSGTOPLUGIN, name.as_ptr() as usize, 0) }
            .expect("still the relay's");
        assert_eq!(bare.target_module(), None);
        assert_eq!(unsafe { bare.deliver(Some(target_proc)) }, 0);
        assert_eq!(CALLS.with(Cell::get), MAX_RELAY_DEPTH, "not delivered");
        // SAFETY: as above.
        assert!(unsafe { plugin_relay(NPPM_MENUCOMMAND, 0, 0) }.is_none());
    }

    /// A kernel-range name pointer is refused before anything reads it.
    #[test]
    fn msgtoplugin_negative_wparam_returns_zero() {
        let mut s = MockServices::default();
        let dummy_info = make_wide("ignored");
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_MSGTOPLUGIN,
                usize::MAX - 7,
                dummy_info.as_ptr() as isize,
            )
        };
        assert_eq!(r, Some(0));
        assert!(s.calls().is_empty());
    }

    #[test]
    fn msgtoplugin_null_args_return_zero() {
        let mut s = MockServices::default();
        // Null wparam (no target name).
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_MSGTOPLUGIN, 0, 1) },
            Some(0)
        );
        // Null lparam (no CommunicationInfo).
        let target = make_wide("anything");
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_MSGTOPLUGIN, target.as_ptr() as usize, 0) },
            Some(0)
        );
        assert!(s.calls().is_empty(), "no forward call should have happened");
    }

    #[test]
    fn msgtoplugin_empty_name_returns_zero() {
        // The empty name names no plugin, and is not asked about, as
        // Notepad++ answers it (measured).
        let mut s = MockServices::default();
        let empty = make_wide("");
        let dummy_info = make_wide("ignored");
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_MSGTOPLUGIN,
                empty.as_ptr() as usize,
                dummy_info.as_ptr() as isize,
            )
        };
        assert_eq!(r, Some(0));
        assert!(s.calls().is_empty());
    }

    #[test]
    fn msgtoplugin_negative_lparam_returns_zero() {
        // A negative `lparam` casts to a high-address kernel-mode
        // pointer on Win64. The dispatcher rejects up front so a
        // buggy source plugin can't trick the target's messageProc
        // into dereferencing kernel space.
        let mut s = MockServices::default();
        let target = make_wide("anything");
        let r =
            unsafe { dispatch_nppm(&mut s, NPPM_MSGTOPLUGIN, target.as_ptr() as usize, -1isize) };
        assert_eq!(r, Some(0));
        assert!(s.calls().is_empty());
    }

    #[test]
    fn msgtoplugin_bad_surrogate_name_returns_zero() {
        // A lone high surrogate without its low pair is a name that
        // does not decode, refused rather than turned into another
        // name that could match a plugin.
        let mut s = MockServices::default();
        let bad: Vec<u16> = vec![0xD800, 0]; // lone high surrogate, NUL-terminated
        let dummy_info = make_wide("ignored");
        let r = unsafe {
            dispatch_nppm(
                &mut s,
                NPPM_MSGTOPLUGIN,
                bad.as_ptr() as usize,
                dummy_info.as_ptr() as isize,
            )
        };
        assert_eq!(r, Some(0));
        assert!(s.calls().is_empty());
    }

    // --- Editor colour queries ---

    #[test]
    fn editor_default_fg_color_passes_through() {
        let mut s = MockServices {
            editor_default_fg_color: 0x0011_2233,
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETEDITORDEFAULTFOREGROUNDCOLOR, 0, 0) };
        assert_eq!(r, Some(0x0011_2233));
    }

    #[test]
    fn editor_default_bg_color_passes_through() {
        let mut s = MockServices {
            editor_default_bg_color: 0x00FF_FFFF,
            ..Default::default()
        };
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETEDITORDEFAULTBACKGROUNDCOLOR, 0, 0) };
        assert_eq!(r, Some(0x00FF_FFFF));
    }

    // --- SETSMOOTHFONT / SETEDITORBORDEREDGE ---

    #[test]
    fn set_smooth_font_returns_previous_and_flips() {
        let mut s = MockServices::default();
        // First SET TRUE: previous was FALSE (default).
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_SETSMOOTHFONT, 1, 0) },
            Some(0)
        );
        assert!(s.smooth_font);
        // Second SET TRUE: previous was TRUE.
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_SETSMOOTHFONT, 1, 0) },
            Some(1)
        );
        // SET FALSE: previous was TRUE, flips off.
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_SETSMOOTHFONT, 0, 0) },
            Some(1)
        );
        assert!(!s.smooth_font);
    }

    #[test]
    fn set_editor_border_edge_returns_previous_and_flips() {
        let mut s = MockServices::default();
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_SETEDITORBORDEREDGE, 1, 0) },
            Some(0)
        );
        assert!(s.editor_border_edge);
        assert_eq!(
            unsafe { dispatch_nppm(&mut s, NPPM_SETEDITORBORDEREDGE, 0, 0) },
            Some(1)
        );
        assert!(!s.editor_border_edge);
    }

    // --- SAVEFILE ---

    #[test]
    fn savefile_routes_known_path_to_services() {
        let mut s = MockServices {
            buffer_paths: vec![(7, PathBuf::from("D:/known.txt"))],
            ..Default::default()
        };
        let p = make_wide("D:/known.txt");
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SAVEFILE, 0, p.as_ptr() as isize) };
        assert_eq!(r, Some(1));
        assert_eq!(s.calls(), vec!["save_file[D:/known.txt=true]"]);
    }

    #[test]
    fn savefile_unknown_path_returns_zero() {
        let mut s = MockServices::default();
        let p = make_wide("D:/missing.txt");
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SAVEFILE, 0, p.as_ptr() as isize) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn savefile_null_lparam_returns_zero() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SAVEFILE, 0, 0) };
        assert_eq!(r, Some(0));
        assert!(s.calls().is_empty());
    }

    // --- DISABLEAUTOUPDATE / Doc switcher trio ---

    #[test]
    fn disable_autoupdate_is_noop_returning_zero() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_DISABLEAUTOUPDATE, 0, 0) };
        assert_eq!(r, Some(0));
        // No HostServices call recorded — the dispatcher handles
        // the no-op directly.
        assert!(s.calls().is_empty());
    }

    #[test]
    fn is_doc_switcher_shown_returns_false() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_ISDOCSWITCHERSHOWN, 0, 0) };
        assert_eq!(r, Some(0));
    }

    #[test]
    fn show_doc_switcher_reads_lparam_and_answers_true() {
        let mut s = MockServices::default();
        for lparam in [1, 0] {
            let r = unsafe { dispatch_nppm(&mut s, NPPM_SHOWDOCSWITCHER, 1, lparam) };
            assert_eq!(r, Some(1));
        }
        assert_eq!(
            s.calls(),
            [
                "set_doc_switcher_shown(true)",
                "set_doc_switcher_shown(false)"
            ]
        );
    }

    #[test]
    fn doc_switcher_disable_column_routes_args() {
        let mut s = MockServices::default();
        for (msg, lparam) in [
            (NPPM_DOCSWITCHERDISABLECOLUMN, 1),
            (NPPM_DOCLISTDISABLEPATHCOLUMN, 0),
        ] {
            assert_eq!(unsafe { dispatch_nppm(&mut s, msg, 7, lparam) }, Some(1));
        }
        assert_eq!(
            s.calls(),
            [
                "doc_switcher_disable_column(0,true)",
                "doc_switcher_disable_column(1,false)"
            ]
        );
    }

    // --- Line-number width mode ---

    #[test]
    fn get_line_number_width_mode_returns_dynamic_default() {
        let mut s = MockServices::default();
        let r = unsafe { dispatch_nppm(&mut s, NPPM_GETLINENUMBERWIDTHMODE, 0, 0) };
        assert_eq!(r, Some(LINENUMWIDTH_DYNAMIC as isize));
    }

    #[test]
    fn set_line_number_width_mode_accepts_dynamic_and_constant() {
        let mut s = MockServices::default();
        for mode in [LINENUMWIDTH_DYNAMIC, LINENUMWIDTH_CONSTANT] {
            let r = unsafe { dispatch_nppm(&mut s, NPPM_SETLINENUMBERWIDTHMODE, mode as usize, 0) };
            assert_eq!(r, Some(1), "mode={mode}");
        }
    }

    #[test]
    fn set_line_number_width_mode_rejects_unknown_value() {
        let mut s = MockServices::default();
        // 99 is outside the {DYNAMIC, CONSTANT} set; the mock
        // (and the production HostBridge) reject it.
        let r = unsafe { dispatch_nppm(&mut s, NPPM_SETLINENUMBERWIDTHMODE, 99, 0) };
        assert_eq!(r, Some(0));
    }
}
