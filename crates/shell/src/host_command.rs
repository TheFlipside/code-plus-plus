//! The commands a plugin can ask the editor for by Notepad++'s menu
//! command ids, shared by the three backends.
//!
//! A plugin runs one of Notepad++'s menu commands by its id
//! (`codepp_plugin_host::idm`), in two ways that Notepad++ treats alike:
//! `NPPM_MENUCOMMAND`, and a `WM_COMMAND` sent to the main window. Both
//! run the command before the plugin's `SendMessage` returns (measured,
//! Notepad++ 8.9.9.1; DESIGN.md §7.4), so a plugin can ask for a new tab
//! and write into it on the next line. The ids a plugin gets from
//! `NPPM_ALLOCATECMDID` come the same two ways, and go to every plugin's
//! `messageProc` instead ([`Shell::allocated_command_targets`]).
//!
//! What this module owns is what the backends must not drift on: which of
//! Notepad++'s ids Code++ has a command for, and which command that is
//! ([`host_command`]). Each backend carries a [`HostCommand`] out with its
//! own menu's handler. [`CommandUnderWay`] bounds how deep such commands
//! nest.

use std::cell::Cell;

use codepp_core::lang::{self, LangType};
use codepp_core::{Encoding, Ending};
// Every constant is one of the ids matched on below.
#[allow(clippy::wildcard_imports)]
use codepp_plugin_host::idm::*;
use codepp_plugin_host::PluginMessageProc;

pub use codepp_editor::folding::FoldTarget;

use crate::{CloseMultiKind, Shell, TabColor, TabCommand};

/// A command of the editor's own, as a plugin names it by one of
/// Notepad++'s menu command ids ([`host_command`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostCommand {
    /// File → New.
    New,
    /// File → Open.
    Open,
    /// File → Close All.
    CloseAll,
    /// File → Save All.
    SaveAll,
    /// File → Load Session.
    LoadSession,
    /// File → Save Session.
    SaveSession,
    /// File → Print Now, without the dialog.
    PrintNow,
    /// File → Exit.
    Exit,
    /// File → Open Folder as Workspace.
    OpenFolderAsWorkspace,
    /// File → Restore Recent Closed File.
    RestoreRecentFile,
    /// File → Open All Recent Files.
    OpenAllRecentFiles,
    /// File → Empty Recent Files List.
    EmptyRecentFiles,
    /// Open the recent file at this index of the File menu's list, the
    /// newest first. The list may be shorter.
    OpenRecentFile(usize),
    /// Edit → Undo.
    Undo,
    /// Edit → Redo.
    Redo,
    /// Edit → Cut.
    Cut,
    /// Edit → Copy.
    Copy,
    /// Edit → Paste.
    Paste,
    /// Edit → Delete.
    Delete,
    /// Edit → Select All.
    SelectAll,
    /// Edit → Begin/End Select, in column mode or not.
    BeginEndSelect {
        /// Whether the selection is a column.
        column: bool,
    },
    /// Edit → EOL Conversion, to this ending.
    ConvertEol(Ending),
    /// Search → Find.
    Find,
    /// Search → Find Next.
    FindNext,
    /// Search → Find Previous.
    FindPrevious,
    /// Search → Replace.
    Replace,
    /// Search → Find in Files.
    FindInFiles,
    /// Search → Go To.
    GoToLine,
    /// Search → Style All Occurrences of Token, in this style, counted from
    /// 0.
    StyleToken(usize),
    /// Search → Style One Token, in this style.
    StyleOneToken(usize),
    /// Search → Clear Style, of this style or of every one.
    ClearTokenStyle(Option<usize>),
    /// Flip one of the View menu's toggles.
    ToggleView(ViewToggle),
    /// View → Fold All, Fold Current Level and Fold Level, or the same with
    /// Unfold.
    Fold {
        /// What is folded.
        target: FoldTarget,
        /// Fold it, not unfold it.
        contract: bool,
    },
    /// View → Zoom In.
    ZoomIn,
    /// View → Zoom Out.
    ZoomOut,
    /// View → the zoom level back to 0.
    ZoomReset,
    /// View → Document Map, a toggle.
    ToggleDocumentMap,
    /// View → Folder as Workspace, a toggle.
    ToggleWorkspace,
    /// View → Focus on Another View: go to the other editor view, if it is
    /// shown ([`Shell::other_pane_to_focus`]).
    FocusOtherView,
    /// Bring a tab to the front.
    ActivateTab(TabTarget),
    /// Move the active tab one place along the strip.
    MoveTab {
        /// To the right, not the left.
        forward: bool,
    },
    /// Encoding → save the current buffer in this encoding.
    SetEncoding(Encoding),
    /// Language → one of the built-in languages.
    SetLanguage(LangType),
    /// Language → the User Defined Language at this index of the menu.
    /// Fewer may be loaded.
    SetUserLanguage(usize),
    /// Language → Define your language.
    DefineLanguage,
    /// Language → Open User Defined Language folder.
    OpenUserLanguageFolder,
    /// Language → the User Defined Languages collection's web page.
    OpenUserLanguageCollection,
    /// Settings → Preferences.
    Preferences,
    /// Settings → Style Configurator.
    StyleConfigurator,
    /// Plugins → Plugin Manager.
    PluginManager,
    /// Plugins → Open Plugin Folder.
    OpenPluginsFolder,
    /// ? → About.
    About,
    /// ? → the home page.
    HomePage,
    /// ? → the project page.
    ProjectPage,
    /// ? → the community forum.
    Community,
    /// ? → Update Code++.
    Update,
    /// A command of the tab context menu, on the active tab. Never one of
    /// the entries that menu always greys.
    Tab(TabCommand),
}

/// The View menu toggles a [`HostCommand::ToggleView`] can name.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ViewToggle {
    /// Word wrap.
    WordWrap,
    /// Spaces and tabs shown.
    Whitespace,
    /// Line endings shown.
    Eol,
    /// Spaces, tabs and line endings together.
    AllCharacters,
    /// The indent guides.
    IndentGuides,
}

/// Which tab a [`HostCommand::ActivateTab`] asks for.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TabTarget {
    /// The tab at this position, or the last one when there are fewer, as
    /// Notepad++'s "1st Tab" to "9th Tab" do (measured).
    AtOrLast(usize),
    /// The tab at this position, or none when there are fewer.
    At(usize),
    /// The first tab.
    First,
    /// The last tab.
    Last,
    /// The tab after the active one, the first after the last.
    Next,
    /// The tab before the active one, the last before the first.
    Previous,
}

/// Notepad++'s Language menu: each command with the language it sets
/// (measured, Notepad++ 8.9.9.1, command by command).
const LANGUAGE_COMMANDS: &[(i32, LangType)] = &[
    (IDM_LANG_C, lang::L_C),
    (IDM_LANG_CPP, lang::L_CPP),
    (IDM_LANG_JAVA, lang::L_JAVA),
    (IDM_LANG_HTML, lang::L_HTML),
    (IDM_LANG_XML, lang::L_XML),
    (IDM_LANG_JS, lang::L_JAVASCRIPT),
    (IDM_LANG_PHP, lang::L_PHP),
    (IDM_LANG_ASP, lang::L_ASP),
    (IDM_LANG_CSS, lang::L_CSS),
    (IDM_LANG_PASCAL, lang::L_PASCAL),
    (IDM_LANG_PYTHON, lang::L_PYTHON),
    (IDM_LANG_PERL, lang::L_PERL),
    (IDM_LANG_OBJC, lang::L_OBJC),
    (IDM_LANG_ASCII, lang::L_ASCII),
    (IDM_LANG_TEXT, lang::L_TEXT),
    (IDM_LANG_RC, lang::L_RC),
    (IDM_LANG_MAKEFILE, lang::L_MAKEFILE),
    (IDM_LANG_INI, lang::L_INI),
    (IDM_LANG_SQL, lang::L_SQL),
    (IDM_LANG_VB, lang::L_VB),
    (IDM_LANG_BATCH, lang::L_BATCH),
    (IDM_LANG_CS, lang::L_CS),
    (IDM_LANG_LUA, lang::L_LUA),
    (IDM_LANG_TEX, lang::L_TEX),
    (IDM_LANG_FORTRAN, lang::L_FORTRAN),
    (IDM_LANG_BASH, lang::L_BASH),
    (IDM_LANG_FLASH, lang::L_FLASH),
    (IDM_LANG_NSIS, lang::L_NSIS),
    (IDM_LANG_TCL, lang::L_TCL),
    (IDM_LANG_LISP, lang::L_LISP),
    (IDM_LANG_SCHEME, lang::L_SCHEME),
    (IDM_LANG_ASM, lang::L_ASM),
    (IDM_LANG_DIFF, lang::L_DIFF),
    (IDM_LANG_PROPS, lang::L_PROPS),
    (IDM_LANG_PS, lang::L_PS),
    (IDM_LANG_RUBY, lang::L_RUBY),
    (IDM_LANG_SMALLTALK, lang::L_SMALLTALK),
    (IDM_LANG_VHDL, lang::L_VHDL),
    (IDM_LANG_CAML, lang::L_CAML),
    (IDM_LANG_KIX, lang::L_KIX),
    (IDM_LANG_ADA, lang::L_ADA),
    (IDM_LANG_VERILOG, lang::L_VERILOG),
    (IDM_LANG_AU3, lang::L_AU3),
    (IDM_LANG_MATLAB, lang::L_MATLAB),
    (IDM_LANG_HASKELL, lang::L_HASKELL),
    (IDM_LANG_INNO, lang::L_INNO),
    (IDM_LANG_CMAKE, lang::L_CMAKE),
    (IDM_LANG_YAML, lang::L_YAML),
    (IDM_LANG_COBOL, lang::L_COBOL),
    (IDM_LANG_D, lang::L_D),
    (IDM_LANG_GUI4CLI, lang::L_GUI4CLI),
    (IDM_LANG_POWERSHELL, lang::L_POWERSHELL),
    (IDM_LANG_R, lang::L_R),
    (IDM_LANG_JSP, lang::L_JSP),
    (IDM_LANG_COFFEESCRIPT, lang::L_COFFEESCRIPT),
    (IDM_LANG_JSON, lang::L_JSON),
    (IDM_LANG_FORTRAN_77, lang::L_FORTRAN_77),
    (IDM_LANG_BAANC, lang::L_BAANC),
    (IDM_LANG_SREC, lang::L_SREC),
    (IDM_LANG_IHEX, lang::L_IHEX),
    (IDM_LANG_TEHEX, lang::L_TEHEX),
    (IDM_LANG_SWIFT, lang::L_SWIFT),
    (IDM_LANG_ASN1, lang::L_ASN1),
    (IDM_LANG_AVS, lang::L_AVS),
    (IDM_LANG_BLITZBASIC, lang::L_BLITZBASIC),
    (IDM_LANG_PUREBASIC, lang::L_PUREBASIC),
    (IDM_LANG_FREEBASIC, lang::L_FREEBASIC),
    (IDM_LANG_CSOUND, lang::L_CSOUND),
    (IDM_LANG_ERLANG, lang::L_ERLANG),
    (IDM_LANG_ESCRIPT, lang::L_ESCRIPT),
    (IDM_LANG_FORTH, lang::L_FORTH),
    (IDM_LANG_LATEX, lang::L_LATEX),
    (IDM_LANG_MMIXAL, lang::L_MMIXAL),
    (IDM_LANG_NIM, lang::L_NIM),
    (IDM_LANG_NNCRONTAB, lang::L_NNCRONTAB),
    (IDM_LANG_OSCRIPT, lang::L_OSCRIPT),
    (IDM_LANG_REBOL, lang::L_REBOL),
    (IDM_LANG_REGISTRY, lang::L_REGISTRY),
    (IDM_LANG_RUST, lang::L_RUST),
    (IDM_LANG_SPICE, lang::L_SPICE),
    (IDM_LANG_TXT2TAGS, lang::L_TXT2TAGS),
    (IDM_LANG_VISUALPROLOG, lang::L_VISUALPROLOG),
    (IDM_LANG_TYPESCRIPT, lang::L_TYPESCRIPT),
    (IDM_LANG_JSON5, lang::L_JSON5),
    (IDM_LANG_MSSQL, lang::L_MSSQL),
    (IDM_LANG_GDSCRIPT, lang::L_GDSCRIPT),
    (IDM_LANG_HOLLYWOOD, lang::L_HOLLYWOOD),
    (IDM_LANG_GOLANG, lang::L_GOLANG),
    (IDM_LANG_RAKU, lang::L_RAKU),
    (IDM_LANG_TOML, lang::L_TOML),
    (IDM_LANG_SAS, lang::L_SAS),
    (IDM_LANG_ERRORLIST, lang::L_ERRORLIST),
    (IDM_LANG_ESCSEQ, lang::L_ESCSEQ),
    (IDM_LANG_STTXT, lang::L_STTXT),
];

/// View → a folding command.
fn fold_command(id: i32) -> Option<HostCommand> {
    // The level whose id is `id`, where the first one's is `first`.
    let level = |first: i32| u8::try_from(id - first + 1).ok().map(FoldTarget::Level);
    let (target, contract) = match id {
        IDM_VIEW_FOLDALL => (FoldTarget::All, true),
        IDM_VIEW_UNFOLDALL => (FoldTarget::All, false),
        IDM_VIEW_FOLD_CURRENT => (FoldTarget::Current, true),
        IDM_VIEW_UNFOLD_CURRENT => (FoldTarget::Current, false),
        IDM_VIEW_FOLD_1..=IDM_VIEW_FOLD_8 => (level(IDM_VIEW_FOLD_1)?, true),
        IDM_VIEW_UNFOLD_1..=IDM_VIEW_UNFOLD_8 => (level(IDM_VIEW_UNFOLD_1)?, false),
        _ => return None,
    };
    Some(HostCommand::Fold { target, contract })
}

/// Search → Style One Token for one style.
fn one_token_style(id: i32) -> Option<HostCommand> {
    let nth = usize::try_from(id - IDM_SEARCH_MARKONEEXT1).ok()?;
    Some(HostCommand::StyleOneToken(nth))
}

/// Search → Style All Occurrences of Token or Clear Style for one style. A
/// style's two commands follow each other, the one that sets it first.
fn token_style(id: i32) -> Option<HostCommand> {
    let nth = usize::try_from(id - IDM_SEARCH_MARKALLEXT1).ok()?;
    Some(if nth % 2 == 0 {
        HostCommand::StyleToken(nth / 2)
    } else {
        HostCommand::ClearTokenStyle(Some(nth / 2))
    })
}

/// The Code++ command Notepad++'s menu command `id` stands for, or `None`
/// for an id Notepad++ gives a command Code++ does not have, or gives
/// none.
///
/// `id` is compared whole. `NPPM_MENUCOMMAND` carries an `int`, and
/// Notepad++ runs nothing for one past 16 bits (measured); a `WM_COMMAND`
/// carries its id in the low word, which the caller cuts out.
#[must_use]
pub fn host_command(id: i32) -> Option<HostCommand> {
    use HostCommand as H;
    use TabCommand as T;
    Some(match id {
        IDM_FILE_NEW => H::New,
        IDM_FILE_OPEN => H::Open,
        IDM_FILE_CLOSE => H::Tab(T::Close),
        IDM_FILE_CLOSEALL => H::CloseAll,
        IDM_FILE_CLOSEALL_BUT_CURRENT => H::Tab(T::CloseMultiple(CloseMultiKind::AllButActive)),
        IDM_FILE_CLOSEALL_BUT_PINNED => H::Tab(T::CloseMultiple(CloseMultiKind::AllButPinned)),
        IDM_FILE_CLOSEALL_TOLEFT => H::Tab(T::CloseMultiple(CloseMultiKind::AllToLeft)),
        IDM_FILE_CLOSEALL_TORIGHT => H::Tab(T::CloseMultiple(CloseMultiKind::AllToRight)),
        IDM_FILE_CLOSEALL_UNCHANGED => H::Tab(T::CloseMultiple(CloseMultiKind::AllUnchanged)),
        IDM_FILE_SAVE => H::Tab(T::Save),
        IDM_FILE_SAVEALL => H::SaveAll,
        IDM_FILE_SAVEAS => H::Tab(T::SaveAs),
        IDM_FILE_LOADSESSION => H::LoadSession,
        IDM_FILE_SAVESESSION => H::SaveSession,
        IDM_FILE_RELOAD => H::Tab(T::Reload),
        IDM_FILE_RENAME => H::Tab(T::Rename),
        IDM_FILE_DELETE => H::Tab(T::MoveToRecycleBin),
        IDM_FILE_PRINT => H::Tab(T::Print),
        IDM_FILE_PRINTNOW => H::PrintNow,
        IDM_FILE_EXIT => H::Exit,
        IDM_FILE_OPEN_FOLDER => H::Tab(T::OpenContainingFileManager),
        IDM_FILE_OPEN_CMD => H::Tab(T::OpenContainingTerminal),
        IDM_FILE_OPEN_POWERSHELL => H::Tab(T::OpenContainingPowerShell),
        IDM_FILE_CONTAININGFOLDERASWORKSPACE => H::Tab(T::OpenContainingWorkspace),
        IDM_FILE_OPENFOLDERASWORKSPACE => H::OpenFolderAsWorkspace,
        IDM_FILE_OPEN_DEFAULT_VIEWER => H::Tab(T::OpenInDefaultViewer),
        IDM_FILE_RESTORELASTCLOSEDFILE => H::RestoreRecentFile,
        IDM_OPEN_ALL_RECENT_FILE => H::OpenAllRecentFiles,
        IDM_CLEAN_RECENT_FILE_LIST => H::EmptyRecentFiles,

        IDM_EDIT_UNDO => H::Undo,
        IDM_EDIT_REDO => H::Redo,
        IDM_EDIT_CUT => H::Cut,
        IDM_EDIT_COPY => H::Copy,
        IDM_EDIT_PASTE => H::Paste,
        IDM_EDIT_DELETE => H::Delete,
        IDM_EDIT_SELECTALL => H::SelectAll,
        IDM_EDIT_BEGINENDSELECT => H::BeginEndSelect { column: false },
        IDM_EDIT_BEGINENDSELECT_COLUMNMODE => H::BeginEndSelect { column: true },
        IDM_EDIT_FULLPATHTOCLIP => H::Tab(T::CopyFullPath),
        IDM_EDIT_FILENAMETOCLIP => H::Tab(T::CopyFileName),
        IDM_EDIT_CURRENTDIRTOCLIP => H::Tab(T::CopyDirPath),

        IDM_SEARCH_FIND => H::Find,
        IDM_SEARCH_FINDNEXT => H::FindNext,
        IDM_SEARCH_FINDPREV => H::FindPrevious,
        IDM_SEARCH_REPLACE => H::Replace,
        IDM_SEARCH_FINDINFILES => H::FindInFiles,
        IDM_SEARCH_GOTOLINE => H::GoToLine,
        IDM_SEARCH_MARKALLEXT1..=IDM_SEARCH_UNMARKALLEXT5 => token_style(id)?,
        IDM_SEARCH_CLEARALLMARKS => H::ClearTokenStyle(None),
        IDM_SEARCH_MARKONEEXT1..=IDM_SEARCH_MARKONEEXT5 => one_token_style(id)?,

        IDM_VIEW_WRAP => H::ToggleView(ViewToggle::WordWrap),
        IDM_VIEW_TAB_SPACE => H::ToggleView(ViewToggle::Whitespace),
        IDM_VIEW_EOL => H::ToggleView(ViewToggle::Eol),
        IDM_VIEW_ALL_CHARACTERS => H::ToggleView(ViewToggle::AllCharacters),
        IDM_VIEW_INDENT_GUIDE => H::ToggleView(ViewToggle::IndentGuides),
        IDM_VIEW_ZOOMIN => H::ZoomIn,
        IDM_VIEW_ZOOMOUT => H::ZoomOut,
        IDM_VIEW_ZOOMRESTORE => H::ZoomReset,
        IDM_VIEW_DOC_MAP => H::ToggleDocumentMap,
        IDM_VIEW_FILEBROWSER => H::ToggleWorkspace,
        IDM_PINTAB => H::Tab(T::TogglePin),
        IDM_VIEW_TAB_START => H::ActivateTab(TabTarget::First),
        IDM_VIEW_TAB_END => H::ActivateTab(TabTarget::Last),
        IDM_VIEW_TAB_NEXT => H::ActivateTab(TabTarget::Next),
        IDM_VIEW_TAB_PREV => H::ActivateTab(TabTarget::Previous),
        IDM_VIEW_TAB_MOVEFORWARD => H::MoveTab { forward: true },
        IDM_VIEW_TAB_MOVEBACKWARD => H::MoveTab { forward: false },
        IDM_VIEW_TAB_COLOUR_NONE => H::Tab(T::RemoveColor),
        IDM_VIEW_GOTO_START => H::Tab(T::MoveToStart),
        IDM_VIEW_GOTO_END => H::Tab(T::MoveToEnd),
        IDM_VIEW_GOTO_ANOTHER_VIEW => H::Tab(T::MoveToOtherView),
        IDM_VIEW_CLONE_TO_ANOTHER_VIEW => H::Tab(T::CloneToOtherView),
        IDM_VIEW_SWITCHTO_OTHER_VIEW => H::FocusOtherView,
        IDM_VIEW_GOTO_NEW_INSTANCE => H::Tab(T::MoveToNewInstance),
        IDM_VIEW_LOAD_IN_NEW_INSTANCE => H::Tab(T::OpenInNewInstance),

        IDM_FORMAT_TODOS => H::ConvertEol(Ending::CrLf),
        IDM_FORMAT_TOUNIX => H::ConvertEol(Ending::Lf),
        IDM_FORMAT_TOMAC => H::ConvertEol(Ending::Cr),
        // Notepad++'s names mislead: `IDM_FORMAT_UTF_8` is UTF-8 with the
        // byte-order mark and `IDM_FORMAT_AS_UTF_8` without. Its "Encode
        // in" and "Convert to" commands differ for a buffer in a code
        // page, which Code++ does not have; for a Unicode one both keep
        // the text and change what it is saved in (measured).
        IDM_FORMAT_AS_UTF_8 | IDM_FORMAT_CONV2_AS_UTF_8 => H::SetEncoding(Encoding::Utf8),
        IDM_FORMAT_UTF_8 | IDM_FORMAT_CONV2_UTF_8 => H::SetEncoding(Encoding::Utf8Bom),
        IDM_FORMAT_UTF_16LE | IDM_FORMAT_CONV2_UTF_16LE => H::SetEncoding(Encoding::Utf16LeBom),
        IDM_FORMAT_UTF_16BE | IDM_FORMAT_CONV2_UTF_16BE => H::SetEncoding(Encoding::Utf16BeBom),

        IDM_LANG_USER_DLG => H::DefineLanguage,
        IDM_LANG_OPENUDLDIR => H::OpenUserLanguageFolder,
        IDM_LANG_UDLCOLLECTION_PROJECT_SITE => H::OpenUserLanguageCollection,

        IDM_SETTING_PREFERENCE => H::Preferences,
        IDM_LANGSTYLE_CONFIG_DLG => H::StyleConfigurator,
        IDM_SETTING_PLUGINADM => H::PluginManager,
        IDM_SETTING_OPENPLUGINSDIR => H::OpenPluginsFolder,

        IDM_ABOUT => H::About,
        IDM_HOMESWEETHOME => H::HomePage,
        IDM_PROJECTPAGE => H::ProjectPage,
        IDM_FORUM => H::Community,
        IDM_UPDATE_NPP => H::Update,

        _ => return fold_command(id).or_else(|| ranged_command(id)),
    })
}

/// The commands Notepad++ numbers as a run, a tab, a language or a recent
/// file each.
fn ranged_command(id: i32) -> Option<HostCommand> {
    use HostCommand as H;
    // `id - first`, when `id` is one of `count` ids from `first` up.
    let nth = |first: i32, count: i32| {
        (first..first + count)
            .contains(&id)
            .then(|| usize::try_from(id - first).ok())
            .flatten()
    };
    if let Some(n) = nth(IDM_VIEW_TAB1, IDM_VIEW_TAB9 - IDM_VIEW_TAB1 + 1) {
        return Some(H::ActivateTab(TabTarget::AtOrLast(n)));
    }
    if let Some(n) = nth(
        IDM_VIEW_TAB_COLOUR_1,
        IDM_VIEW_TAB_COLOUR_5 - IDM_VIEW_TAB_COLOUR_1 + 1,
    ) {
        let color = TabColor::ALL.get(n).copied()?;
        return Some(H::Tab(TabCommand::ApplyColor(color)));
    }
    if let Some(n) = nth(
        IDM_WINDOW_MRU_FIRST,
        IDM_WINDOW_MRU_LIMIT - IDM_WINDOW_MRU_FIRST + 1,
    ) {
        return Some(H::ActivateTab(TabTarget::At(n)));
    }
    if let Some(n) = nth(IDM_DROPLIST_MRU_FIRST, DROPLIST_TABS) {
        return Some(H::ActivateTab(TabTarget::At(n)));
    }
    // The recent files follow the last File command.
    if let Some(n) = nth(IDM_FILE_OPEN_POWERSHELL + 1, RECENT_FILES) {
        return Some(H::OpenRecentFile(n));
    }
    // A lexer a plugin supplies, `L_EXTERNAL + n`: chosen as any other
    // language is, and refused while no plugin has given that lexer.
    if let Some(n) = nth(
        IDM_LANG_EXTERNAL,
        IDM_LANG_EXTERNAL_LIMIT - IDM_LANG_EXTERNAL + 1,
    ) {
        let n = i32::try_from(n).ok()?;
        return Some(H::SetLanguage(LangType(lang::L_EXTERNAL.as_npp_id() + n)));
    }
    if let Some(n) = nth(IDM_LANG_USER + 1, IDM_LANG_USER_LIMIT - IDM_LANG_USER - 1) {
        return Some(H::SetUserLanguage(n));
    }
    LANGUAGE_COMMANDS
        .iter()
        .find(|&&(command, _)| command == id)
        .map(|&(_, lang)| H::SetLanguage(lang))
}

/// How many tabs of the drop-down list have a command. Notepad++ numbers
/// as many as are open; this is Code++'s cap on open tabs, and ends well
/// below the next block of Notepad++'s ids, its macros' from 20000.
const DROPLIST_TABS: i32 = 1024;
const _: () = assert!(DROPLIST_TABS as usize == crate::MAX_OPEN_TABS);

/// How many recent files have a command: the most the recent files list
/// can be set to hold, in Notepad++ and here.
const RECENT_FILES: i32 = 30;

impl Shell {
    /// The index of the tab a [`HostCommand::ActivateTab`] asks for, or
    /// `None` when there is no such tab.
    #[must_use]
    pub fn tab_at_target(&self, target: TabTarget) -> Option<usize> {
        // Places in the strip of the view in front.
        let pane = self.front_pane();
        let strip = self.strip(pane);
        let last = strip.len().checked_sub(1)?;
        let place = match target {
            TabTarget::AtOrLast(n) => n.min(last),
            TabTarget::At(n) if n <= last => n,
            TabTarget::At(_) => return None,
            TabTarget::First => 0,
            TabTarget::Last => last,
            TabTarget::Next => match self.place_in(pane, self.active_tab?)? {
                active if active < last => active + 1,
                _ => 0,
            },
            TabTarget::Previous => match self.place_in(pane, self.active_tab?)? {
                0 => last,
                active => (active - 1).min(last),
            },
        };
        strip.get(place).copied()
    }

    /// Move the active tab one place along the strip, for a
    /// [`HostCommand::MoveTab`]. Pinned tabs stay in front, as they do for
    /// a drag ([`Self::move_tab`]). Returns whether it moved; a move
    /// queues `NPPN_DOCORDERCHANGED`.
    pub fn move_active_tab(&mut self, forward: bool) -> bool {
        let pane = self.front_pane();
        let from = self.active_tab.and_then(|idx| self.place_in(pane, idx));
        let Some(from) = from else {
            return false;
        };
        let to = if forward {
            from.checked_add(1)
        } else {
            from.checked_sub(1)
        };
        to.is_some_and(|to| self.move_in_strip(pane, from, to))
    }

    /// Who is told of the command `id` when it is one a plugin allocated
    /// with `NPPM_ALLOCATECMDID`: every loaded plugin, in the order they
    /// loaded, whichever of them allocated it, as in Notepad++ (measured).
    /// Empty for any other id, one not handed out yet included.
    ///
    /// Each is sent `(WM_COMMAND, id, 0)` through
    /// [`PluginMessageProc::send`] with no borrow of the shell held, since
    /// a plugin's `messageProc` calls back into the host.
    #[must_use]
    pub fn allocated_command_targets(&self, id: i32) -> Vec<PluginMessageProc> {
        self.plugins.allocated_command_targets(id)
    }
}

/// A plugin's command being carried out, until dropped, an unwind
/// included.
///
/// A command runs plugin code before it is done: what it changed is
/// announced. A plugin that asks for a command from every notification it
/// hears would nest them until the stack ran out, as it does in Notepad++
/// (read from its source, not tried). Past [`MAX_NESTED_COMMANDS`] the
/// next one is not run.
#[must_use = "hold it until the command is done"]
pub struct CommandUnderWay(());

/// How many plugin commands may be under way on a thread at once.
pub const MAX_NESTED_COMMANDS: usize = 8;

thread_local! {
    static COMMANDS_UNDER_WAY: Cell<usize> = const { Cell::new(0) };
}

impl CommandUnderWay {
    /// Begin a command, or `None` when as many as may nest are under way.
    #[must_use]
    pub fn enter() -> Option<Self> {
        COMMANDS_UNDER_WAY.with(|n| {
            (n.get() < MAX_NESTED_COMMANDS).then(|| {
                n.set(n.get() + 1);
                Self(())
            })
        })
    }
}

impl Drop for CommandUnderWay {
    fn drop(&mut self) {
        COMMANDS_UNDER_WAY.with(|n| n.set(n.get().saturating_sub(1)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codepp_plugin_host::{is_plugin_cmd_id, Notification};

    /// The language each of Notepad++'s built-in Language commands set,
    /// from `IDM_LANG + 2` up, read back with `NPPM_GETCURRENTLANGTYPE` in
    /// Notepad++ 8.9.9.1 after each command.
    const MEASURED_LANGUAGES: [i32; 94] = [
        2, 3, 6, 8, 9, 58, 1, 16, 20, 11, 22, 21, 5, 14, 0, 7, 10, 13, 17, 18, 12, 4, 23, 24, 25,
        26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 41, 39, 42, 43, 40, 44, 45, 46, 48, 49,
        50, 52, 51, 53, 54, 55, 56, 57, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70, 71, 72, 73,
        74, 75, 76, 77, 78, 79, 80, 81, 82, 83, 84, 85, 86, 87, 88, 89, 90, 91, 92, 93, 94, 95, 96,
    ];

    #[test]
    fn a_language_command_sets_the_language_notepad_plus_plus_sets() {
        for (i, &number) in MEASURED_LANGUAGES.iter().enumerate() {
            let id = 46_002 + i32::try_from(i).unwrap();
            let Some(HostCommand::SetLanguage(lang)) = host_command(id) else {
                panic!("{id} sets no language");
            };
            assert_eq!(lang.as_npp_id(), number, "{id}");
        }
        assert_eq!(LANGUAGE_COMMANDS.len(), MEASURED_LANGUAGES.len());
        assert_eq!(host_command(46_096), None);
    }

    /// Each command by Notepad++'s number for it, so that neither a wrong
    /// constant nor two swapped arms pass.
    #[test]
    #[allow(clippy::too_many_lines)] // one row for each command
    fn each_id_is_the_command_notepad_plus_plus_gives_it() {
        use HostCommand as H;
        use TabCommand as T;
        let fold = |target, contract| H::Fold { target, contract };
        for (id, command) in [
            (41_001, H::New),
            (41_002, H::Open),
            (41_003, H::Tab(T::Close)),
            (41_004, H::CloseAll),
            (
                41_005,
                H::Tab(T::CloseMultiple(CloseMultiKind::AllButActive)),
            ),
            (41_006, H::Tab(T::Save)),
            (41_007, H::SaveAll),
            (41_008, H::Tab(T::SaveAs)),
            (41_009, H::Tab(T::CloseMultiple(CloseMultiKind::AllToLeft))),
            (41_010, H::Tab(T::Print)),
            (1_001, H::PrintNow),
            (41_011, H::Exit),
            (41_012, H::LoadSession),
            (41_013, H::SaveSession),
            (41_014, H::Tab(T::Reload)),
            (41_016, H::Tab(T::MoveToRecycleBin)),
            (41_017, H::Tab(T::Rename)),
            (41_018, H::Tab(T::CloseMultiple(CloseMultiKind::AllToRight))),
            (41_019, H::Tab(T::OpenContainingFileManager)),
            (41_020, H::Tab(T::OpenContainingTerminal)),
            (41_021, H::RestoreRecentFile),
            (41_022, H::OpenFolderAsWorkspace),
            (41_023, H::Tab(T::OpenInDefaultViewer)),
            (
                41_024,
                H::Tab(T::CloseMultiple(CloseMultiKind::AllUnchanged)),
            ),
            (41_025, H::Tab(T::OpenContainingWorkspace)),
            (
                41_026,
                H::Tab(T::CloseMultiple(CloseMultiKind::AllButPinned)),
            ),
            (41_027, H::Tab(T::OpenContainingPowerShell)),
            (41_028, H::OpenRecentFile(0)),
            (41_057, H::OpenRecentFile(29)),
            (42_001, H::Cut),
            (42_002, H::Copy),
            (42_003, H::Undo),
            (42_004, H::Redo),
            (42_005, H::Paste),
            (42_006, H::Delete),
            (42_007, H::SelectAll),
            (42_020, H::BeginEndSelect { column: false }),
            (42_029, H::Tab(T::CopyFullPath)),
            (42_030, H::Tab(T::CopyFileName)),
            (42_031, H::Tab(T::CopyDirPath)),
            (42_040, H::OpenAllRecentFiles),
            (42_041, H::EmptyRecentFiles),
            (42_089, H::BeginEndSelect { column: true }),
            (43_001, H::Find),
            (43_002, H::FindNext),
            (43_003, H::Replace),
            (43_004, H::GoToLine),
            (43_010, H::FindPrevious),
            (43_013, H::FindInFiles),
            (43_022, H::StyleToken(0)),
            (43_023, H::ClearTokenStyle(Some(0))),
            (43_030, H::StyleToken(4)),
            (43_031, H::ClearTokenStyle(Some(4))),
            (43_032, H::ClearTokenStyle(None)),
            (43_062, H::StyleOneToken(0)),
            (43_066, H::StyleOneToken(4)),
            (44_010, fold(FoldTarget::All, true)),
            (44_029, fold(FoldTarget::All, false)),
            (44_030, fold(FoldTarget::Current, true)),
            (44_031, fold(FoldTarget::Current, false)),
            (44_051, fold(FoldTarget::Level(1), true)),
            (44_058, fold(FoldTarget::Level(8), true)),
            (44_061, fold(FoldTarget::Level(1), false)),
            (44_068, fold(FoldTarget::Level(8), false)),
            (44_019, H::ToggleView(ViewToggle::AllCharacters)),
            (44_020, H::ToggleView(ViewToggle::IndentGuides)),
            (44_022, H::ToggleView(ViewToggle::WordWrap)),
            (44_023, H::ZoomIn),
            (44_024, H::ZoomOut),
            (44_025, H::ToggleView(ViewToggle::Whitespace)),
            (44_026, H::ToggleView(ViewToggle::Eol)),
            (44_033, H::ZoomReset),
            (44_048, H::Tab(T::TogglePin)),
            (44_080, H::ToggleDocumentMap),
            (44_085, H::ToggleWorkspace),
            (44_086, H::ActivateTab(TabTarget::AtOrLast(0))),
            (44_094, H::ActivateTab(TabTarget::AtOrLast(8))),
            (44_095, H::ActivateTab(TabTarget::Next)),
            (44_096, H::ActivateTab(TabTarget::Previous)),
            (44_098, H::MoveTab { forward: true }),
            (44_099, H::MoveTab { forward: false }),
            (44_110, H::Tab(T::RemoveColor)),
            (44_111, H::Tab(T::ApplyColor(TabColor::Yellow))),
            (44_115, H::Tab(T::ApplyColor(TabColor::Pink))),
            (44_116, H::ActivateTab(TabTarget::First)),
            (44_117, H::ActivateTab(TabTarget::Last)),
            (10_001, H::Tab(T::MoveToOtherView)),
            (10_002, H::Tab(T::CloneToOtherView)),
            (44_072, H::FocusOtherView),
            (10_003, H::Tab(T::MoveToNewInstance)),
            (10_004, H::Tab(T::OpenInNewInstance)),
            (10_005, H::Tab(T::MoveToStart)),
            (10_006, H::Tab(T::MoveToEnd)),
            (11_020, H::ActivateTab(TabTarget::At(0))),
            (11_059, H::ActivateTab(TabTarget::At(39))),
            (14_020, H::ActivateTab(TabTarget::At(0))),
            (15_043, H::ActivateTab(TabTarget::At(1023))),
            (45_001, H::ConvertEol(Ending::CrLf)),
            (45_002, H::ConvertEol(Ending::Lf)),
            (45_003, H::ConvertEol(Ending::Cr)),
            (45_005, H::SetEncoding(Encoding::Utf8Bom)),
            (45_006, H::SetEncoding(Encoding::Utf16BeBom)),
            (45_007, H::SetEncoding(Encoding::Utf16LeBom)),
            (45_008, H::SetEncoding(Encoding::Utf8)),
            (45_010, H::SetEncoding(Encoding::Utf8)),
            (45_011, H::SetEncoding(Encoding::Utf8Bom)),
            (45_012, H::SetEncoding(Encoding::Utf16BeBom)),
            (45_013, H::SetEncoding(Encoding::Utf16LeBom)),
            (46_001, H::StyleConfigurator),
            (46_165, H::SetLanguage(lang::L_EXTERNAL)),
            (
                46_179,
                H::SetLanguage(LangType(lang::L_EXTERNAL.as_npp_id() + 14)),
            ),
            (46_181, H::SetUserLanguage(0)),
            (46_209, H::SetUserLanguage(28)),
            (46_250, H::DefineLanguage),
            (46_300, H::OpenUserLanguageFolder),
            (46_301, H::OpenUserLanguageCollection),
            (47_000, H::About),
            (47_001, H::HomePage),
            (47_002, H::ProjectPage),
            (47_004, H::Community),
            (47_006, H::Update),
            (48_011, H::Preferences),
            (48_014, H::OpenPluginsFolder),
            (48_015, H::PluginManager),
        ] {
            assert_eq!(host_command(id), Some(command), "{id}");
        }
    }

    /// Nothing is made of an id Notepad++ gives a command Code++ lacks, of
    /// one it gives none, or of one whose low 16 bits alone would name a
    /// command; and no id Code++ reads as Notepad++'s is a plugin's.
    #[test]
    fn every_other_id_names_nothing() {
        for id in [
            0,
            -1,
            i32::MIN,
            i32::MAX,
            65_536 + 41_001,
            // The section bases.
            40_000,
            41_000,
            42_000,
            46_000,
            48_000,
            // Encode in ANSI and Convert to ANSI; the unnamed User Defined
            // Language; past the last row of one; word completion; past the last recent file.
            45_004,
            45_009,
            // Either side of the plugin lexers' commands.
            46_164,
            46_180,
            46_210,
            50_001,
            41_058,
        ] {
            assert_eq!(host_command(id), None, "{id}");
        }
        for id in 0..=0xFFFF {
            assert!(
                host_command(id).is_none() || !is_plugin_cmd_id(id),
                "{id} is a plugin's command too"
            );
        }
    }

    fn shell_with_tabs(count: usize, active: usize) -> Shell {
        let mut shell = Shell::new(std::sync::Arc::new(|| {})).unwrap();
        shell.tabs = (0..count)
            .map(|i| crate::Tab {
                id: i32::try_from(i).unwrap() + 1,
                ..crate::Tab::default()
            })
            .collect();
        shell.active_tab = Some(active);
        shell
    }

    /// Which tab each target is, as measured in Notepad++.
    #[test]
    fn a_tab_target_is_the_tab_notepad_plus_plus_shows() {
        let at = |active, target| shell_with_tabs(3, active).tab_at_target(target);
        assert_eq!(at(2, TabTarget::AtOrLast(0)), Some(0));
        assert_eq!(at(0, TabTarget::AtOrLast(1)), Some(1));
        assert_eq!(at(0, TabTarget::AtOrLast(8)), Some(2));
        assert_eq!(at(0, TabTarget::At(2)), Some(2));
        assert_eq!(at(0, TabTarget::At(3)), None);
        assert_eq!(at(2, TabTarget::First), Some(0));
        assert_eq!(at(0, TabTarget::Last), Some(2));
        assert_eq!(at(0, TabTarget::Next), Some(1));
        assert_eq!(at(2, TabTarget::Next), Some(0));
        assert_eq!(at(1, TabTarget::Previous), Some(0));
        assert_eq!(at(0, TabTarget::Previous), Some(2));

        let mut none = shell_with_tabs(0, 0);
        none.active_tab = None;
        for target in [TabTarget::First, TabTarget::Last, TabTarget::Next] {
            assert_eq!(none.tab_at_target(target), None);
        }
    }

    #[test]
    fn the_active_tab_moves_one_place_and_stops_at_the_ends() {
        let mut shell = shell_with_tabs(3, 1);
        let order = |shell: &Shell| shell.tabs.iter().map(|t| t.id).collect::<Vec<_>>();
        assert!(shell.move_active_tab(true));
        assert_eq!((order(&shell), shell.active_tab), (vec![1, 3, 2], Some(2)));
        assert!(!shell.move_active_tab(true));
        assert!(shell.move_active_tab(false));
        assert!(shell.move_active_tab(false));
        assert_eq!((order(&shell), shell.active_tab), (vec![2, 1, 3], Some(0)));
        assert!(!shell.move_active_tab(false));
        let told = shell.take_notifications();
        assert_eq!(told.len(), 3);
        assert!(told
            .iter()
            .all(|n| matches!(n, Notification::DocOrderChanged { .. })));
    }

    /// As many commands nest as may, the next is refused, and each that
    /// ends, an unwind included, makes room.
    #[test]
    fn plugin_commands_nest_so_deep_and_no_deeper() {
        let mut held: Vec<_> = (0..MAX_NESTED_COMMANDS)
            .map(|i| CommandUnderWay::enter().unwrap_or_else(|| panic!("refused at {i}")))
            .collect();
        assert!(CommandUnderWay::enter().is_none());
        held.pop();
        let unwound = std::panic::catch_unwind(|| {
            let _one = CommandUnderWay::enter().expect("room for one");
            panic!("the command panicked");
        });
        assert!(unwound.is_err());
        assert!(CommandUnderWay::enter().is_some());
        held.clear();
        assert!(CommandUnderWay::enter().is_some());
    }
}
