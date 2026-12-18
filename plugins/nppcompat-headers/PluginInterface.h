/*
 * PluginInterface.h — Notepad++-compatible plugin entry-point ABI.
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
 */

#ifndef CODEPP_NPPCOMPAT_PLUGININTERFACE_H
#define CODEPP_NPPCOMPAT_PLUGININTERFACE_H

/*
 * A plugin DLL exports exactly six C entry points that Code++ resolves
 * at load time. The Win32 calling convention is __cdecl on x86 and
 * x64 (__cdecl is a no-op on x64; this matches what Notepad++ does and
 * keeps every existing plugin DLL ABI-compatible).
 *
 * Plugins are responsible for #defining UNICODE / _UNICODE before
 * including this header, so TCHAR resolves to wchar_t. Code++ on
 * Windows passes wide strings throughout, so an ANSI plugin (isUnicode()
 * returning FALSE) is refused at load, before any other entry point
 * runs — as Notepad++ refuses it.
 */

#include <windows.h>
#include "Scintilla.h"            /* SCNotification, sptr_t, uptr_t */
#include "Notepad_plus_msgs.h"    /* NPPM_*, NPPN_* */

#ifdef __cplusplus
#  include <cstdbool>             /* bool in extern "C" structs (C++17+) */
extern "C" {
#else
#  include <stdbool.h>            /* bool in pure C builds */
#endif

/*
 * Convenience macro for plugin authors. Apply at each entry-point
 * **definition** so the function exports with C linkage regardless of
 * whether the .cpp / .c file wraps it in `extern "C"`. Not applying
 * this (or hand-writing `extern "C" __declspec(dllexport)`) on the
 * definition produces a name-mangled symbol that GetProcAddress
 * cannot resolve — Code++ then refuses to load the DLL with a
 * "missing entry point" error.
 *
 * Example:
 *
 *   CODEPP_PLUGIN_EXPORT void setInfo(NppData data) { ... }
 */
#ifdef __cplusplus
#  define CODEPP_PLUGIN_EXPORT extern "C" __declspec(dllexport)
#else
#  define CODEPP_PLUGIN_EXPORT __declspec(dllexport)
#endif

/*
 * Maximum number of TCHARs in a FuncItem's menu-item name, **including**
 * the trailing null. Notepad++ has historically capped this at 64.
 */
#define MENU_TITLE_LENGTH 64

/*
 * Host data delivered to the plugin in the first setInfo() call.
 *
 *   _nppHandle             — the main Code++ window. Plugins SendMessage
 *                            this with NPPM_* requests.
 *   _scintillaMainHandle   — the primary Scintilla view's HWND. Plugins
 *                            SendMessage this with SCI_* requests.
 *   _scintillaSecondHandle — the second view's handle: a live Scintilla,
 *                            set up as the main one is. As in Notepad++
 *                            it is hidden until a tab is moved to it,
 *                            and then holds the empty "new 1" that
 *                            NPPM_GETBUFFERIDFROMPOS(0, SUB_VIEW) names;
 *                            the main view is, the same way, while every
 *                            tab is in the second. Ask which view is in
 *                            front with NPPM_GETCURRENTSCINTILLA. What
 *                            either notifies reaches beNotified, so
 *                            check hwndFrom. Text put into a hidden view
 *                            is not saved: it is dropped without a
 *                            question, when a tab comes to that view or
 *                            Code++ exits.
 *                            NULL until Phase 5, and still if the host
 *                            could not make the view.
 */
typedef struct NppData_ {
    HWND _nppHandle;
    HWND _scintillaMainHandle;
    HWND _scintillaSecondHandle;
} NppData;

/*
 * Keyboard accelerator for a plugin menu item. _isCtrl/_isAlt/_isShift
 * are the modifier flags; _key is the virtual-key code (VK_* per the
 * Win32 API). NULL in FuncItem._pShKey means "no accelerator".
 *
 * Field types are `bool` (1 byte each), not Win32 `BOOL` (4 bytes).
 * This matches the public ABI: a plugin compiled against the standard
 * Notepad++ headers passes a 4-byte struct (3 × bool + 1 × UCHAR),
 * not a 16-byte one. Reading `BOOL` here would dereference past the
 * struct and corrupt subsequent parsing of the plugin's accelerator
 * table.
 */
typedef struct ShortcutKey_ {
    bool _isCtrl;
    bool _isAlt;
    bool _isShift;
    UCHAR _key;
} ShortcutKey;

/*
 * Function pointer for a plugin's menu command. Called on the UI
 * thread; takes no parameters and returns nothing.
 */
typedef void (*PFUNCPLUGINCMD)(void);

/*
 * One menu entry contributed by the plugin. The plugin returns an
 * array of these from getFuncsArray(). Each entry becomes a Code++
 * menu item under "Plugins → <plugin name> → <_itemName>".
 *
 *   _itemName       — UTF-16 menu label, null-terminated, ≤ MENU_TITLE_LENGTH.
 *   _pFunc          — invoked when the item is clicked.
 *   _cmdID          — set by Code++ at load time to the menu-command
 *                     identifier; plugins read this back to send
 *                     NPPM_MENUCOMMAND or check menu state. Plugins
 *                     should leave this 0 in the static initializer.
 *   _init2Check     — if TRUE, the menu item starts in the checked state
 *                     (a checkmark glyph). Plugins toggle subsequently
 *                     via NPPM_SETMENUITEMCHECK; a click never ticks or
 *                     unticks the item by itself. Honoured on every
 *                     platform.
 *   _pShKey         — optional accelerator. Heap-allocated by the plugin
 *                     (typically `new ShortcutKey{...}`); ownership stays
 *                     with the plugin and survives until SHUTDOWN.
 */
typedef struct FuncItem_ {
    TCHAR _itemName[MENU_TITLE_LENGTH];
    PFUNCPLUGINCMD _pFunc;
    int _cmdID;
    BOOL _init2Check;
    ShortcutKey *_pShKey;
} FuncItem;

/*
 * The six required entry points. Plugins implement these in their own
 * translation unit; the dllexport attribute makes them visible to
 * Code++'s GetProcAddress lookups.
 *
 * Lifecycle — Notepad++'s order, measured with a probe plugin loaded
 * into both hosts:
 *
 *   1. Code++ enumerates plugin DLLs in the plugins folder, in
 *      Notepad++'s layout and no other: plugins\<name>\<name>.dll,
 *      the folder and file names matched regardless of case. A DLL
 *      placed directly in the plugins folder, one a level deeper, and
 *      anything in plugins\config are not loaded — nor by Notepad++.
 *      Each DLL stays unloaded.
 *   2. On first user touch (Plugins menu open, a hotkey the plugin
 *      owns, or a dock panel of its restored from the last session)
 *      every pending plugin is loaded. For each, the DLL is mapped,
 *      the six entry points are resolved, then:
 *        a) isUnicode() — FALSE refuses the plugin; nothing else runs.
 *        b) getName() — returns the menu-bar label for this plugin.
 *        c) setInfo(NppData) — host hands over its window handles.
 *        d) getFuncsArray() — returns the menu entries; each gets its
 *           _cmdID.
 *   3. Once all of them are loaded, their menu items are installed
 *      (_init2Check applied), and then — each notification reaching
 *      every one of those plugins before the next begins:
 *        NPPN_TBMODIFICATION; then, for each of their dock panels
 *        that was open when the host last quit, that panel's own
 *        command FuncItem[tTbData.dlgID] is run, as if clicked (see
 *        Docking.h); then NPPN_BUFFERACTIVATED for the current
 *        buffer; then NPPN_READY.
 *      A plugin can therefore tick its own menu items from either
 *      handler, and is told READY only after every plugin of its
 *      batch has had TBMODIFICATION and its panels are back — or, on
 *      Windows and Linux, not at all if the host is asked to quit
 *      meanwhile (6).
 *   4. beNotified() is called for every NPPN_ notification delivered
 *      while the plugin is loaded, and for Scintilla's own SCN_
 *      notifications (nmhdr.code 2000 to 2999), as in Notepad++:
 *        - Whose. The editor's, with nmhdr.hwndFrom the editor's
 *          handle. On Windows also those of a Scintilla control made
 *          in the host's own window (NPPM_CREATESCINTILLAHANDLE with a
 *          NULL lParam or the npp handle), with hwndFrom that control,
 *          so compare hwndFrom before acting on "the editor". On Linux
 *          and macOS a plugin's own Scintilla notifies its
 *          messageProc (5).
 *        - Which. Every code, SCN_PAINTED and SCN_UPDATEUI included,
 *          with the exceptions below, so a handler returns at once
 *          for a code it does not use.
 *          Of SCN_MODIFIED only those carrying an inserted or deleted
 *          text, an undo or redo step or an indicator change, until a
 *          plugin asks for more (NPPM_ADDSCNMODIFIEDFLAGS).
 *        - When. One raised by the user's typing, or by a SCI_
 *          message a plugin sent, arrives inside it and before the
 *          host acts on it, as in Notepad++: the handler's own NPPM_
 *          and SCI_ messages are answered, and a notification they
 *          raise arrives nested inside the handler, so before the
 *          plugins after this one hear the outer one. One raised by
 *          the host's own work (Undo from its menu, a line-ending
 *          conversion, a save's save point) arrives when that work is
 *          done, in the order raised: before the NPPM_ message that
 *          asked for it returns, and before the NPPN_ notifications
 *          of the same command. A menu command asked for from inside
 *          a notification of the document itself (SCN_MODIFIED, the
 *          save points, SCN_MODIFYATTEMPTRO, SCN_STYLENEEDED,
 *          SCN_NEEDSHOWN) runs once that notification is over, since it may switch or
 *          close the document that is raising it; from any other, at
 *          once. For the same reason the host's own windows take no
 *          input while a message loop of the plugin's runs inside one
 *          of those; the plugin's windows and its docked panels do.
 *          The text of one that waited (SCN_MODIFIED's, and the
 *          string of an autocompletion, user-list or URI-dropped
 *          notification) is a copy; position and the other numbers
 *          are as they were when it was raised, and the document may
 *          have changed since. The text of one passed on at once is
 *          Scintilla's own memory, which every plugin is handed.
 *          Either is valid for the call only: copy what you keep,
 *          and do not write to it.
 *        - What is not passed on. What the host does to a document
 *          for its own bookkeeping: a file's text being put in as it
 *          is opened or reloaded, and a document shown for a moment
 *          to save it or read it from behind the tab in front.
 *          Notepad++ does that work in a view of its own, and plugins
 *          hear nothing of it there either (measured for a file
 *          being opened). Nothing is passed on once the host has
 *          begun to quit, and what was still waiting then is dropped.
 *      A plugin is loaded when it is first needed (2), and hears
 *      nothing before that. Until Phase 5 Code++ passed no SCN_
 *      notification on at all.
 *   5. messageProc() is called for plugin-targeted Win32 messages
 *      that aren't NPPN/SCN notifications. On Linux and macOS it also
 *      receives the DMN_* notifications about the plugin's dock panels,
 *      which Windows sends to the panel's own window instead
 *      (Docking.h). There it also receives, as WM_NOTIFY, the
 *      notifications of the Scintilla widgets and views the host made
 *      for the plugin (NPPM_CREATESCINTILLAHANDLE), which Windows sends
 *      to the control's parent window. The NMHDR's hwndFrom tells the
 *      two apart: the npp handle for a DMN_*, the widget or view for a
 *      Scintilla notification.
 *   6. NPPN_SHUTDOWN fires at exit. On Windows the DLL is then
 *      unloaded, as in Notepad++, once every window is gone: end your
 *      threads by then, since one still running in the DLL crashes. On
 *      Linux and macOS it stays loaded until the process ends.
 *      On Windows and Linux the quit runs only once whatever asked for
 *      it has returned — from the host's own main loop, or on Linux at
 *      startup before that loop starts — never inside a handler, a call
 *      the host made into a plugin, or a loop a plugin runs (a
 *      GetMessage loop or gtk_main() until its window closes, say). On
 *      Windows that also keeps the host's WM_QUIT out of a plugin's own
 *      loop. So NPPN_BEFORESHUTDOWN and NPPN_SHUTDOWN never arrive
 *      inside plugin code that is still running, and once they have
 *      been sent no NPPN_ or DMN_ notification follows and no plugin
 *      command runs. SCN_ notifications to beNotified stop when the
 *      quit begins (4); those a Scintilla control of the plugin's own
 *      sends to its messageProc, or to a window of the plugin's, are
 *      not affected. A quit asked for while plugins are
 *      loading stops the load at its next step: a plugin loaded by then
 *      may hear the shutdown pair without having heard NPPN_READY — or
 *      NPPN_TBMODIFICATION, if the stop came before its turn — no
 *      restored panel's command runs, and once the load has stopped its
 *      own commands are refused. Save in NPPN_SHUTDOWN only what was
 *      loaded before NPPN_READY (in setInfo, say), or check that READY
 *      came.
 *
 * Plugins must not perform expensive work in setInfo or getName —
 * those run synchronously on the UI thread.
 */

__declspec(dllexport) void         setInfo(NppData);
__declspec(dllexport) const TCHAR *getName(void);
__declspec(dllexport) FuncItem    *getFuncsArray(int *nbF);
__declspec(dllexport) void         beNotified(SCNotification *notification);
__declspec(dllexport) LRESULT      messageProc(UINT message, WPARAM wParam, LPARAM lParam);
__declspec(dllexport) BOOL         isUnicode(void);

/*
 * Lexers. A plugin that also exports Lexilla's GetLexerCount offers
 * lexers, and must then export GetLexerName and CreateLexer too, or it
 * is refused (both hosts). They are read after getFuncsArray(): each
 * name, once, is a language numbered from L_EXTERNAL in the order taken,
 * as many as the Language menu has rows for (IDM_LANG_EXTERNAL to
 * IDM_LANG_EXTERNAL_LIMIT, in menuCmdID.h), and CreateLexer is called
 * for a new lexer each time a buffer is given the language. Its colours,
 * keywords and file extensions come from <module name>.xml in the
 * plugins' configuration folder (NPPM_GETPLUGINSCONFIGDIR), in
 * Notepad++'s own <Languages> and <LexerStyles> shapes; Notepad++
 * refuses a plugin whose file is missing, where Code++ takes its lexers
 * with no colours of their own. Code++ loads plugins lazily, so a file a
 * lexer claims shows plain until its plugin has loaded, and is given the
 * lexer once the plugin has heard NPPN_READY. The three functions are
 * declared in Lexilla.h, with LEXILLA_CALL (__stdcall on 32-bit
 * Windows). A plugin that does not offer lexers must not export them:
 * a static Lexilla linked into it would.
 */

#ifdef __cplusplus
}
#endif

#endif /* CODEPP_NPPCOMPAT_PLUGININTERFACE_H */
