//! Notepad++'s menu command ids (its `menuCmdID.h`), the ones Code++
//! uses: the built-in commands a plugin can ask for with
//! `NPPM_MENUCOMMAND` or a `WM_COMMAND`, which `codepp_shell`'s
//! `host_command` reads for every backend, and can mark with
//! `NPPM_SETMENUITEMCHECK`; the base the User Defined Language rows
//! count from (`NPPM_GETNBUSERLANG`), the auto-completion commands,
//! which Code++ does not map but which its plugin commands must not be numbered on, and the two that bound
//! where Code++'s own Win32 commands may be numbered: Print Now and
//! the lowest of the other ids Notepad++ numbers below its menu
//! sections.
//!
//! A plugin sends these numbers compiled in from Notepad++'s header, so
//! each value must be Notepad++'s exactly, not just its name: a wrong
//! number is not a command that goes unanswered, it is a different
//! command answered confidently. `tools/npp-abi-check/check.py`
//! compares the constants here, and those in the compat header
//! `plugins/nppcompat-headers/menuCmdID.h`, with upstream's, and fails
//! on a name Notepad++ does not define or a declaration it cannot read.
//! Until Phase 5 nothing did, and eleven of the ids Win32 mapped were
//! wrong, some on other Notepad++ commands (DESIGN.md §7.4).

/// The base every built-in command counts from.
pub const IDM: i32 = 40_000;

/// The File menu.
pub const IDM_FILE: i32 = IDM + 1000;
/// File → New.
pub const IDM_FILE_NEW: i32 = IDM_FILE + 1;
/// File → Open.
pub const IDM_FILE_OPEN: i32 = IDM_FILE + 2;
/// File → Close.
pub const IDM_FILE_CLOSE: i32 = IDM_FILE + 3;
/// File → Close All.
pub const IDM_FILE_CLOSEALL: i32 = IDM_FILE + 4;
/// File → Save.
pub const IDM_FILE_SAVE: i32 = IDM_FILE + 6;
/// File → Save All.
pub const IDM_FILE_SAVEALL: i32 = IDM_FILE + 7;
/// File → Save As.
pub const IDM_FILE_SAVEAS: i32 = IDM_FILE + 8;
/// File → Print, with its dialog.
pub const IDM_FILE_PRINT: i32 = IDM_FILE + 10;
/// File → Exit.
pub const IDM_FILE_EXIT: i32 = IDM_FILE + 11;
/// File → Reload from Disk.
pub const IDM_FILE_RELOAD: i32 = IDM_FILE + 14;
/// File → Rename.
pub const IDM_FILE_RENAME: i32 = IDM_FILE + 17;
/// File → Close Multiple Documents → all but the current one.
pub const IDM_FILE_CLOSEALL_BUT_CURRENT: i32 = IDM_FILE + 5;
/// File → Close Multiple Documents → all to the left.
pub const IDM_FILE_CLOSEALL_TOLEFT: i32 = IDM_FILE + 9;
/// File → Load Session.
pub const IDM_FILE_LOADSESSION: i32 = IDM_FILE + 12;
/// File → Save Session.
pub const IDM_FILE_SAVESESSION: i32 = IDM_FILE + 13;
/// File → Move to Recycle Bin, despite the name.
pub const IDM_FILE_DELETE: i32 = IDM_FILE + 16;
/// File → Close Multiple Documents → all to the right.
pub const IDM_FILE_CLOSEALL_TORIGHT: i32 = IDM_FILE + 18;
/// File → Open Containing Folder → the file manager.
pub const IDM_FILE_OPEN_FOLDER: i32 = IDM_FILE + 19;
/// File → Open Containing Folder → cmd.
pub const IDM_FILE_OPEN_CMD: i32 = IDM_FILE + 20;
/// File → Restore Recent Closed File.
pub const IDM_FILE_RESTORELASTCLOSEDFILE: i32 = IDM_FILE + 21;
/// File → Open Folder as Workspace.
pub const IDM_FILE_OPENFOLDERASWORKSPACE: i32 = IDM_FILE + 22;
/// File → Open in Default Viewer.
pub const IDM_FILE_OPEN_DEFAULT_VIEWER: i32 = IDM_FILE + 23;
/// File → Close Multiple Documents → all unchanged.
pub const IDM_FILE_CLOSEALL_UNCHANGED: i32 = IDM_FILE + 24;
/// File → Open Containing Folder → as the workspace.
pub const IDM_FILE_CONTAININGFOLDERASWORKSPACE: i32 = IDM_FILE + 25;
/// File → Close Multiple Documents → all but the pinned ones.
pub const IDM_FILE_CLOSEALL_BUT_PINNED: i32 = IDM_FILE + 26;
/// File → Open Containing Folder → PowerShell. The last File command:
/// Notepad++ numbers its recent files straight after it, one command each,
/// the newest first.
pub const IDM_FILE_OPEN_POWERSHELL: i32 = IDM_FILE + 27;
/// File → Print Now, which prints without the dialog.
///
/// Notepad++ numbers it below its menu sections, among the numbers
/// `ui_win32` gives its own commands, so Code++ must leave it free: a
/// plugin that sends it as a raw `WM_COMMAND`, a common way to drive
/// Notepad++, would otherwise run one of Code++'s commands. Until
/// Phase 5 it ran File → Exit (DESIGN.md §7.4).
pub const IDM_FILE_PRINTNOW: i32 = 1001;

/// The Edit menu.
pub const IDM_EDIT: i32 = IDM + 2000;
/// Edit → Cut.
pub const IDM_EDIT_CUT: i32 = IDM_EDIT + 1;
/// Edit → Copy.
pub const IDM_EDIT_COPY: i32 = IDM_EDIT + 2;
/// Edit → Undo.
pub const IDM_EDIT_UNDO: i32 = IDM_EDIT + 3;
/// Edit → Redo.
pub const IDM_EDIT_REDO: i32 = IDM_EDIT + 4;
/// Edit → Paste.
pub const IDM_EDIT_PASTE: i32 = IDM_EDIT + 5;
/// Edit → Delete.
pub const IDM_EDIT_DELETE: i32 = IDM_EDIT + 6;
/// Edit → Select All.
pub const IDM_EDIT_SELECTALL: i32 = IDM_EDIT + 7;
/// Edit → Begin/End Select: mark one end of a selection, then the other.
pub const IDM_EDIT_BEGINENDSELECT: i32 = IDM_EDIT + 20;
/// Edit → Copy to Clipboard → the current file's full path.
pub const IDM_EDIT_FULLPATHTOCLIP: i32 = IDM_EDIT + 29;
/// Edit → Copy to Clipboard → the current file's name.
pub const IDM_EDIT_FILENAMETOCLIP: i32 = IDM_EDIT + 30;
/// Edit → Copy to Clipboard → the current file's folder.
pub const IDM_EDIT_CURRENTDIRTOCLIP: i32 = IDM_EDIT + 31;
/// File → Open All Recent Files, numbered in the Edit section.
pub const IDM_OPEN_ALL_RECENT_FILE: i32 = IDM_EDIT + 40;
/// File → Empty Recent Files List, numbered in the Edit section.
pub const IDM_CLEAN_RECENT_FILE_LIST: i32 = IDM_EDIT + 41;
/// Edit → Begin/End Select in Column Mode.
pub const IDM_EDIT_BEGINENDSELECT_COLUMNMODE: i32 = IDM_EDIT + 89;

/// Edit → Auto-Completion → function completion. Notepad++ numbers its
/// six auto-completion commands above its menu sections, from 50000,
/// where Code++ numbered its plugin commands until Phase 5; Code++ maps
/// none of them, and the plugin command range now stays clear of all
/// six ([`crate::is_plugin_cmd_id`]).
pub const IDM_EDIT_AUTOCOMPLETE: i32 = 50_000;
/// Edit → Auto-Completion → word completion.
pub const IDM_EDIT_AUTOCOMPLETE_CURRENTFILE: i32 = 50_001;
/// Edit → Auto-Completion → the function-parameter hint.
pub const IDM_EDIT_FUNCCALLTIP: i32 = 50_002;
/// Edit → Auto-Completion → path completion.
pub const IDM_EDIT_AUTOCOMPLETE_PATH: i32 = 50_006;
/// Edit → Auto-Completion → the previous function-parameter hint.
pub const IDM_EDIT_FUNCCALLTIP_PREVIOUS: i32 = 50_010;
/// Edit → Auto-Completion → the next function-parameter hint.
pub const IDM_EDIT_FUNCCALLTIP_NEXT: i32 = 50_011;

/// The Search menu.
pub const IDM_SEARCH: i32 = IDM + 3000;
/// Search → Find.
pub const IDM_SEARCH_FIND: i32 = IDM_SEARCH + 1;
/// Search → Find Next.
pub const IDM_SEARCH_FINDNEXT: i32 = IDM_SEARCH + 2;
/// Search → Replace.
pub const IDM_SEARCH_REPLACE: i32 = IDM_SEARCH + 3;
/// Search → Go To (a line).
pub const IDM_SEARCH_GOTOLINE: i32 = IDM_SEARCH + 4;
/// Search → Find Previous.
pub const IDM_SEARCH_FINDPREV: i32 = IDM_SEARCH + 10;
/// Search → Find in Files.
pub const IDM_SEARCH_FINDINFILES: i32 = IDM_SEARCH + 13;
/// Search → Style All Occurrences of Token → the first style.
pub const IDM_SEARCH_MARKALLEXT1: i32 = IDM_SEARCH + 22;
/// Search → Clear Style → the first style.
pub const IDM_SEARCH_UNMARKALLEXT1: i32 = IDM_SEARCH + 23;
/// Search → Style All Occurrences of Token → the second style.
pub const IDM_SEARCH_MARKALLEXT2: i32 = IDM_SEARCH + 24;
/// Search → Clear Style → the second style.
pub const IDM_SEARCH_UNMARKALLEXT2: i32 = IDM_SEARCH + 25;
/// Search → Style All Occurrences of Token → the third style.
pub const IDM_SEARCH_MARKALLEXT3: i32 = IDM_SEARCH + 26;
/// Search → Clear Style → the third style.
pub const IDM_SEARCH_UNMARKALLEXT3: i32 = IDM_SEARCH + 27;
/// Search → Style All Occurrences of Token → the fourth style.
pub const IDM_SEARCH_MARKALLEXT4: i32 = IDM_SEARCH + 28;
/// Search → Clear Style → the fourth style.
pub const IDM_SEARCH_UNMARKALLEXT4: i32 = IDM_SEARCH + 29;
/// Search → Style All Occurrences of Token → the fifth style.
pub const IDM_SEARCH_MARKALLEXT5: i32 = IDM_SEARCH + 30;
/// Search → Clear Style → the fifth style.
pub const IDM_SEARCH_UNMARKALLEXT5: i32 = IDM_SEARCH + 31;
/// Search → Clear Style → every style.
pub const IDM_SEARCH_CLEARALLMARKS: i32 = IDM_SEARCH + 32;
/// Search → Style One Token → the first style.
pub const IDM_SEARCH_MARKONEEXT1: i32 = IDM_SEARCH + 62;
/// Search → Style One Token → the second style.
pub const IDM_SEARCH_MARKONEEXT2: i32 = IDM_SEARCH + 63;
/// Search → Style One Token → the third style.
pub const IDM_SEARCH_MARKONEEXT3: i32 = IDM_SEARCH + 64;
/// Search → Style One Token → the fourth style.
pub const IDM_SEARCH_MARKONEEXT4: i32 = IDM_SEARCH + 65;
/// Search → Style One Token → the fifth style.
pub const IDM_SEARCH_MARKONEEXT5: i32 = IDM_SEARCH + 66;

/// The View menu.
pub const IDM_VIEW: i32 = IDM + 4000;
/// View → Word wrap, a toggle.
pub const IDM_VIEW_WRAP: i32 = IDM_VIEW + 22;
/// View → Fold All.
pub const IDM_VIEW_FOLDALL: i32 = IDM_VIEW + 10;
/// View → Unfold All.
pub const IDM_VIEW_UNFOLDALL: i32 = IDM_VIEW + 29;
/// View → Fold Current Level.
pub const IDM_VIEW_FOLD_CURRENT: i32 = IDM_VIEW + 30;
/// View → Unfold Current Level.
pub const IDM_VIEW_UNFOLD_CURRENT: i32 = IDM_VIEW + 31;
/// View → Fold Level, the first of eight. The other levels' follow.
pub const IDM_VIEW_FOLD_1: i32 = IDM_VIEW + 51;
/// The last level's.
pub const IDM_VIEW_FOLD_8: i32 = IDM_VIEW + 58;
/// View → Unfold Level, the first of eight. The other levels' follow.
pub const IDM_VIEW_UNFOLD_1: i32 = IDM_VIEW + 61;
/// The last level's.
pub const IDM_VIEW_UNFOLD_8: i32 = IDM_VIEW + 68;
/// View → Zoom → Zoom In.
pub const IDM_VIEW_ZOOMIN: i32 = IDM_VIEW + 23;
/// View → Zoom → Zoom Out.
pub const IDM_VIEW_ZOOMOUT: i32 = IDM_VIEW + 24;
/// View → Zoom → back to zoom level 0; Code++ calls the command
/// "reset".
pub const IDM_VIEW_ZOOMRESTORE: i32 = IDM_VIEW + 33;
/// View → Show Symbol → Show All Characters, a toggle.
pub const IDM_VIEW_ALL_CHARACTERS: i32 = IDM_VIEW + 19;
/// View → Show Symbol → Show Indent Guide, a toggle.
pub const IDM_VIEW_INDENT_GUIDE: i32 = IDM_VIEW + 20;
/// View → Show Symbol → Show Space and Tab, a toggle.
pub const IDM_VIEW_TAB_SPACE: i32 = IDM_VIEW + 25;
/// View → Show Symbol → Show End of Line, a toggle.
pub const IDM_VIEW_EOL: i32 = IDM_VIEW + 26;
/// Pin the current tab, or unpin it.
pub const IDM_PINTAB: i32 = IDM_VIEW + 48;
/// View → Document Map, a toggle.
pub const IDM_VIEW_DOC_MAP: i32 = IDM_VIEW + 80;
/// View → Folder as Workspace, a toggle.
pub const IDM_VIEW_FILEBROWSER: i32 = IDM_VIEW + 85;
/// View → Tab → 1st Tab. The 2nd to the 9th follow it.
pub const IDM_VIEW_TAB1: i32 = IDM_VIEW + 86;
/// View → Tab → 9th Tab.
pub const IDM_VIEW_TAB9: i32 = IDM_VIEW + 94;
/// View → Tab → Next Tab, around the end.
pub const IDM_VIEW_TAB_NEXT: i32 = IDM_VIEW + 95;
/// View → Tab → Previous Tab, around the start.
pub const IDM_VIEW_TAB_PREV: i32 = IDM_VIEW + 96;
/// View → Tab → Move Tab Forward, one place to the right.
pub const IDM_VIEW_TAB_MOVEFORWARD: i32 = IDM_VIEW + 98;
/// View → Tab → Move Tab Backward, one place to the left.
pub const IDM_VIEW_TAB_MOVEBACKWARD: i32 = IDM_VIEW + 99;
/// View → Tab → Remove Color.
pub const IDM_VIEW_TAB_COLOUR_NONE: i32 = IDM_VIEW + 110;
/// View → Tab → Apply Color 1. Colors 2 to 5 follow it.
pub const IDM_VIEW_TAB_COLOUR_1: i32 = IDM_VIEW + 111;
/// View → Tab → Apply Color 5.
pub const IDM_VIEW_TAB_COLOUR_5: i32 = IDM_VIEW + 115;
/// View → Tab → First Tab.
pub const IDM_VIEW_TAB_START: i32 = IDM_VIEW + 116;
/// View → Tab → Last Tab.
pub const IDM_VIEW_TAB_END: i32 = IDM_VIEW + 117;
/// Move the document to the other view. Also the lowest of the ids
/// Notepad++ numbers below its menu sections, after
/// [`IDM_FILE_PRINTNOW`]. Every other is at or above it: five more
/// View commands up to 10006, its Window menu's from 11001, its tab
/// drop-down list's from 14001, and the ranges it gives macros, Run
/// menu commands and plugin commands, from 20000 to 24999. Code++
/// numbers its own Win32 commands below this one and off Print Now, for
/// the reason given there.
pub const IDM_VIEW_GOTO_ANOTHER_VIEW: i32 = 10_001;
/// Show the document in the other view as well.
pub const IDM_VIEW_CLONE_TO_ANOTHER_VIEW: i32 = 10_002;
/// Go to the other view.
pub const IDM_VIEW_SWITCHTO_OTHER_VIEW: i32 = IDM_VIEW + 72;
/// Move the document to a new instance.
pub const IDM_VIEW_GOTO_NEW_INSTANCE: i32 = 10_003;
/// Open the document in a new instance as well.
pub const IDM_VIEW_LOAD_IN_NEW_INSTANCE: i32 = 10_004;
/// Move the document's tab to the start.
pub const IDM_VIEW_GOTO_START: i32 = 10_005;
/// Move the document's tab to the end.
pub const IDM_VIEW_GOTO_END: i32 = 10_006;

/// The Window menu's first tab. The other tabs follow it, in tab order.
pub const IDM_WINDOW_MRU_FIRST: i32 = 11_020;
/// The last id the Window menu gives a tab.
pub const IDM_WINDOW_MRU_LIMIT: i32 = 11_059;
/// The first tab of the tab bar's drop-down list. The other tabs follow
/// it, in tab order.
pub const IDM_DROPLIST_MRU_FIRST: i32 = 14_020;

/// The Encoding menu. The "Encode in" commands below set the current
/// buffer's encoding; the names mislead about the byte-order mark, so each
/// says which. Code++ reads them as its own Encoding commands, which keep
/// the text and change the encoding it is saved in; it has no ANSI command
/// yet, so Encode in ANSI does nothing.
pub const IDM_FORMAT: i32 = IDM + 5000;
/// Edit → EOL Conversion → Windows (CR LF): convert the current buffer's
/// line endings to CRLF. Notepad++ numbers its EOL Conversion commands in
/// its Encoding section.
pub const IDM_FORMAT_TODOS: i32 = IDM_FORMAT + 1;
/// Edit → EOL Conversion → Unix (LF).
pub const IDM_FORMAT_TOUNIX: i32 = IDM_FORMAT + 2;
/// Edit → EOL Conversion → Macintosh (CR).
pub const IDM_FORMAT_TOMAC: i32 = IDM_FORMAT + 3;
/// Encode in ANSI.
pub const IDM_FORMAT_ANSI: i32 = IDM_FORMAT + 4;
/// Encode in UTF-8 *with* the byte-order mark, despite the name.
pub const IDM_FORMAT_UTF_8: i32 = IDM_FORMAT + 5;
/// Encode in UTF-16 BE, with the byte-order mark.
pub const IDM_FORMAT_UTF_16BE: i32 = IDM_FORMAT + 6;
/// Encode in UTF-16 LE, with the byte-order mark.
pub const IDM_FORMAT_UTF_16LE: i32 = IDM_FORMAT + 7;
/// Encode in UTF-8 *without* the byte-order mark.
pub const IDM_FORMAT_AS_UTF_8: i32 = IDM_FORMAT + 8;
/// Convert to UTF-8, without the byte-order mark.
pub const IDM_FORMAT_CONV2_AS_UTF_8: i32 = IDM_FORMAT + 10;
/// Convert to UTF-8 *with* the byte-order mark, despite the name.
pub const IDM_FORMAT_CONV2_UTF_8: i32 = IDM_FORMAT + 11;
/// Convert to UTF-16 BE, with the byte-order mark.
pub const IDM_FORMAT_CONV2_UTF_16BE: i32 = IDM_FORMAT + 12;
/// Convert to UTF-16 LE, with the byte-order mark.
pub const IDM_FORMAT_CONV2_UTF_16LE: i32 = IDM_FORMAT + 13;

/// The Language menu.
pub const IDM_LANG: i32 = IDM + 6000;
/// Settings → Style Configurator, numbered in the Language section.
pub const IDM_LANGSTYLE_CONFIG_DLG: i32 = IDM_LANG + 1;

// The built-in languages, one command each. The numbers are the menu's,
// not the `L_*` numbers of `codepp_core::lang`, and in another order.
/// `L_C`.
pub const IDM_LANG_C: i32 = IDM_LANG + 2;
/// `L_CPP`.
pub const IDM_LANG_CPP: i32 = IDM_LANG + 3;
/// `L_JAVA`.
pub const IDM_LANG_JAVA: i32 = IDM_LANG + 4;
/// `L_HTML`.
pub const IDM_LANG_HTML: i32 = IDM_LANG + 5;
/// `L_XML`.
pub const IDM_LANG_XML: i32 = IDM_LANG + 6;
/// `L_JS`.
pub const IDM_LANG_JS: i32 = IDM_LANG + 7;
/// `L_PHP`.
pub const IDM_LANG_PHP: i32 = IDM_LANG + 8;
/// `L_ASP`.
pub const IDM_LANG_ASP: i32 = IDM_LANG + 9;
/// `L_CSS`.
pub const IDM_LANG_CSS: i32 = IDM_LANG + 10;
/// `L_PASCAL`.
pub const IDM_LANG_PASCAL: i32 = IDM_LANG + 11;
/// `L_PYTHON`.
pub const IDM_LANG_PYTHON: i32 = IDM_LANG + 12;
/// `L_PERL`.
pub const IDM_LANG_PERL: i32 = IDM_LANG + 13;
/// `L_OBJC`.
pub const IDM_LANG_OBJC: i32 = IDM_LANG + 14;
/// `L_ASCII`.
pub const IDM_LANG_ASCII: i32 = IDM_LANG + 15;
/// `L_TEXT`.
pub const IDM_LANG_TEXT: i32 = IDM_LANG + 16;
/// `L_RC`.
pub const IDM_LANG_RC: i32 = IDM_LANG + 17;
/// `L_MAKEFILE`.
pub const IDM_LANG_MAKEFILE: i32 = IDM_LANG + 18;
/// `L_INI`.
pub const IDM_LANG_INI: i32 = IDM_LANG + 19;
/// `L_SQL`.
pub const IDM_LANG_SQL: i32 = IDM_LANG + 20;
/// `L_VB`.
pub const IDM_LANG_VB: i32 = IDM_LANG + 21;
/// `L_BATCH`.
pub const IDM_LANG_BATCH: i32 = IDM_LANG + 22;
/// `L_CS`.
pub const IDM_LANG_CS: i32 = IDM_LANG + 23;
/// `L_LUA`.
pub const IDM_LANG_LUA: i32 = IDM_LANG + 24;
/// `L_TEX`.
pub const IDM_LANG_TEX: i32 = IDM_LANG + 25;
/// `L_FORTRAN`.
pub const IDM_LANG_FORTRAN: i32 = IDM_LANG + 26;
/// `L_BASH`.
pub const IDM_LANG_BASH: i32 = IDM_LANG + 27;
/// `L_FLASH`.
pub const IDM_LANG_FLASH: i32 = IDM_LANG + 28;
/// `L_NSIS`.
pub const IDM_LANG_NSIS: i32 = IDM_LANG + 29;
/// `L_TCL`.
pub const IDM_LANG_TCL: i32 = IDM_LANG + 30;
/// `L_LISP`.
pub const IDM_LANG_LISP: i32 = IDM_LANG + 31;
/// `L_SCHEME`.
pub const IDM_LANG_SCHEME: i32 = IDM_LANG + 32;
/// `L_ASM`.
pub const IDM_LANG_ASM: i32 = IDM_LANG + 33;
/// `L_DIFF`.
pub const IDM_LANG_DIFF: i32 = IDM_LANG + 34;
/// `L_PROPS`.
pub const IDM_LANG_PROPS: i32 = IDM_LANG + 35;
/// `L_PS`.
pub const IDM_LANG_PS: i32 = IDM_LANG + 36;
/// `L_RUBY`.
pub const IDM_LANG_RUBY: i32 = IDM_LANG + 37;
/// `L_SMALLTALK`.
pub const IDM_LANG_SMALLTALK: i32 = IDM_LANG + 38;
/// `L_VHDL`.
pub const IDM_LANG_VHDL: i32 = IDM_LANG + 39;
/// `L_CAML`.
pub const IDM_LANG_CAML: i32 = IDM_LANG + 40;
/// `L_KIX`.
pub const IDM_LANG_KIX: i32 = IDM_LANG + 41;
/// `L_ADA`.
pub const IDM_LANG_ADA: i32 = IDM_LANG + 42;
/// `L_VERILOG`.
pub const IDM_LANG_VERILOG: i32 = IDM_LANG + 43;
/// `L_AU3`.
pub const IDM_LANG_AU3: i32 = IDM_LANG + 44;
/// `L_MATLAB`.
pub const IDM_LANG_MATLAB: i32 = IDM_LANG + 45;
/// `L_HASKELL`.
pub const IDM_LANG_HASKELL: i32 = IDM_LANG + 46;
/// `L_INNO`.
pub const IDM_LANG_INNO: i32 = IDM_LANG + 47;
/// `L_CMAKE`.
pub const IDM_LANG_CMAKE: i32 = IDM_LANG + 48;
/// `L_YAML`.
pub const IDM_LANG_YAML: i32 = IDM_LANG + 49;
/// `L_COBOL`.
pub const IDM_LANG_COBOL: i32 = IDM_LANG + 50;
/// `L_D`.
pub const IDM_LANG_D: i32 = IDM_LANG + 51;
/// `L_GUI4CLI`.
pub const IDM_LANG_GUI4CLI: i32 = IDM_LANG + 52;
/// `L_POWERSHELL`.
pub const IDM_LANG_POWERSHELL: i32 = IDM_LANG + 53;
/// `L_R`.
pub const IDM_LANG_R: i32 = IDM_LANG + 54;
/// `L_JSP`.
pub const IDM_LANG_JSP: i32 = IDM_LANG + 55;
/// `L_COFFEESCRIPT`.
pub const IDM_LANG_COFFEESCRIPT: i32 = IDM_LANG + 56;
/// `L_JSON`.
pub const IDM_LANG_JSON: i32 = IDM_LANG + 57;
/// `L_FORTRAN_77`.
pub const IDM_LANG_FORTRAN_77: i32 = IDM_LANG + 58;
/// `L_BAANC`.
pub const IDM_LANG_BAANC: i32 = IDM_LANG + 59;
/// `L_SREC`.
pub const IDM_LANG_SREC: i32 = IDM_LANG + 60;
/// `L_IHEX`.
pub const IDM_LANG_IHEX: i32 = IDM_LANG + 61;
/// `L_TEHEX`.
pub const IDM_LANG_TEHEX: i32 = IDM_LANG + 62;
/// `L_SWIFT`.
pub const IDM_LANG_SWIFT: i32 = IDM_LANG + 63;
/// `L_ASN1`.
pub const IDM_LANG_ASN1: i32 = IDM_LANG + 64;
/// `L_AVS`.
pub const IDM_LANG_AVS: i32 = IDM_LANG + 65;
/// `L_BLITZBASIC`.
pub const IDM_LANG_BLITZBASIC: i32 = IDM_LANG + 66;
/// `L_PUREBASIC`.
pub const IDM_LANG_PUREBASIC: i32 = IDM_LANG + 67;
/// `L_FREEBASIC`.
pub const IDM_LANG_FREEBASIC: i32 = IDM_LANG + 68;
/// `L_CSOUND`.
pub const IDM_LANG_CSOUND: i32 = IDM_LANG + 69;
/// `L_ERLANG`.
pub const IDM_LANG_ERLANG: i32 = IDM_LANG + 70;
/// `L_ESCRIPT`.
pub const IDM_LANG_ESCRIPT: i32 = IDM_LANG + 71;
/// `L_FORTH`.
pub const IDM_LANG_FORTH: i32 = IDM_LANG + 72;
/// `L_LATEX`.
pub const IDM_LANG_LATEX: i32 = IDM_LANG + 73;
/// `L_MMIXAL`.
pub const IDM_LANG_MMIXAL: i32 = IDM_LANG + 74;
/// `L_NIM`.
pub const IDM_LANG_NIM: i32 = IDM_LANG + 75;
/// `L_NNCRONTAB`.
pub const IDM_LANG_NNCRONTAB: i32 = IDM_LANG + 76;
/// `L_OSCRIPT`.
pub const IDM_LANG_OSCRIPT: i32 = IDM_LANG + 77;
/// `L_REBOL`.
pub const IDM_LANG_REBOL: i32 = IDM_LANG + 78;
/// `L_REGISTRY`.
pub const IDM_LANG_REGISTRY: i32 = IDM_LANG + 79;
/// `L_RUST`.
pub const IDM_LANG_RUST: i32 = IDM_LANG + 80;
/// `L_SPICE`.
pub const IDM_LANG_SPICE: i32 = IDM_LANG + 81;
/// `L_TXT2TAGS`.
pub const IDM_LANG_TXT2TAGS: i32 = IDM_LANG + 82;
/// `L_VISUALPROLOG`.
pub const IDM_LANG_VISUALPROLOG: i32 = IDM_LANG + 83;
/// `L_TYPESCRIPT`.
pub const IDM_LANG_TYPESCRIPT: i32 = IDM_LANG + 84;
/// `L_JSON5`.
pub const IDM_LANG_JSON5: i32 = IDM_LANG + 85;
/// `L_MSSQL`.
pub const IDM_LANG_MSSQL: i32 = IDM_LANG + 86;
/// `L_GDSCRIPT`.
pub const IDM_LANG_GDSCRIPT: i32 = IDM_LANG + 87;
/// `L_HOLLYWOOD`.
pub const IDM_LANG_HOLLYWOOD: i32 = IDM_LANG + 88;
/// `L_GOLANG`.
pub const IDM_LANG_GOLANG: i32 = IDM_LANG + 89;
/// `L_RAKU`.
pub const IDM_LANG_RAKU: i32 = IDM_LANG + 90;
/// `L_TOML`.
pub const IDM_LANG_TOML: i32 = IDM_LANG + 91;
/// `L_SAS`.
pub const IDM_LANG_SAS: i32 = IDM_LANG + 92;
/// `L_ERRORLIST`.
pub const IDM_LANG_ERRORLIST: i32 = IDM_LANG + 93;
/// `L_ESCSEQ`.
pub const IDM_LANG_ESCSEQ: i32 = IDM_LANG + 94;
/// `L_STTXT`.
pub const IDM_LANG_STTXT: i32 = IDM_LANG + 95;

/// Notepad++'s `IDM_LANG_EXTERNAL`: the command of the first lexer a
/// plugin supplies, `L_EXTERNAL`; the `i`-th is `IDM_LANG_EXTERNAL + i`,
/// up to and including [`IDM_LANG_EXTERNAL_LIMIT`].
pub const IDM_LANG_EXTERNAL: i32 = IDM_LANG + 165;

/// Notepad++'s `IDM_LANG_EXTERNAL_LIMIT`: the last plugin lexer's command.
/// Inclusive, as Notepad++ reads it: 15 commands in all.
pub const IDM_LANG_EXTERNAL_LIMIT: i32 = IDM_LANG + 179;

/// Notepad++'s `IDM_LANG_USER`: the command its Language menu's User
/// Defined Language rows count from, which `NPPM_GETNBUSERLANG` hands a
/// plugin. `NPPM_MENUCOMMAND` with `IDM_LANG_USER + 1 + i` switches the
/// current buffer to the `i`-th UDL in the order the host lists them,
/// for every `i` that keeps the command below [`IDM_LANG_USER_LIMIT`].
/// `IDM_LANG_USER` itself is Notepad++'s unnamed User Defined Language,
/// which Code++ does not have.
pub const IDM_LANG_USER: i32 = IDM_LANG + 180;

/// Notepad++'s `IDM_LANG_USER_LIMIT`: the User Defined Language commands
/// are the ids strictly between [`IDM_LANG_USER`] and this one.
pub const IDM_LANG_USER_LIMIT: i32 = IDM_LANG + 210;
/// Language → User Defined Language → Define your language.
pub const IDM_LANG_USER_DLG: i32 = IDM_LANG + 250;
/// Language → User Defined Language → Open User Defined Language folder.
pub const IDM_LANG_OPENUDLDIR: i32 = IDM_LANG + 300;
/// Language → User Defined Language → the collection's web page.
pub const IDM_LANG_UDLCOLLECTION_PROJECT_SITE: i32 = IDM_LANG + 301;

/// The ? menu, and ? → About itself.
pub const IDM_ABOUT: i32 = IDM + 7000;
/// ? → the home page.
pub const IDM_HOMESWEETHOME: i32 = IDM_ABOUT + 1;
/// ? → the project page.
pub const IDM_PROJECTPAGE: i32 = IDM_ABOUT + 2;
/// ? → the community forum.
pub const IDM_FORUM: i32 = IDM_ABOUT + 4;
/// ? → Update.
pub const IDM_UPDATE_NPP: i32 = IDM_ABOUT + 6;

/// The Settings menu.
pub const IDM_SETTING: i32 = IDM + 8000;
/// Settings → Preferences.
pub const IDM_SETTING_PREFERENCE: i32 = IDM_SETTING + 11;
/// Plugins → Open Plugins Folder, numbered in the Settings section.
pub const IDM_SETTING_OPENPLUGINSDIR: i32 = IDM_SETTING + 14;
/// Plugins → Plugins Admin, numbered in the Settings section.
pub const IDM_SETTING_PLUGINADM: i32 = IDM_SETTING + 15;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// Every constant above, by name, with Notepad++'s number for it
    /// (its `menuCmdID.h`), so a regression fails without the network.
    /// The comparison that found the old numbers wrong is
    /// `tools/npp-abi-check/check.py`, which reads upstream's header;
    /// this pins only what it last agreed with. Each constant is listed,
    /// section bases included: a mapping test that compares a constant
    /// with itself cannot see a wrong number.
    const PINNED: &[(&str, i32, i32)] = &[
        ("IDM", IDM, 40_000),
        ("IDM_FILE", IDM_FILE, 41_000),
        ("IDM_FILE_NEW", IDM_FILE_NEW, 41_001),
        ("IDM_FILE_OPEN", IDM_FILE_OPEN, 41_002),
        ("IDM_FILE_CLOSE", IDM_FILE_CLOSE, 41_003),
        ("IDM_FILE_CLOSEALL", IDM_FILE_CLOSEALL, 41_004),
        ("IDM_FILE_SAVE", IDM_FILE_SAVE, 41_006),
        ("IDM_FILE_SAVEALL", IDM_FILE_SAVEALL, 41_007),
        ("IDM_FILE_SAVEAS", IDM_FILE_SAVEAS, 41_008),
        ("IDM_FILE_PRINT", IDM_FILE_PRINT, 41_010),
        ("IDM_FILE_EXIT", IDM_FILE_EXIT, 41_011),
        ("IDM_FILE_RELOAD", IDM_FILE_RELOAD, 41_014),
        ("IDM_FILE_RENAME", IDM_FILE_RENAME, 41_017),
        ("IDM_FILE_PRINTNOW", IDM_FILE_PRINTNOW, 1_001),
        ("IDM_EDIT", IDM_EDIT, 42_000),
        ("IDM_EDIT_CUT", IDM_EDIT_CUT, 42_001),
        ("IDM_EDIT_COPY", IDM_EDIT_COPY, 42_002),
        ("IDM_EDIT_UNDO", IDM_EDIT_UNDO, 42_003),
        ("IDM_EDIT_REDO", IDM_EDIT_REDO, 42_004),
        ("IDM_EDIT_PASTE", IDM_EDIT_PASTE, 42_005),
        ("IDM_EDIT_DELETE", IDM_EDIT_DELETE, 42_006),
        ("IDM_EDIT_SELECTALL", IDM_EDIT_SELECTALL, 42_007),
        ("IDM_EDIT_AUTOCOMPLETE", IDM_EDIT_AUTOCOMPLETE, 50_000),
        (
            "IDM_EDIT_AUTOCOMPLETE_CURRENTFILE",
            IDM_EDIT_AUTOCOMPLETE_CURRENTFILE,
            50_001,
        ),
        ("IDM_EDIT_FUNCCALLTIP", IDM_EDIT_FUNCCALLTIP, 50_002),
        (
            "IDM_EDIT_AUTOCOMPLETE_PATH",
            IDM_EDIT_AUTOCOMPLETE_PATH,
            50_006,
        ),
        (
            "IDM_EDIT_FUNCCALLTIP_PREVIOUS",
            IDM_EDIT_FUNCCALLTIP_PREVIOUS,
            50_010,
        ),
        (
            "IDM_EDIT_FUNCCALLTIP_NEXT",
            IDM_EDIT_FUNCCALLTIP_NEXT,
            50_011,
        ),
        ("IDM_SEARCH", IDM_SEARCH, 43_000),
        ("IDM_SEARCH_FIND", IDM_SEARCH_FIND, 43_001),
        ("IDM_SEARCH_FINDNEXT", IDM_SEARCH_FINDNEXT, 43_002),
        ("IDM_SEARCH_REPLACE", IDM_SEARCH_REPLACE, 43_003),
        ("IDM_SEARCH_GOTOLINE", IDM_SEARCH_GOTOLINE, 43_004),
        ("IDM_SEARCH_FINDINFILES", IDM_SEARCH_FINDINFILES, 43_013),
        ("IDM_SEARCH_MARKALLEXT1", IDM_SEARCH_MARKALLEXT1, 43_022),
        ("IDM_SEARCH_UNMARKALLEXT1", IDM_SEARCH_UNMARKALLEXT1, 43_023),
        ("IDM_SEARCH_MARKALLEXT2", IDM_SEARCH_MARKALLEXT2, 43_024),
        ("IDM_SEARCH_UNMARKALLEXT2", IDM_SEARCH_UNMARKALLEXT2, 43_025),
        ("IDM_SEARCH_MARKALLEXT3", IDM_SEARCH_MARKALLEXT3, 43_026),
        ("IDM_SEARCH_UNMARKALLEXT3", IDM_SEARCH_UNMARKALLEXT3, 43_027),
        ("IDM_SEARCH_MARKALLEXT4", IDM_SEARCH_MARKALLEXT4, 43_028),
        ("IDM_SEARCH_UNMARKALLEXT4", IDM_SEARCH_UNMARKALLEXT4, 43_029),
        ("IDM_SEARCH_MARKALLEXT5", IDM_SEARCH_MARKALLEXT5, 43_030),
        ("IDM_SEARCH_UNMARKALLEXT5", IDM_SEARCH_UNMARKALLEXT5, 43_031),
        ("IDM_SEARCH_CLEARALLMARKS", IDM_SEARCH_CLEARALLMARKS, 43_032),
        ("IDM_SEARCH_MARKONEEXT1", IDM_SEARCH_MARKONEEXT1, 43_062),
        ("IDM_SEARCH_MARKONEEXT2", IDM_SEARCH_MARKONEEXT2, 43_063),
        ("IDM_SEARCH_MARKONEEXT3", IDM_SEARCH_MARKONEEXT3, 43_064),
        ("IDM_SEARCH_MARKONEEXT4", IDM_SEARCH_MARKONEEXT4, 43_065),
        ("IDM_SEARCH_MARKONEEXT5", IDM_SEARCH_MARKONEEXT5, 43_066),
        ("IDM_VIEW", IDM_VIEW, 44_000),
        ("IDM_VIEW_WRAP", IDM_VIEW_WRAP, 44_022),
        ("IDM_VIEW_FOLDALL", IDM_VIEW_FOLDALL, 44_010),
        ("IDM_VIEW_UNFOLDALL", IDM_VIEW_UNFOLDALL, 44_029),
        ("IDM_VIEW_FOLD_CURRENT", IDM_VIEW_FOLD_CURRENT, 44_030),
        ("IDM_VIEW_UNFOLD_CURRENT", IDM_VIEW_UNFOLD_CURRENT, 44_031),
        ("IDM_VIEW_FOLD_1", IDM_VIEW_FOLD_1, 44_051),
        ("IDM_VIEW_FOLD_8", IDM_VIEW_FOLD_8, 44_058),
        ("IDM_VIEW_UNFOLD_1", IDM_VIEW_UNFOLD_1, 44_061),
        ("IDM_VIEW_UNFOLD_8", IDM_VIEW_UNFOLD_8, 44_068),
        ("IDM_VIEW_ZOOMIN", IDM_VIEW_ZOOMIN, 44_023),
        ("IDM_VIEW_ZOOMOUT", IDM_VIEW_ZOOMOUT, 44_024),
        ("IDM_VIEW_ZOOMRESTORE", IDM_VIEW_ZOOMRESTORE, 44_033),
        (
            "IDM_VIEW_SWITCHTO_OTHER_VIEW",
            IDM_VIEW_SWITCHTO_OTHER_VIEW,
            44_072,
        ),
        (
            "IDM_VIEW_GOTO_ANOTHER_VIEW",
            IDM_VIEW_GOTO_ANOTHER_VIEW,
            10_001,
        ),
        (
            "IDM_VIEW_CLONE_TO_ANOTHER_VIEW",
            IDM_VIEW_CLONE_TO_ANOTHER_VIEW,
            10_002,
        ),
        ("IDM_FORMAT", IDM_FORMAT, 45_000),
        ("IDM_FORMAT_TODOS", IDM_FORMAT_TODOS, 45_001),
        ("IDM_FORMAT_TOUNIX", IDM_FORMAT_TOUNIX, 45_002),
        ("IDM_FORMAT_TOMAC", IDM_FORMAT_TOMAC, 45_003),
        ("IDM_FORMAT_ANSI", IDM_FORMAT_ANSI, 45_004),
        ("IDM_FORMAT_UTF_8", IDM_FORMAT_UTF_8, 45_005),
        ("IDM_FORMAT_UTF_16BE", IDM_FORMAT_UTF_16BE, 45_006),
        ("IDM_FORMAT_UTF_16LE", IDM_FORMAT_UTF_16LE, 45_007),
        ("IDM_FORMAT_AS_UTF_8", IDM_FORMAT_AS_UTF_8, 45_008),
        ("IDM_LANG", IDM_LANG, 46_000),
        ("IDM_LANG_EXTERNAL", IDM_LANG_EXTERNAL, 46_165),
        ("IDM_LANG_EXTERNAL_LIMIT", IDM_LANG_EXTERNAL_LIMIT, 46_179),
        ("IDM_LANG_USER", IDM_LANG_USER, 46_180),
        ("IDM_LANG_USER_LIMIT", IDM_LANG_USER_LIMIT, 46_210),
        (
            "IDM_FILE_CLOSEALL_BUT_CURRENT",
            IDM_FILE_CLOSEALL_BUT_CURRENT,
            41_005,
        ),
        ("IDM_FILE_CLOSEALL_TOLEFT", IDM_FILE_CLOSEALL_TOLEFT, 41_009),
        ("IDM_FILE_LOADSESSION", IDM_FILE_LOADSESSION, 41_012),
        ("IDM_FILE_SAVESESSION", IDM_FILE_SAVESESSION, 41_013),
        ("IDM_FILE_DELETE", IDM_FILE_DELETE, 41_016),
        (
            "IDM_FILE_CLOSEALL_TORIGHT",
            IDM_FILE_CLOSEALL_TORIGHT,
            41_018,
        ),
        ("IDM_FILE_OPEN_FOLDER", IDM_FILE_OPEN_FOLDER, 41_019),
        ("IDM_FILE_OPEN_CMD", IDM_FILE_OPEN_CMD, 41_020),
        (
            "IDM_FILE_RESTORELASTCLOSEDFILE",
            IDM_FILE_RESTORELASTCLOSEDFILE,
            41_021,
        ),
        (
            "IDM_FILE_OPENFOLDERASWORKSPACE",
            IDM_FILE_OPENFOLDERASWORKSPACE,
            41_022,
        ),
        (
            "IDM_FILE_OPEN_DEFAULT_VIEWER",
            IDM_FILE_OPEN_DEFAULT_VIEWER,
            41_023,
        ),
        (
            "IDM_FILE_CLOSEALL_UNCHANGED",
            IDM_FILE_CLOSEALL_UNCHANGED,
            41_024,
        ),
        (
            "IDM_FILE_CONTAININGFOLDERASWORKSPACE",
            IDM_FILE_CONTAININGFOLDERASWORKSPACE,
            41_025,
        ),
        (
            "IDM_FILE_CLOSEALL_BUT_PINNED",
            IDM_FILE_CLOSEALL_BUT_PINNED,
            41_026,
        ),
        ("IDM_FILE_OPEN_POWERSHELL", IDM_FILE_OPEN_POWERSHELL, 41_027),
        ("IDM_EDIT_BEGINENDSELECT", IDM_EDIT_BEGINENDSELECT, 42_020),
        ("IDM_EDIT_FULLPATHTOCLIP", IDM_EDIT_FULLPATHTOCLIP, 42_029),
        ("IDM_EDIT_FILENAMETOCLIP", IDM_EDIT_FILENAMETOCLIP, 42_030),
        (
            "IDM_EDIT_CURRENTDIRTOCLIP",
            IDM_EDIT_CURRENTDIRTOCLIP,
            42_031,
        ),
        ("IDM_OPEN_ALL_RECENT_FILE", IDM_OPEN_ALL_RECENT_FILE, 42_040),
        (
            "IDM_CLEAN_RECENT_FILE_LIST",
            IDM_CLEAN_RECENT_FILE_LIST,
            42_041,
        ),
        (
            "IDM_EDIT_BEGINENDSELECT_COLUMNMODE",
            IDM_EDIT_BEGINENDSELECT_COLUMNMODE,
            42_089,
        ),
        ("IDM_SEARCH_FINDPREV", IDM_SEARCH_FINDPREV, 43_010),
        ("IDM_VIEW_ALL_CHARACTERS", IDM_VIEW_ALL_CHARACTERS, 44_019),
        ("IDM_VIEW_INDENT_GUIDE", IDM_VIEW_INDENT_GUIDE, 44_020),
        ("IDM_VIEW_TAB_SPACE", IDM_VIEW_TAB_SPACE, 44_025),
        ("IDM_VIEW_EOL", IDM_VIEW_EOL, 44_026),
        ("IDM_PINTAB", IDM_PINTAB, 44_048),
        ("IDM_VIEW_DOC_MAP", IDM_VIEW_DOC_MAP, 44_080),
        ("IDM_VIEW_FILEBROWSER", IDM_VIEW_FILEBROWSER, 44_085),
        ("IDM_VIEW_TAB1", IDM_VIEW_TAB1, 44_086),
        ("IDM_VIEW_TAB9", IDM_VIEW_TAB9, 44_094),
        ("IDM_VIEW_TAB_NEXT", IDM_VIEW_TAB_NEXT, 44_095),
        ("IDM_VIEW_TAB_PREV", IDM_VIEW_TAB_PREV, 44_096),
        ("IDM_VIEW_TAB_MOVEFORWARD", IDM_VIEW_TAB_MOVEFORWARD, 44_098),
        (
            "IDM_VIEW_TAB_MOVEBACKWARD",
            IDM_VIEW_TAB_MOVEBACKWARD,
            44_099,
        ),
        ("IDM_VIEW_TAB_COLOUR_NONE", IDM_VIEW_TAB_COLOUR_NONE, 44_110),
        ("IDM_VIEW_TAB_COLOUR_1", IDM_VIEW_TAB_COLOUR_1, 44_111),
        ("IDM_VIEW_TAB_COLOUR_5", IDM_VIEW_TAB_COLOUR_5, 44_115),
        ("IDM_VIEW_TAB_START", IDM_VIEW_TAB_START, 44_116),
        ("IDM_VIEW_TAB_END", IDM_VIEW_TAB_END, 44_117),
        (
            "IDM_VIEW_GOTO_NEW_INSTANCE",
            IDM_VIEW_GOTO_NEW_INSTANCE,
            10_003,
        ),
        (
            "IDM_VIEW_LOAD_IN_NEW_INSTANCE",
            IDM_VIEW_LOAD_IN_NEW_INSTANCE,
            10_004,
        ),
        ("IDM_VIEW_GOTO_START", IDM_VIEW_GOTO_START, 10_005),
        ("IDM_VIEW_GOTO_END", IDM_VIEW_GOTO_END, 10_006),
        ("IDM_WINDOW_MRU_FIRST", IDM_WINDOW_MRU_FIRST, 11_020),
        ("IDM_WINDOW_MRU_LIMIT", IDM_WINDOW_MRU_LIMIT, 11_059),
        ("IDM_DROPLIST_MRU_FIRST", IDM_DROPLIST_MRU_FIRST, 14_020),
        (
            "IDM_FORMAT_CONV2_AS_UTF_8",
            IDM_FORMAT_CONV2_AS_UTF_8,
            45_010,
        ),
        ("IDM_FORMAT_CONV2_UTF_8", IDM_FORMAT_CONV2_UTF_8, 45_011),
        (
            "IDM_FORMAT_CONV2_UTF_16BE",
            IDM_FORMAT_CONV2_UTF_16BE,
            45_012,
        ),
        (
            "IDM_FORMAT_CONV2_UTF_16LE",
            IDM_FORMAT_CONV2_UTF_16LE,
            45_013,
        ),
        ("IDM_LANG_USER_DLG", IDM_LANG_USER_DLG, 46_250),
        ("IDM_LANG_OPENUDLDIR", IDM_LANG_OPENUDLDIR, 46_300),
        (
            "IDM_LANG_UDLCOLLECTION_PROJECT_SITE",
            IDM_LANG_UDLCOLLECTION_PROJECT_SITE,
            46_301,
        ),
        ("IDM_HOMESWEETHOME", IDM_HOMESWEETHOME, 47_001),
        ("IDM_PROJECTPAGE", IDM_PROJECTPAGE, 47_002),
        ("IDM_FORUM", IDM_FORUM, 47_004),
        ("IDM_UPDATE_NPP", IDM_UPDATE_NPP, 47_006),
        ("IDM_SETTING_PREFERENCE", IDM_SETTING_PREFERENCE, 48_011),
        (
            "IDM_SETTING_OPENPLUGINSDIR",
            IDM_SETTING_OPENPLUGINSDIR,
            48_014,
        ),
        ("IDM_SETTING_PLUGINADM", IDM_SETTING_PLUGINADM, 48_015),
        ("IDM_LANGSTYLE_CONFIG_DLG", IDM_LANGSTYLE_CONFIG_DLG, 46_001),
        ("IDM_ABOUT", IDM_ABOUT, 47_000),
        ("IDM_SETTING", IDM_SETTING, 48_000),
        ("IDM_LANG_C", IDM_LANG_C, 46_002),
        ("IDM_LANG_CPP", IDM_LANG_CPP, 46_003),
        ("IDM_LANG_JAVA", IDM_LANG_JAVA, 46_004),
        ("IDM_LANG_HTML", IDM_LANG_HTML, 46_005),
        ("IDM_LANG_XML", IDM_LANG_XML, 46_006),
        ("IDM_LANG_JS", IDM_LANG_JS, 46_007),
        ("IDM_LANG_PHP", IDM_LANG_PHP, 46_008),
        ("IDM_LANG_ASP", IDM_LANG_ASP, 46_009),
        ("IDM_LANG_CSS", IDM_LANG_CSS, 46_010),
        ("IDM_LANG_PASCAL", IDM_LANG_PASCAL, 46_011),
        ("IDM_LANG_PYTHON", IDM_LANG_PYTHON, 46_012),
        ("IDM_LANG_PERL", IDM_LANG_PERL, 46_013),
        ("IDM_LANG_OBJC", IDM_LANG_OBJC, 46_014),
        ("IDM_LANG_ASCII", IDM_LANG_ASCII, 46_015),
        ("IDM_LANG_TEXT", IDM_LANG_TEXT, 46_016),
        ("IDM_LANG_RC", IDM_LANG_RC, 46_017),
        ("IDM_LANG_MAKEFILE", IDM_LANG_MAKEFILE, 46_018),
        ("IDM_LANG_INI", IDM_LANG_INI, 46_019),
        ("IDM_LANG_SQL", IDM_LANG_SQL, 46_020),
        ("IDM_LANG_VB", IDM_LANG_VB, 46_021),
        ("IDM_LANG_BATCH", IDM_LANG_BATCH, 46_022),
        ("IDM_LANG_CS", IDM_LANG_CS, 46_023),
        ("IDM_LANG_LUA", IDM_LANG_LUA, 46_024),
        ("IDM_LANG_TEX", IDM_LANG_TEX, 46_025),
        ("IDM_LANG_FORTRAN", IDM_LANG_FORTRAN, 46_026),
        ("IDM_LANG_BASH", IDM_LANG_BASH, 46_027),
        ("IDM_LANG_FLASH", IDM_LANG_FLASH, 46_028),
        ("IDM_LANG_NSIS", IDM_LANG_NSIS, 46_029),
        ("IDM_LANG_TCL", IDM_LANG_TCL, 46_030),
        ("IDM_LANG_LISP", IDM_LANG_LISP, 46_031),
        ("IDM_LANG_SCHEME", IDM_LANG_SCHEME, 46_032),
        ("IDM_LANG_ASM", IDM_LANG_ASM, 46_033),
        ("IDM_LANG_DIFF", IDM_LANG_DIFF, 46_034),
        ("IDM_LANG_PROPS", IDM_LANG_PROPS, 46_035),
        ("IDM_LANG_PS", IDM_LANG_PS, 46_036),
        ("IDM_LANG_RUBY", IDM_LANG_RUBY, 46_037),
        ("IDM_LANG_SMALLTALK", IDM_LANG_SMALLTALK, 46_038),
        ("IDM_LANG_VHDL", IDM_LANG_VHDL, 46_039),
        ("IDM_LANG_CAML", IDM_LANG_CAML, 46_040),
        ("IDM_LANG_KIX", IDM_LANG_KIX, 46_041),
        ("IDM_LANG_ADA", IDM_LANG_ADA, 46_042),
        ("IDM_LANG_VERILOG", IDM_LANG_VERILOG, 46_043),
        ("IDM_LANG_AU3", IDM_LANG_AU3, 46_044),
        ("IDM_LANG_MATLAB", IDM_LANG_MATLAB, 46_045),
        ("IDM_LANG_HASKELL", IDM_LANG_HASKELL, 46_046),
        ("IDM_LANG_INNO", IDM_LANG_INNO, 46_047),
        ("IDM_LANG_CMAKE", IDM_LANG_CMAKE, 46_048),
        ("IDM_LANG_YAML", IDM_LANG_YAML, 46_049),
        ("IDM_LANG_COBOL", IDM_LANG_COBOL, 46_050),
        ("IDM_LANG_D", IDM_LANG_D, 46_051),
        ("IDM_LANG_GUI4CLI", IDM_LANG_GUI4CLI, 46_052),
        ("IDM_LANG_POWERSHELL", IDM_LANG_POWERSHELL, 46_053),
        ("IDM_LANG_R", IDM_LANG_R, 46_054),
        ("IDM_LANG_JSP", IDM_LANG_JSP, 46_055),
        ("IDM_LANG_COFFEESCRIPT", IDM_LANG_COFFEESCRIPT, 46_056),
        ("IDM_LANG_JSON", IDM_LANG_JSON, 46_057),
        ("IDM_LANG_FORTRAN_77", IDM_LANG_FORTRAN_77, 46_058),
        ("IDM_LANG_BAANC", IDM_LANG_BAANC, 46_059),
        ("IDM_LANG_SREC", IDM_LANG_SREC, 46_060),
        ("IDM_LANG_IHEX", IDM_LANG_IHEX, 46_061),
        ("IDM_LANG_TEHEX", IDM_LANG_TEHEX, 46_062),
        ("IDM_LANG_SWIFT", IDM_LANG_SWIFT, 46_063),
        ("IDM_LANG_ASN1", IDM_LANG_ASN1, 46_064),
        ("IDM_LANG_AVS", IDM_LANG_AVS, 46_065),
        ("IDM_LANG_BLITZBASIC", IDM_LANG_BLITZBASIC, 46_066),
        ("IDM_LANG_PUREBASIC", IDM_LANG_PUREBASIC, 46_067),
        ("IDM_LANG_FREEBASIC", IDM_LANG_FREEBASIC, 46_068),
        ("IDM_LANG_CSOUND", IDM_LANG_CSOUND, 46_069),
        ("IDM_LANG_ERLANG", IDM_LANG_ERLANG, 46_070),
        ("IDM_LANG_ESCRIPT", IDM_LANG_ESCRIPT, 46_071),
        ("IDM_LANG_FORTH", IDM_LANG_FORTH, 46_072),
        ("IDM_LANG_LATEX", IDM_LANG_LATEX, 46_073),
        ("IDM_LANG_MMIXAL", IDM_LANG_MMIXAL, 46_074),
        ("IDM_LANG_NIM", IDM_LANG_NIM, 46_075),
        ("IDM_LANG_NNCRONTAB", IDM_LANG_NNCRONTAB, 46_076),
        ("IDM_LANG_OSCRIPT", IDM_LANG_OSCRIPT, 46_077),
        ("IDM_LANG_REBOL", IDM_LANG_REBOL, 46_078),
        ("IDM_LANG_REGISTRY", IDM_LANG_REGISTRY, 46_079),
        ("IDM_LANG_RUST", IDM_LANG_RUST, 46_080),
        ("IDM_LANG_SPICE", IDM_LANG_SPICE, 46_081),
        ("IDM_LANG_TXT2TAGS", IDM_LANG_TXT2TAGS, 46_082),
        ("IDM_LANG_VISUALPROLOG", IDM_LANG_VISUALPROLOG, 46_083),
        ("IDM_LANG_TYPESCRIPT", IDM_LANG_TYPESCRIPT, 46_084),
        ("IDM_LANG_JSON5", IDM_LANG_JSON5, 46_085),
        ("IDM_LANG_MSSQL", IDM_LANG_MSSQL, 46_086),
        ("IDM_LANG_GDSCRIPT", IDM_LANG_GDSCRIPT, 46_087),
        ("IDM_LANG_HOLLYWOOD", IDM_LANG_HOLLYWOOD, 46_088),
        ("IDM_LANG_GOLANG", IDM_LANG_GOLANG, 46_089),
        ("IDM_LANG_RAKU", IDM_LANG_RAKU, 46_090),
        ("IDM_LANG_TOML", IDM_LANG_TOML, 46_091),
        ("IDM_LANG_SAS", IDM_LANG_SAS, 46_092),
        ("IDM_LANG_ERRORLIST", IDM_LANG_ERRORLIST, 46_093),
        ("IDM_LANG_ESCSEQ", IDM_LANG_ESCSEQ, 46_094),
        ("IDM_LANG_STTXT", IDM_LANG_STTXT, 46_095),
    ];

    #[test]
    fn the_ids_are_notepad_plus_pluses() {
        for &(name, ours, theirs) in PINNED {
            assert_eq!(ours, theirs, "{name}");
        }
    }

    /// A constant added to this module is pinned by number too: the
    /// names `PINNED` lists are exactly the `pub const`s defined above.
    #[test]
    fn every_id_is_pinned() {
        let source = include_str!("idm.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or("");
        let defined: BTreeSet<&str> = production
            .lines()
            .filter_map(|line| line.trim().strip_prefix("pub const "))
            .filter_map(|rest| rest.split(':').next())
            .collect();
        let pinned: BTreeSet<&str> = PINNED.iter().map(|&(name, _, _)| name).collect();
        assert!(!defined.is_empty(), "no constants found in idm.rs");
        assert_eq!(defined, pinned);
    }

    /// Every id has a number of its own, so no two can be mapped onto
    /// one menu item. `ui_win32` matches on them, where a duplicate would
    /// be an unreachable arm that only a Windows build would report.
    #[test]
    fn no_two_ids_share_a_number() {
        let mut seen = std::collections::HashMap::new();
        for &(name, value, _) in PINNED {
            if let Some(other) = seen.insert(value, name) {
                panic!("{name} and {other} are both {value}");
            }
        }
    }

    /// No Notepad++ id is a plugin command id, so a plugin that names
    /// one cannot reach a plugin's command instead, as one naming an
    /// auto-completion command did until Phase 5 (DESIGN.md §7.4).
    #[test]
    fn no_id_is_a_plugin_command_id() {
        for &(name, value, _) in PINNED {
            assert!(!crate::is_plugin_cmd_id(value), "{name} ({value})");
        }
    }
}
