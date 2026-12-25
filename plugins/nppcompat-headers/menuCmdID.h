/*
 * menuCmdID.h — Notepad++-compatible menu-command identifiers.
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
 * Plugins reference these identifiers when they want to invoke a
 * built-in menu command, with NPPM_MENUCOMMAND or by sending the npp
 * handle a WM_COMMAND with the id in wParam; the two do the same. The
 * command has run when SendMessage returns, as in Notepad++: ask for
 * IDM_FILE_NEW and the next message reaches the new tab. Asked for from
 * plugin code that runs inside another NPPM_* message (a window
 * procedure the host's own work calls), it runs once that message has
 * been answered, and one of these asked for from inside a notification
 * of the document, SCN_MODIFIED for one, runs once that is over
 * (PluginInterface.h).
 *
 * An id Code++ has no command for does nothing. On Linux and macOS that
 * includes a few Windows has: the User Defined Language editor and
 * PowerShell, the updater on Linux, and on macOS also the session
 * files, Print Now and Begin/End Select.
 *
 * Every value is Notepad++'s, name for name: tools/npp-abi-check
 * compares them with Notepad++'s published numbers. Until Phase 5 many
 * were not, some sitting on other Notepad++ commands (DESIGN.md §7.4).
 */

#ifndef CODEPP_NPPCOMPAT_MENUCMDID_H
#define CODEPP_NPPCOMPAT_MENUCMDID_H

/*
 * Base id for built-in menu commands, Notepad++'s IDM. Plugin-allocated
 * cmdIDs (via NPPM_ALLOCATECMDID) come from a non-overlapping range;
 * see Notepad_plus_msgs.h.
 */
#define IDM 40000

/* File menu (v1: Phase 2 already supports Save / Exit; Phase 3 adds
 * the rest). */
#define IDM_FILE       (IDM + 1000)
#define IDM_FILE_NEW              (IDM_FILE + 1)
#define IDM_FILE_OPEN             (IDM_FILE + 2)
#define IDM_FILE_CLOSE            (IDM_FILE + 3)
#define IDM_FILE_CLOSEALL         (IDM_FILE + 4)
#define IDM_FILE_CLOSEALL_BUT_CURRENT (IDM_FILE + 5)
#define IDM_FILE_SAVE             (IDM_FILE + 6)
#define IDM_FILE_SAVEALL          (IDM_FILE + 7)
#define IDM_FILE_SAVEAS           (IDM_FILE + 8)
#define IDM_FILE_PRINT            (IDM_FILE + 10)
/* Print without the dialog. Notepad++ numbers it outside the File
 * range. */
#define IDM_FILE_PRINTNOW         1001
#define IDM_FILE_EXIT             (IDM_FILE + 11)
#define IDM_FILE_LOADSESSION      (IDM_FILE + 12)
#define IDM_FILE_SAVESESSION      (IDM_FILE + 13)
#define IDM_FILE_RELOAD           (IDM_FILE + 14)
#define IDM_FILE_SAVECOPYAS       (IDM_FILE + 15)
#define IDM_FILE_DELETE           (IDM_FILE + 16)
#define IDM_FILE_RENAME           (IDM_FILE + 17)
#define IDM_FILE_CLOSEALL_TOLEFT  (IDM_FILE + 9)
#define IDM_FILE_CLOSEALL_TORIGHT (IDM_FILE + 18)
#define IDM_FILE_OPEN_FOLDER      (IDM_FILE + 19)
#define IDM_FILE_OPEN_CMD         (IDM_FILE + 20)
#define IDM_FILE_RESTORELASTCLOSEDFILE (IDM_FILE + 21)
#define IDM_FILE_OPENFOLDERASWORKSPACE (IDM_FILE + 22)
#define IDM_FILE_OPEN_DEFAULT_VIEWER (IDM_FILE + 23)
#define IDM_FILE_CLOSEALL_UNCHANGED (IDM_FILE + 24)
#define IDM_FILE_CONTAININGFOLDERASWORKSPACE (IDM_FILE + 25)
#define IDM_FILE_CLOSEALL_BUT_PINNED (IDM_FILE + 26)
#define IDM_FILE_OPEN_POWERSHELL  (IDM_FILE + 27)

/* Edit menu (v3+). Code++ wires Cut/Copy/Paste in Phase 3. */
#define IDM_EDIT       (IDM + 2000)
#define IDM_EDIT_CUT              (IDM_EDIT + 1)
#define IDM_EDIT_COPY             (IDM_EDIT + 2)
#define IDM_EDIT_UNDO             (IDM_EDIT + 3)
#define IDM_EDIT_REDO             (IDM_EDIT + 4)
#define IDM_EDIT_PASTE            (IDM_EDIT + 5)
#define IDM_EDIT_DELETE           (IDM_EDIT + 6)
#define IDM_EDIT_SELECTALL        (IDM_EDIT + 7)
#define IDM_EDIT_DUP_LINE         (IDM_EDIT + 10)
#define IDM_EDIT_TRANSPOSE_LINE   (IDM_EDIT + 11)
#define IDM_EDIT_SPLIT_LINES      (IDM_EDIT + 12)
#define IDM_EDIT_JOIN_LINES       (IDM_EDIT + 13)
#define IDM_EDIT_BEGINENDSELECT   (IDM_EDIT + 20)
#define IDM_EDIT_FULLPATHTOCLIP   (IDM_EDIT + 29)
#define IDM_EDIT_FILENAMETOCLIP   (IDM_EDIT + 30)
#define IDM_EDIT_CURRENTDIRTOCLIP (IDM_EDIT + 31)
#define IDM_OPEN_ALL_RECENT_FILE  (IDM_EDIT + 40)
#define IDM_CLEAN_RECENT_FILE_LIST (IDM_EDIT + 41)
#define IDM_EDIT_BEGINENDSELECT_COLUMNMODE (IDM_EDIT + 89)

/* Search menu (v4: Find/Replace + find-in-files). */
#define IDM_SEARCH     (IDM + 3000)
#define IDM_SEARCH_FIND           (IDM_SEARCH + 1)
#define IDM_SEARCH_FINDNEXT       (IDM_SEARCH + 2)
#define IDM_SEARCH_REPLACE        (IDM_SEARCH + 3)
#define IDM_SEARCH_GOTOLINE       (IDM_SEARCH + 4)
#define IDM_SEARCH_TOGGLE_BOOKMARK (IDM_SEARCH + 5)
#define IDM_SEARCH_NEXT_BOOKMARK  (IDM_SEARCH + 6)
#define IDM_SEARCH_PREV_BOOKMARK  (IDM_SEARCH + 7)
#define IDM_SEARCH_CLEAR_BOOKMARKS (IDM_SEARCH + 8)
#define IDM_SEARCH_FINDPREV       (IDM_SEARCH + 10)
#define IDM_SEARCH_FINDINFILES    (IDM_SEARCH + 13)
#define IDM_SEARCH_MARKALLEXT1   (IDM_SEARCH + 22)
#define IDM_SEARCH_UNMARKALLEXT1 (IDM_SEARCH + 23)
#define IDM_SEARCH_MARKALLEXT2   (IDM_SEARCH + 24)
#define IDM_SEARCH_UNMARKALLEXT2 (IDM_SEARCH + 25)
#define IDM_SEARCH_MARKALLEXT3   (IDM_SEARCH + 26)
#define IDM_SEARCH_UNMARKALLEXT3 (IDM_SEARCH + 27)
#define IDM_SEARCH_MARKALLEXT4   (IDM_SEARCH + 28)
#define IDM_SEARCH_UNMARKALLEXT4 (IDM_SEARCH + 29)
#define IDM_SEARCH_MARKALLEXT5   (IDM_SEARCH + 30)
#define IDM_SEARCH_UNMARKALLEXT5 (IDM_SEARCH + 31)
#define IDM_SEARCH_CLEARALLMARKS  (IDM_SEARCH + 32)
#define IDM_SEARCH_MARKONEEXT1    (IDM_SEARCH + 62)
#define IDM_SEARCH_MARKONEEXT2    (IDM_SEARCH + 63)
#define IDM_SEARCH_MARKONEEXT3    (IDM_SEARCH + 64)
#define IDM_SEARCH_MARKONEEXT4    (IDM_SEARCH + 65)
#define IDM_SEARCH_MARKONEEXT5    (IDM_SEARCH + 66)

/* View menu (v3+: tab strip; v4: zoom / wrap). */
#define IDM_VIEW       (IDM + 4000)
#define IDM_VIEW_FOLDALL          (IDM_VIEW + 10)
#define IDM_VIEW_WRAP             (IDM_VIEW + 22)
#define IDM_VIEW_ZOOMIN           (IDM_VIEW + 23)
#define IDM_VIEW_ZOOMOUT          (IDM_VIEW + 24)
#define IDM_VIEW_UNFOLDALL        (IDM_VIEW + 29)
#define IDM_VIEW_FOLD_CURRENT     (IDM_VIEW + 30)
#define IDM_VIEW_UNFOLD_CURRENT   (IDM_VIEW + 31)
/* The other levels' ids lie between the first's and the eighth's. */
#define IDM_VIEW_FOLD_1           (IDM_VIEW + 51)
#define IDM_VIEW_FOLD_8           (IDM_VIEW + 58)
#define IDM_VIEW_UNFOLD_1         (IDM_VIEW + 61)
#define IDM_VIEW_UNFOLD_8         (IDM_VIEW + 68)
#define IDM_VIEW_FULLSCREENTOGGLE (IDM_VIEW + 32)
#define IDM_VIEW_ZOOMRESTORE      (IDM_VIEW + 33)
#define IDM_VIEW_ALL_CHARACTERS   (IDM_VIEW + 19)
#define IDM_VIEW_INDENT_GUIDE     (IDM_VIEW + 20)
#define IDM_VIEW_TAB_SPACE        (IDM_VIEW + 25)
#define IDM_VIEW_EOL              (IDM_VIEW + 26)
#define IDM_PINTAB                (IDM_VIEW + 48)
/* To the other of the two views, while both are shown. */
#define IDM_VIEW_SWITCHTO_OTHER_VIEW (IDM_VIEW + 72)
#define IDM_VIEW_DOC_MAP          (IDM_VIEW + 80)
#define IDM_VIEW_FILEBROWSER      (IDM_VIEW + 85)
#define IDM_VIEW_TAB1             (IDM_VIEW + 86)
#define IDM_VIEW_TAB9             (IDM_VIEW + 94)
#define IDM_VIEW_TAB_MOVEFORWARD  (IDM_VIEW + 98)
#define IDM_VIEW_TAB_MOVEBACKWARD (IDM_VIEW + 99)
#define IDM_VIEW_TAB_COLOUR_NONE  (IDM_VIEW + 110)
#define IDM_VIEW_TAB_COLOUR_1     (IDM_VIEW + 111)
#define IDM_VIEW_TAB_COLOUR_5     (IDM_VIEW + 115)
#define IDM_VIEW_TAB_START        (IDM_VIEW + 116)
#define IDM_VIEW_TAB_END          (IDM_VIEW + 117)
/* Numbered outside the View range, as the Window menu's tabs and the tab
 * bar's drop-down list are. */
/* Move the current tab to the other view, showing that view for it. */
#define IDM_VIEW_GOTO_ANOTHER_VIEW 10001
/* Show the current tab in the other view as well: one buffer, one id, in
 * both. */
#define IDM_VIEW_CLONE_TO_ANOTHER_VIEW 10002
#define IDM_VIEW_GOTO_NEW_INSTANCE 10003
#define IDM_VIEW_LOAD_IN_NEW_INSTANCE 10004
#define IDM_VIEW_GOTO_START       10005
#define IDM_VIEW_GOTO_END         10006
#define IDM_WINDOW_MRU_FIRST      11020
#define IDM_WINDOW_MRU_LIMIT      11059
#define IDM_DROPLIST_MRU_FIRST    14020
#define IDM_VIEW_TAB_NEXT         (IDM_VIEW + 95)
#define IDM_VIEW_TAB_PREV         (IDM_VIEW + 96)

/* Encoding menu (v4). The "Encode in" commands reinterpret the buffer
 * and the "Convert to" (CONV2) ones re-encode it. Mind the names:
 * IDM_FORMAT_UTF_8 is UTF-8 *with* the byte-order mark and
 * IDM_FORMAT_AS_UTF_8 is UTF-8 without it. */
#define IDM_FORMAT     (IDM + 5000)
/* Edit -> EOL Conversion: convert the current buffer's line endings to
 * CRLF, LF or CR. Sent with NPPM_MENUCOMMAND, these work on every
 * platform. */
#define IDM_FORMAT_TODOS          (IDM_FORMAT + 1)
#define IDM_FORMAT_TOUNIX         (IDM_FORMAT + 2)
#define IDM_FORMAT_TOMAC          (IDM_FORMAT + 3)
#define IDM_FORMAT_ANSI           (IDM_FORMAT + 4)
#define IDM_FORMAT_UTF_8          (IDM_FORMAT + 5)
#define IDM_FORMAT_UTF_16BE       (IDM_FORMAT + 6)
#define IDM_FORMAT_UTF_16LE       (IDM_FORMAT + 7)
#define IDM_FORMAT_AS_UTF_8       (IDM_FORMAT + 8)
#define IDM_FORMAT_CONV2_ANSI     (IDM_FORMAT + 9)
#define IDM_FORMAT_CONV2_AS_UTF_8 (IDM_FORMAT + 10)
#define IDM_FORMAT_CONV2_UTF_8    (IDM_FORMAT + 11)
#define IDM_FORMAT_CONV2_UTF_16BE (IDM_FORMAT + 12)
#define IDM_FORMAT_CONV2_UTF_16LE (IDM_FORMAT + 13)

/* Language menu (v4.6). IDM_LANG_EXTERNAL + i is the i-th lexer a plugin
 * supplies, language L_EXTERNAL + i, up to and including
 * IDM_LANG_EXTERNAL_LIMIT. IDM_LANG_USER is the base the User Defined
 * Language rows count from, which NPPM_GETNBUSERLANG also hands out:
 * NPPM_MENUCOMMAND with IDM_LANG_USER + 1 + i switches the current
 * buffer to the i-th of them, while the command stays below
 * IDM_LANG_USER_LIMIT. */
#define IDM_LANG       (IDM + 6000)
#define IDM_LANG_EXTERNAL         (IDM_LANG + 165)
#define IDM_LANG_EXTERNAL_LIMIT   (IDM_LANG + 179)
#define IDM_LANG_USER             (IDM_LANG + 180)
#define IDM_LANG_USER_LIMIT       (IDM_LANG + 210)
#define IDM_LANG_USER_DLG         (IDM_LANG + 250)
#define IDM_LANG_OPENUDLDIR       (IDM_LANG + 300)
#define IDM_LANG_UDLCOLLECTION_PROJECT_SITE (IDM_LANG + 301)
#define IDM_LANGSTYLE_CONFIG_DLG  (IDM_LANG + 1)
/* The built-in languages. The menu's numbers, not the L_* ones. */
#define IDM_LANG_C                (IDM_LANG + 2)
#define IDM_LANG_CPP              (IDM_LANG + 3)
#define IDM_LANG_JAVA             (IDM_LANG + 4)
#define IDM_LANG_HTML             (IDM_LANG + 5)
#define IDM_LANG_XML              (IDM_LANG + 6)
#define IDM_LANG_JS               (IDM_LANG + 7)
#define IDM_LANG_PHP              (IDM_LANG + 8)
#define IDM_LANG_ASP              (IDM_LANG + 9)
#define IDM_LANG_CSS              (IDM_LANG + 10)
#define IDM_LANG_PASCAL           (IDM_LANG + 11)
#define IDM_LANG_PYTHON           (IDM_LANG + 12)
#define IDM_LANG_PERL             (IDM_LANG + 13)
#define IDM_LANG_OBJC             (IDM_LANG + 14)
#define IDM_LANG_ASCII            (IDM_LANG + 15)
#define IDM_LANG_TEXT             (IDM_LANG + 16)
#define IDM_LANG_RC               (IDM_LANG + 17)
#define IDM_LANG_MAKEFILE         (IDM_LANG + 18)
#define IDM_LANG_INI              (IDM_LANG + 19)
#define IDM_LANG_SQL              (IDM_LANG + 20)
#define IDM_LANG_VB               (IDM_LANG + 21)
#define IDM_LANG_BATCH            (IDM_LANG + 22)
#define IDM_LANG_CS               (IDM_LANG + 23)
#define IDM_LANG_LUA              (IDM_LANG + 24)
#define IDM_LANG_TEX              (IDM_LANG + 25)
#define IDM_LANG_FORTRAN          (IDM_LANG + 26)
#define IDM_LANG_BASH             (IDM_LANG + 27)
#define IDM_LANG_FLASH            (IDM_LANG + 28)
#define IDM_LANG_NSIS             (IDM_LANG + 29)
#define IDM_LANG_TCL              (IDM_LANG + 30)
#define IDM_LANG_LISP             (IDM_LANG + 31)
#define IDM_LANG_SCHEME           (IDM_LANG + 32)
#define IDM_LANG_ASM              (IDM_LANG + 33)
#define IDM_LANG_DIFF             (IDM_LANG + 34)
#define IDM_LANG_PROPS            (IDM_LANG + 35)
#define IDM_LANG_PS               (IDM_LANG + 36)
#define IDM_LANG_RUBY             (IDM_LANG + 37)
#define IDM_LANG_SMALLTALK        (IDM_LANG + 38)
#define IDM_LANG_VHDL             (IDM_LANG + 39)
#define IDM_LANG_CAML             (IDM_LANG + 40)
#define IDM_LANG_KIX              (IDM_LANG + 41)
#define IDM_LANG_ADA              (IDM_LANG + 42)
#define IDM_LANG_VERILOG          (IDM_LANG + 43)
#define IDM_LANG_AU3              (IDM_LANG + 44)
#define IDM_LANG_MATLAB           (IDM_LANG + 45)
#define IDM_LANG_HASKELL          (IDM_LANG + 46)
#define IDM_LANG_INNO             (IDM_LANG + 47)
#define IDM_LANG_CMAKE            (IDM_LANG + 48)
#define IDM_LANG_YAML             (IDM_LANG + 49)
#define IDM_LANG_COBOL            (IDM_LANG + 50)
#define IDM_LANG_D                (IDM_LANG + 51)
#define IDM_LANG_GUI4CLI          (IDM_LANG + 52)
#define IDM_LANG_POWERSHELL       (IDM_LANG + 53)
#define IDM_LANG_R                (IDM_LANG + 54)
#define IDM_LANG_JSP              (IDM_LANG + 55)
#define IDM_LANG_COFFEESCRIPT     (IDM_LANG + 56)
#define IDM_LANG_JSON             (IDM_LANG + 57)
#define IDM_LANG_FORTRAN_77       (IDM_LANG + 58)
#define IDM_LANG_BAANC            (IDM_LANG + 59)
#define IDM_LANG_SREC             (IDM_LANG + 60)
#define IDM_LANG_IHEX             (IDM_LANG + 61)
#define IDM_LANG_TEHEX            (IDM_LANG + 62)
#define IDM_LANG_SWIFT            (IDM_LANG + 63)
#define IDM_LANG_ASN1             (IDM_LANG + 64)
#define IDM_LANG_AVS              (IDM_LANG + 65)
#define IDM_LANG_BLITZBASIC       (IDM_LANG + 66)
#define IDM_LANG_PUREBASIC        (IDM_LANG + 67)
#define IDM_LANG_FREEBASIC        (IDM_LANG + 68)
#define IDM_LANG_CSOUND           (IDM_LANG + 69)
#define IDM_LANG_ERLANG           (IDM_LANG + 70)
#define IDM_LANG_ESCRIPT          (IDM_LANG + 71)
#define IDM_LANG_FORTH            (IDM_LANG + 72)
#define IDM_LANG_LATEX            (IDM_LANG + 73)
#define IDM_LANG_MMIXAL           (IDM_LANG + 74)
#define IDM_LANG_NIM              (IDM_LANG + 75)
#define IDM_LANG_NNCRONTAB        (IDM_LANG + 76)
#define IDM_LANG_OSCRIPT          (IDM_LANG + 77)
#define IDM_LANG_REBOL            (IDM_LANG + 78)
#define IDM_LANG_REGISTRY         (IDM_LANG + 79)
#define IDM_LANG_RUST             (IDM_LANG + 80)
#define IDM_LANG_SPICE            (IDM_LANG + 81)
#define IDM_LANG_TXT2TAGS         (IDM_LANG + 82)
#define IDM_LANG_VISUALPROLOG     (IDM_LANG + 83)
#define IDM_LANG_TYPESCRIPT       (IDM_LANG + 84)
#define IDM_LANG_JSON5            (IDM_LANG + 85)
#define IDM_LANG_MSSQL            (IDM_LANG + 86)
#define IDM_LANG_GDSCRIPT         (IDM_LANG + 87)
#define IDM_LANG_HOLLYWOOD        (IDM_LANG + 88)
#define IDM_LANG_GOLANG           (IDM_LANG + 89)
#define IDM_LANG_RAKU             (IDM_LANG + 90)
#define IDM_LANG_TOML             (IDM_LANG + 91)
#define IDM_LANG_SAS              (IDM_LANG + 92)
#define IDM_LANG_ERRORLIST        (IDM_LANG + 93)
#define IDM_LANG_ESCSEQ           (IDM_LANG + 94)
#define IDM_LANG_STTXT            (IDM_LANG + 95)

/* "?" menu. */
#define IDM_ABOUT      (IDM + 7000)
#define IDM_HOMESWEETHOME         (IDM_ABOUT + 1)
#define IDM_PROJECTPAGE           (IDM_ABOUT + 2)
#define IDM_FORUM                 (IDM_ABOUT + 4)
#define IDM_UPDATE_NPP            (IDM_ABOUT + 6)

/* Settings menu (v4+). */
#define IDM_SETTING    (IDM + 8000)
#define IDM_SETTING_PREFERENCE    (IDM_SETTING + 11)
#define IDM_SETTING_OPENPLUGINSDIR (IDM_SETTING + 14)
#define IDM_SETTING_PLUGINADM     (IDM_SETTING + 15)

/* Tools menu. */
#define IDM_TOOL       (IDM + 8500)

/* Run menu. */
#define IDM_EXECUTE    (IDM + 9000)

#endif /* CODEPP_NPPCOMPAT_MENUCMDID_H */
