//! Shared FFI helpers for Code++ plugin cdylibs.
//!
//! Every in-tree plugin (`example-hello`, `cppmimetools`,
//! `cppconverter`, `cppexport`) used to duplicate the same Win32 +
//! Scintilla scaffolding: the `SyncCell<T>` wrapper for static
//! `FuncItem` arrays, the three `AtomicPtr<c_void>` slots for
//! `NppData` handles, the `extern "system" SendMessageW` link, the
//! NPPM/SCI message constants, the `menu_label` const-fn, and the
//! selection / status-bar round-trip helpers. This crate
//! consolidates them so each plugin's `imp.rs` can focus on the
//! transform body and menu-item layout.
//!
//! ## Linkage
//!
//! `codepp-plugin-sdk` is a plain `rlib`. Each plugin cdylib that
//! depends on it links a **private copy** of the SDK's `static`
//! atomics into its own binary — Rust's standard rlib semantics.
//! Two plugins loaded into the same host process therefore see
//! independent `NPP_HANDLE` / `SCINTILLA_*` slots; each plugin's
//! `setInfo` writes to its own copy.
//!
//! ## Cross-platform transport
//!
//! On Windows the plugin's `SendMessage(scintillaHandle, SCI_*, …)` is
//! routed by the OS message pump for free — the handle *is* the
//! Scintilla window — so `SendMessageW` is a direct `#[link(name =
//! "user32")]` import. On Linux/macOS a plugin `.so`/`.dylib` has no
//! Scintilla linked and there is no OS pump, so `SendMessageW` forwards
//! to a **host-installed callback** (`HOST_DISPATCH`) instead. The
//! host resolves `codepp_plugin_set_dispatch` in the loaded library
//! once its `isUnicode` check passes, before anything else of it runs,
//! and hands the plugin a routing function that
//! sends `NPPM_*` to the host dispatcher and `SCI_*` to the Scintilla
//! widget or view it names. Each plugin is handed a function of its
//! own — each of the first 128 the host finds — so every message it
//! sends on the main thread tells the host which plugin sent it, from a
//! host call or from a signal handler, timer or action of the plugin's
//! own alike. Every SDK helper (and every plugin) goes through the one
//! `SendMessageW` alias, so the transport swap is invisible above it.

use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::sync::atomic::{AtomicPtr, Ordering};

// ---- Re-exports of the host's public FFI types ------------------
//
// Plugins build their `FuncItem` arrays and dispatch on
// `SCNotification` via these types. Re-exporting from the SDK means
// each plugin only needs `codepp-plugin-sdk` as a dep, not both
// `codepp-plugin-sdk` and `codepp-plugin-host`.

// `Hwnd` and `HostDispatchFn` are re-exported (not redefined) so this
// ABI-critical pair can never silently drift from the host's copy.
pub use codepp_plugin_host::ffi::{
    FuncItem, HostDispatchFn, Hwnd, NppData, SCNotification, SciNotifyHeader, TbData, TbRect,
    MENU_TITLE_LENGTH,
};

/// Code++ extension messages + payload constants (see
/// [`export_save_dialog`] / [`set_clipboard`]). Re-exported so a plugin
/// depends only on the SDK, not directly on `codepp-plugin-host`.
pub use codepp_plugin_host::{
    CLIP_FORMAT_HTML, CLIP_FORMAT_PLAIN, CLIP_FORMAT_RTF, CODEPPM_GETZOOMLEVEL, EXPORT_KIND_HTML,
    EXPORT_KIND_OTHER, EXPORT_KIND_RTF,
};

/// `DWS_*` docking-window style bits for a `tTbData.u_mask`.
/// Re-exported for the same reason as the block above.
///
/// The four `DWS_DF_CONT_*` values are a *value* in the mask's top
/// nibble rather than four independent bits — `DWS_DF_CONT_LEFT` is
/// zero, so a `u_mask` carrying none of them reads as "dock left",
/// which is what upstream means by it. They name the container on a
/// side, not a band of a plugin's own: two plugins asking for the
/// same one become tabs of a single dock group.
pub use codepp_plugin_host::{
    DWS_ADDINFO, DWS_DF_CONT_BOTTOM, DWS_DF_CONT_LEFT, DWS_DF_CONT_RIGHT, DWS_DF_CONT_TOP,
    DWS_DF_FLOATING, DWS_ICONTAB,
};

/// The messages a plugin sends to have the host make something for it —
/// a Scintilla view (`NPPM_CREATESCINTILLAHANDLE`), a toolbar button
/// (`NPPM_ADDTOOLBARICON`, whose payload is a [`ToolbarIcons`], or
/// `NPPM_ADDTOOLBARICON_FORDARKMODE`, which takes an image for the dark
/// scheme as well, in a [`ToolbarIconsWithDarkMode`]) — or to
/// register a modeless dialog (`NPPM_MODELESSDIALOG` with
/// [`MODELESSDIALOGADD`] or [`MODELESSDIALOGREMOVE`]), and the
/// notification a plugin undoes such registrations on
/// (`NPPN_SHUTDOWN`). Re-exported from the host's dispatcher rather than
/// redeclared, for the reason `Hwnd` is: numbers the dispatcher is
/// checked against upstream for (`tools/npp-abi-check`) cannot drift here.
///
/// What each handle is off Windows — an `NSView*`, an `NSImage*`, an
/// `NSWindow*` on macOS; a `GtkContainer*`, a `GdkPixbuf*`, a
/// `GtkWindow*` on GTK — is in `Notepad_plus_msgs.h`.
pub use codepp_plugin_host::dispatch::{
    MODELESSDIALOGADD, MODELESSDIALOGREMOVE, NPPM_ADDTOOLBARICON, NPPM_ADDTOOLBARICON_FORDARKMODE,
    NPPM_CREATESCINTILLAHANDLE, NPPM_MODELESSDIALOG, NPPN_SHUTDOWN,
};
pub use codepp_plugin_host::ffi::{ToolbarIcons, ToolbarIconsWithDarkMode};

/// `NPPN_FILEBEFORESAVE`: a buffer is about to be saved, and
/// `nmhdr.idFrom` carries its id. The host delivers it before it reads
/// the buffer, for its own Save, Save As and Save All and for a save a
/// plugin asks for (`NPPM_SAVECURRENTFILE` and its siblings), so an edit
/// made from the handler is in the file. The buffer is not brought to the
/// front for it: compare the id with [`current_buffer_id`] before editing
/// "the current Scintilla".
/// `NPPM_GETCURRENTBUFFERID` is the message behind that helper.
/// Re-exported from the dispatcher, as the block above is.
pub use codepp_plugin_host::dispatch::{NPPM_GETCURRENTBUFFERID, NPPN_FILEBEFORESAVE};

/// Scintilla's own notifications, which the host passes on to
/// `beNotified` as Notepad++ does: `nmhdr.code` is the `SCN_*` code and
/// `nmhdr.hwndFrom` the Scintilla that sent it, the editor's handle for
/// the editor. Most arrive inside whatever raised them, before the host
/// acts on them: the user's typing, or a `SCI_*` message of the plugin's
/// own, whose notifications arrive nested inside the handler that sent
/// it. One the host's own work raised, an Undo from its menu say,
/// arrives as that work ends, in the order raised and with its text
/// copied. The structure is the plugin's own copy, and its to write.
///
/// Of `SCN_MODIFIED`, only those carrying one of five modification flags
/// are passed on (`SC_MOD_INSERTTEXT`, `SC_MOD_DELETETEXT`,
/// `SC_PERFORMED_UNDO`, `SC_PERFORMED_REDO`, `SC_MOD_CHANGEINDICATOR`),
/// until a plugin asks for more with [`NPPM_ADDSCNMODIFIEDFLAGS`].
///
/// Re-exported from the host's relay, whose numbers are checked against
/// the vendored `Scintilla.h`.
pub use codepp_plugin_host::sci_relay::{SCN_CHARADDED, SCN_MODIFIED, SCN_UPDATEUI};

/// `NPPM_ADDSCNMODIFIEDFLAGS(0, flags)`: have `SCN_MODIFIED`
/// notifications that carry any of `flags` passed on too, for the rest of
/// the session (`SC_MOD_BEFOREINSERT`, say). Send it once, from
/// `NPPN_READY` or when the plugin first needs them. Re-exported from the
/// dispatcher, as the messages above are.
pub use codepp_plugin_host::dispatch::NPPM_ADDSCNMODIFIEDFLAGS;

// ---- SendMessageW transport -------------------------------------
//
// On Windows this is the Win32 `#[link(name = "user32")]` import; the
// attribute propagates to dependent cdylibs at link time, so each
// plugin gets `user32.dll` resolved without re-declaring the link. On
// non-Windows it forwards to the host callback installed via
// [`codepp_plugin_set_dispatch`]. Either way it is `pub` so plugins can
// send one-off messages the helpers below don't cover, and the two
// definitions share one signature so call sites are identical.

#[cfg(target_os = "windows")]
#[link(name = "user32")]
extern "system" {
    /// Win32 `SendMessageW`. Synchronous round-trip into the target
    /// window's `wnd_proc`; returns whatever the message handler produced.
    pub fn SendMessageW(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> isize;
}

/// The host callback installed by [`codepp_plugin_set_dispatch`]. Null
/// until the host runs the handshake (i.e. before the plugin's
/// `setInfo`), the same window in which the handle atomics are also
/// null — so a message sent that early is a no-op either way.
#[cfg(not(target_os = "windows"))]
static HOST_DISPATCH: AtomicPtr<c_void> = AtomicPtr::new(core::ptr::null_mut());

/// Install the host's message-routing callback into this plugin.
///
/// The host resolves this symbol in each freshly-loaded plugin (via
/// `dlsym`) and calls it once, before `setInfo`, passing the routing
/// function — one of the plugin's own, so that what the plugin sends
/// through it says which plugin sent it. It replaces the Win32 OS message
/// pump the Windows build gets for free. A null argument clears the
/// callback.
///
/// # Safety
///
/// The host must pass a function pointer valid for the plugin's entire
/// loaded lifetime, matching [`HostDispatchFn`]'s ABI.
#[cfg(not(target_os = "windows"))]
#[no_mangle]
pub extern "C" fn codepp_plugin_set_dispatch(dispatch: Option<HostDispatchFn>) {
    let ptr = dispatch.map_or(core::ptr::null_mut(), |f| f as *mut c_void);
    HOST_DISPATCH.store(ptr, Ordering::Release);
}

/// Non-Windows `SendMessageW`: forward to the host callback installed
/// via [`codepp_plugin_set_dispatch`]. Returns 0 when no callback is
/// installed yet — mirroring Win32 `SendMessage` to a null/invalid
/// window, which also returns 0 without dereferencing.
///
/// # Safety
///
/// Same contract as Win32 `SendMessageW`: `wparam`/`lparam` must be
/// valid for whatever the message documents (e.g. a valid out-pointer
/// for `NPPM_GETCURRENTSCINTILLA`), and the host callback must be a live
/// [`HostDispatchFn`].
#[cfg(not(target_os = "windows"))]
#[allow(non_snake_case)]
pub unsafe fn SendMessageW(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> isize {
    let ptr = HOST_DISPATCH.load(Ordering::Acquire);
    if ptr.is_null() {
        return 0;
    }
    // SAFETY: `ptr` was stored from a valid `HostDispatchFn` by
    // `codepp_plugin_set_dispatch`; transmuting it back to that fn type
    // and calling it is sound. The message-argument contract is the
    // caller's responsibility, exactly as for the Win32 import.
    let dispatch: HostDispatchFn = unsafe { core::mem::transmute(ptr) };
    unsafe { dispatch(hwnd, msg, wparam, lparam) }
}

// ---- SyncCell ---------------------------------------------------
//
// Wrapper providing `Sync` for `UnsafeCell<T>`, for the statics a
// plugin shares with the host. The host writes `cmd_id` into a
// plugin's static FuncItem array at load time — the inherent "shared
// memory mutated by foreign code" pattern `UnsafeCell` exists for —
// and reads a plugin's static `tTbData` whenever the docking messages
// say it may. A plugin may read `cmd_id` back (to tick its own items
// with NPPM_SETMENUITEMCHECK, as example-hello does) and fill in its
// `tTbData`. All of it is sound for one reason: every one of those
// accesses, the host's and the plugin's, happens on the host's UI
// thread, where the host calls plugins and plugins answer, so none is
// ever concurrent with another.
//
// We deliberately do **not** bound `T: Send`: `FuncItem` carries a
// `*mut ShortcutKey` raw pointer that prevents auto-derivation of
// `Send`, but the host's access is single-threaded (the UI thread
// only) and the only field it mutates is `cmd_id`, which is plain
// `i32`. The bound would refuse a perfectly safe pattern.

/// `Sync`-friendly cell for static `FuncItem` arrays.
#[repr(transparent)]
pub struct SyncCell<T>(UnsafeCell<T>);

// SAFETY: see the comment above. Every access to the inner value — the
// host's writes and reads, and the plugin's — happens on the host's UI
// thread, so no two are ever concurrent.
unsafe impl<T> Sync for SyncCell<T> {}

impl<T> SyncCell<T> {
    /// Construct a fresh `SyncCell` wrapping `val`. `const` so
    /// plugins can build a static `FuncItem` array at compile time.
    pub const fn new(val: T) -> Self {
        Self(UnsafeCell::new(val))
    }

    /// Returns a raw mutable pointer to the inner value. The host's
    /// loader writes into the `FuncItem` array via this pointer.
    pub fn get(&self) -> *mut T {
        self.0.get()
    }
}

// ---- menu_label() ----------------------------------------------

/// Build a fixed-size NUL-padded UTF-16 menu label from an ASCII
/// byte string. `const fn` so the `FuncItem` array initialiser is
/// a compile-time constant. Truncates at `MENU_TITLE_LENGTH - 1`
/// to leave room for the implicit NUL terminator that the host's
/// `TCM_INSERTITEMW` round-trip relies on.
///
/// **ASCII-only.** Non-ASCII bytes can't be `as`-cast to `u16`
/// losslessly (the upper byte of a multibyte UTF-8 sequence isn't
/// a valid UTF-16 code unit), so we assert at compile time —
/// because this is a `const fn` invoked during static
/// initialisation, an assertion failure becomes a build error
/// rather than a runtime panic. Plugin authors who need
/// non-ASCII labels would need a separate non-const helper that
/// does proper UTF-8 → UTF-16 conversion; we don't ship one yet
/// because every in-tree plugin's labels are ASCII.
///
/// # Panics
///
/// Compile-time panic via `const_panic` when any input byte is
/// `>= 128` (non-ASCII). Build-time only; never reaches runtime
/// because `menu_label` is invoked from `const` contexts at the
/// plugin authoring site.
#[must_use]
pub const fn menu_label(bytes: &[u8]) -> [u16; MENU_TITLE_LENGTH] {
    let mut buf = [0u16; MENU_TITLE_LENGTH];
    let mut i = 0;
    while i < bytes.len() && i < MENU_TITLE_LENGTH - 1 {
        assert!(
            bytes[i] < 128,
            "menu_label requires ASCII bytes; use a UTF-8 helper for non-ASCII labels",
        );
        buf[i] = bytes[i] as u16;
        i += 1;
    }
    buf
}

// ---- NPPM/SCI constants -----------------------------------------
//
// The minimal set every selection-mutating plugin needs. Plugins
// with more exotic message use (cppexport's per-style queries,
// example-hello's SCI_INSERTTEXT) declare their own constants
// locally to keep the SDK's surface from sprawling.

/// `WM_USER + 1000` — base for every NPPM_* message id.
pub const NPPMSG: u32 = 0x0400 + 1000;

/// `NPPM_GETCURRENTSCINTILLA(0, &mut int)` — write the active view
/// index (0 = main, 1 = secondary) through the lparam pointer.
/// Used by [`active_scintilla`] to discover which Scintilla HWND
/// is currently bound.
pub const NPPM_GETCURRENTSCINTILLA: u32 = NPPMSG + 4;

/// `NPPM_SETSTATUSBAR(section, *wchar)` — overlay a UTF-16 string
/// onto the host's status bar. Used by [`set_status`].
pub const NPPM_SETSTATUSBAR: u32 = NPPMSG + 24;

/// Status-bar slot 0 (the doc-type field). [`set_status`] writes
/// here.
pub const STATUSBAR_DOC_TYPE: usize = 0;

/// `NPPM_GETFULLPATHFROMBUFFERID(id, *wchar)` — write the full path
/// name of buffer `id` through the lparam buffer: its file, or an
/// untitled buffer's name. Returns its length in UTF-16 units, the NUL
/// not counted, from the write and from a probe with a NULL lparam alike;
/// -1 for an unknown id, or a path the host will not write whole. Used by
/// [`buffer_path`].
pub const NPPM_GETFULLPATHFROMBUFFERID: u32 = NPPMSG + 58;

/// `NPPM_DMMREGASDCKDLG(0, *tTbData)` — register a plugin-owned
/// dialog HWND as a dockable panel. The host adopts it as the content
/// of a dock panel; the plugin keeps ownership of the HWND *and* of the
/// `tTbData`, which the host retains for
/// [`NPPM_DMMUPDATEDISPINFO`]. On Windows, registering a docked `hClient`
/// again refreshes its registration from the `tTbData` given now.
pub const NPPM_DMMREGASDCKDLG: u32 = NPPMSG + 33;

/// `NPPM_DMMSHOW(0, hClient)` — show the panel registered for
/// `hClient`. Registration shows it already, as in Notepad++, unless it
/// is made while the plugin is loading (`setInfo` to `NPPN_READY`). The
/// panel then takes keyboard focus, as in Notepad++. Returns non-zero
/// whatever `hClient` is, as Notepad++ does, so the answer cannot tell
/// a plugin that a panel was shown; so do [`NPPM_DMMHIDE`] and
/// [`NPPM_DMMUPDATEDISPINFO`].
pub const NPPM_DMMSHOW: u32 = NPPMSG + 30;

/// `NPPM_DMMHIDE(0, hClient)` — hide it again. The registration
/// survives, so a later [`NPPM_DMMSHOW`] re-shows.
pub const NPPM_DMMHIDE: u32 = NPPMSG + 31;

/// `NPPM_DMMVIEWOTHERTAB(0, *wchar)` — bring the panel registered
/// under that `psz_name`, matched exactly, to the front of whatever
/// container it shares, showing it if it was hidden. Focus moves as
/// for [`NPPM_DMMSHOW`]. Returns non-zero for any name the host can
/// read, one nobody registered included, as Notepad++ does, so it
/// cannot tell a plugin that its panel exists. Returns zero only for a
/// null or kernel-range pointer, which the host does not read.
pub const NPPM_DMMVIEWOTHERTAB: u32 = NPPMSG + 35;

/// `NPPM_DMMUPDATEDISPINFO(0, hClient)` — the plugin has re-pointed
/// its `tTbData`'s `psz_name` (or the other display fields) and
/// wants the host to re-read them.
pub const NPPM_DMMUPDATEDISPINFO: u32 = NPPMSG + 32;

/// `DMN_CLOSE` — the user closed a docked panel. Delivered as a
/// plain `WM_NOTIFY` to the plugin's **own dialog HWND**, not through
/// `beNotified`: `nmhdr.hwndFrom` is the host's main window,
/// `nmhdr.idFrom` is 0, and the `wParam` is 0. That is the upstream
/// Notepad++ shape, which is the only one a plugin built against the
/// public headers listens for. Compare `code & 0xFFFF`: the `DMN_*`
/// family carries data in the high word.
///
/// The `DMN_*` numbers start at 1050, as upstream's do. This SDK had
/// them at `0x1000`, which the host matched — so the in-tree plugins
/// agreed with Code++ and with nothing else.
pub const DMN_CLOSE: u32 = 1050 + 1;

/// `DMN_DOCK` — the panel is docked. Delivered like [`DMN_CLOSE`],
/// with the side's container number (`CONT_LEFT` 0 … `CONT_BOTTOM` 3)
/// in the high word of `nmhdr.code`. Sent at registration and on
/// every move into a different container.
pub const DMN_DOCK: u32 = 1050 + 2;

/// `DMN_FLOAT` — the panel is floating. Same delivery as
/// [`DMN_DOCK`]; the high word is a floating container number (4 and
/// up).
pub const DMN_FLOAT: u32 = 1050 + 3;

/// `DMN_SWITCHIN` — the panel came on screen: its tab is now the one
/// its group shows, where it had been hidden or behind another tab.
/// Nothing in the high word — compare the whole code, as Notepad++'s own
/// panels do. On Windows it arrives at the panel's window procedure
/// like [`DMN_CLOSE`], but from the panel's container window and not
/// from the main window; off Windows it arrives like [`DMN_CLOSE`]. See
/// `Docking.h` for when each backend sends it.
pub const DMN_SWITCHIN: u32 = 1050 + 4;

/// `DMN_SWITCHOFF` — another tab of the panel's group was brought in
/// front of it; the panel is still open behind it. A panel that is
/// closed gets no `DMN_SWITCHOFF`. Same delivery as [`DMN_SWITCHIN`].
pub const DMN_SWITCHOFF: u32 = 1050 + 5;

/// `DMN_FLOATDROPPED` — the panel has been laid out somewhere new: its
/// group was shown, moved, resized, floated or docked, or gained or lost
/// its tab bar. Docked panels get it too, despite the name, as they do
/// in Notepad++. Same delivery as [`DMN_SWITCHIN`].
pub const DMN_FLOATDROPPED: u32 = 1050 + 6;

/// Notepad++'s menu command ids, for [`NPPM_MENUCOMMAND`].
pub use codepp_plugin_host::idm;
/// `WM_COMMAND`, with Notepad++'s menu command ids in [`idm`]: sent to the
/// npp handle it runs the command it names before the send returns, as
/// [`NPPM_MENUCOMMAND`] does, on every platform; and it is the message a
/// `messageProc` is handed, the id in `wParam`, when a command id a plugin
/// allocated with [`NPPM_ALLOCATECMDID`] is chosen.
pub use codepp_plugin_host::WM_COMMAND;
/// `WM_NOTIFY` — the message every `DMN_*` arrives on: at the panel's
/// window procedure on Windows, at the plugin's own `messageProc`
/// elsewhere, with the panel's `h_client` in `wParam` (see
/// `codepp_plugin_host::WM_NOTIFY`). Re-exported so a plugin needn't
/// pull in a Win32 binding crate just to name it.
pub use codepp_plugin_host::WM_NOTIFY;

/// `NPPM_ALLOCATECMDID(count, int*)`: reserve `count` command ids in a
/// row, for a toolbar button or a control of the plugin's own. Choosing
/// one brings `WM_COMMAND` to every plugin's `messageProc`.
pub use codepp_plugin_host::dispatch::NPPM_ALLOCATECMDID;
/// `NPPM_MENUCOMMAND(0, cmdID)`: run a menu command. See
/// [`run_menu_command`].
pub use codepp_plugin_host::dispatch::NPPM_MENUCOMMAND;

/// `NPPM_SETMENUITEMCHECK(cmdID, BOOL)` — tick or untick one of the
/// plugin's own menu items, by the `cmd_id` the host wrote into its
/// `FuncItem`. A click never ticks an item by itself; this is how a
/// "Show Panel" style item stays in step with the panel.
pub const NPPM_SETMENUITEMCHECK: u32 = NPPMSG + 40;

/// Base of the `NPPN_*` notification codes a plugin receives in
/// `SCNotification.nmhdr.code` through `beNotified`.
pub const NPPN_FIRST: u32 = 1000;

/// `NPPN_TBMODIFICATION` — the host's toolbar and docking
/// manager are up. The canonical moment to create and register a
/// dockable dialog (`NPPM_DMMREGASDCKDLG`): the host answers `NPPM_*`
/// from here, and a panel the user had docked last session is
/// waiting for its content window, so registering any later leaves a
/// restored group empty until the user clicks something.
pub const NPPN_TBMODIFICATION: u32 = NPPN_FIRST + 2;

/// `NPPN_FILEBEFORECLOSE` — a buffer is about to close;
/// `nmhdr.idFrom` carries its id. Delivered while the buffer is
/// still open, so [`buffer_path`] resolves it.
pub const NPPN_FILEBEFORECLOSE: u32 = NPPN_FIRST + 3;

/// The longest path [`buffer_path`] allocates for, in UTF-16 units:
/// Windows' longest, `\\?\` paths included. A host that answers more is
/// refused rather than handed a buffer that large. The host reads no
/// longer a path from a plugin, so the two are one constant.
const MAX_PATH_UNITS: usize = codepp_plugin_host::dispatch::MAX_PLUGIN_PATH_UNITS;

/// `SCI_GETSELTEXT` — copy the selection (and, in Scintilla 5,
/// return the byte length without the trailing NUL).
pub const SCI_GETSELTEXT: u32 = 2161;

/// `SCI_GETSELECTIONS` — how many ranges the selection has: 1 for an
/// ordinary selection or a caret, more for a multiple selection or a
/// rectangle over several lines. Read by [`selection`] and
/// [`replace_selection`].
pub const SCI_GETSELECTIONS: u32 = 2570;

/// `SCI_GETSELECTIONSTART` — document position of the selection
/// anchor. Used by [`replace_selection`] to set the target range.
pub const SCI_GETSELECTIONSTART: u32 = 2143;

/// `SCI_GETSELECTIONEND` — document position of the selection
/// caret. Used by [`replace_selection`] to set the target range.
pub const SCI_GETSELECTIONEND: u32 = 2145;

/// `SCI_SETTARGETRANGE(start, end)` — set the target range for
/// subsequent `SCI_REPLACETARGET` / `SCI_SEARCHIN*` calls.
pub const SCI_SETTARGETRANGE: u32 = 2686;

/// `SCI_REPLACETARGET(length, *char)` — explicit-length replace
/// over the target range. **Binary-safe**, unlike `SCI_REPLACESEL`
/// (which reads its `lparam` as a NUL-terminated C string and
/// silently truncates at the first interior `\0`).
pub const SCI_REPLACETARGET: u32 = 2194;

/// `SCI_GETEOLMODE` — the document's line ending: `SC_EOL_CRLF` (0),
/// `SC_EOL_CR` (1) or `SC_EOL_LF` (2). Read by [`document_eol`].
pub const SCI_GETEOLMODE: u32 = 2030;

// ---- NppData handle storage -------------------------------------

static NPP_HANDLE: AtomicPtr<c_void> = AtomicPtr::new(core::ptr::null_mut());
static SCINTILLA_MAIN: AtomicPtr<c_void> = AtomicPtr::new(core::ptr::null_mut());
static SCINTILLA_SECONDARY: AtomicPtr<c_void> = AtomicPtr::new(core::ptr::null_mut());

/// Snapshot the three handles from the host's `setInfo` call into
/// the SDK's per-plugin static atomics. The plugin's exported
/// `setInfo` should be a one-line forward to this:
///
/// ```ignore
/// #[no_mangle]
/// pub extern "C" fn setInfo(data: NppData) {
///     codepp_plugin_sdk::store_handles(data);
/// }
/// ```
///
/// Atomics so a hypothetical concurrent menu callback (today
/// always single-threaded UI dispatch, but defense in depth)
/// reads consistent values without locking. `Release` write
/// pairs with the `Acquire` reads inside [`active_scintilla`] /
/// [`set_status`].
pub fn store_handles(data: NppData) {
    NPP_HANDLE.store(data.npp_handle, Ordering::Release);
    SCINTILLA_MAIN.store(data.scintilla_main_handle, Ordering::Release);
    SCINTILLA_SECONDARY.store(data.scintilla_second_handle, Ordering::Release);
}

/// Read the host's main-window HWND. Returns null until
/// [`store_handles`] has run (i.e. before the plugin's `setInfo`
/// fires); callers should treat null as "give up silently".
pub fn npp_handle() -> Hwnd {
    NPP_HANDLE.load(Ordering::Acquire)
}

// The selection / status helpers below take raw `Hwnd` pointers
// without an `unsafe fn` marker, which clippy's
// `not_unsafe_ptr_arg_deref` lint flags by default. The contract
// that makes these safe at the SDK boundary:
//
//   * Each helper null-checks the input HWND and returns
//     empty / no-op on null.
//   * For non-null but dangling / unrecognised handles, the
//     transport fails soft on both platforms: Win32's
//     `SendMessageW` returns 0 without dereferencing (documented
//     behaviour), and the non-Windows host routing identity-checks
//     the handle (the npp sentinel, or a live Scintilla widget or view
//     of the host's making — its own, or one it made for a plugin and
//     the plugin has not destroyed) and returns 0 for anything else
//     rather than dereferencing it. So
//     plugins can't corrupt memory through these APIs on either
//     backend; the worst case is "nothing happens".
//   * Plugins always source HWNDs through `active_scintilla()`
//     or `npp_handle()`, both of which wrap atomics that the
//     SDK initialised from `setInfo`.
//
// Marking the helpers `unsafe fn` would force every plugin
// menu callback into an `unsafe { sdk::get_selection_bytes(...) }`
// wrapper without buying any safety the contract above doesn't
// already provide. The `#[allow]` keeps the API ergonomic.

/// Resolve the active Scintilla view's HWND.
///
/// Asks the host (`NPPM_GETCURRENTSCINTILLA` writes 0 = main / 1 =
/// secondary into the out-pointer) and looks up the matching handle
/// stored by [`store_handles`]. Returns null if `setInfo` hasn't
/// run yet — menu callbacks treat null as "give up silently",
/// which matches Notepad++'s plugin convention.
pub fn active_scintilla() -> Hwnd {
    let npp = NPP_HANDLE.load(Ordering::Acquire);
    if npp.is_null() {
        return core::ptr::null_mut();
    }
    let mut which: i32 = 0;
    // SAFETY: `&mut which` is a valid `int*` for the SendMessage
    // call. NPPM_GETCURRENTSCINTILLA is documented to write through
    // it (the host's dispatcher implements that contract).
    unsafe {
        SendMessageW(npp, NPPM_GETCURRENTSCINTILLA, 0, &raw mut which as isize);
    }
    // Clamp to the documented range. A buggy or hostile host
    // dispatcher could write a garbage value through `which`;
    // treating non-{0,1} as "no view available" is safer than
    // silently routing to the secondary slot, which is null in
    // single-view mode and would mask the misdispatch.
    match which {
        0 => SCINTILLA_MAIN.load(Ordering::Acquire),
        1 => SCINTILLA_SECONDARY.load(Ordering::Acquire),
        _ => core::ptr::null_mut(),
    }
}

// ---- Selection round-trip ---------------------------------------

/// What [`selection`] finds to transform.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selected {
    /// Nothing is selected, or there is no view.
    Nothing,
    /// The selection has several ranges: a multiple selection, or a
    /// rectangle over more than one line, empty carets among its ranges
    /// included. Scintilla copies such a selection as its ranges joined
    /// by line ends, and a transform of that has no one place to go
    /// back to, so [`replace_selection`] writes nothing then, and a
    /// plugin should say so rather than act. Notepad++'s mimeTools
    /// does nothing for such a selection (measured, 8.9.9.1).
    SeveralRanges,
    /// The one range's bytes. A rectangle on one line is one range.
    Bytes(Vec<u8>),
}

/// The active selection, for a transform that replaces it with
/// [`replace_selection`]: its bytes when it is one range, or why there
/// is nothing to transform.
///
/// A selection of several ranges is refused rather than read: Scintilla
/// copies such a selection as its ranges joined by line ends, and the
/// result of transforming that has no one place to go back to. Written
/// over the main range, it would leave the other ranges as they were;
/// written over the span from the first range to the last, as
/// `SCI_GETSELECTIONSTART`..`SCI_GETSELECTIONEND` give it for a
/// rectangle, it would replace the unselected text between them too.
#[must_use]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn selection(sci: Hwnd) -> Selected {
    if sci.is_null() {
        return Selected::Nothing;
    }
    match selection_ranges(sci) {
        1 => {}
        // A count Scintilla never gives, as a message that reached no
        // view answers: nothing to work on.
        n if n < 1 => return Selected::Nothing,
        _ => return Selected::SeveralRanges,
    }
    let bytes = get_selection_bytes(sci);
    if bytes.is_empty() {
        Selected::Nothing
    } else {
        Selected::Bytes(bytes)
    }
}

/// How many ranges the selection in `sci` has (`SCI_GETSELECTIONS`):
/// at least 1 for any view, a bare caret included, and 0 when the
/// message reached none.
fn selection_ranges(sci: Hwnd) -> isize {
    // SAFETY: a pure query, no pointer arguments.
    unsafe { SendMessageW(sci, SCI_GETSELECTIONS, 0, 0) }
}

/// Read the active selection as raw bytes via `SCI_GETSELTEXT`.
///
/// A selection of several ranges comes back as its ranges joined by
/// line ends, which [`replace_selection`] cannot put back; a transform
/// reads the selection through [`selection`], which refuses one.
///
/// Two-phase: first call with null `text` gets the length; second
/// call with a sized buffer fills it. Scintilla 5 returns the byte
/// count of the selection (without the NUL); we allocate `len + 1`
/// so Scintilla can write its own terminator into the trailing
/// byte, then truncate it off before returning.
///
/// Hardened with `usize::try_from` + `checked_add` so a
/// pathological `isize::MAX` return on a 32-bit target can't
/// underflow into an undersized buffer — defense in depth, since
/// Code++ targets `x86_64` today and Scintilla returns sane values
/// for any real document.
///
/// **No TOCTOU between length and fill.** The two-phase
/// `SCI_GETSELTEXT` call structure superficially looks racy
/// (length-then-fill could read different selection sizes if
/// something edited the buffer in between), but Scintilla and
/// the SDK both run on the host's single UI thread *and* this
/// helper is invoked only from menu callbacks the host
/// dispatches synchronously inside its own `wnd_proc`. No other
/// code path can mutate the selection mid-call. If a future
/// path ever calls this off the UI thread or across an `await`
/// boundary, the assumption breaks and the fill could overflow
/// the buffer — flag it then.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn get_selection_bytes(sci: Hwnd) -> Vec<u8> {
    if sci.is_null() {
        return Vec::new();
    }
    // SAFETY: passing wparam=0, lparam=0 to SCI_GETSELTEXT asks
    // for the length only and writes nothing through any pointer.
    let len = unsafe { SendMessageW(sci, SCI_GETSELTEXT, 0, 0) };
    if len <= 0 {
        return Vec::new();
    }
    let Ok(len_us) = usize::try_from(len) else {
        return Vec::new();
    };
    let Some(alloc) = len_us.checked_add(1) else {
        return Vec::new();
    };
    let mut buf = vec![0u8; alloc];
    // SAFETY: `buf.as_mut_ptr()` is valid for `alloc` bytes
    // (= `len_us + 1`). Scintilla writes the selection content
    // followed by a NUL terminator into the buffer, totalling
    // `len_us + 1` bytes — see the no-TOCTOU note in the
    // function-level doc-comment above for why the length read
    // by the prior call is still authoritative when this fill
    // call runs.
    unsafe {
        SendMessageW(sci, SCI_GETSELTEXT, 0, buf.as_mut_ptr() as isize);
    }
    buf.truncate(len_us);
    buf
}

/// Replace the active selection with `bytes`.
///
/// Uses the `SCI_SETTARGETRANGE` then `SCI_REPLACETARGET` pair so
/// the replacement is binary-safe: `SCI_REPLACETARGET` takes an
/// explicit length, whereas `SCI_REPLACESEL` reads its `lparam` as
/// a NUL-terminated C string and would silently truncate at the
/// first interior `\0`. Matters for any decode path (HEX, Base64,
/// Quoted-Printable) that can produce embedded NULs.
///
/// Writes nothing unless the selection is one range (see
/// [`Selected::SeveralRanges`]): for several, the target range would be
/// the main range alone, or for a rectangle the whole span from its first
/// line to its last, unselected text included. The two plugins in the
/// tree read through [`selection`] and never get here with several, so
/// this check is for a plugin that reads with [`get_selection_bytes`].
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn replace_selection(sci: Hwnd, bytes: &[u8]) {
    if sci.is_null() || selection_ranges(sci) != 1 {
        return;
    }
    // SAFETY: pure queries, no pointer arguments.
    let (start, end) = unsafe {
        (
            SendMessageW(sci, SCI_GETSELECTIONSTART, 0, 0),
            SendMessageW(sci, SCI_GETSELECTIONEND, 0, 0),
        )
    };
    // SAFETY: SCI_SETTARGETRANGE takes wparam=start, lparam=end as
    // document positions. No pointer arguments. The
    // `start as usize` cast is intentional — Scintilla document
    // positions are non-negative isize values; the lint
    // suppression is local.
    #[allow(clippy::cast_sign_loss)]
    let start_usize = start as usize;
    unsafe {
        SendMessageW(sci, SCI_SETTARGETRANGE, start_usize, end);
    }
    // SAFETY: SCI_REPLACETARGET reads `wparam` bytes from `lparam`.
    // `bytes.as_ptr()` is valid for `bytes.len()` bytes for the
    // duration of the call; Scintilla doesn't retain the pointer.
    unsafe {
        SendMessageW(sci, SCI_REPLACETARGET, bytes.len(), bytes.as_ptr() as isize);
    }
}

/// The line ending of the document in `sci`, as bytes: what a plugin
/// writes between the lines it inserts so they match the rest of the
/// file. `\r\n` when `sci` is null or the mode is unknown, the
/// default on Windows.
#[must_use]
// `sci` is a window handle the host routes a message to, never
// dereferenced here, which the lint cannot tell from a data pointer.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn document_eol(sci: Hwnd) -> &'static [u8] {
    if sci.is_null() {
        return eol_bytes(-1);
    }
    // SAFETY: a pure query, no pointer arguments.
    eol_bytes(unsafe { SendMessageW(sci, SCI_GETEOLMODE, 0, 0) })
}

/// The bytes of a Scintilla EOL mode, as [`document_eol`] answers it.
fn eol_bytes(mode: isize) -> &'static [u8] {
    match mode {
        1 => b"\r",
        2 => b"\n",
        _ => b"\r\n",
    }
}

// ---- Status bar -------------------------------------------------

/// Resolve buffer `id` (as carried in an `NPPN_*` notification's
/// `nmhdr.idFrom`) to its full path name via
/// `NPPM_GETFULLPATHFROMBUFFERID`: its file, or for an untitled buffer
/// its name (`new 1`), as Notepad++ answers. Asked as the message's
/// contract says: the length first, then the path into a buffer of that
/// plus one, which is how a path longer than `MAX_PATH` is answered.
/// `None` when the host does not know the id, will not write the path
/// whole, or `setInfo` hasn't run yet.
///
/// The interesting caller is a `beNotified` handler: Notepad++
/// delivers `NPPN_FILEBEFORECLOSE` while the buffer is still open,
/// and Code++ does the same, so this resolves from inside that
/// handler — which is the only moment a plugin can learn *which*
/// file is closing.
#[must_use]
pub fn buffer_path(id: usize) -> Option<String> {
    let npp = NPP_HANDLE.load(Ordering::Acquire);
    if npp.is_null() {
        return None;
    }
    // SAFETY: a NULL lParam asks only for the length; nothing is
    // written. `id` is passed by value.
    let len = unsafe { SendMessageW(npp, NPPM_GETFULLPATHFROMBUFFERID, id, 0) };
    let len = usize::try_from(len)
        .ok()
        .filter(|&len| (1..=MAX_PATH_UNITS).contains(&len))?;
    let mut buf = vec![0u16; len + 1];
    // SAFETY: `buf` is a live, writable wide buffer of the probe's
    // answer plus one, the size the message's contract requires, sent
    // straight after the probe, as the host requires to write a path
    // longer than `MAX_PATH`.
    let written = unsafe {
        SendMessageW(
            npp,
            NPPM_GETFULLPATHFROMBUFFERID,
            id,
            buf.as_mut_ptr() as isize,
        )
    };
    if written <= 0 {
        return None;
    }
    let end = buf.iter().position(|&u| u == 0).unwrap_or(buf.len());
    if end == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..end]))
}

/// The id of the buffer in front (`NPPM_GETCURRENTBUFFERID`), the one the
/// current Scintilla view shows. `None` before `setInfo` has run, and
/// when the host has no buffer.
///
/// What a handler of a per-buffer notification compares `nmhdr.idFrom`
/// with before it touches the view: a notification about a buffer names
/// that buffer, which need not be the one in front.
#[must_use]
pub fn current_buffer_id() -> Option<usize> {
    let npp = NPP_HANDLE.load(Ordering::Acquire);
    if npp.is_null() {
        return None;
    }
    // SAFETY: the message takes no pointers.
    let id = unsafe { SendMessageW(npp, NPPM_GETCURRENTBUFFERID, 0, 0) };
    usize::try_from(id).ok().filter(|&id| id != 0)
}

/// Set the host status bar's "doc-type" pane (slot 0) to the given
/// text. Plugins drive this for transient feedback ("no selection",
/// "wrote /path/foo.html", etc.); the host's own status update
/// repaints the standard fields on the next chrome refresh.
///
/// No-op if `setInfo` hasn't run yet (`NPP_HANDLE` is null).
pub fn set_status(text: &str) {
    let npp = NPP_HANDLE.load(Ordering::Acquire);
    if npp.is_null() {
        return;
    }
    let wide: Vec<u16> = text.encode_utf16().chain(core::iter::once(0)).collect();
    // SAFETY: `wide.as_ptr()` is a valid NUL-terminated UTF-16
    // buffer for the duration of the call. NPPM_SETSTATUSBAR's
    // `lparam` is documented to take a `wchar_t*`.
    unsafe {
        SendMessageW(
            npp,
            NPPM_SETSTATUSBAR,
            STATUSBAR_DOC_TYPE,
            wide.as_ptr() as isize,
        );
    }
}

/// Run one of Notepad++'s menu commands, by its id in [`idm`], or the
/// plugin's own by its `cmd_id`: `NPPM_MENUCOMMAND`. The command has run
/// when this returns. An id the host has no command for does nothing.
pub fn run_menu_command(id: i32) {
    let npp = npp_handle();
    if npp.is_null() {
        return;
    }
    // SAFETY: the handle is the host's, and the message carries a number.
    unsafe { SendMessageW(npp, NPPM_MENUCOMMAND, 0, id as isize) };
}

/// Tick or untick one of this plugin's own menu items —
/// [`NPPM_SETMENUITEMCHECK`]. `cmd_id` is the id the host wrote into the
/// item's `FuncItem` at load. A click never ticks an item by itself, so
/// this is how a "Show Panel" style item stays in step with the panel.
///
/// No-op if `setInfo` hasn't run yet (`NPP_HANDLE` is null), or for a
/// negative id, which no `FuncItem` carries.
pub fn set_menu_item_check(cmd_id: i32, checked: bool) {
    let npp = NPP_HANDLE.load(Ordering::Acquire);
    let Ok(cmd_id) = usize::try_from(cmd_id) else {
        return;
    };
    if npp.is_null() {
        return;
    }
    // SAFETY: both arguments are plain integers; the message
    // dereferences nothing.
    unsafe {
        SendMessageW(npp, NPPM_SETMENUITEMCHECK, cmd_id, isize::from(checked));
    }
}

// ---- Code++ host services (export dialog + clipboard) -----------
//
// These wrap the two Code++ extension messages so a plugin never has
// to touch the platform's Save-As dialog or clipboard directly — the
// host does the OS-specific work, which is what keeps the plugin
// portable across Win32 / GTK / Cocoa. See `codepp_plugin_host::codepp_ext`.

/// Ask the host to write `data` to a user-picked path via a native
/// Save-As dialog. `suggested_name` pre-fills the dialog's file name;
/// `kind` is one of [`EXPORT_KIND_HTML`] / [`EXPORT_KIND_RTF`] /
/// [`EXPORT_KIND_OTHER`] (dialog filter + default extension). The host
/// shows the dialog, writes the bytes, and reports the outcome on the
/// status bar.
///
/// Fire-and-forget: the dialog runs *after* this call returns, so the
/// return value is only whether the host **accepted** the request
/// (`true`), never the chosen path or the write result. No-op returning
/// `false` if `setInfo` hasn't run yet (`NPP_HANDLE` null) or `data` is
/// empty.
pub fn export_save_dialog(data: &[u8], suggested_name: &str, kind: u32) -> bool {
    let npp = NPP_HANDLE.load(Ordering::Acquire);
    if npp.is_null() || data.is_empty() {
        return false;
    }
    let name: Vec<u16> = suggested_name
        .encode_utf16()
        .chain(core::iter::once(0))
        .collect();
    let req = codepp_plugin_host::ExportSaveRequest {
        data: data.as_ptr(),
        data_len: data.len(),
        suggested_name: name.as_ptr(),
        kind,
    };
    // SAFETY: `req` and every buffer it points at (`data`, `name`)
    // outlive this synchronous `SendMessage`; the host copies the bytes
    // out before returning and retains no pointer past the call.
    let r = unsafe {
        SendMessageW(
            npp,
            codepp_plugin_host::CODEPPM_EXPORTSAVEDIALOG,
            0,
            core::ptr::addr_of!(req) as isize,
        )
    };
    r != 0
}

/// Put one or more clipboard formats on the system clipboard in a
/// single operation, so a pasting app can pick whichever it
/// understands. Each entry is `(format, bytes)` where `format` is one
/// of [`CLIP_FORMAT_PLAIN`] / [`CLIP_FORMAT_HTML`] / [`CLIP_FORMAT_RTF`]
/// and the host maps it to the platform's native clipboard type.
///
/// Runs synchronously (no dialog) and returns `true` if the clipboard
/// now holds the payload. No-op returning `false` if `setInfo` hasn't
/// run yet or `payloads` is empty.
pub fn set_clipboard(payloads: &[(u32, &[u8])]) -> bool {
    let npp = NPP_HANDLE.load(Ordering::Acquire);
    if npp.is_null() || payloads.is_empty() {
        return false;
    }
    let entries: Vec<codepp_plugin_host::ClipEntry> = payloads
        .iter()
        .map(|(format, bytes)| codepp_plugin_host::ClipEntry {
            format: *format,
            data: bytes.as_ptr(),
            data_len: bytes.len(),
        })
        .collect();
    let req = codepp_plugin_host::ClipboardSetRequest {
        count: entries.len(),
        entries: entries.as_ptr(),
    };
    // SAFETY: `req`, the `entries` vec, and every slice each entry
    // points at outlive this synchronous `SendMessage`; the host copies
    // every payload out before returning.
    let r = unsafe {
        SendMessageW(
            npp,
            codepp_plugin_host::CODEPPM_SETCLIPBOARD,
            0,
            core::ptr::addr_of!(req) as isize,
        )
    };
    r != 0
}

#[cfg(test)]
mod abi_lock {
    //! The `NPPM_*` / `NPPN_*` values above are hand-copied from the
    //! host rather than re-exported, so a plugin depends only on the
    //! SDK's small surface. That makes silent drift possible; these
    //! pin each copy to the host's definition, which is itself pinned
    //! to the public header by `nppmsg_constants_match_header`.
    use codepp_plugin_host::dispatch as host;

    #[test]
    fn sdk_message_constants_match_the_host() {
        assert_eq!(super::NPPMSG, host::NPPMSG);
        assert_eq!(
            super::NPPM_GETCURRENTSCINTILLA,
            host::NPPM_GETCURRENTSCINTILLA
        );
        assert_eq!(super::NPPM_SETSTATUSBAR, host::NPPM_SETSTATUSBAR);
        assert_eq!(
            super::NPPM_GETFULLPATHFROMBUFFERID,
            host::NPPM_GETFULLPATHFROMBUFFERID
        );
        assert_eq!(super::NPPN_FIRST, host::NPPN_FIRST);
        assert_eq!(super::NPPN_TBMODIFICATION, host::NPPN_TBMODIFICATION);
        assert_eq!(super::NPPN_FILEBEFORECLOSE, host::NPPN_FILEBEFORECLOSE);
        assert_eq!(super::NPPM_DMMREGASDCKDLG, host::NPPM_DMMREGASDCKDLG);
        assert_eq!(super::NPPM_DMMSHOW, host::NPPM_DMMSHOW);
        assert_eq!(super::NPPM_DMMHIDE, host::NPPM_DMMHIDE);
        assert_eq!(super::NPPM_DMMUPDATEDISPINFO, host::NPPM_DMMUPDATEDISPINFO);
        assert_eq!(super::NPPM_DMMVIEWOTHERTAB, host::NPPM_DMMVIEWOTHERTAB);
        assert_eq!(super::NPPM_SETMENUITEMCHECK, host::NPPM_SETMENUITEMCHECK);
    }

    /// The `DMN_*` codes live in the host's `ffi` module rather than
    /// `dispatch` (they are notification codes, not message ids), so they
    /// get their own test rather than joining the block above.
    #[test]
    fn sdk_dmn_notifications_match_the_host() {
        assert_eq!(super::DMN_CLOSE, codepp_plugin_host::DMN_CLOSE);
        assert_eq!(super::DMN_DOCK, codepp_plugin_host::DMN_DOCK);
        assert_eq!(super::DMN_FLOAT, codepp_plugin_host::DMN_FLOAT);
        assert_eq!(super::DMN_SWITCHIN, codepp_plugin_host::DMN_SWITCHIN);
        assert_eq!(super::DMN_SWITCHOFF, codepp_plugin_host::DMN_SWITCHOFF);
        assert_eq!(
            super::DMN_FLOATDROPPED,
            codepp_plugin_host::DMN_FLOATDROPPED
        );
    }
}

#[cfg(test)]
mod eol_tests {
    use super::{document_eol, eol_bytes, SCI_GETEOLMODE};

    /// The vendored Scintilla's header, which the numbers below are
    /// pinned to.
    const SCINTILLA_H: &str =
        include_str!("../../scintilla-sys/vendor/scintilla/include/Scintilla.h");

    #[test]
    fn each_eol_mode_writes_its_own_line_ending() {
        for (define, bytes) in [
            ("SC_EOL_CRLF", &b"\r\n"[..]),
            ("SC_EOL_CR", b"\r"),
            ("SC_EOL_LF", b"\n"),
        ] {
            let line = format!("#define {define} ");
            let mode: isize = SCINTILLA_H
                .lines()
                .find_map(|l| l.strip_prefix(&line))
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or_else(|| panic!("{define} not in Scintilla.h"));
            assert_eq!(eol_bytes(mode), bytes, "{define}");
        }
        // A whole line, so that 2030 is not taken for the start of a
        // longer number, and through `lines`, which reads the header
        // the same whether it was checked out with LF or CRLF: the
        // submodule's files are outside this repository's
        // `.gitattributes`.
        let define = format!("#define SCI_GETEOLMODE {SCI_GETEOLMODE}");
        assert!(SCINTILLA_H.lines().any(|l| l == define), "{define}");
        // A mode Scintilla does not have is the Windows default.
        assert_eq!(eol_bytes(7), b"\r\n");
    }

    #[test]
    fn no_view_is_the_windows_default() {
        assert_eq!(document_eol(core::ptr::null_mut()), b"\r\n");
    }

    #[test]
    fn the_selection_count_is_scintillas() {
        let define = format!("#define SCI_GETSELECTIONS {}", super::SCI_GETSELECTIONS);
        assert!(SCINTILLA_H.lines().any(|l| l == define), "{define}");
    }

    #[test]
    fn no_view_has_nothing_selected() {
        assert_eq!(
            super::selection(core::ptr::null_mut()),
            super::Selected::Nothing
        );
    }
}
