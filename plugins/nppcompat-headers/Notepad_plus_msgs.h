/*
 * Notepad_plus_msgs.h — NPPM_* host-control and NPPN_* notification
 * message numbers for Notepad++-compatible plugins.
 *
 * Part of Code++ (https://git.fiedler.live/tux/code-plus-plus).
 *
 * This header is an independent reimplementation of the Notepad++
 * plugin ABI. No source has been copied from Notepad++ or its plugin
 * SDK. The ABI surface defined here — message numbers, struct
 * layouts, function signatures, and behavior contracts — is not
 * protected by copyright; the original header source is, and is
 * therefore not used.
 *
 * Code++ is licensed under the MIT License. See LICENSE at the
 * repository root for the full text.
 *
 * Copyright (c) 2026 Max Fiedler and Code++ contributors.
 *
 * The constants below are organized by purpose. Coverage in Code++ is
 * staged: Phase 3 ships the messages tagged "v1" inline; later phases
 * fill in the rest. Plugins that send an unimplemented NPPM_* receive
 * 0 and a tracing warning is logged on the host side, so a plugin
 * compiled against this header always *links* — Code++ surfaces
 * unsupported features at runtime rather than at plugin-build time.
 *
 * The authoritative coverage matrix lives in `docs/nppm-coverage.md`.
 */

#ifndef CODEPP_NPPCOMPAT_NOTEPAD_PLUS_MSGS_H
#define CODEPP_NPPCOMPAT_NOTEPAD_PLUS_MSGS_H

#include <windows.h>

/*
 * Base message numbers.
 *
 *   NPPMSG    — host-control messages plugins SEND to the main window.
 *   NPPN_FIRST — notification codes Code++ delivers to plugins via
 *                beNotified()'s SCNotification.nmhdr.code.
 *
 * Both bases are stable across the entire Notepad++ plugin ecosystem;
 * Code++ matches them so existing binary plugins resolve our messages
 * to the same numbers they were compiled against.
 *
 * Paths a plugin passes: every message that takes a path or a name to
 * match whole (NPPM_DOOPEN, NPPM_SAVECURRENTFILEAS, NPPM_SAVEFILE,
 * NPPM_RELOADFILE, NPPM_SWITCHTOFILE, the session messages, and
 * NPPM_LAUNCHFINDINFILESDLG) reads it up to 32,767 TCHARs, the NUL not
 * counted: Windows' longest path. A longer one, one that is not valid
 * UTF-16, an empty one and a kernel-range pointer are refused, and the
 * message acts on nothing. Notepad++ opens no file whose path is 259
 * TCHARs or more; Code++ does, so a plugin may pass one back. Until
 * Phase 5 these messages read a path only up to MAX_PATH and acted on
 * what they had read, a path cut short that named another file.
 */
#define NPPMSG     (WM_USER + 1000)

/*
 * NPPN_FIRST is intentionally bare 1000 — *not* relative to WM_USER.
 * Notification codes travel through `SCNotification.nmhdr.code`, which
 * is a Scintilla-defined identifier space, not a Win32 message
 * number. Plugins compiled against the public ABI use 1000; matching
 * keeps the binary contract.
 */
#define NPPN_FIRST 1000

/* ------------------------------------------------------------------ */
/* NPPM_* — host-control messages (plugin -> Code++ main window)      */
/* ------------------------------------------------------------------ */

/* Buffer / view queries -------------------------------------------- */

/* v1: writes which view is in front through lParam, an int*: MAIN_VIEW
 *     or SUB_VIEW. Its handle is the NppData one of that view. Returns
 *     TRUE; FALSE, writing nothing, for a NULL lParam. Until Phase 5
 *     Code++ always wrote MAIN_VIEW and returned 0. */
#define NPPM_GETCURRENTSCINTILLA          (NPPMSG + 4)
/* v1: writes the active buffer's lang-type id (LangType) through
 *     lParam, an int*, and returns TRUE; FALSE, writing nothing, for a
 *     NULL lParam, and FALSE, writing L_TEXT, with no current buffer. A
 *     buffer in any User Defined Language is L_USER;
 *     NPPM_GETLANGUAGENAME with L_USER names the language. */
#define NPPM_GETCURRENTLANGTYPE           (NPPMSG + 5)
/* v1: sets the active buffer's lang-type id to lParam; a negative one
 *     is refused (FALSE). L_USER names no particular User Defined
 *     Language: TRUE, changing nothing, on a buffer already in one, so
 *     writing back what was read changes nothing; FALSE on any other.
 *     Switch a buffer to a User Defined Language with NPPM_MENUCOMMAND
 *     (see NPPM_GETNBUSERLANG). */
#define NPPM_SETCURRENTLANGTYPE           (NPPMSG + 6)
/* v2: the number of open buffers, an untitled one included.
 *     wParam: not used.
 *     lParam: the selector, ALL_OPEN_FILES, PRIMARY_VIEW or
 *             SECOND_VIEW; any other answers 0.
 *     A view with no tab is hidden, the second one until a tab is moved
 *     to it. As in Notepad++, a hidden view holds an empty "new 1" of
 *     its own, which ALL and that view's selector count. Until
 *     Phase 5 Code++ read the selector from wParam, left untitled
 *     buffers out, and had no second-view buffer. */
#define NPPM_GETNBOPENFILES               (NPPMSG + 7)
/* v2: fills wParam (TCHAR**) with the full path names of the open
 *     buffers, as NPPM_GETFULLPATHFROMBUFFERID answers them: an
 *     untitled buffer's name ("new 1") included.
 *     wParam: pointer to caller-allocated array of TCHAR* slots,
 *             each pointing to a buffer of at least MAX_PATH wide
 *             chars. NULL returns 0; count with NPPM_GETNBOPENFILES.
 *     lParam: array capacity (slot count).
 *     Both views' buffers, the main view's first; the -PRIMARY /
 *     -SECOND aliases below name one view's each. Return value is
 *     the number of slots actually written, NOT the count
 *     attempted: a slot whose plugin-allocated pointer is NULL is
 *     logged and skipped, and the return reflects the gap. A path
 *     too long for MAX_PATH, or not valid Unicode, is written as an
 *     empty string, never cut short. A negative wParam, a
 *     kernel-range pointer, returns 0. Notepad++'s header marks
 *     this message deprecated, in favour of NPPM_GETBUFFERIDFROMPOS
 *     and NPPM_GETFULLPATHFROMBUFFERID. Until Phase 5 Code++ left
 *     untitled buffers out and answered a NULL wParam with the
 *     count. */
#define NPPM_GETOPENFILENAMES             (NPPMSG + 8)
/* v3: register or unregister a plugin-owned modeless-dialog
 *     HWND with the host's message pump. The pump consults each
 *     registered HWND via `IsDialogMessageW` so Tab / Enter /
 *     Esc / mnemonic handling works inside the dialog.
 *     wParam: MODELESSDIALOGADD (0) or MODELESSDIALOGREMOVE (1).
 *     lParam: HWND of the dialog.
 *     Returns: lParam on success (the upstream "echo HWND back
 *             so the call can chain" idiom), 0 on bad args.
 *     CONTRACT: the plugin owns the dialog's lifetime and MUST
 *     call REMOVE before destroying the HWND. The pump's
 *     `IsWindow` guard before each `IsDialogMessageW` call
 *     turns a forgotten REMOVE into a clean miss instead of
 *     UB on a freed handle, but plugins should not rely on
 *     that defensive backstop.
 *     On macOS lParam is an NSWindow*. Registering changes
 *     nothing there — AppKit moves focus within every window
 *     itself, and the host's plugin shortcuts fire only in its
 *     main window — so the host checks that the handle is a
 *     window that is not one of its own and answers it. REMOVE
 *     does not look at what the pointer points at: it refuses
 *     only the handles the host knows without doing so — null,
 *     the npp handle, a Scintilla view it made — and answers any
 *     other.
 *     On Linux (GTK) lParam is a GtkWindow*. GTK, too, moves
 *     focus within every window itself, and the host's
 *     accelerators belong to its main window, so nothing is
 *     routed. Instead registering makes the dialog transient for
 *     the host's main window when it has no transient parent of
 *     its own, so the window manager keeps it above the editor:
 *     what a Windows plugin gets by creating its dialog with the
 *     npp handle as owner, which on GTK is not a window. Register
 *     before the dialog is first shown, so the link is in place
 *     when it maps — a dialog positioned with
 *     GTK_WIN_POS_CENTER_ON_PARENT then opens centred on the main
 *     window — and unset it after registering to keep the dialog
 *     independent. The host refuses its own windows (the main
 *     window, its floating dock windows, the dock's drop hint).
 *     REMOVE is answered as on macOS, and leaves the transient
 *     link as it is. */
#define NPPM_MODELESSDIALOG               (NPPMSG + 12)
/* Selectors for NPPM_MODELESSDIALOG's wParam. */
#ifndef MODELESSDIALOGADD
#define MODELESSDIALOGADD     0
#endif
#ifndef MODELESSDIALOGREMOVE
#define MODELESSDIALOGREMOVE  1
#endif

/*
 * Plugin-supplied session-write payload. Used by NPPM_SAVESESSION:
 * the plugin allocates this struct, fills in the destination path
 * and the file list, then sends a pointer to it as lParam.
 *
 * Layout matches Notepad++'s `sessionInfo` struct verbatim — same
 * field order, same C types — so a plugin that includes both this
 * header and the upstream N++ header sees the same wire format.
 *
 * Field semantics:
 *   - sessionFilePathName: wide path of the destination XML file.
 *     Must be non-null and null-terminated.
 *   - nbFile: count of valid entries in `files`. Negative values
 *     are rejected by the host; positive values are bounded at
 *     1024 (defensive cap against malformed plugin input).
 *   - files: array of `nbFile` wide-string pointers. Null entries
 *     are skipped without aborting the iteration.
 */
#ifndef NPP_SESSION_INFO_DEFINED
#define NPP_SESSION_INFO_DEFINED
typedef struct sessionInfo_ {
    TCHAR* sessionFilePathName;
    int    nbFile;
    TCHAR** files;
} sessionInfo;
#endif

/* Session ----------------------------------------------------------- */

/* v2: count of files in the Notepad++ session file at lParam: those of
 *     the main view and of the second, one that was in both counted
 *     twice, as Notepad++ counts them (measured, 8.9.9.1).
 *     wParam: unused. lParam: TCHAR* path to a session file.
 *     Returns: file count, or 0 on parse failure (or for an empty
 *     session). A file an earlier Code++ wrote in its own format for
 *     these messages is still read; that format was the only one until
 *     Phase 5. */
#define NPPM_GETNBSESSIONFILES            (NPPMSG + 13)
/* v2: write file paths from a session-XML into a plugin-allocated
 *     TCHAR** array.
 *     wParam: TCHAR** array of plugin-allocated buffers, each at
 *             least MAX_PATH wide chars. The main view's files come
 *             first, then the second's.
 *     lParam: TCHAR* path to the session file.
 *     Returns: 1 on success, 0 on bad arguments (a NULL or
 *     negative wParam or lParam among them) / parse failure.
 *     Plugins should call NPPM_GETNBSESSIONFILES first to size the
 *     array. A path too long for MAX_PATH, or not valid Unicode, is
 *     written as an empty string, never cut short. */
#define NPPM_GETSESSIONFILES              (NPPMSG + 14)
/* v2: write a Notepad++ session file containing the supplied file
 *     list, all in the main view.
 *     wParam: unused.
 *     lParam: pointer to a `sessionInfo` struct (path + count +
 *             TCHAR** array of file paths).
 *     Returns: lParam (the original pointer) on success — same
 *     "you can chain the call" idiom Notepad++ uses; 0 on bad
 *     args or write failure. The host enforces a count cap of
 *     1024 to bound the per-call allocation. */
#define NPPM_SAVESESSION                  (NPPMSG + 15)
/* v2: write a Notepad++ session file at lParam with every file open
 *     in each view, one in both views in both lists, and with each
 *     view's caret and the tab in front. Untitled tabs are excluded, as
 *     in Notepad++. `activeIndex` counts the files written; Notepad++
 *     counts its untitled tabs too (measured, 8.9.9.1).
 *     wParam: unused. lParam: TCHAR* destination path.
 *     Returns: 1 on success, 0 on I/O failure. Notepad++ returns lParam
 *     on success. */
#define NPPM_SAVECURRENTSESSION           (NPPMSG + 16)

/* Multi-view (split-view) — primary / secondary --------------------- */

/* v2: NPPM_GETOPENFILENAMES for the main view's buffers only. */
#define NPPM_GETOPENFILENAMESPRIMARY      (NPPMSG + 17)
/* v2: NPPM_GETOPENFILENAMES for the second view's buffers only.
 *     While that view is hidden it holds an empty "new 1" of its own,
 *     as in Notepad++, so given an array of at least one slot this
 *     writes "new 1" and returns 1. Until Phase 5 it wrote nothing and
 *     returned 0. */
#define NPPM_GETOPENFILENAMESSECOND       (NPPMSG + 18)

/* Scintilla handle management -------------------------------------- */

/* v3: create a fresh Scintilla control as a child of the
 *     plugin-supplied parent HWND (lParam). wParam is unused.
 *     Returns the new HWND as LRESULT, or 0 on failure (dead
 *     parent, CreateWindowExW failure). Plugin owns the
 *     new control's lifetime — it MUST DestroyWindow before
 *     the parent goes away.
 *     A NULL lParam is the host's own window, as in Notepad++
 *     ("otherwise the parent window is Notepad++"), and is
 *     taken exactly as the npp handle is for lParam. On Windows
 *     that makes a hidden, zero-sized child of the main window
 *     (Notepad++ 8.9.8.1, measured, makes the same child, 100 by
 *     100), which goes with the main window at exit unless the
 *     plugin destroys it first. Its notifications go to the main
 *     window, which passes them on to every plugin's beNotified
 *     with nmhdr.hwndFrom the control, as Notepad++ does
 *     (measured; PluginInterface.h has the contract). Until
 *     Phase 5 Code++ passed them to nobody. On macOS and Linux, where
 *     the npp handle is no window, NULL makes a view or widget
 *     in no window or container, as described below. Until
 *     Phase 5 a NULL lParam answered 0 on every platform. A
 *     negative lParam still answers 0.
 *     The control is initialised with
 *     SCI_SETCODEPAGE = SC_CP_UTF8 so it inherits the host's
 *     UTF-8-internal invariant; plugins are free to override
 *     that and any other Scintilla setting via direct
 *     SendMessage calls (or via SCI_GETDIRECTFUNCTION /
 *     SCI_GETDIRECTPOINTER for the hot-path direct-call API).
 *     On macOS lParam is an NSView*, and the answer is a
 *     ScintillaView* inside it, hidden and zero-sized for the
 *     plugin to size (setFrame:, an autoresizing mask) and show
 *     (setHidden:NO). The npp handle as lParam, or NULL, makes
 *     a view in no window: a text buffer driven through SCI_*
 *     alone, or placed by the plugin later. The parent must be the
 *     plugin's own — a view in the host's main window or a
 *     floating dock window is refused unless it is inside the
 *     plugin's docked panel. The host keeps every view it makes
 *     for the rest of the process, as Notepad++ keeps the
 *     Scintillas it makes for plugins until it exits, and makes
 *     at most 16 per plugin and 64 in all. A view's
 *     notifications reach the plugin's messageProc as
 *     WM_NOTIFY: wParam the view's control id
 *     (SCI_SETIDENTIFIER, 0 by default), lParam an
 *     SCNotification whose nmhdr.hwndFrom is the view. The
 *     plugin told is the one that asked for the view,
 *     wherever on the main thread it asked from — an action,
 *     a timer or another handler of its own counts as much as
 *     a command — since a plugin's messages reach the host by
 *     a route of its own (for the first 128 plugins the host
 *     finds; past those, only while Code++ is calling the
 *     plugin). After
 *     each of a view's paints, a scroll width narrower than its
 *     text area is widened to it, so the blank area right of a
 *     short line takes the mouse as it does on Windows; that
 *     width follows the view back down while nothing else has
 *     changed it, and SCI_GETSCROLLWIDTH reads it. A width set
 *     at least as wide is left as set, unless it equals the
 *     width the host last installed, which the host cannot tell
 *     from its own.
 *     On Linux (GTK) lParam is a GtkContainer*, and the answer
 *     is a Scintilla GtkWidget* added to it with the container's
 *     plain add, hidden, for the plugin to show
 *     (gtk_widget_show). Scintilla asks for next to no room, so
 *     a GtkBox packs it all but invisible unless the plugin sets
 *     hexpand / vexpand on it. A container that turns the widget
 *     away for a reason of its own (a GtkMenu takes only menu
 *     items) leaves it in no container, still answered and
 *     routed; the npp handle as lParam, or NULL, makes a widget
 *     in no container too. The parent must be the plugin's own, as on
 *     macOS: a widget in the host's main window or a floating
 *     dock window is refused unless it is inside a plugin's dock
 *     panel, wherever that panel is, and so are the host's
 *     container around such a panel, a Scintilla widget, a
 *     GtkBin that already holds a child (a GtkComboBox or a
 *     GtkActionBar always does: it holds one of its own), and a
 *     GtkPaned that already holds two.
 *     The widget is the plugin's to destroy, with its container
 *     or on its own, as a Windows plugin destroys its control.
 *     Once it is destroyed, SCI_* sent to it answers 0, as
 *     SendMessage to a destroyed window does, its notifications
 *     stop, and its direct-call pair must not be used again. Nor
 *     may it be added to a container again, registered as a dock
 *     panel or shown: Scintilla would lay it out from parts its
 *     destruction took away, and the host refuses it wherever it
 *     is asked to take it. The
 *     host keeps a reference to it for the process, so its
 *     handle never comes to name another object, and a destroyed
 *     widget still counts against the caps: make one and reuse
 *     it. The caps and the notifications are as on macOS,
 *     nmhdr.hwndFrom being the widget; the plugin told is the
 *     one that asked for it, a GTK signal handler of its own
 *     included. Use a widget's
 *     direct-call pair on the UI thread only: Scintilla raises
 *     its notifications on the calling thread, and one raised on
 *     another thread ends the process. The scroll-width floor is
 *     not needed on GTK, but on each SCN_UPDATEUI the host holds
 *     the horizontal scroll offset within the scroll width — the
 *     widest line seen, once the plugin turns
 *     SCI_SETSCROLLWIDTHTRACKING on — as it does in its own view,
 *     which the mouse wheel could otherwise scroll past. The
 *     host adds the widget inside its own dispatch, so a handler
 *     that addition sets off, the container's add for one, runs
 *     where every NPPM_* is declined (answered 0), and so does
 *     the container's teardown if such a handler let go of it;
 *     and a parent named while the host is laying out its dock
 *     panels is refused. */
#define NPPM_CREATESCINTILLAHANDLE        (NPPMSG + 20)
/* v3: deprecated upstream. Returns TRUE and does nothing: destroy the
 *     control yourself, or leave it to go at exit. */
#define NPPM_DESTROYSCINTILLAHANDLE       (NPPMSG + 21)
/* v3: number of User Defined Languages the host has loaded. A
 *     non-NULL lParam, an int*, receives the command their rows count
 *     from, Notepad++'s IDM_LANG_USER (46180): NPPM_MENUCOMMAND with
 *     that + 1 + i switches the current buffer to the i-th of them,
 *     while the command stays below IDM_LANG_USER_LIMIT (46210). */
#define NPPM_GETNBUSERLANG                (NPPMSG + 22)
/* v2: returns the active tab index in the requested view.
 *     wParam: not used.
 *     lParam: the view, SUB_VIEW or else MAIN_VIEW, as Notepad++
 *             reads it (read from its source).
 *     Returns -1 when the view has no active tab or is hidden, as
 *     Code++'s second view always is. Until Phase 5 Code++ read the
 *     view from wParam. */
#define NPPM_GETCURRENTDOCINDEX           (NPPMSG + 23)

/* UI / menu / status bar ------------------------------------------- */

/* v1: lParam = const TCHAR*; sets the status-bar text. */
#define NPPM_SETSTATUSBAR                 (NPPMSG + 24)
/* v1: returns the menu HMENU for one of NPPMAINMENU / NPPPLUGINMENU. */
#define NPPM_GETMENUHANDLE                (NPPMSG + 25)
/* v2: convert the active buffer of the view at wParam (0 = primary,
 *     1 = secondary) to UTF-8 (no BOM). Code++'s Scintilla view is
 *     always UTF-8 internally; this is a metadata flip on the
 *     active tab's encoding, the same path as
 *     NPPM_SETBUFFERENCODING(id, UNI_COOKIE). Returns the new
 *     encoding numeric (UNI_COOKIE) on success, -1 if the view has
 *     no active buffer. A hidden view's is its own "new 1", as in
 *     Notepad++; until Phase 5 wParam 1 answered -1. */
#define NPPM_ENCODESCI                    (NPPMSG + 26)
/* v2: inverse of NPPM_ENCODESCI — convert the active buffer of the
 *     view at wParam to single-byte ANSI. Same metadata-flip path
 *     as NPPM_SETBUFFERENCODING(id, UNI_8BIT); the on-disk encoding
 *     becomes the system codepage on the next save. Returns the
 *     new encoding numeric (UNI_8BIT) on success, -1 if the view
 *     has no active buffer. */
#define NPPM_DECODESCI                    (NPPMSG + 27)
/* v1: activates the buffer at a position in a view.
 *     wParam: the view, MAIN_VIEW or SUB_VIEW; any other means the
 *             view in front.
 *     lParam: the position in that view.
 *     A hidden view cannot be switched to, so the position is then
 *     taken in the view in front. A position past the last tab of the
 *     other view brings that view to the front with the tab it shows.
 *     Returns TRUE whether or not a buffer was activated, as
 *     Notepad++ does. Until Phase 5 Code++ returned FALSE for the
 *     second view, any other view, and a position past the last
 *     buffer. */
#define NPPM_ACTIVATEDOC                  (NPPMSG + 28)

/* Find-in-files dialog --------------------------------------------- */

/* Open the Find in Files dialog with optional pre-fill.
 * wParam: TCHAR* directory (or NULL to leave the field unchanged).
 * lParam: TCHAR* filters   (or NULL to leave the field unchanged).
 * Each is read whole, as a path is (see the note at NPPMSG). An
 * empty string, and one that cannot be read whole, is treated as
 * NULL, so a single corrupt arg can't trash a good prefill on the
 * other arg, and a field is never filled with a cut directory or
 * filter. */
#define NPPM_LAUNCHFINDINFILESDLG         (NPPMSG + 29)

/* Docking / docked-dialog API (DM = "Docking Manager") -------------
 *
 * The host adopts the plugin's `hClient` HWND as the content of a
 * dock panel and re-parents it into whichever group container the
 * panel currently lives in; the plugin keeps ownership of the HWND.
 * Destroying it, or re-parenting it out of the host's windows, ends
 * the registration and closes the panel; registering again brings
 * it back (see Docking.h). The host also rewrites `hClient`'s window
 * styles
 * to those of a child window — a dialog created as a top-level
 * window would otherwise draw its own caption and border inside
 * the host's. See `Docking.h` for the `tTbData` struct, the `DWS_*`
 * style flags, and the `DMN_*` notification codes.
 *
 * Register from NPPN_TBMODIFICATION. The host restores its dock
 * arrangement before any plugin loads, so a panel the user had
 * docked last session already has a place waiting and is missing
 * only its content window; registering later leaves that place
 * empty until the plugin gets round to it. */

/* v3: show the panel previously registered for the `hClient`
 *     HWND in lParam (wParam unused). A panel that is already
 *     visible but behind another tab is brought to the front.
 *     On Windows `hClient` then takes keyboard focus, every time,
 *     even when the panel was already in front, as in Notepad++.
 *     On macOS the first view that accepts first responder, the
 *     `NSView*` itself or one inside it, takes it. On Linux the
 *     `GtkWidget*` or the first widget inside it that can take focus
 *     takes it, unless focus is inside the panel already.
 *     Returns 1 whatever lParam is, one no panel is registered for
 *     included, as Notepad++ does (measured in 8.9.8.1 for a window
 *     never registered, a handle that names none, NULL, -1 and a
 *     destroyed panel; its header says "Return TRUE"). Nothing
 *     happens for such a handle, and the answer cannot tell a plugin
 *     that its panel was shown; keep track of your own registrations.
 *     Until Phase 5 Code++ answered 0 for it. */
#define NPPM_DMMSHOW                      (NPPMSG + 30)
/* v3: hide the panel previously registered for the `hClient`
 *     HWND in lParam (wParam unused). Registration survives, and
 *     so does the panel's position — a subsequent NPPM_DMMSHOW
 *     reopens it where it was. The user clicking the panel's X
 *     routes through the same hide path (no DestroyWindow), after
 *     the plugin has been sent DMN_CLOSE. Returns 1 whatever
 *     lParam is, as NPPM_DMMSHOW does and as Notepad++ does, measured
 *     for the same handles. */
#define NPPM_DMMHIDE                      (NPPMSG + 31)
/* v3: refresh the panel's display info from the plugin's
 *     tTbData. wParam unused; lParam: registered hClient. The
 *     host re-reads the tTbData pointer it was given at
 *     registration, so that pointer and the strings it names must
 *     still be alive — see the lifetime note in Docking.h. A
 *     changed pszName moves the name NPPM_DMMGETPLUGINHWNDBYNAME
 *     and NPPM_DMMVIEWOTHERTAB find the panel by, as upstream
 *     does. The caption does not move: it is the name the panel's
 *     saved position is kept under, and a caption that followed
 *     every rename would lose the user's layout each time.
 *     Returns 1 whatever lParam is, as NPPM_DMMSHOW does and as
 *     Notepad++ does, measured for the same handles; for a handle no
 *     panel is registered for, nothing is read. */
#define NPPM_DMMUPDATEDISPINFO            (NPPMSG + 32)
/* v3: register a plugin's HWND as a dockable dialog. wParam
 *     unused; lParam: pointer to a `tTbData` (see Docking.h).
 *     The host restyles `hClient` as a child window, parks it,
 *     and stores the registration. The panel is then shown, unless
 *     the plugin is loading; see Docking.h.
 *     The tTbData pointer is retained, not copied, because
 *     NPPM_DMMUPDATEDISPINFO re-reads it — keep the struct and
 *     the strings it names alive for as long as the registration
 *     lasts. A stack temporary is a dangling pointer the moment
 *     this call returns.
 *     Returns 1 on success, 0 for null hClient / dead HWND /
 *     an hClient owned by another process or belonging to the
 *     host itself / a second window under a pszName and
 *     pszModuleName another registered window has / the host's
 *     per-session registration cap / a new pszName once the
 *     same pszModuleName has registered 8 distinct names in
 *     this session / on Windows, a registration made once the
 *     host has begun to quit. On Windows a registration that
 *     has ended (hClient destroyed, or re-parented out of the
 *     host's windows) is no duplicate, and neither is the
 *     same hClient registered again while it is docked: that
 *     refreshes the registration from the tTbData given now
 *     and returns 1, as Notepad++ returns 1 for it, unless it
 *     names another pszModuleName or the host can tell another
 *     plugin sent it, which return 0. See Docking.h for both.
 *     On Linux hClient is a GtkWidget* instead, and hIconTab a
 *     GdkPixbuf*; on macOS they are an NSView* and an NSImage*: see
 *     Docking.h for those contracts and for how the DMN_*
 *     notifications reach the plugin there. */
#define NPPM_DMMREGASDCKDLG               (NPPMSG + 33)
/* v2: open every file of the Notepad++ session file at lParam, each
 *     in the view it is listed in and with its caret, language and pin,
 *     and bring the tab in front of each view to the front. As in
 *     Notepad++ (measured, 8.9.9.1), the tabs already open stay, a file
 *     that is open stays in its view, and one listed for the second view
 *     that is open in the main one alone is then in both.
 *     wParam: unused. lParam: TCHAR* session path.
 *     Returns: 1 on a successful parse, 0 on read / parse failure, where
 *     Notepad++ shows a message or answers 1. */
#define NPPM_LOADSESSION                  (NPPMSG + 34)
/* v3: bring the dock panel named at lParam to the front of
 *     whatever container it shares (wParam unused). The name is
 *     the pszName the panel was registered with, matched exactly,
 *     case included, as Notepad++ matches it. A hidden panel is
 *     shown; a panel alone in its container is already frontmost,
 *     so the call succeeds and changes nothing. Focus moves to the
 *     panel as for NPPM_DMMSHOW.
 *     Returns 1 whether or not a panel by that name is registered,
 *     as Notepad++ does (measured), so the answer cannot tell a
 *     plugin its panel exists; keep track of your own registrations.
 *     Returns 0 only for a NULL or kernel-range lParam, which the
 *     host does not read. */
#define NPPM_DMMVIEWOTHERTAB              (NPPMSG + 35)

/* File operations -------------------------------------------------- */

/* v1: reload an open buffer from disk.
 *     wParam: TRUE to ask the user before discarding unsaved edits.
 *     lParam: TCHAR* the buffer's full path name, matched as
 *             NPPM_SWITCHTOFILE matches it: compared whole and
 *             regardless of ASCII case only, in a shown view, a
 *             buffer named exactly winning.
 *     Returns what NPPM_RELOADBUFFERID returns for that buffer. NULL, a
 *     name no shown buffer has and an untitled buffer answer FALSE, and
 *     nothing is reloaded or opened: use NPPM_DOOPEN to open a file. As
 *     Notepad++ 8.9.8.1 does, read from its source; until Phase 5 Code++
 *     reloaded the current buffer for NULL and opened a path no tab
 *     held. */
#define NPPM_RELOADFILE                   (NPPMSG + 36)
/* v1: bring an open buffer to the front by its full path name.
 *     lParam: TCHAR* the name NPPM_GETFULLPATHFROMBUFFERID answers for
 *             the buffer: a file's path, or an untitled buffer's name
 *             ("new 1"), compared whole and regardless of ASCII case
 *             only. No other spelling of a path matches: not forward
 *             slashes, not a relative path. A buffer named exactly
 *             wins over one whose name differs in ASCII case alone.
 *     Returns TRUE when a buffer in a shown view has that name, and
 *     FALSE otherwise. Never opens a file: use NPPM_DOOPEN for that. A
 *     hidden view's "new 1" is in no shown view, so it is never
 *     switched to. As Notepad++ 8.9.8.1 does, measured; until Phase 5
 *     Code++ opened a name it did not find as a file.
 *     The name is read whole, as a path is (see the note at
 *     NPPMSG), so a buffer whose path is longer than MAX_PATH is
 *     found too. */
#define NPPM_SWITCHTOFILE                 (NPPMSG + 37)
/* v1: save the active buffer. Returns TRUE if the file was written,
 *     FALSE if the save was refused or failed: an untitled buffer, a
 *     file still loading, a write error. Notepad++ documents FALSE for
 *     a file that does not need saving as well; Code++ writes a buffer
 *     with no unsaved changes too, and answers TRUE.
 *     The save is made before the message returns, and both of its
 *     notifications arrive inside the call: NPPN_FILEBEFORESAVE before
 *     the buffer is read, NPPN_FILESAVED once the file is written. So
 *     a plugin's beNotified is entered while its own SendMessage is
 *     still on the stack, as in Notepad++. A plugin that saves from
 *     those handlers needs a guard of its own there; the host stops
 *     announcing eight saves deep, and refuses a buffer's 17th save
 *     from inside one delivery of notifications (FALSE). */
#define NPPM_SAVECURRENTFILE              (NPPMSG + 38)
/* v2: save every buffer that has a file, in tab order, before the
 *     message returns. Each is announced as NPPM_SAVECURRENTFILE's is,
 *     one buffer's NPPN_FILESAVED before the next buffer's
 *     NPPN_FILEBEFORESAVE, and none is brought to the front for it.
 *     Untitled buffers are skipped; a buffer that fails is logged and
 *     the rest are saved. Returns 1 whatever was saved, and 0 only
 *     where the message is declined (NPPM_SAVECURRENTFILE). Notepad++ saves
 *     only the buffers with unsaved changes (read from its source). */
#define NPPM_SAVEALLFILES                 (NPPMSG + 39)

#define NPPM_SETMENUITEMCHECK             (NPPMSG + 40)
/* v3: add a plugin-supplied icon to the host toolbar bound to
 *     `wParam` (cmd id). A click on the new toolbar button
 *     posts WM_COMMAND with the plugin's cmd id — same path
 *     Code++'s built-in toolbar buttons use.
 *     wParam: cmd id.
 *     lParam: pointer to a `toolbarIcons` struct
 *             ({ HBITMAP hToolbarBmp; HICON hToolbarIcon; }).
 *     Returns: TRUE on success, FALSE on null icon / imagelist
 *             failure / TB_ADDBUTTONS rejection.
 *     **Code++ uses `hToolbarIcon` only.** The legacy
 *     `hToolbarBmp` (16x16 16-color bitmap, kept for old
 *     Win9x-era N++) is logged-and-ignored — modern plugins
 *     ship the 32-bpp HICON. Plugins owning only the legacy
 *     bitmap get a FALSE return and should fall back to
 *     installing a menu-only command. The plugin owns the
 *     HICON's lifetime; `ImageList_ReplaceIcon` internally
 *     copies the bits, so the plugin can free its handle
 *     immediately after this call returns.
 *     wParam must be a plugin command id: any other id, a
 *     Notepad++ command's included, returns FALSE, where
 *     Notepad++ adds the button. That is one of a plugin's menu
 *     commands or an NPPM_ALLOCATECMDID id, on every platform.
 *     On macOS hToolbarIcon is an NSImage*, which the host
 *     retains, so the plugin may release its own reference once
 *     this returns. The button runs a menu command as the menu
 *     item does, shows the item's label as its tooltip (one with
 *     an allocated id has none) and its check mark
 *     (NPPM_SETMENUITEMCHECK) as pressed, and a second call for
 *     the same command replaces the image. Plugins may add 64
 *     buttons in all.
 *     On Linux (GTK) hToolbarIcon is a GdkPixbuf*, which the host
 *     draws a copy of, so the plugin may drop its reference once
 *     this returns. It is drawn at its own size, scaled down to
 *     the toolbar's 24-pixel cell if larger. The rest is as on
 *     macOS, and the command's label also names the button in
 *     the toolbar's overflow menu. */
#define NPPM_ADDTOOLBARICON               (NPPMSG + 41)
/* Plugin-supplied icon payload for `NPPM_ADDTOOLBARICON`. */
#ifndef NPP_TOOLBAR_ICONS_DEFINED
#define NPP_TOOLBAR_ICONS_DEFINED
typedef struct toolbarIcons_ {
    HBITMAP hToolbarBmp;     /* legacy 16-color bitmap (ignored by Code++) */
    HICON   hToolbarIcon;    /* 32-bpp icon (preferred) */
} toolbarIcons;
#endif
/* v1: returns Notepad++'s `winVer` enum value for the running OS
 *     (... WV_WIN10 = 16, WV_WIN11 = 17). Probed via `RtlGetVersion`
 *     so the binary doesn't need a manifest declaring Win11 support
 *     to read the real kernel version. Falls back to `WV_WIN10` if
 *     the probe fails. */
#define NPPM_GETWINDOWSVERSION            (NPPMSG + 42)
/* v3: look up a registered docking dialog's `hClient` by the
 *     module that registered it.
 *     wParam: TCHAR* window name — the pszName it was registered
 *             with — or NULL for the module's first panel.
 *     lParam: TCHAR* module name — the pszModuleName it was
 *             registered with, the plugin's file name with its
 *             extension ("NppExec.dll"). Required: NULL returns 0.
 *     Both names are compared regardless of ASCII case, and only
 *     ASCII case: "NPPEXEC.DLL" finds "NppExec.dll", but "ö" does
 *     not find "Ö". An empty window name is a name, not NULL; a
 *     name the host cannot decode (an unpaired surrogate or a
 *     U+FFFD) finds nothing.
 *     Returns the matching hClient, or 0 if no registration
 *     matches. Plugins use this to find another plugin's docked
 *     dialog. Measured against Notepad++ 8.9.8.1. With a NULL
 *     wParam and several panels it answers the first in its own
 *     container order — a panel docked on the right before one
 *     docked at the bottom, whichever registered first — where
 *     Code++ answers the module's first registration.
 *     Code++ read the two arguments the other way round, and
 *     compared them case included, until Phase 5. */
#define NPPM_DMMGETPLUGINHWNDBYNAME       (NPPMSG + 43)
#define NPPM_MAKECURRENTBUFFERDIRTY       (NPPMSG + 44)
#define NPPM_GETENABLETHEMETEXTUREFUNC    (NPPMSG + 45)  /* deprecated upstream */

/* v1: the per-user plugin config dir. The contract of the four
 *     directory messages, as measured against Notepad++ 8.9.8.1
 *     except where noted:
 *     wParam: capacity in TCHARs, the NUL included.
 *     lParam: TCHAR* OUT, or NULL to ask for the directory's length.
 *     A NULL lParam returns the length in TCHARs, the NUL not counted,
 *     whatever wParam says: allocate that plus one and call again.
 *     A write returns 1 here (NPPM_GETPLUGINHOMEPATH,
 *     NPPM_GETSETTINGSCLOUDPATH and NPPM_GETNPPSETTINGSDIRPATH return
 *     the length) if the directory fits with its NUL, whatever its
 *     length (read from Notepad++'s source), and 0 with nothing
 *     written if it does not, a capacity equal to the length
 *     included. Code++ returns 0 from the probe
 *     and the write alike for a directory that is not valid
 *     Unicode, rather than approximate it; 0 and nothing written
 *     for a negative lParam. Until Phase 5 Code++ returned 0 for a
 *     NULL lParam, took a capacity as at most MAX_PATH, refused a
 *     directory of MAX_PATH TCHARs or more, and left an empty
 *     string when it refused a write. */
#define NPPM_GETPLUGINSCONFIGDIR          (NPPMSG + 46)
/* v3: send another plugin a message.
 *     wParam: TCHAR* the target's file name, "NppExec.dll": compared
 *             exactly, its case included.
 *     lParam: pointer to a `CommunicationInfo` struct (defined below).
 *     The target's messageProc is called with NPPM_MSGTOPLUGIN and
 *     both arguments as they came; it reads the struct.
 *     Returns: 1 when a loaded plugin has that file name, whatever its
 *             messageProc answered, and 0 when none has, or lParam is
 *             NULL. As in Notepad++ (measured, 8.9.9.1). It also
 *             reaches nobody, and answers 0, when it is sent from where
 *             the host's state is out of reach: from inside another
 *             NPPM message's handling, or a call the host makes into
 *             a plugin with its state held, as Code++ on Windows
 *             holds it across the shutdown notifications. A plugin
 *             Code++ has not loaded yet, which it loads when first
 *             needed, is not found; Notepad++ loads every plugin at
 *             startup. The target's own messages to the host, from
 *             inside its messageProc, are answered as they are in
 *             Notepad++. Relays inside one another stop 8 deep: the
 *             ninth answers 0 and reaches nobody, where Notepad++
 *             recurses until the stack runs out. Until Phase 5 Code++
 *             found the target by its getName() value and called its
 *             messageProc with internalMsg. */
#define NPPM_MSGTOPLUGIN                  (NPPMSG + 47)

/*
 * Plugin-to-plugin messaging payload. Used by NPPM_MSGTOPLUGIN.
 * The source plugin fills the three fields and passes a pointer to
 * this struct in lParam; the host reads none of it, and the target's
 * messageProc gets the pointer as its lParam. Layout matches
 * Notepad++'s upstream `CommunicationInfo` verbatim.
 */
#ifndef NPP_COMMUNICATION_INFO_DEFINED
#define NPP_COMMUNICATION_INFO_DEFINED
typedef struct CommunicationInfo_ {
    long         internalMsg;     /* custom message code chosen by sender */
    const TCHAR* srcModuleName;   /* the sender's file name, by convention */
    void*        info;            /* sender-defined opaque payload */
} CommunicationInfo;
#endif
/* v1: run the menu command lParam names: one of menuCmdID.h's, a
 *     plugin's own menu item by its FuncItem._cmdID, or an id allocated
 *     with NPPM_ALLOCATECMDID. The command has run when the message
 *     returns; menuCmdID.h has the two exceptions. A User Defined
 *     Language's command (see NPPM_GETNBUSERLANG) switches the current
 *     buffer to that language. Returns 1 whatever lParam is; from a
 *     thread other than the host's UI thread, 0 on Linux and macOS,
 *     with nothing run. A WM_COMMAND sent to the npp handle, with the
 *     id in wParam's low word, does the same on every platform.
 *     Commands nest eight deep: one asked for from inside eight others,
 *     by a handler of what they changed, is not run. */
#define NPPM_MENUCOMMAND                  (NPPMSG + 48)
/* v3: open the tab-bar context menu programmatically.
 *     wParam: view (0 = primary, 1 = secondary).
 *     lParam: tab index (or -1 for "use the active tab").
 *     Returns: BOOL — TRUE if the menu opened.
 *     **Phase 4 polish (DESIGN.md §7.4):** Code++'s tab strip
 *     has no context menu yet (no Close / Close-Others /
 *     Move-to-other-view / Rename / Delete-from-disk entries),
 *     so this is currently a no-op returning FALSE. */
#define NPPM_TRIGGERTABBARCONTEXTMENU     (NPPMSG + 49)
/* v1: the Notepad++ release whose messages Code++ answers, not Code++'s
 *     own version: 8.9.9.1. High word the major number, low word the
 *     others run together (991); wParam TRUE pads the low word with zeros
 *     to three digits, so that versions compare with a plain <. It was
 *     8.4.1 until Phase 5. A message can be answered for something
 *     Code++ does not have, so ask for the thing itself where the header
 *     has a message for that. */
#define NPPM_GETNPPVERSION                (NPPMSG + 50)

/* v2: hide or show the tab strip. wParam: not used. lParam = BOOL
 *     (TRUE hides, FALSE shows). Returns the *previous* hidden state
 *     so a plugin can detect "I just changed it" (return != lParam)
 *     vs. "it was already in this state". The Scintilla view
 *     auto-resizes to fill the freed space when hidden, and
 *     shrinks back to its original height when shown — driven
 *     by a deferred WM_SIZE PostMessage to avoid re-entering
 *     wnd_proc under PluginCallGuard. */
#define NPPM_HIDETABBAR                   (NPPMSG + 51)
/* v2: returns BOOL — current tab-strip hidden state. */
#define NPPM_ISTABBARHIDDEN               (NPPMSG + 52)

/* Buffer-id queries ------------------------------------------------ */

/* v1: tab-strip position of the buffer whose id is in wParam.
 *     wParam: buffer id.
 *     lParam: priority view, MAIN_VIEW or SUB_VIEW: the view
 *             searched first. It decides for a buffer that is in both
 *             views, as one the user cloned is.
 *     Returns the position in the view found, with bit 0x40000000 set
 *     if that is the second view, whose own "new 1" while it is
 *     hidden answers 0x40000000. -1 if the buffer id is unknown. */
#define NPPM_GETPOSFROMBUFFERID           (NPPMSG + 57)
/* v1: the full path of the buffer whose id is in wParam: its file,
 *     or for an untitled buffer its name ("new 1").
 *     lParam: TCHAR* OUT, or NULL to ask the length.
 *     Returns the length in TCHARs, the NUL not counted, from the
 *     write and from the NULL-lParam probe alike: allocate that plus
 *     one. The path ends at its first NUL.
 *     Send the write straight after the probe of the same buffer, from
 *     the same code, with no other NPPM message in between: the host
 *     then writes up to the probe's answer plus one. Sent any other
 *     way, it takes the buffer to be MAX_PATH TCHARs, the size a
 *     plugin written for Notepad++ often passes without asking, since
 *     Notepad++ opens no file whose path is 259 TCHARs or more (read
 *     from its source); a path that does not fit is refused. Code++
 *     opens such files. So a plugin that probes, then sends another
 *     NPPM message, then writes, is refused a long path.
 *     -1, and nothing written, for a path that does not fit, for one
 *     that is not valid Unicode, for an unknown buffer id, and for a
 *     negative lParam. Until Phase 5 Code++ refused a path of
 *     MAX_PATH TCHARs or more from the probe and the write alike. */
#define NPPM_GETFULLPATHFROMBUFFERID      (NPPMSG + 58)
/* v1: buffer id of the buffer at the requested view-relative
 *     position.
 *     wParam: position (0-based index into the view's buffers).
 *     lParam: the view, MAIN_VIEW or SUB_VIEW.
 *     Returns the buffer id, or 0 (N++'s "no buffer" sentinel) if
 *     the position is out of range or the view is unknown. Position 0
 *     of the second view is its hidden "new 1", whose id answers the
 *     buffer messages as any buffer's does. Until Phase 5 Code++
 *     answered 0 for the second view. */
#define NPPM_GETBUFFERIDFROMPOS           (NPPMSG + 59)
/* v1: returns the active buffer's id (LRESULT). */
#define NPPM_GETCURRENTBUFFERID           (NPPMSG + 60)
/* v2: reload the buffer at wParam (buffer id) from disk, blowing
 *     away in-memory edits.
 *     wParam: buffer id.
 *     lParam: BOOL — TRUE asks for the "modified externally —
 *             reload?" confirmation, FALSE for a silent reload.
 *     **Phase 4 limitation:** Code++ silently reloads regardless of
 *     the alert flag; the dialog-routing wiring lands in a later
 *     polish. Plugins passing TRUE see a `tracing::warn!` so the
 *     gap is visible in the host log.
 *     Returns 1 on success (id resolved to a path and reload was
 *     issued), 0 if the id is unknown or has no on-disk path. */
#define NPPM_RELOADBUFFERID               (NPPMSG + 61)
/* v1: returns the lang-type id for the buffer at wParam, -1 for an
 *     unknown buffer, and L_USER for a buffer in any User Defined
 *     Language. */
#define NPPM_GETBUFFERLANGTYPE            (NPPMSG + 64)
/* v1: sets the lang-type id of the buffer at wParam to lParam. L_USER
 *     and negative ids are refused (FALSE), as in Notepad++; switch a
 *     buffer to a User Defined Language with NPPM_MENUCOMMAND (see
 *     NPPM_GETNBUSERLANG). */
#define NPPM_SETBUFFERLANGTYPE            (NPPMSG + 65)
/* v2: returns the encoding (UniMode enum) of the buffer at wParam.
 *     -1 if the buffer id is unknown — distinct from UNI_8BIT (0)
 *     so plugins can tell "no such buffer" from "8-bit buffer".
 *     Code++'s `Encoding::Other(label)` (an unknown WHATWG codepage
 *     such as `windows-1252` or `shift_jis`) collapses to UNI_8BIT
 *     because N++'s ABI carries no codepage identity past this
 *     return value either. */
#define NPPM_GETBUFFERENCODING            (NPPMSG + 66)
#define NPPM_SETBUFFERENCODING            (NPPMSG + 67)
/* v2: returns the EOL format (EolType enum) of the buffer at wParam.
 *     -1 if the buffer id is unknown — same separation rationale as
 *     NPPM_GETBUFFERENCODING. A buffer whose file ends its lines in
 *     more than one way (Code++'s status bar says "Mixed") answers the
 *     format of its first line ending, which is what Enter inserts
 *     there, as in Notepad++. */
#define NPPM_GETBUFFERFORMAT              (NPPMSG + 68)
#define NPPM_SETBUFFERFORMAT              (NPPMSG + 69)

/* UI chrome toggles ------------------------------------------------ */

/* v2: hide / show the toolbar.
 *     wParam: not used. lParam: BOOL (TRUE hides, FALSE shows).
 *     Returns: the *previous* hidden state — same contract shape
 *     as `NPPM_HIDETABBAR`. The editor area auto-relayouts to fill
 *     the freed band (Win32 routes via deferred `WM_SIZE`). */
#define NPPM_HIDETOOLBAR                  (NPPMSG + 70)
/* v2: BOOL — current toolbar hidden state. */
#define NPPM_ISTOOLBARHIDDEN              (NPPMSG + 71)
/* v2: hide / show the main menu bar. Win32 swaps via
 *     `SetMenu(NULL)` / `SetMenu(main_menu)` + `DrawMenuBar`.
 *     Same lParam / return contract as `NPPM_HIDETOOLBAR`. */
#define NPPM_HIDEMENU                     (NPPMSG + 72)
/* v2: BOOL — current menu bar hidden state. */
#define NPPM_ISMENUHIDDEN                 (NPPMSG + 73)
/* v2: hide / show the status bar. Same lParam / return contract. */
#define NPPM_HIDESTATUSBAR                (NPPMSG + 74)
/* v2: BOOL — current status bar hidden state. */
#define NPPM_ISSTATUSBARHIDDEN            (NPPMSG + 75)

/* v3: look up the keyboard shortcut bound to a plugin's menu
 *     command. wParam: cmd id. lParam: ShortcutKey* OUT — host
 *     writes the binding's Ctrl/Alt/Shift bits + virtual key.
 *     Returns: BOOL — TRUE if a binding exists, FALSE
 *     otherwise (out-buffer untouched on FALSE). Any other id,
 *     a built-in command's included, returns FALSE, as in
 *     Notepad++. */
#define NPPM_GETSHORTCUTBYCMDID           (NPPMSG + 76)
/* v1: open the file at lParam (TCHAR*). As in Notepad++ the file is in
 *     the view, and NPPN_FILEOPENED and NPPN_BUFFERACTIVATED have been
 *     sent, when the message returns, so a plugin can go on to work on
 *     it. So it is for a reload, and for NPPM_LOADSESSION. Not for one
 *     that takes longer than ten seconds to read, or the ninth opened
 *     from inside the notifications of the one before, or asked for from
 *     where the host may not change the document in the view (inside a
 *     notification of the document's own such as SCN_MODIFIED): it then
 *     lands after the message. */
#define NPPM_DOOPEN                       (NPPMSG + 77)
/* v2: save the active buffer to a new path.
 *     wParam: BOOL — TRUE writes a copy without re-pointing the
 *             active tab; FALSE renames the active tab to the new
 *             path and subsequent saves write there.
 *     lParam: TCHAR* destination path.
 *     Returns: 1 on success, 0 on I/O / encoding failure or when
 *             there is no active buffer.
 *     With FALSE the save is made and announced before the message
 *     returns, as NPPM_SAVECURRENTFILE's is; at NPPN_FILEBEFORESAVE
 *     the buffer still answers its old path. A copy is not announced,
 *     unless it is onto the buffer's own path, which saves in place. */
#define NPPM_SAVECURRENTFILEAS            (NPPMSG + 78)
#define NPPM_GETCURRENTNATIVELANGENCODING (NPPMSG + 79)
/* v3: BOOL — `TRUE` when the host supports
 *     `NPPM_ALLOCATECMDID` / `NPPM_ALLOCATEMARKER` (the
 *     plugin-driven id reservation messages). Plugins gate
 *     `if (NPPM_ALLOCATESUPPORTED) { … }` on this. Code++ now
 *     supports both allocators — this returns `TRUE`. */
#define NPPM_ALLOCATESUPPORTED            (NPPMSG + 80)
/* v3: reserve `wParam` consecutive plugin-command IDs.
 *     wParam: count requested.
 *     lParam: int* OUT — host writes the starting id.
 *     Returns: TRUE on success (plugin then uses ids
 *             `*lParam .. *lParam + wParam`),
 *             FALSE on bad args (count <= 0, NULL out) or pool
 *             exhaustion. Code++ pool: 61_000..65_500 (4500 ids).
 *             Allocations are durable for the host's lifetime.
 *     When one of the ids is chosen, from a toolbar button or a
 *     control of the plugin's or by NPPM_MENUCOMMAND or WM_COMMAND,
 *     every loaded plugin's messageProc is called with WM_COMMAND,
 *     wParam the id and lParam 0, as in Notepad++; a notify code the
 *     command carried is dropped. */
#define NPPM_ALLOCATECMDID                (NPPMSG + 81)
/* v3: reserve `wParam` consecutive Scintilla marker numbers.
 *     Same shape as `NPPM_ALLOCATECMDID`. Code++ pool: 25..=31
 *     (seven markers above the bookmark slot at 24). */
#define NPPM_ALLOCATEMARKER               (NPPMSG + 82)
/* v3: BOOL NPPM_ALLOCATEINDICATOR(int count, int* start)
 *     Reserve `count` consecutive Scintilla indicator numbers, as
 *     NPPM_ALLOCATEMARKER reserves markers. The pool is Notepad++'s, 9 to
 *     20. FALSE when it does not hold that many, and *start is then left
 *     as it was. */
#define NPPM_ALLOCATEINDICATOR            (NPPMSG + 113)
/* v1: name (GETLANGUAGENAME) or description (GETLANGUAGEDESC) of the
 *     lang-type id in wParam, written as a wide string through lParam;
 *     a NULL lParam asks only for the length. Both calls return the
 *     number of characters without the NUL: allocate one more. For
 *     L_USER, "udf" or "User Defined language file", followed, when
 *     the current buffer is in a User Defined Language, by " - " and
 *     that language's name, so it can change between the two calls if
 *     the current buffer does; a plugin that cannot rule that out
 *     passes MAX_PATH (260) units, which no write exceeds. An unknown
 *     id has an empty name. */
#define NPPM_GETLANGUAGENAME              (NPPMSG + 83)
#define NPPM_GETLANGUAGEDESC              (NPPMSG + 84)
/* v3: BOOL NPPM_SHOWDOCSWITCHER(0, BOOL show)
 *     Show or hide the document list (NPPM_SHOWDOCLIST upstream). Returns
 *     TRUE. Code++ has no such panel: nothing happens, and
 *     NPPM_ISDOCSWITCHERSHOWN goes on answering FALSE. */
#define NPPM_SHOWDOCSWITCHER              (NPPMSG + 85)
/* v3: BOOL — doc-switcher currently shown? Code++ has no panel,
 *     so this is permanently FALSE. */
#define NPPM_ISDOCSWITCHERSHOWN           (NPPMSG + 86)
/* v3: BOOL — `TRUE` when plugins installed under
 *     `%APPDATA%\Code++\plugins` are honoured (per-user, no admin
 *     restriction). Code++ always loads from the per-user dir, so
 *     this is unconditionally `TRUE`. */
#define NPPM_GETAPPDATAPLUGINSALLOWED     (NPPMSG + 87)
/* v3: returns the view in front, MAIN_VIEW or SUB_VIEW. */
#define NPPM_GETCURRENTVIEW               (NPPMSG + 88)
/* v3: BOOL NPPM_DOCSWITCHERDISABLECOLUMN(0, BOOL hide) and
 *     BOOL NPPM_DOCLISTDISABLEPATHCOLUMN(0, BOOL hide)
 *     Hide the document list's extension or path column. TRUE, and
 *     nothing done: there is no such panel. */
#define NPPM_DOCLISTDISABLEPATHCOLUMN     (NPPMSG + 102)
#define NPPM_DOCSWITCHERDISABLECOLUMN     (NPPMSG + 89)
/* v3: returns the editor's default foreground colour as a Win32
 *     `COLORREF` (`0x00BBGGRR`). Reads
 *     `SCI_STYLEGETFORE(STYLE_DEFAULT)` on the active editor. */
#define NPPM_GETEDITORDEFAULTFOREGROUNDCOLOR (NPPMSG + 90)
/* v3: returns the editor's default background colour. Same
 *     `COLORREF` layout as the foreground peer. */
#define NPPM_GETEDITORDEFAULTBACKGROUNDCOLOR (NPPMSG + 91)
/* v3: toggle the font-rendering quality of both editor views.
 *     wParam: unused (0).
 *     lParam: BOOL (TRUE = LCD-optimised / ClearType,
 *             FALSE = the system's default). No effect on Linux.
 *     Returns: TRUE. */
#define NPPM_SETSMOOTHFONT                (NPPMSG + 92)
/* v3: toggle the `WS_EX_CLIENTEDGE` border of both editor views.
 *     Windows only. wParam: unused (0). lParam: BOOL. Returns TRUE. */
#define NPPM_SETEDITORBORDEREDGE          (NPPMSG + 93)
/* v3: save the open buffer whose file `lParam` (TCHAR* path) names,
 *     wherever it is in the tab order. Returns 1 on success, 0 on bad
 *     args / a path no buffer has / write failure.
 *     The save is made and announced before the message returns, as
 *     NPPM_SAVECURRENTFILE's is. A buffer behind another is not
 *     brought to the front: in the handlers nmhdr.idFrom is the saved
 *     buffer and the current buffer is still the one in front. */
#define NPPM_SAVEFILE                     (NPPMSG + 94)
/* v3: tell the host to suppress auto-update prompts.
 *     wParam / lParam: unused. Code++ has no auto-update; the
 *     call is unconditionally a no-op. */
#define NPPM_DISABLEAUTOUPDATE            (NPPMSG + 95)
/* v3: remove every keyboard binding for the given plugin menu
 *     command.
 *     wParam: cmd id whose binding to drop.
 *     lParam: unused.
 *     Returns: TRUE if a binding existed and was removed, FALSE
 *             otherwise (unknown cmd id, or no binding to remove). It
 *             acts on plugin commands only, as Notepad++'s does; for
 *             any other id, a built-in command's included, it changes
 *             nothing and returns FALSE, where Notepad++ returns TRUE
 *             for any id but 0, whether or not a binding was removed,
 *             so a plugin cannot rely on either answer. After a
 *             successful REMOVE, NPPM_GETSHORTCUTBYCMDID for the same
 *             cmd id returns FALSE, and the binding no longer fires. On
 *             Windows the host also rebuilds its accelerator table
 *             without it — Win32 has no in-place mutation API, so that
 *             is copy → filter → create-new → destroy-old → swap on the
 *             HACCEL it stores — and the message pump reads the live
 *             handle on every iteration, so the change takes effect on
 *             the very next keystroke. */
#define NPPM_REMOVESHORTCUTBYCMDID        (NPPMSG + 96)
/* v3: the per-user plugins directory (parent of every plugin
 *     subdirectory). Contract as NPPM_GETPLUGINSCONFIGDIR, except a
 *     write that fits returns the directory's length. 0 for an
 *     unresolvable config dir (a sandboxed runner). Until Phase 5
 *     a write returned 1 and a NULL lParam 0. */
#define NPPM_GETPLUGINHOMEPATH            (NPPMSG + 97)
/* v3: the settings cloud-sync directory if the user opted in.
 *     Contract as NPPM_GETPLUGINHOMEPATH. Code++ has no cloud sync,
 *     so the directory is empty, which Notepad++ answers for an unset
 *     one: 0 from the probe and the write, and an empty string
 *     written into a buffer of at least one TCHAR. Until Phase 5 a
 *     write returned 1. Notepad++'s header names this message
 *     NPPM_GETSETTINGSONCLOUDPATH; the number is the same. */
#define NPPM_GETSETTINGSCLOUDPATH         (NPPMSG + 98)
/* v3: set the line-number margin width mode (DYNAMIC / CONSTANT).
 *     wParam: one of `LINENUMWIDTH_DYNAMIC` (0) or
 *             `LINENUMWIDTH_CONSTANT` (1).
 *     Returns 1 on accepted value, 0 on unknown. **Phase 4
 *     polish:** Code++ records the request but the visible
 *     margin always uses dynamic width until the constant-mode
 *     pin lands. */
#define NPPM_SETLINENUMBERWIDTHMODE       (NPPMSG + 99)
/* v3: returns the current line-number margin width mode. Code++
 *     reports `LINENUMWIDTH_DYNAMIC` until the constant-mode pin
 *     lands. */
#define NPPM_GETLINENUMBERWIDTHMODE       (NPPMSG + 100)

#ifndef LINENUMWIDTH_DYNAMIC
#define LINENUMWIDTH_DYNAMIC  0
#endif
#ifndef LINENUMWIDTH_CONSTANT
#define LINENUMWIDTH_CONSTANT 1
#endif

/* v3: NPPM_ADDTOOLBARICON with an image for the dark scheme as well.
 *     wParam: cmd id, as for NPPM_ADDTOOLBARICON.
 *     lParam: pointer to a `toolbarIconsWithDarkMode` struct
 *             ({ HBITMAP hToolbarBmp; HICON hToolbarIcon;
 *                HICON hToolbarIconDarkMode; }).
 *     Returns: TRUE if the button was added, FALSE otherwise.
 *     The refusals are NPPM_ADDTOOLBARICON's: a plugin command only,
 *     no NULL lParam, no NULL hToolbarIcon. hToolbarBmp is ignored.
 *     A NULL hToolbarIconDarkMode means hToolbarIcon in both schemes;
 *     a dark image that is not an image refuses the whole request.
 *     Notepad++ registers nothing unless all three handles are set,
 *     and answers TRUE either way (read in its source, not measured).
 *     On Linux (GTK) both images are GdkPixbuf*s, of which the host
 *     draws copies, so the plugin may drop its references once this
 *     returns; the button shows the image for the scheme the host is
 *     in, and swaps it when the GTK theme turns light or dark. On
 *     macOS both are NSImage*s, and the host shows hToolbarIcon in
 *     both schemes for now. On Windows the host shows hToolbarIcon:
 *     it draws no dark scheme yet (DESIGN.md §7.4, the dark-mode
 *     entry). */
#define NPPM_ADDTOOLBARICON_FORDARKMODE   (NPPMSG + 101)
/* Plugin-supplied icon payload for `NPPM_ADDTOOLBARICON_FORDARKMODE`. */
#ifndef NPP_TOOLBAR_ICONS_WITH_DARK_MODE_DEFINED
#define NPP_TOOLBAR_ICONS_WITH_DARK_MODE_DEFINED
typedef struct toolbarIconsWithDarkMode_ {
    HBITMAP hToolbarBmp;          /* legacy 16-color bitmap (ignored by Code++) */
    HICON   hToolbarIcon;         /* the light scheme's icon */
    HICON   hToolbarIconDarkMode; /* the dark scheme's icon, or NULL */
} toolbarIconsWithDarkMode;
#endif
/* v3: returns the Scintilla marker number reserved for bookmarks.
 *     Code++ uses N++'s convention of marker 24, so plugins that
 *     install a bookmark via `SCI_MARKERADD(line, 24)` work the
 *     same way they would in N++. (Code++'s UI does not yet style
 *     marker 24 as a visible bookmark glyph — Phase 4 polish —
 *     but the marker is set on the buffer correctly.) */
#define NPPM_GETBOOKMARKID                (NPPMSG + 111)
/* NPPM_GETZOOMLEVEL was declared here, at (NPPMSG + 102), and has
 * been removed: Notepad++ has no zoom-level message, and that number
 * is upstream's NPPM_DOCLISTDISABLEPATHCOLUMN. It survives as the
 * Code++ extension CODEPPM_GETZOOMLEVEL at (WM_USER + 5000 + 2).
 * The CODEPPM_* band has no C header yet, so the number is spelled
 * out here rather than cross-referenced; a Rust plugin gets it as
 * `codepp_plugin_sdk::CODEPPM_GETZOOMLEVEL`. */

/* Dark-mode query family. Plugins observe a change of scheme
 * via `NPPN_DARKMODECHANGED` then re-read the live host state
 * via these two queries. On Linux (GTK) Code++ follows the GTK
 * theme: dark when the theme's text is lighter than its window
 * background. On Windows and macOS it follows Preferences → Dark
 * Mode: light, dark, or the system's appearance. On Windows the
 * editor, the title bar, the menus, the main window's chrome and
 * the plugin dialogs themed through NPPM_DARKMODESUBCLASSANDTHEME
 * follow it; Code++'s own dialogs are still drawn light (DESIGN.md
 * §7.4, the dark-mode entry). */

/* v3: returns BOOL — TRUE iff the host is currently rendering
 *     its own chrome in dark mode. The user can override the
 *     system theme independently of the system setting, so
 *     plugins should re-read this on every NPPN_DARKMODECHANGED
 *     rather than caching from the system signal alone.
 *     Code++: TRUE while its editor is drawn dark: on Linux while
 *     the GTK theme is dark, on Windows and macOS while
 *     Preferences → Dark Mode, or the system's appearance it
 *     follows, says dark. */
#define NPPM_ISDARKMODEENABLED            (NPPMSG + 107)

/* Plugin-side payload struct for NPPM_GETDARKMODECOLORS — 12 ×
 * COLORREF (each `0x00BBGGRR`, 4 bytes), 48 bytes total on
 * every platform. Plugins allocate one instance and pass its
 * size + pointer in wParam / lParam. */
#ifndef NPP_DARK_MODE_COLORS_DEFINED
#define NPP_DARK_MODE_COLORS_DEFINED
typedef struct NppDarkModeColors_ {
    COLORREF background;
    COLORREF ctrlBackground;
    COLORREF hotBackground;
    COLORREF dlgBackground;
    COLORREF errorBackground;
    COLORREF text;
    COLORREF darkerText;
    COLORREF disabledText;
    COLORREF linkText;
    COLORREF edge;
    COLORREF hotEdge;
    COLORREF disabledEdge;
} NppDarkModeColors;
#endif

/* v3: write the host's dark-mode palette into the plugin's
 *     `NppDarkModeColors` buffer.
 *     wParam: sizeof(NppDarkModeColors) — the host validates
 *             against its own `sizeof` and refuses to write
 *             on mismatch (layout-drift defence).
 *     lParam: pointer to the plugin's NppDarkModeColors.
 *     Returns: BOOL — TRUE if 12 COLORREFs were written,
 *             FALSE otherwise (a wrong size, a NULL lParam).
 *             Code++ writes them in either scheme, as Notepad++
 *             does (read in its source, not measured): on Linux
 *             in the dark scheme, the GTK theme's colours; in any
 *             other case, Code++'s own dark colours. */
#define NPPM_GETDARKMODECOLORS            (NPPMSG + 108)

/* v3: asks the host to subclass and theme a plugin dialog so it
 *     follows the host's dark mode.
 *     wParam: flags — 0x01 subclass the dialog, 0x02 subclass and
 *             theme its controls, 0x04 theme its controls, 0x08 its
 *             title bar, 0x10 the dark Explorer style on the dialog
 *             itself; 0x0B once the dialog's children exist, 0x0C
 *             from NPPN_DARKMODECHANGED.
 *     lParam: the dialog's HWND, a window of the host's UI thread.
 *     Returns: the flags the host applied, as Notepad++ answers them
 *             (measured against 8.9.9.1): 0x02 answers 0x06, 0x08
 *             only for a window with a caption, 0x0B 0x0F on a
 *             captioned dialog and 0x07 on one without, in either
 *             scheme; 0 for a NULL HWND or no flag it knows. Code++
 *             also answers 0 for a window of another thread, for one
 *             of its own, and for a call made from inside another
 *             NPPM_* message or from a control's handler while it is
 *             being styled. On Windows a dialog subclassed this way
 *             is themed again at each scheme change, so it follows
 *             even without the 0x0C call; Notepad++ leaves that to
 *             the plugin. In the light scheme only what the host made
 *             dark is undone: a control it never styled keeps the
 *             style and colours its plugin gave it, and one it styled
 *             gets its colours back with the default visual style.
 *             On Linux and macOS the toolkit draws a
 *             plugin's dialog in the scheme already, and the host
 *             answers 0. */
#define NPPM_DARKMODESUBCLASSANDTHEME     (NPPMSG + 112)

/* v3: BOOL NPPM_ADDSCNMODIFIEDFLAGS(0, unsigned long flags).
 *     Of Scintilla's SCN_MODIFIED notifications, beNotified() is
 *     given only those whose modificationType has one of
 *       SC_MOD_INSERTTEXT | SC_MOD_DELETETEXT | SC_PERFORMED_UNDO |
 *       SC_PERFORMED_REDO | SC_MOD_CHANGEINDICATOR
 *     which is what Notepad++ itself asks Scintilla for. This message
 *     adds `flags` (SC_MOD_* and SC_PERFORMED_* bits, in lParam) to
 *     that set, for every plugin and for the rest of the session;
 *     nothing takes a flag away again. Send it once, from NPPN_READY
 *     or when the plugin first needs them. wParam is not read. Returns
 *     TRUE. Measured against Notepad++ 8.9.9.1: no SC_MOD_BEFOREINSERT
 *     notification arrives before the message is sent, and one
 *     precedes every insertion after it. Notepad++ widens Scintilla's
 *     own event mask (SCI_SETMODEVENTMASK) for its two views (read
 *     from its source, as is its default mask above); Code++ leaves
 *     Scintilla's mask alone and filters what it passes on, so
 *     SCI_GETMODEVENTMASK does not show the flags. Until Phase 5
 *     Code++ did not handle the message, and returned 0. */
#define NPPM_ADDSCNMODIFIEDFLAGS          (NPPMSG + 117)

/* v3: the directory the host keeps its own settings in. Contract as
 *     NPPM_GETPLUGINHOMEPATH. Code++ answers its configuration
 *     directory, where config.xml and session.xml live; Notepad++
 *     answers whichever of -settingsDir, the cloud directory,
 *     %APPDATA%\Notepad++ or its own folder holds its settings.
 *     Until Phase 5 Code++ did not handle it, and returned 0. */
#define NPPM_GETNPPSETTINGSDIRPATH        (NPPMSG + 119)

/* v3: int NPPM_GETCURRENTCMDLINE(size_t capacity, wchar_t* out)
 *     The arguments Code++ was started with, on one line, without the
 *     program's name. Returns the length without the NUL: ask with a NULL
 *     `out`, allocate one more, ask again. 0, and nothing written, when
 *     `capacity` is too small. */
#define NPPM_GETCURRENTCMDLINE            (NPPMSG + 109)
/* v3: void* NPPM_CREATELEXER(0, const wchar_t* name)
 *     A new ILexer5* of the Lexilla Code++ is built with, for SCI_SETILEXER
 *     on a Scintilla of the plugin's own, which takes it over and releases
 *     it. NULL for a name Lexilla does not know. `name` is Lexilla's
 *     ("cpp", "python"). */
#define NPPM_CREATELEXER                  (NPPMSG + 110)
/* v3: int NPPM_GETTABCOLORID(int view, int index)
 *     The colour of a tab: 0 yellow, 1 green, 2 blue, 3 orange, 4 pink, -1
 *     none or no such tab. view: MAIN_VIEW, SUB_VIEW or -1 for the one in
 *     front; index: -1 for the tab in front. */
#define NPPM_GETTABCOLORID                (NPPMSG + 114)
/* v3: BOOL NPPM_SETUNTITLEDNAME(BufferID id, const wchar_t* name)
 *     Name an untitled buffer's tab. id 0 or -1 is the current buffer
 *     (upstream's header says -1, and 8.9.9.1 takes only 0). FALSE, and
 *     nothing changed, for a buffer with a file, for a name that is empty
 *     once trimmed, has more than 63 characters or holds one of
 *     < > : " / \ | ? * or a tab, and for one a buffer has already, ASCII
 *     case aside. NPPN_FILEBEFORERENAME and NPPN_FILERENAMED are sent
 *     before it returns. */
#define NPPM_SETUNTITLEDNAME              (NPPMSG + 115)
/* v3: answers about things Code++ does not have, each what Notepad++
 *     answers for having none:
 *     - the file name of the host's translation, char*: 0, nothing
 *       written;
 *     - whether new lines are indented as the one before: FALSE;
 *     - the macro status: 0, idle;
 *     - auto-indentation of a language whose lexer a plugin brings: FALSE,
 *       nothing written;
 *     - which of Notepad++'s toolbar icon sets is shown: 4, its standard
 *       icons, the one a fresh Notepad++ 8.9.9.1 answers. */
#define NPPM_GETNATIVELANGFILENAME        (NPPMSG + 116)
#define NPPM_ISAUTOINDENTON               (NPPMSG + 105)
#define NPPM_GETCURRENTMACROSTATUS        (NPPMSG + 106)
#define NPPM_GETEXTERNALLEXERAUTOINDENTMODE (NPPMSG + 103)
#define NPPM_SETEXTERNALLEXERAUTOINDENTMODE (NPPMSG + 104)
#define NPPM_GETTOOLBARICONSETCHOICE      (NPPMSG + 118)

/*
 * RUNCOMMAND_USER family. Notepad++ split a handful of host-state-
 * as-environment queries (the application's directory, the running
 * executable's full path, ...) into a separate base at WM_USER+3000
 * rather than tucking them inside the main NPPMSG range. Code++
 * mirrors the base value so plugins compiled against the upstream
 * header reach the right routing.
 */
#define RUNCOMMAND_USER                   (WM_USER + 3000)
/* v3: the active buffer's path, in five parts. One contract for
 *     all five:
 *     wParam: capacity in TCHARs, the terminating NUL included,
 *             taken as stated: a path of any length reaches a
 *             buffer that holds it. 0 means MAX_PATH (Notepad++
 *             takes 0 as "large enough" and writes without a bound,
 *             but opens no file whose path is 259 TCHARs or more;
 *             Code++ opens such files, and bounds 0). Until Phase 5
 *             Code++ took any capacity as at most MAX_PATH.
 *     lParam: TCHAR* OUT.
 *     Returns TRUE and writes the answer if it fits; FALSE and
 *     writes nothing if it does not, for a NULL lParam, or for a
 *     path that is not valid Unicode.
 *     An untitled buffer answers its name ("new 1", or the name it
 *     was renamed to) as its full path, file name and name part,
 *     and an empty directory and extension. */
#define NPPM_GETFULLCURRENTPATH           (RUNCOMMAND_USER + 1)
/* v3: the directory, with no trailing separator except at a
 *     drive's root ("C:\"). */
#define NPPM_GETCURRENTDIRECTORY          (RUNCOMMAND_USER + 2)
/* v3: the file name, extension included. */
#define NPPM_GETFILENAME                  (RUNCOMMAND_USER + 3)
/* v3: the file name without its extension. */
#define NPPM_GETNAMEPART                  (RUNCOMMAND_USER + 4)
/* v3: the extension, dot included. It runs from the file name's
 *     last dot, so ".gitignore" is all extension, and a part that
 *     holds a space is no extension ("name.my ext" has none) — the
 *     Windows shell's rule, on every platform. */
#define NPPM_GETEXTPART                   (RUNCOMMAND_USER + 5)
/* v3: the text at the caret in the main view: the selection, or with
 *     nothing selected the word around the caret, which is then
 *     selected (anchor at its start, caret at its end). Only word
 *     characters count, so on a space the answer is empty and nothing
 *     is selected. One contract for it and the two text messages
 *     below:
 *     wParam: capacity in TCHARs, the terminating NUL included. 0
 *             means MAX_PATH, except for NPPM_GETFILENAMEATCURSOR,
 *             which refuses it.
 *     lParam: TCHAR* OUT.
 *     Returns TRUE and writes the answer if it fits; FALSE and writes
 *     nothing if it does not, or for a NULL lParam. A NULL lParam
 *     selects nothing; an answer that does not fit has had the word
 *     selected all the same, as in Notepad++. An answer is at most
 *     2047 TCHARs: a longer selection is cut, between characters. */
#define NPPM_GETCURRENTWORD               (RUNCOMMAND_USER + 6)
/* v3: the caret's line, counted from 0. wParam, lParam: 0. */
#define NPPM_GETCURRENTLINE               (RUNCOMMAND_USER + 8)
/* v3: the caret's column, counted from 0, with tabs expanded to the
 *     tab width. wParam, lParam: 0. */
#define NPPM_GETCURRENTCOLUMN             (RUNCOMMAND_USER + 9)
/* v3: the file name at the caret: the selection or word, read and
 *     selected as for NPPM_GETCURRENTWORD, if it holds a backslash or
 *     a slash. Otherwise the text around where the word's selection
 *     leaves the caret, at the word's end: from just after a space,
 *     tab, '[', '(', double quote, '<' or '>' on its left, to just
 *     before one of those, ':', ')', ']', CR or LF on its right. When
 *     the character there itself ends a name on its left, the word is
 *     the answer: with the caret anywhere in "txt" of "foo.txt bar",
 *     the answer is "txt". Contract as NPPM_GETCURRENTWORD. */
#define NPPM_GETFILENAMEATCURSOR          (RUNCOMMAND_USER + 11)
/* v3: the caret's line, its line end included; nothing is selected.
 *     A line of 2048 bytes or more is answered empty. Contract as
 *     NPPM_GETCURRENTWORD. */
#define NPPM_GETCURRENTLINESTR            (RUNCOMMAND_USER + 12)
/* v1: the directory that holds the `plugins` directory, as Notepad++'s
 *     does, so that <it>\plugins\<name> is a plugin's own. In Code++
 *     that is the configuration directory and not the executable's; ask
 *     NPPM_GETNPPFULLFILEPATH for the executable. The contract of
 *     NPPM_GETFULLCURRENTPATH above; FALSE also when it cannot be
 *     resolved. */
#define NPPM_GETNPPDIRECTORY              (RUNCOMMAND_USER + 7)
/* v1: the full path of the running executable. Same contract. */
#define NPPM_GETNPPFULLFILEPATH           (RUNCOMMAND_USER + 10)

/*
 * Selectors for NPPM_GETMENUHANDLE — Notepad++ has historically
 * used these constants for the wParam.
 */
#define NPPPLUGINMENU 0  /* the per-plugin submenu under "Plugins" */
#define NPPMAINMENU   1  /* the entire main menu bar (HMENU) */

/*
 * Selectors for NPPM_GETNBOPENFILES's lParam. ALL_OPEN_FILES
 * counts both views; PRIMARY_VIEW and SECOND_VIEW one each. The
 * numeric values match Notepad++'s public ABI so plugins compiled
 * against either header use the same codes on the wire.
 */
#define ALL_OPEN_FILES 0
#define PRIMARY_VIEW   1
#define SECOND_VIEW    2

/*
 * The views, as NPPM_GETCURRENTDOCINDEX, NPPM_ACTIVATEDOC,
 * NPPM_GETBUFFERIDFROMPOS and NPPM_GETPOSFROMBUFFERID name them.
 * Numeric values match Notepad++'s public ABI.
 */
#define MAIN_VIEW 0
#define SUB_VIEW  1

/*
 * Encoding (UniMode) values returned by NPPM_GETBUFFERENCODING.
 * Numeric values match Notepad++'s public ABI so plugins compiled
 * against either header use the same wire codes.
 *
 * Each name is a `#define` rather than an `enum` member so a plugin
 * source that also includes Notepad++'s upstream header (the typical
 * port-from-N++ scenario) is safe regardless of which definition
 * style upstream uses. Per-name `#ifndef` guards mean the second
 * header to be included observes the values already defined and
 * skips redefining them — the values agree, so whichever header
 * runs first wins and the other is a no-op.
 *
 *   uni8Bit         (0) - ANSI / system codepage / unknown 8-bit.
 *   uniUTF8         (1) - UTF-8 with BOM (the BOM-prefixed variant).
 *   uniUTF16BE      (2) - UTF-16 big-endian, with BOM.
 *   uniUTF16LE      (3) - UTF-16 little-endian, with BOM.
 *   uniCookie       (4) - UTF-8 without BOM.
 *   uni7Bit         (5) - pure 7-bit ASCII. Code++'s detection
 *                         pipeline reports pure ASCII as `uniCookie`
 *                         (UTF-8 without BOM); this constant exists
 *                         for ABI completeness and is never the
 *                         return value of NPPM_GETBUFFERENCODING.
 *   uniUTF16BE_NoBOM(6) - UTF-16 BE, no BOM (heuristic-detected).
 *   uniUTF16LE_NoBOM(7) - UTF-16 LE, no BOM (heuristic-detected).
 *   uniEnd          (8) - sentinel; never returned.
 */
#ifndef uni8Bit
#define uni8Bit          0
#endif
#ifndef uniUTF8
#define uniUTF8          1
#endif
#ifndef uniUTF16BE
#define uniUTF16BE       2
#endif
#ifndef uniUTF16LE
#define uniUTF16LE       3
#endif
#ifndef uniCookie
#define uniCookie        4
#endif
#ifndef uni7Bit
#define uni7Bit          5
#endif
#ifndef uniUTF16BE_NoBOM
#define uniUTF16BE_NoBOM 6
#endif
#ifndef uniUTF16LE_NoBOM
#define uniUTF16LE_NoBOM 7
#endif
#ifndef uniEnd
#define uniEnd           8
#endif

/* Type alias for `UniMode`. `int` (rather than `enum UniMode_`) so
 * plugins that include both this header and upstream N++ don't see
 * conflicting tag declarations. Numeric values are stable per the
 * ABI; an `int` here is wide enough and unambiguous. */
#ifndef NPP_UNIMODE_TYPEDEF
#define NPP_UNIMODE_TYPEDEF
typedef int UniMode;
#endif

/*
 * EOL format (EolType) values returned by NPPM_GETBUFFERFORMAT.
 * Numeric values match Notepad++'s public ABI. Same per-name
 * `#ifndef` guard rationale as UniMode above.
 *
 *   WIN_FORMAT  (0) - CRLF (Windows / DOS / HTTP / most net protocols).
 *   MAC_FORMAT  (1) - CR (pre-OS X Macintosh).
 *   UNIX_FORMAT (2) - LF (Unix / Linux / modern macOS).
 */
#ifndef WIN_FORMAT
#define WIN_FORMAT  0
#endif
#ifndef MAC_FORMAT
#define MAC_FORMAT  1
#endif
#ifndef UNIX_FORMAT
#define UNIX_FORMAT 2
#endif

#ifndef NPP_EOLTYPE_TYPEDEF
#define NPP_EOLTYPE_TYPEDEF
typedef int EolType;
#endif

/*
 * Lang-type IDs returned by NPPM_GETCURRENTLANGTYPE etc.: Notepad++'s
 * `LangType` enum, with its numbers, which it gives by position and
 * only ever appends to, before L_EXTERNAL. tools/npp-abi-check compares
 * this enum with Notepad++'s published header.
 *
 * Until Phase 5 the numbers from 86 up were Code++'s own and named
 * other languages than Notepad++'s do (L_GOLANG was 88, which is
 * L_GDSCRIPT); a plugin built against that header needs a rebuild
 * (DESIGN.md §7.4).
 *
 * Code++ has no language yet for L_MSSQL, L_ESCSEQ and L_STTXT, nor for
 * a few older ones (L_ASCII, L_FLASH, L_JS_EMBEDDED, L_SEARCHRESULT): a
 * buffer may be set to one and reports it, and is shown as plain text.
 * A buffer in any User Defined Language reports L_USER. L_EXTERNAL is
 * where Notepad++ begins numbering plugins' external lexers, which
 * Code++ does not load.
 */
typedef enum LangType_ {
    L_TEXT = 0,
    L_PHP, L_C, L_CPP, L_CS, L_OBJC, L_JAVA, L_RC, L_HTML, L_XML,
    L_MAKEFILE, L_PASCAL, L_BATCH, L_INI, L_ASCII, L_USER, L_ASP,
    L_SQL, L_VB, L_JS_EMBEDDED, L_CSS, L_PERL, L_PYTHON, L_LUA, L_TEX,
    L_FORTRAN, L_BASH, L_FLASH, L_NSIS, L_TCL, L_LISP, L_SCHEME,
    L_ASM, L_DIFF, L_PROPS, L_PS, L_RUBY, L_SMALLTALK, L_VHDL,
    L_KIX, L_AU3, L_CAML, L_ADA, L_VERILOG, L_MATLAB, L_HASKELL,
    L_INNO, L_SEARCHRESULT, L_CMAKE, L_YAML, L_COBOL, L_GUI4CLI,
    L_D, L_POWERSHELL, L_R, L_JSP, L_COFFEESCRIPT, L_JSON,
    L_JAVASCRIPT, L_FORTRAN_77, L_BAANC, L_SREC, L_IHEX, L_TEHEX,
    L_SWIFT, L_ASN1, L_AVS, L_BLITZBASIC, L_PUREBASIC, L_FREEBASIC,
    L_CSOUND, L_ERLANG, L_ESCRIPT, L_FORTH, L_LATEX, L_MMIXAL,
    L_NIM, L_NNCRONTAB, L_OSCRIPT, L_REBOL, L_REGISTRY, L_RUST,
    L_SPICE, L_TXT2TAGS, L_VISUALPROLOG, L_TYPESCRIPT, L_JSON5,
    L_MSSQL, L_GDSCRIPT, L_HOLLYWOOD, L_GOLANG, L_RAKU, L_TOML,
    L_SAS, L_ERRORLIST, L_ESCSEQ, L_STTXT,
    /* The end of the enumerated languages: always the last. */
    L_EXTERNAL
} LangType;

/* Notepad++'s name for L_JS_EMBEDDED until it renamed it: JavaScript
 * embedded in HTML. Use L_JAVASCRIPT for a JavaScript file. */
#define L_JS L_JS_EMBEDDED

/* ------------------------------------------------------------------ */
/* NPPN_* — notification codes (Code++ -> plugin via beNotified())     */
/* ------------------------------------------------------------------ */

/* v1: plugin has been initialized; setInfo/getFuncsArray have run. */
#define NPPN_READY                 (NPPN_FIRST + 1)
/* v1: toolbar-button registration window. */
#define NPPN_TBMODIFICATION        (NPPN_FIRST + 2)
#define NPPN_FILEBEFORECLOSE       (NPPN_FIRST + 3)
/* v1: a file was opened. */
#define NPPN_FILEOPENED            (NPPN_FIRST + 4)
/* v1: a file was closed. */
#define NPPN_FILECLOSED            (NPPN_FIRST + 5)
/* v2: a file is being opened into the buffer nmhdr.idFrom, which
 *     answers the file's path already. Delivered with the read on its way,
 *     so nothing a handler does stops it. Followed by NPPN_FILEOPENED or
 *     NPPN_FILELOADFAILED. Until Phase 5 idFrom was 0. */
#define NPPN_FILEBEFOREOPEN        (NPPN_FIRST + 6)
/* v2: a buffer is about to be saved; nmhdr.idFrom is its id. Pairs
 *     with NPPN_FILESAVED.
 *     File > Save, Save As and Save All send it before the host reads
 *     the buffer, and answer NPPM_* and SCI_* sent from the handler. So
 *     an edit made from the handler is in the file, and the buffer is
 *     clean afterwards, as in Notepad++.
 *     The buffer is not brought to the front for it: compare idFrom
 *     with NPPM_GETCURRENTBUFFERID before editing the current view.
 *     Save All sends it for each buffer in tab order, and that buffer's
 *     NPPN_FILESAVED before the next buffer's NPPN_FILEBEFORESAVE. At
 *     a Save As the buffer still answers its old path. A save the host
 *     refuses is not announced.
 *     A save a plugin asks for (NPPM_SAVECURRENTFILE,
 *     NPPM_SAVECURRENTFILEAS, NPPM_SAVEFILE, NPPM_SAVEALLFILES) sends
 *     it the same way, from inside the plugin's SendMessage.
 *     Sent after the write instead: for a save made more than eight
 *     deep in other saves' handlers. */
#define NPPN_FILEBEFORESAVE        (NPPN_FIRST + 7)
/* v1: a file was saved. */
#define NPPN_FILESAVED             (NPPN_FIRST + 8)
/* v1: Code++ is shutting down; plugin should clean up. */
#define NPPN_SHUTDOWN              (NPPN_FIRST + 9)
/* v1: a different buffer became the active one. */
#define NPPN_BUFFERACTIVATED       (NPPN_FIRST + 10)
/* v1: the active buffer's lang-type changed. */
#define NPPN_LANGCHANGED           (NPPN_FIRST + 11)

/* v3: the user saved the Style Configurator. nmhdr.idFrom is the current
 *     buffer. Sent once the editor is drawn in the new styles. */
#define NPPN_WORDSTYLESUPDATED     (NPPN_FIRST + 12)
/* v3: a plugin's command-shortcut binding was changed.
 *     `nmhdr.idFrom` is the cmd id whose binding moved.
 *     `nmhdr.hwndFrom` carries a `ShortcutKey*` for an
 *     add/remap, NULL for a removal. Code++ today only
 *     fires this on the removal path (`NPPM_REMOVESHORTCUTBYCMDID`
 *     success); the add/remap path lands with
 *     `NPPM_SETSHORTCUTBYCMDID` in Phase 5. Plugins watching
 *     their own bindings see "the user removed your
 *     shortcut" by matching cmd id + NULL hwndFrom. */
#define NPPN_SHORTCUTREMAPPED      (NPPN_FIRST + 13)
/* v3: a file is about to be read. Sent just before NPPN_FILEBEFOREOPEN,
 *     with nmhdr.idFrom 0. */
#define NPPN_FILEBEFORELOAD        (NPPN_FIRST + 14)
/* v3: a previously-issued open did not complete successfully —
 *     load worker reported an error or the file was missing /
 *     unreadable. nmhdr.idFrom is 0: a buffer made for the open is
 *     gone by then. Do not pair the notifications of an open by id:
 *     an open that is refused sends this with no
 *     NPPN_FILEBEFOREOPEN before it, and a file that arrives at a
 *     buffer the user has typed into meanwhile opens in another,
 *     which is the one NPPN_FILEOPENED names. */
#define NPPN_FILELOADFAILED        (NPPN_FIRST + 15)
/* Never sent: Code++ has no read-only buffers. */
#define NPPN_READONLYCHANGED       (NPPN_FIRST + 16)
/* v3: tab order changed via the user's drag-to-reorder gesture
 *     or via `NPPM_*` paths that route through `Shell::move_tab`.
 *     Plugins that maintain per-tab UI state can re-sync from
 *     `NPPM_GETOPENFILENAMES`. nmhdr.idFrom is the buffer whose tab
 *     moved and nmhdr.hwndFrom, a number here and no handle, its new
 *     position. Both were the host's own until Phase 5.
 *     No-op moves (drag-and-drop back to the same slot) are
 *     filtered out by the host — plugins only see real
 *     reorders. */
#define NPPN_DOCORDERCHANGED       (NPPN_FIRST + 17)
/* v3: a session-restored buffer was rehydrated from its dirty
 *     backup file (untitled `new N` or a saved file whose
 *     last-edit was unsaved). Fires once per restored tab,
 *     after the buffer text is populated and the tab's metadata
 *     is in place. Carries the freshly-allocated buffer id.
 *     Plugins that audit-log file activity treat this like a
 *     `FILEOPENED` for the "what happened to last session's
 *     unsaved work" path. */
#define NPPN_SNAPSHOTDIRTYFILELOADED (NPPN_FIRST + 18)
/* v3: app is about to commit to shutdown — fired before
 *     NPPN_SHUTDOWN so plugins can save their own state
 *     alongside the host's session save. Upstream allows
 *     plugins to *veto* shutdown by responding to this in
 *     `beNotified`; Code++'s queue-deferred delivery means
 *     a veto cannot stop teardown that is already in
 *     progress, so the notification is informational only.
 *     Carries no buffer id; `nmhdr.idFrom` is 0. */
#define NPPN_BEFORESHUTDOWN        (NPPN_FIRST + 19)
/* Never sent: a quit of Code++ is not called off. */
#define NPPN_CANCELSHUTDOWN        (NPPN_FIRST + 20)
/* v3: an untitled buffer, nmhdr.idFrom, got another name, from the user
 *     or from NPPM_SETUNTITLEDNAME. The two come together, so a handler of
 *     the first is answered the new name already, where Notepad++'s is
 *     answered the old one. Renaming a buffer that has a file is a Save As
 *     in Code++ and is announced as one. A rename that is announced has
 *     happened, so NPPN_FILERENAMECANCEL is never sent. */
#define NPPN_FILEBEFORERENAME      (NPPN_FIRST + 21)
#define NPPN_FILERENAMECANCEL      (NPPN_FIRST + 22)
#define NPPN_FILERENAMED           (NPPN_FIRST + 23)
/* v3: the user is having the file of the buffer nmhdr.idFrom moved to the
 *     Recycle Bin. The first is sent once that is confirmed and before
 *     anything is done; NPPN_FILEDELETED or NPPN_FILEDELETEFAILED follows.
 *     If a handler of the first brings another tab to the front, nothing
 *     is deleted. */
#define NPPN_FILEBEFOREDELETE      (NPPN_FIRST + 24)
#define NPPN_FILEDELETEFAILED      (NPPN_FIRST + 25)
/* v3: the file the user had moved to the Recycle Bin is gone (above),
 *     its tab closed. Or a file open in a tab was deleted (or moved out
 *     from under us) externally — by another process, the OS file
 *     manager, a sync client, etc. Code++'s file watcher
 *     reports the `FileChange::Removed` event; the host queues
 *     this notification when the path matches a currently-open
 *     tab. The buffer text stays in memory (the tab is NOT
 *     auto-closed; the user can save-as to recover the file).
 *     Watcher stragglers — Removed events for paths no longer
 *     in any tab — are silently dropped, so plugins only see
 *     the notification for files they could have observed open.
 *     `nmhdr.idFrom` carries the deleted file's buffer id. */
#define NPPN_FILEDELETED           (NPPN_FIRST + 26)
/* v3: the OS-level dark/light theme preference changed.
 *     On Windows the host detects this via `WM_SETTINGCHANGE`
 *     with `lparam` pointing at the wide string
 *     `"ImmersiveColorSet"`. Plugins that paint their own
 *     chrome (a docked panel, a custom dialog, themed
 *     tooltips) re-read the system colour state and repaint
 *     when they observe this notification. Code++ sends it when
 *     its own scheme turns dark or light, once it has restyled
 *     the editor, so NPPM_ISDARKMODEENABLED and
 *     NPPM_GETDARKMODECOLORS already answer for the new scheme:
 *     on Linux (GTK) when the GTK theme does, on Windows and
 *     macOS when Preferences → Dark Mode or the system's
 *     appearance it follows does. A system change that leaves
 *     Code++'s scheme as it was sends nothing. Carries no
 *     payload; `nmhdr.idFrom` is 0. */
#define NPPN_DARKMODECHANGED       (NPPN_FIRST + 27)
#define NPPN_CMDLINEPLUGINMSG      (NPPN_FIRST + 28)
#define NPPN_EXTERNALLEXERBUFFER   (NPPN_FIRST + 29)
/* v3: a Replace All, or a Replace in Files, changed an open buffer.
 *     nmhdr.hwndFrom is the buffer's id, a number and no handle, and
 *     nmhdr.idFrom is 0. No SCN_MODIFIED is sent for any of its
 *     replacements, so a plugin that follows the text reads it again. */
#define NPPN_GLOBALMODIFIED        (NPPN_FIRST + 30)

#endif /* CODEPP_NPPCOMPAT_NOTEPAD_PLUS_MSGS_H */
