//! Settings → Preferences… dialog.
//!
//! N++-style modeless Preferences window built on the standard
//! `#32770` dialog class via [`crate::dlgtemplate`]. Layout matches
//! N++'s Preferences box: left-side category listbox + right-side
//! per-category panel + bottom Close button.
//!
//! Seven categories today: **Editing 1**
//! (`codepp_core::preferences::EditingConfig`), which holds the "Current
//! Line Indicator", the "Caret Settings", the "Line Wrap" and nine
//! checkboxes;
//! **Margins/Border/Edge**, which holds the "Fold Margin Style"
//! (`codepp_core::preferences::MarginsConfig`) and the
//! "Vertical Edge Settings" (`codepp_core::preferences::EdgeConfig`): the
//! columns the editor marks with a line, and "Background mode", which
//! colours the text past a single column instead; **Recent Files
//! History**; **Highlighting**
//! (`codepp_core::preferences::HighlightingConfig`), laid out as
//! Notepad++'s page is; **Security**,
//! which Notepad++ does not have — it holds the switch for the check
//! on plugin panels' startup commands (`codepp_core::dock::CommandSeal`);
//! **MISC.**, which holds the "Auto-updater" drop-down
//! (DESIGN.md §11.5); and **Dark Mode**, which holds the "Appearance"
//! drop-down: light, dark, or the system's (DESIGN.md §7.4, the
//! dark-mode entry). Every other N++ Preferences pane (General,
//! Toolbar, Tab Bar, Editing 2, the rest of Margins/Border/Edge, New
//! Document, Default Directory, File Association, Language,
//! Indentation, Print, Searching, Backup,
//! Auto-Completion, Multi-Instance & Date, Delimiter, Performance,
//! Cloud & Link, Search Engine, and the rest of MISC.) is a future
//! commit — each adds a listbox row, a page of controls, and an entry
//! in [`PrefsState::pages`], which the listbox selection switches
//! between.
//!
//! **It stays open beside the editor**, as Notepad++'s does, so a change
//! can be tried there. The Editing 1 page's settings and the edge are
//! shown at once; every close hands all of the settings to
//! [`crate::store_preferences`], and so does a quit with the dialog open
//! ([`store_open`]). This module never touches disk directly.

use std::cell::Cell;
use std::ffi::c_void;

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, WPARAM};
use windows::Win32::Foundation::{LRESULT, SIZE};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, GetDC, GetStockObject, GetSysColor, GetTextExtentPoint32W,
    GetTextMetricsW, ReleaseDC, SelectObject, SetBkColor, SetTextColor, COLOR_3DFACE,
    COLOR_GRAYTEXT, DEFAULT_GUI_FONT, HBRUSH, HDC, HFONT, TEXTMETRICW,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    TBS_BOTH, TBS_NOTICKS, TOOLTIPS_CLASSW, TTDT_AUTOPOP, TTF_IDISHWND, TTF_SUBCLASS, TTM_ADDTOOLW,
    TTM_SETDELAYTIME, TTM_SETMAXTIPWIDTH, TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled, SetFocus};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_TAB};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetDlgItem, GetWindowLongPtrW, GetWindowTextLengthW,
    GetWindowTextW, SendMessageW, SetForegroundWindow, SetWindowLongPtrW, ShowWindow, BM_GETCHECK,
    BM_SETCHECK, BN_CLICKED, BS_AUTOCHECKBOX, BS_AUTORADIOBUTTON, BS_DEFPUSHBUTTON,
    CBS_DROPDOWNLIST, CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, DLGC_WANTALLKEYS, DLGC_WANTTAB,
    GWLP_USERDATA, HMENU, LBN_SELCHANGE, LBS_HASSTRINGS, LBS_NOTIFY, LB_ADDSTRING, LB_GETCURSEL,
    LB_SETCURSEL, MSG, SW_HIDE, SW_SHOW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND, WM_CTLCOLORBTN,
    WM_CTLCOLORSTATIC, WM_GETDLGCODE, WM_HSCROLL, WM_INITDIALOG, WM_KEYDOWN, WM_NCDESTROY,
    WM_SETFONT, WM_SETTEXT, WS_BORDER, WS_CHILD, WS_EX_CONTROLPARENT, WS_EX_TOPMOST, WS_GROUP,
    WS_POPUP, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

use codepp_core::preferences::{
    edge_background_mode_applies, filter_edge_text, EdgeConfig, EditingConfig, HighlightingConfig,
    HighlightingFrame, MarginsConfig, Platform, Preferences, RecentFileDisplayMode,
    APPEARANCE_CHOICES, APPEARANCE_HELP, AUTO_UPDATER_CHOICES, AUTO_UPDATER_HELP,
    AUTO_UPDATER_UNAVAILABLE, CARET_BLINK_FAST_LABEL, CARET_BLINK_LABEL, CARET_BLINK_PAGE_MS,
    CARET_BLINK_SLOW_LABEL, CARET_CHOICES, CARET_FRAME_TITLE, CARET_WIDTH_LABEL,
    CURRENT_LINE_CHOICES, CURRENT_LINE_FRAME_TITLE, CURRENT_LINE_WIDTH_LABEL,
    CUSTOM_MAX_LENGTH_LIMIT, EDGE_BACKGROUND_MODE_LABEL, EDGE_CATEGORY, EDGE_FIELD_FOCUS_RGB,
    EDGE_FIELD_LINES, EDGE_FRAME_TITLE, EDGE_HELP, EDITING_CATEGORY, EDITING_CHECKS,
    EDITING_CHECK_COUNT, FASTEST_CARET_BLINK_MS, FOLD_MARGIN_CHOICES, FOLD_MARGIN_FRAME_TITLE,
    HIGHLIGHTING_CATEGORY, HIGHLIGHTING_CHECKS, HIGHLIGHTING_CHECK_COUNT, LINE_WRAP_CHOICES,
    LINE_WRAP_FRAME_TITLE, MAX_CURRENT_LINE_FRAME_WIDTH, MAX_EDGE_TEXT_CHARS, MAX_ENTRIES_LIMIT,
    MIN_CURRENT_LINE_FRAME_WIDTH, SLOWEST_CARET_BLINK_MS,
};

use crate::{dialog_face_brush, dlgtemplate, SS_CENTERIMAGE, SS_ETCHEDFRAME};

/// Client-area size of the Preferences dialog, in pixels. Matches
/// N++'s Preferences proportions — left listbox, right per-category
/// panel, bottom Close, but wide enough for the Editing 1 page's
/// checkboxes beside its frames.
const PREFS_CLIENT_W: i32 = 756;
const PREFS_CLIENT_H: i32 = 440;

/// Control ids. Kept in the 900..=999 block so they never
/// collide with the main window's menu ids or the other
/// dialogs' control ids (Style Configurator uses 800..=899).
const IDC_PREFS_CATEGORY_LIST: u16 = 900;
const IDC_PREFS_ENABLED: u16 = 901;
const IDC_PREFS_MAX_ENTRIES: u16 = 902;
const IDC_PREFS_IN_SUBMENU: u16 = 903;
const IDC_PREFS_RADIO_ONLY_NAME: u16 = 904;
const IDC_PREFS_RADIO_FULL_PATH: u16 = 905;
const IDC_PREFS_RADIO_CUSTOM_LEN: u16 = 906;
const IDC_PREFS_CUSTOM_LEN_EDIT: u16 = 907;
const IDC_PREFS_CLOSE: u16 = 908;
const IDC_PREFS_VERIFY_PANEL_COMMANDS: u16 = 909;
const IDC_PREFS_AUTO_UPDATER: u16 = 910;
const IDC_PREFS_APPEARANCE: u16 = 911;
const IDC_PREFS_EDGE_COLUMNS: u16 = 912;
const IDC_PREFS_EDGE_BACKGROUND: u16 = 913;
const IDC_PREFS_EDGE_HELP: u16 = 914;
const IDC_PREFS_EDGE_UNDERLINE: u16 = 915;
const IDC_PREFS_FRAME_WIDTH_LABEL: u16 = 916;
const IDC_PREFS_FRAME_WIDTH: u16 = 917;
const IDC_PREFS_FRAME_WIDTH_VALUE: u16 = 918;
const IDC_PREFS_CARET_WIDTH: u16 = 950;
const IDC_PREFS_CARET_BLINK: u16 = 951;
/// The "Current Line Indicator" radio buttons, in [`CURRENT_LINE_CHOICES`]'
/// order.
const IDC_PREFS_CURRENT_LINE_FIRST: u16 = 940;
const IDC_PREFS_CURRENT_LINE_LAST: u16 =
    IDC_PREFS_CURRENT_LINE_FIRST + CURRENT_LINE_CHOICES.len() as u16 - 1;
/// The "Line Wrap" radio buttons, in [`LINE_WRAP_CHOICES`]' order.
const IDC_PREFS_LINE_WRAP_FIRST: u16 = 960;
const IDC_PREFS_LINE_WRAP_LAST: u16 =
    IDC_PREFS_LINE_WRAP_FIRST + LINE_WRAP_CHOICES.len() as u16 - 1;
/// The "Fold Margin Style" radio buttons, in [`FOLD_MARGIN_CHOICES`]' order.
const IDC_PREFS_FOLD_STYLE_FIRST: u16 = 980;
const IDC_PREFS_FOLD_STYLE_LAST: u16 =
    IDC_PREFS_FOLD_STYLE_FIRST + FOLD_MARGIN_CHOICES.len() as u16 - 1;
/// The Editing 1 page's checkboxes, in [`EDITING_CHECKS`]' order.
const IDC_PREFS_EDITING_CHECK_FIRST: u16 = 970;
const IDC_PREFS_EDITING_CHECK_LAST: u16 =
    IDC_PREFS_EDITING_CHECK_FIRST + EDITING_CHECK_COUNT as u16 - 1;
/// The Highlighting page's checkboxes, in [`HIGHLIGHTING_CHECKS`]' order.
const IDC_PREFS_HIGHLIGHTING_FIRST: u16 = 920;
const IDC_PREFS_HIGHLIGHTING_LAST: u16 =
    IDC_PREFS_HIGHLIGHTING_FIRST + HIGHLIGHTING_CHECK_COUNT as u16 - 1;

/// The category list's rows, in order. A row's index is its page's
/// index in [`PrefsState::pages`]. The dialog opens on the first.
const CATEGORIES: [&str; 7] = [
    EDITING_CATEGORY,
    EDGE_CATEGORY,
    "Recent Files History",
    HIGHLIGHTING_CATEGORY,
    "Security",
    "MISC.",
    "Dark Mode",
];

/// The Security page's checkbox label: what the switch does, in the
/// fewest words that still say it.
const VERIFY_PANEL_COMMANDS_LABEL: &str = "Run only signed plugin panel commands at startup";

/// What the checkbox means, below it. The panel is narrow, so this is
/// the one place the whole story is told.
const VERIFY_PANEL_COMMANDS_HELP: &str = "\
Code++ reopens a plugin's panel at startup the way Notepad++ does: \
by running the plugin's own command for it. It signs each command it \
records from the panel's own plugin, with a key only your Windows \
account can read.\r\n\r\n\
With this on, Code++ neither runs a command it did not sign nor loads \
its plugin at startup. That covers a command from an edited or copied \
session file, and one set by a plugin that is not the panel's own. \
The panel keeps its place until you open it from its plugin's menu.\r\n\r\n\
With this off, every saved command runs, as in Notepad++.";

/// Per-dialog state. Lives on the heap and its raw pointer is
/// parked in `GWLP_USERDATA` on the dialog HWND. Access from
/// `wnd_proc` goes through the pointer, never a fresh `&mut`
/// — same Stacked-Borrows-safe pattern the print preview
/// module uses.
struct PrefsState {
    /// The settings as they were when the dialog opened, mutated in
    /// place by control callbacks, and stored as it closes.
    prefs: Preferences,
    /// The main window: the dialog is centred on it, and hands it the
    /// settings.
    owner_hwnd: HWND,
    /// Child HWNDs, cached so control callbacks don't need to
    /// re-query via `GetDlgItem` on every read/write.
    hwnd_category: HWND,
    hwnd_enabled: HWND,
    hwnd_max_entries: HWND,
    hwnd_in_submenu: HWND,
    hwnd_only_name: HWND,
    hwnd_full_path: HWND,
    hwnd_custom_len_radio: HWND,
    hwnd_custom_len_edit: HWND,
    hwnd_close: HWND,
    hwnd_verify_panel_commands: HWND,
    /// The MISC. page's "Auto-updater" drop-down.
    hwnd_auto_updater: HWND,
    /// Whether this copy of Code++ can update itself
    /// (`Shell::can_self_update`). While it cannot, the drop-down is
    /// greyed: it shows the stored choice and cannot change it.
    can_self_update: bool,
    /// The Dark Mode page's "Appearance" drop-down.
    hwnd_appearance: HWND,
    /// The Margins/Border/Edge page's column field.
    hwnd_edge_columns: HWND,
    /// The Margins/Border/Edge page's "Background mode" checkbox, enabled
    /// only while the field names exactly one column.
    hwnd_edge_background: HWND,
    /// The line under the column field, shown while the field has the
    /// focus.
    hwnd_edge_underline: HWND,
    /// The brush that line is painted with, deleted when the dialog ends.
    edge_underline_brush: HBRUSH,
    /// Every control of each category's page, indexed like
    /// [`CATEGORIES`]. Only the selected page's are shown; the dialog
    /// manager skips hidden controls when tabbing, so the others are
    /// out of the way entirely.
    pages: [Vec<HWND>; CATEGORIES.len()],
}

thread_local! {
    /// The dialog while it is open: set by [`show_preferences_dialog`],
    /// cleared by its `WM_NCDESTROY`. Here and not in the window's state,
    /// so that the dialog's procedure needs no borrow of that to clear it.
    static OPEN: Cell<Option<HWND>> = const { Cell::new(None) };
}

/// The Preferences dialog, while it is open: for the message loop, which
/// gives it its keys.
pub(crate) fn open_dialog() -> Option<HWND> {
    OPEN.with(Cell::get)
}

/// Store what the dialog shows, if it is open. For a quit, which does not
/// close it first.
pub(crate) fn store_open() {
    if let Some(hwnd) = open_dialog() {
        // SAFETY: a live dialog of this module's, on its thread.
        unsafe {
            store(hwnd);
        }
    }
}

/// Take the controls' values and have the main window store them. `None`
/// if it could not; otherwise the main window, and whether the
/// appearance changed.
unsafe fn store(hwnd: HWND) -> Option<(HWND, bool)> {
    unsafe {
        sync_state_from_controls(hwnd);
        let state_ptr = state_from(hwnd)?;
        // Copied out first: storing them can send the dialog messages.
        let (owner, prefs) = ((*state_ptr).owner_hwnd, (*state_ptr).prefs.clone());
        crate::store_preferences(owner, prefs).map(|appearance| (owner, appearance))
    }
}

/// Open the Preferences dialog beside `main_hwnd`, showing `current`, or
/// bring the open one to the front. The Close button, Esc and the title
/// bar's X all store what it shows.
pub(crate) fn show_preferences_dialog(
    main_hwnd: HWND,
    current: Preferences,
    can_self_update: bool,
) {
    unsafe {
        if let Some(open) = open_dialog() {
            let _ = SetForegroundWindow(open);
            return;
        }
        let Ok(instance) = GetModuleHandleW(None) else {
            return;
        };

        // Box up an empty state so the pointer is stable across the
        // `WM_INITDIALOG` callback. Fields are patched in by
        // `populate_controls` once the child controls exist.
        let state = Box::new(PrefsState {
            prefs: current,
            owner_hwnd: main_hwnd,
            hwnd_category: HWND(std::ptr::null_mut()),
            hwnd_enabled: HWND(std::ptr::null_mut()),
            hwnd_max_entries: HWND(std::ptr::null_mut()),
            hwnd_in_submenu: HWND(std::ptr::null_mut()),
            hwnd_only_name: HWND(std::ptr::null_mut()),
            hwnd_full_path: HWND(std::ptr::null_mut()),
            hwnd_custom_len_radio: HWND(std::ptr::null_mut()),
            hwnd_custom_len_edit: HWND(std::ptr::null_mut()),
            hwnd_close: HWND(std::ptr::null_mut()),
            hwnd_verify_panel_commands: HWND(std::ptr::null_mut()),
            hwnd_auto_updater: HWND(std::ptr::null_mut()),
            can_self_update,
            hwnd_appearance: HWND(std::ptr::null_mut()),
            hwnd_edge_columns: HWND(std::ptr::null_mut()),
            hwnd_edge_background: HWND(std::ptr::null_mut()),
            hwnd_edge_underline: HWND(std::ptr::null_mut()),
            edge_underline_brush: CreateSolidBrush(COLORREF(codepp_core::colour::to_colorref(
                EDGE_FIELD_FOCUS_RGB,
            ))),
            pages: std::array::from_fn(|_| Vec::new()),
        });
        let state_ptr = Box::into_raw(state);

        let template = dlgtemplate::DialogTemplate::new(
            "Preferences",
            dlgtemplate::dialog_style(),
            WS_EX_CONTROLPARENT.0,
            360,
            210,
        )
        .finish();

        // The dialog owns the state from its `WM_INITDIALOG` on, and its
        // `WM_NCDESTROY` frees it. A failed creation leaks it: whether it
        // was freed then cannot be told from here.
        let Some(dialog) = dlgtemplate::create_modeless(
            instance,
            &template,
            main_hwnd,
            Some(prefs_dlg_proc),
            state_ptr as isize,
        ) else {
            tracing::error!("could not create the Preferences dialog");
            return;
        };
        OPEN.with(|open| open.set(Some(dialog)));
        let _ = ShowWindow(dialog, SW_SHOW);
        // The category list has the focus, so that Tab goes on to the
        // page's controls and Shift+Tab to Close.
        if let Some(state_ptr) = state_from(dialog) {
            let _ = SetFocus(Some((*state_ptr).hwnd_category));
        }
    }
}

/// Cast the raw `GWLP_USERDATA` pointer back to a mutable
/// [`PrefsState`] reference. Returns `None` when the slot
/// isn't populated (either before `WM_NCCREATE` fires or
/// after `WM_NCDESTROY` clears it).
unsafe fn state_from(hwnd: HWND) -> Option<*mut PrefsState> {
    unsafe {
        let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        if raw == 0 {
            None
        } else {
            Some(raw as *mut PrefsState)
        }
    }
}

/// Dialog procedure. `BOOL` semantics: nonzero means handled, zero
/// hands the message to `DefDlgProc`.
unsafe extern "system" fn prefs_dlg_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    unsafe {
        match msg {
            WM_INITDIALOG => {
                // The dialog manager hands our
                // `CreateDialogIndirectParamW` param straight through
                // as `lparam`; park it in GWLP_USERDATA for every
                // subsequent callback. Once only: a second one, which
                // only another program would send, has no state to give.
                if lparam.0 == 0 || state_from(hwnd).is_some() {
                    return 0;
                }
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, lparam.0);
                // Populate the child controls, cache their HWNDs,
                // and prime their values from the current
                // Preferences snapshot.
                populate_controls(hwnd);
                crate::dark_dialogs::adopt_host_dialog(hwnd);
                // FALSE: `show_preferences_dialog` sets the focus.
                0
            }
            WM_CTLCOLORSTATIC
                if state_from(hwnd).is_some_and(|st| {
                    !(*st).hwnd_edge_underline.0.is_null()
                        && lparam.0 == (*st).hwnd_edge_underline.0 as isize
                }) =>
            {
                // The edge field's focus line: its brush fills the static.
                state_from(hwnd).map_or(0, |st| (*st).edge_underline_brush.0 as isize)
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
                // Return an *opaque* brush — the dialog face —
                // rather than falling through to `DefDlgProc` or
                // returning `NULL_BRUSH`. `DefDlgProc` would supply
                // the same brush for these two messages, but the
                // background *colour* has to be set alongside it,
                // and three things here depend on the fill actually
                // happening:
                //
                //   * The SS_ETCHEDFRAME caption STATICs ("Recent
                //     Files History", "Display") rely on the
                //     client-rect fill to break the frame's top
                //     border line at the caption position — a
                //     `NULL_BRUSH` return would leave the etched
                //     line running through the caption glyphs.
                //   * Any STATIC updated via SetWindowTextW
                //     (dynamic hint text, error messages) needs a
                //     real brush to erase the previous frame's text,
                //     or successive updates stack unreadable glyph
                //     ghosts.
                //   * Checkboxes and radios repaint their glyph +
                //     text on every state change and need the rect
                //     cleared first, for the same reason.
                //
                // Using the system dialog face rather than a
                // hardcoded shade is what lets these controls keep
                // their Win11 visual style: before the `#32770`
                // migration they were stripped with
                // `disable_visual_style` so they would fall back to
                // the classic paint path and honour a brush that did
                // not match what the theme drew.
                let hdc = HDC(wparam.0 as *mut c_void);
                let _ = SetBkColor(hdc, COLORREF(GetSysColor(COLOR_3DFACE)));
                // The frame width's label and value are greyed with its
                // slider. Greyed here and not disabled, since Windows
                // embosses a disabled static on the dark face.
                if frame_width_is_greyed(hwnd, HWND(lparam.0 as *mut c_void)) {
                    SetTextColor(hdc, COLORREF(GetSysColor(COLOR_GRAYTEXT)));
                }
                dialog_face_brush().0 as isize
            }
            WM_HSCROLL => {
                let is = |id: u16| {
                    GetDlgItem(Some(hwnd), i32::from(id))
                        .is_ok_and(|slider| slider.0 as isize == lparam.0)
                };
                if is(IDC_PREFS_FRAME_WIDTH) || is(IDC_PREFS_CARET_BLINK) {
                    editing_changed(hwnd);
                    return 1;
                }
                0
            }
            WM_COMMAND => {
                // wparam packs (notify_code, cmd_id); lparam is
                // the child HWND (or 0 for menu commands).
                let cmd_id = (wparam.0 & 0xFFFF) as u16;
                let notify = ((wparam.0 >> 16) & 0xFFFF) as u16;
                // IsDialogMessageW translates Esc/Enter into
                // IDCANCEL/IDOK — both close the dialog.
                let effective = if cmd_id == 1 || cmd_id == 2 {
                    IDC_PREFS_CLOSE
                } else {
                    cmd_id
                };
                if u32::from(notify) == BN_CLICKED
                    || notify == EN_KILLFOCUS
                    || (cmd_id == IDC_PREFS_EDGE_COLUMNS
                        && (notify == EN_CHANGE || notify == EN_SETFOCUS))
                    || u32::from(notify) == LBN_SELCHANGE
                    || cmd_id == 1
                    || cmd_id == 2
                {
                    handle_command(hwnd, effective, notify);
                    return 1;
                }
                0
            }
            WM_NCDESTROY => {
                OPEN.with(|open| open.set(None));
                let state_ptr = state_from(hwnd);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                if let Some(state_ptr) = state_ptr {
                    // The box `show_preferences_dialog` made, freed once:
                    // the slot that named it is empty now.
                    let state = Box::from_raw(state_ptr);
                    if !state.edge_underline_brush.is_invalid() {
                        let _ = DeleteObject(state.edge_underline_brush.into());
                    }
                }
                0
            }
            // No `WM_CLOSE` arm: `DefDlgProc` turns the title-bar X
            // and Alt-F4 into `WM_COMMAND(IDCANCEL)`, which the arm
            // above normalises to `IDC_PREFS_CLOSE` — so the
            // read-back through `sync_state_from_controls` happens
            // on that path too.
            _ => 0,
        }
    }
}

/// `EN_KILLFOCUS` — edit-control notify code fired when the
/// user tabs out of an edit box. Not re-exported by the
/// windows-rs `WindowsAndMessaging` prelude, so we spell the
/// constant out.
const EN_KILLFOCUS: u16 = 0x0200;

/// `EN_CHANGE`: an edit control's text changed, after it is shown.
/// Spelled out for the reason [`EN_KILLFOCUS`] is.
const EN_CHANGE: u16 = 0x0300;

/// `EN_SETFOCUS`: an edit control took the keyboard focus. Spelled out for
/// the reason [`EN_KILLFOCUS`] is.
const EN_SETFOCUS: u16 = 0x0100;

/// `SS_NOTIFY`: a static control takes the mouse, which the "?"'s tooltip
/// needs, since a plain static is transparent to it.
const SS_NOTIFY: u32 = 0x0100;

/// `SS_CENTER`: a static control centres its text.
const SS_CENTER: u32 = 0x0001;

/// `SS_RIGHT`: a static control's text ends at its right edge.
const SS_RIGHT: u32 = 0x0002;

/// `CBN_SELCHANGE`: a combo box's selection changed. Spelled out for the
/// reason [`EN_KILLFOCUS`] is.
const CBN_SELCHANGE: u16 = 1;

/// Handle a `WM_COMMAND` after normalising the effective id.
/// Runs on the UI thread; safe to mutate the `PrefsState` behind
/// `GWLP_USERDATA` — no other message can be dispatched
/// concurrently.
unsafe fn handle_command(hwnd: HWND, effective: u16, notify: u16) {
    unsafe {
        match effective {
            IDC_PREFS_CLOSE => {
                // It stays open if the settings cannot be stored now, so
                // that nothing is lost: the main window's state is out of
                // reach while a plugin call holds it.
                if let Some((owner, appearance_changed)) = store(hwnd) {
                    // Nothing here is read after this: `WM_NCDESTROY`
                    // frees the dialog's state.
                    let _ = DestroyWindow(hwnd);
                    crate::preferences_closed(owner, appearance_changed);
                }
            }
            IDC_PREFS_ENABLED
            | IDC_PREFS_IN_SUBMENU
            | IDC_PREFS_RADIO_ONLY_NAME
            | IDC_PREFS_RADIO_FULL_PATH
            | IDC_PREFS_RADIO_CUSTOM_LEN
            | IDC_PREFS_VERIFY_PANEL_COMMANDS
                if u32::from(notify) == BN_CLICKED =>
            {
                sync_state_from_controls(hwnd);
            }
            IDC_PREFS_CATEGORY_LIST if u32::from(notify) == LBN_SELCHANGE => {
                show_selected_page(hwnd);
            }
            IDC_PREFS_EDGE_COLUMNS if notify == EN_CHANGE => {
                edge_columns_changed(hwnd);
            }
            IDC_PREFS_EDGE_COLUMNS if notify == EN_SETFOCUS || notify == EN_KILLFOCUS => {
                if let Some(state_ptr) = state_from(hwnd) {
                    let show = if notify == EN_SETFOCUS {
                        SW_SHOW
                    } else {
                        SW_HIDE
                    };
                    let _ = ShowWindow((*state_ptr).hwnd_edge_underline, show);
                }
            }
            IDC_PREFS_EDGE_BACKGROUND if u32::from(notify) == BN_CLICKED => {
                sync_state_from_controls(hwnd);
                preview_edge(hwnd);
            }
            IDC_PREFS_CURRENT_LINE_FIRST..=IDC_PREFS_CURRENT_LINE_LAST
            | IDC_PREFS_LINE_WRAP_FIRST..=IDC_PREFS_LINE_WRAP_LAST
            | IDC_PREFS_EDITING_CHECK_FIRST..=IDC_PREFS_EDITING_CHECK_LAST
                if u32::from(notify) == BN_CLICKED =>
            {
                editing_changed(hwnd);
            }
            IDC_PREFS_FOLD_STYLE_FIRST..=IDC_PREFS_FOLD_STYLE_LAST
                if u32::from(notify) == BN_CLICKED =>
            {
                sync_state_from_controls(hwnd);
                if let Some(state_ptr) = state_from(hwnd) {
                    // Copied out, as in `editing_changed`.
                    let (owner, margins) = ((*state_ptr).owner_hwnd, (*state_ptr).prefs.margins);
                    crate::preview_margins(owner, margins);
                }
            }
            // Past the dialog procedure's filter as the auto-updater's is.
            IDC_PREFS_CARET_WIDTH if notify == CBN_SELCHANGE => {
                editing_changed(hwnd);
            }
            IDC_PREFS_HIGHLIGHTING_FIRST..=IDC_PREFS_HIGHLIGHTING_LAST
                if u32::from(notify) == BN_CLICKED =>
            {
                sync_state_from_controls(hwnd);
                enable_highlighting_checks(hwnd);
            }
            // `CBN_SELCHANGE` has `LBN_SELCHANGE`'s value, which is how
            // it gets past the dialog procedure's filter.
            IDC_PREFS_AUTO_UPDATER if notify == CBN_SELCHANGE => {
                sync_state_from_controls(hwnd);
            }
            // Edit-control values are re-read on close and on
            // kill-focus. Both paths funnel through
            // `sync_state_from_controls`, which clamps to the
            // valid range so a mid-edit intermediate (empty
            // string, out-of-range digit) never leaks into
            // `PrefsState.prefs`.
            IDC_PREFS_MAX_ENTRIES | IDC_PREFS_CUSTOM_LEN_EDIT if notify == EN_KILLFOCUS => {
                sync_state_from_controls(hwnd);
            }
            _ => {}
        }
    }
}

/// Pull the current values off the child controls and write
/// them back into `PrefsState.prefs`, clamping to the valid
/// range so downstream `set_preferences` never sees invalid
/// input. Called on close and on every meaningful control
/// mutation so read-back is trivial.
unsafe fn sync_state_from_controls(hwnd: HWND) {
    unsafe {
        let Some(state_ptr) = state_from(hwnd) else {
            return;
        };
        let state = &mut *state_ptr;
        let cfg = &mut state.prefs.recent_files_history;

        // Label inversion: the checkbox reads "Don't check at
        // launch time" (N++ wording, negative sense), so
        // BST_CHECKED means the feature is OFF. Storage holds
        // the positive-sense `enabled`, so the render side
        // (see `populate_controls`) writes `!enabled` and this
        // read side inverts back with `!is_checked(...)`. Both
        // halves of the inversion MUST stay in lockstep — a
        // no-op open+close of the dialog is otherwise silently
        // destructive (flips `enabled` → `!enabled`, which
        // then triggers `Shell::set_preferences`'s "user
        // disabled the feature" side-effect and wipes the
        // retained recent-files list).
        cfg.enabled = !is_checked(state.hwnd_enabled);
        cfg.in_submenu = is_checked(state.hwnd_in_submenu);
        cfg.max_entries = read_edit_u32(state.hwnd_max_entries).unwrap_or(cfg.max_entries);
        cfg.custom_max_length =
            read_edit_u32(state.hwnd_custom_len_edit).unwrap_or(cfg.custom_max_length);

        if is_checked(state.hwnd_only_name) {
            cfg.display_mode = RecentFileDisplayMode::OnlyFileName;
        } else if is_checked(state.hwnd_custom_len_radio) {
            cfg.display_mode = RecentFileDisplayMode::CustomMaxLength;
        } else {
            // Default to FullPath — the third radio is the
            // "always fits" fallback.
            cfg.display_mode = RecentFileDisplayMode::FullPath;
        }

        cfg.clamp();

        state.prefs.security.verify_panel_commands = is_checked(state.hwnd_verify_panel_commands);

        if let Some(checks) = highlighting_checks(hwnd) {
            state.prefs.highlighting =
                HighlightingConfig::from_checks(checks.map(|c| is_checked(c)));
        }

        // `CB_ERR` (-1), nothing selected, is no row, and changes
        // nothing. Nor does a drop-down that was never created: a
        // message to no window answers 0, which is the "Disable" row.
        if !state.hwnd_auto_updater.0.is_null() {
            let row = SendMessageW(state.hwnd_auto_updater, CB_GETCURSEL, None, None).0;
            if let Ok(row) = usize::try_from(row) {
                state.prefs.misc.set_auto_updater_row(row);
            }
        }
        // As the auto-updater's: no row selected changes nothing.
        if !state.hwnd_appearance.0.is_null() {
            let row = SendMessageW(state.hwnd_appearance, CB_GETCURSEL, None, None).0;
            if let Ok(row) = usize::try_from(row) {
                state.prefs.dark_mode.set_appearance_row(row);
            }
        }
        // The checkbox keeps its state while it is greyed, so the choice
        // comes back with a single column; `EdgeConfig::mode` decides
        // whether it takes effect.
        if !state.hwnd_edge_columns.0.is_null() {
            let text = read_edit_text(state.hwnd_edge_columns);
            state.prefs.edge.set_columns_text(&text);
            state.prefs.edge.background_mode = is_checked(state.hwnd_edge_background);
        }
        if let Some(row) = checked_row(hwnd, IDC_PREFS_FOLD_STYLE_FIRST..=IDC_PREFS_FOLD_STYLE_LAST)
        {
            state.prefs.margins.set_fold_style_row(row);
        }
        read_editing(hwnd, &mut state.prefs.editing);
    }
}

/// Which of the radio buttons `ids` is checked, counted from the first.
unsafe fn checked_row(hwnd: HWND, mut ids: std::ops::RangeInclusive<u16>) -> Option<usize> {
    ids.position(|id| unsafe {
        GetDlgItem(Some(hwnd), i32::from(id)).is_ok_and(|radio| is_checked(radio))
    })
}

/// Take what the Editing 1 page's controls show into `editing`. A control
/// that is not there changes nothing.
unsafe fn read_editing(hwnd: HWND, editing: &mut EditingConfig) {
    unsafe {
        if let Some(row) = checked_row(
            hwnd,
            IDC_PREFS_CURRENT_LINE_FIRST..=IDC_PREFS_CURRENT_LINE_LAST,
        ) {
            editing.set_current_line_row(row);
        }
        if let Some(row) = checked_row(hwnd, IDC_PREFS_LINE_WRAP_FIRST..=IDC_PREFS_LINE_WRAP_LAST) {
            editing.set_line_wrap_row(row);
        }
        if let Ok(slider) = GetDlgItem(Some(hwnd), i32::from(IDC_PREFS_FRAME_WIDTH)) {
            let width = SendMessageW(slider, crate::TBM_GETPOS, None, None).0;
            editing.frame_width = u32::try_from(width).unwrap_or(editing.frame_width);
            editing.clamp();
        }
        if let Ok(combo) = GetDlgItem(Some(hwnd), i32::from(IDC_PREFS_CARET_WIDTH)) {
            // No row selected is -1, which is no row.
            let row = SendMessageW(combo, CB_GETCURSEL, None, None).0;
            if let Ok(row) = usize::try_from(row) {
                editing.set_caret_row(row);
            }
        }
        if let Ok(slider) = GetDlgItem(Some(hwnd), i32::from(IDC_PREFS_CARET_BLINK)) {
            let position = SendMessageW(slider, crate::TBM_GETPOS, None, None).0;
            if let Ok(position) = u32::try_from(position) {
                editing.set_caret_blink_slider(position);
            }
        }
        let mut checks = editing.checks();
        for (id, on) in (i32::from(IDC_PREFS_EDITING_CHECK_FIRST)..).zip(&mut checks) {
            if let Ok(check) = GetDlgItem(Some(hwnd), id) {
                *on = is_checked(check);
            }
        }
        editing.set_checks(checks);
    }
}

/// A control of the Editing 1 page was changed: take it, show the frame's
/// width and whether it applies, and give the editor the settings at once,
/// without storing them.
unsafe fn editing_changed(hwnd: HWND) {
    unsafe {
        sync_state_from_controls(hwnd);
        let Some(state_ptr) = state_from(hwnd) else {
            return;
        };
        // Copied out: the preview reaches the main window's state, not this.
        let (owner, editing) = ((*state_ptr).owner_hwnd, (*state_ptr).prefs.editing);
        show_frame_width(hwnd, editing);
        crate::preview_editing(owner, editing);
    }
}

/// Show the frame's width beside its slider, and enable the slider only
/// while the frame is chosen.
unsafe fn show_frame_width(hwnd: HWND, editing: EditingConfig) {
    unsafe {
        let item = |id: u16| GetDlgItem(Some(hwnd), i32::from(id)).unwrap_or_default();
        let _ = EnableWindow(item(IDC_PREFS_FRAME_WIDTH), editing.frame_width_applies());
        // Setting a static's text paints it again, and with it its colour.
        set_edit_text(item(IDC_PREFS_FRAME_WIDTH_LABEL), CURRENT_LINE_WIDTH_LABEL);
        set_edit_text(
            item(IDC_PREFS_FRAME_WIDTH_VALUE),
            &editing.frame_width.to_string(),
        );
    }
}

/// Whether `control` is the frame width's label or value, and the width does
/// not apply.
unsafe fn frame_width_is_greyed(hwnd: HWND, control: HWND) -> bool {
    unsafe {
        let is = |id: u16| GetDlgItem(Some(hwnd), i32::from(id)).is_ok_and(|item| item == control);
        (is(IDC_PREFS_FRAME_WIDTH_LABEL) || is(IDC_PREFS_FRAME_WIDTH_VALUE))
            && GetDlgItem(Some(hwnd), i32::from(IDC_PREFS_FRAME_WIDTH))
                .is_ok_and(|slider| !IsWindowEnabled(slider).as_bool())
    }
}

/// The Highlighting page's checkboxes, in [`HIGHLIGHTING_CHECKS`]' order, or
/// `None` if one is not there.
unsafe fn highlighting_checks(hwnd: HWND) -> Option<[HWND; HIGHLIGHTING_CHECK_COUNT]> {
    let checks = std::array::from_fn(|i| {
        let id = i32::from(IDC_PREFS_HIGHLIGHTING_FIRST) + i as i32;
        unsafe { GetDlgItem(Some(hwnd), id) }.unwrap_or_default()
    });
    checks
        .iter()
        .all(|check: &HWND| !check.is_invalid())
        .then_some(checks)
}

/// Grey the Highlighting page's checkboxes that have no effect with the
/// others as they are.
unsafe fn enable_highlighting_checks(hwnd: HWND) {
    unsafe {
        let Some(checks) = highlighting_checks(hwnd) else {
            return;
        };
        let states = checks.map(|check| is_checked(check));
        let enabled = HighlightingConfig::from_checks(states).checks_enabled();
        for (check, on) in checks.into_iter().zip(enabled) {
            let _ = EnableWindow(check, on);
        }
    }
}

/// The column field's text changed, by typing or pasting: keep only what
/// it takes (`filter_edge_text`), with the caret after the same
/// characters it followed, then enable "Background mode" only for a
/// single column. Putting the filtered text back raises `EN_CHANGE`
/// again, which finds nothing to filter and stops there.
unsafe fn edge_columns_changed(hwnd: HWND) {
    unsafe {
        let Some(state_ptr) = state_from(hwnd) else {
            return;
        };
        let (edit, checkbox) = (
            (*state_ptr).hwnd_edge_columns,
            (*state_ptr).hwnd_edge_background,
        );
        // Before the page is recorded there is nothing to do yet. The field
        // gets its first text as it is created, which raises no
        // `EN_CHANGE`; this guards against one all the same.
        if edit.0.is_null() {
            return;
        }
        let text = read_edit_text(edit);
        let filtered = filter_edge_text(&text);
        if filtered != text {
            // The caret's place in UTF-16 units: the selection's end, as
            // `EM_GETSEL` writes it through `lparam`.
            let mut caret = 0u32;
            SendMessageW(
                edit,
                EM_GETSEL,
                None,
                Some(LPARAM(std::ptr::from_mut(&mut caret) as isize)),
            );
            let before = String::from_utf16_lossy(
                &text
                    .encode_utf16()
                    .take(caret as usize)
                    .collect::<Vec<u16>>(),
            );
            let at = filter_edge_text(&before).encode_utf16().count();
            set_edit_text(edit, &filtered);
            SendMessageW(edit, EM_SETSEL, Some(WPARAM(at)), Some(LPARAM(at as isize)));
        }
        let _ = EnableWindow(checkbox, edge_background_mode_applies(&filtered));
        sync_state_from_controls(hwnd);
        preview_edge(hwnd);
    }
}

/// Show the edge the dialog holds on the editor at once, without storing
/// it: Close stores it, through `Shell::set_preferences`.
unsafe fn preview_edge(hwnd: HWND) {
    unsafe {
        let Some(state_ptr) = state_from(hwnd) else {
            return;
        };
        // Copied out: the preview reaches the main window's state, not this.
        let (owner, edge) = ((*state_ptr).owner_hwnd, (*state_ptr).prefs.edge.clone());
        crate::preview_vertical_edge(owner, &edge);
    }
}

/// `EM_GETSEL`: read an edit control's selection; the start is written
/// through `wparam` and the end through `lparam` when they are not null.
const EM_GETSEL: u32 = 0x00B0;

/// `EM_SETSEL`: select from `wparam` to `lparam` in an edit control.
const EM_SETSEL: u32 = 0x00B1;

/// `EM_SETLIMITTEXT`: the most characters an edit control holds.
const EM_SETLIMITTEXT: u32 = 0x00C5;

/// An edit control's whole text.
unsafe fn read_edit_text(edit: HWND) -> String {
    unsafe {
        let len = usize::try_from(GetWindowTextLengthW(edit)).unwrap_or(0);
        let mut buf = vec![0u16; len + 1];
        let n = usize::try_from(GetWindowTextW(edit, &mut buf)).unwrap_or(0);
        String::from_utf16_lossy(&buf[..n.min(len)])
    }
}

/// Show the page of the category selected in the list, and hide the
/// rest. An out-of-range selection (none, `LB_ERR`) shows the first.
unsafe fn show_selected_page(hwnd: HWND) {
    unsafe {
        let Some(state_ptr) = state_from(hwnd) else {
            return;
        };
        let state = &*state_ptr;
        let selected = SendMessageW(state.hwnd_category, LB_GETCURSEL, None, None).0;
        let selected = usize::try_from(selected)
            .ok()
            .filter(|&i| i < state.pages.len())
            .unwrap_or(0);
        for (i, page) in state.pages.iter().enumerate() {
            let show = if i == selected { SW_SHOW } else { SW_HIDE };
            for &control in page {
                let _ = ShowWindow(control, show);
            }
        }
    }
}

/// `Button.IsChecked` in one line. Returns `true` iff the
/// window's `BM_GETCHECK` reply is `BST_CHECKED == 1`.
unsafe fn is_checked(button: HWND) -> bool {
    unsafe { SendMessageW(button, BM_GETCHECK, None, None).0 == 1 }
}

/// Read an edit control's text and parse it as `u32`. Returns
/// `None` when the field is empty or contains non-digit
/// characters; the caller preserves the previous value in
/// that case.
unsafe fn read_edit_u32(edit: HWND) -> Option<u32> {
    unsafe {
        let mut buf = [0u16; 16];
        let n = GetWindowTextW(edit, &mut buf) as usize;
        if n == 0 {
            return None;
        }
        let text = String::from_utf16_lossy(&buf[..n]);
        text.trim().parse::<u32>().ok()
    }
}

/// Build the child controls. Runs once during `WM_CREATE`.
/// Every control uses the same `DEFAULT_GUI_FONT` so the dialog
/// blends with the system theme.
unsafe fn populate_controls(hwnd: HWND) {
    unsafe {
        let Some(state_ptr) = state_from(hwnd) else {
            return;
        };
        let state = &mut *state_ptr;

        // Size and centre first: every layout constant below is
        // client-relative, so the client rect has to be final before
        // any child is positioned.
        dlgtemplate::size_client_and_center(hwnd, state.owner_hwnd, PREFS_CLIENT_W, PREFS_CLIENT_H);

        let font = HFONT(GetStockObject(DEFAULT_GUI_FONT).0);

        // Layout constants. Matches N++ layout roughly.
        const PAD: i32 = 12;
        const LIST_W: i32 = 180;
        const LIST_Y: i32 = PAD;
        const LIST_H: i32 = 340;
        const PANEL_X: i32 = PAD + LIST_W + PAD;
        const PANEL_Y: i32 = PAD;

        // 1. Category listbox on the left.
        let category = create_child(
            hwnd,
            windows::core::w!("LISTBOX"),
            None,
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WS_VSCROLL
                | WS_TABSTOP
                | WINDOW_STYLE(LBS_NOTIFY as u32)
                | WINDOW_STYLE(LBS_HASSTRINGS as u32),
            PAD,
            LIST_Y,
            LIST_W,
            LIST_H,
            IDC_PREFS_CATEGORY_LIST,
        );
        state.hwnd_category = category;
        set_font(category, font);
        for name in CATEGORIES {
            add_listbox_string(category, name);
        }
        // Open on the first row; `show_selected_page`, at the end, shows
        // its page and hides the rest.
        SendMessageW(category, LB_SETCURSEL, Some(WPARAM(0)), None);

        // NOTE: the checkboxes and radios below deliberately keep
        // their visual style. Before the `#32770` migration they
        // were stripped with `disable_visual_style` so their themed
        // background (drawn at `COLOR_3DFACE`) would not sit as a
        // darker patch on a dialog whose class brush was a
        // hardcoded `#F9F9F9`. `DefDlgProc` paints the dialog at the
        // same system colour the themed controls use, so they blend
        // as-is and keep the Win11 look.
        const GROUP_TOP_H: i32 = 96;
        const CAPTION_TEXT_H: i32 = 18;
        let group_top = create_child(
            hwnd,
            windows::core::w!("STATIC"),
            None,
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_ETCHEDFRAME),
            PANEL_X,
            PANEL_Y,
            420,
            GROUP_TOP_H,
            0,
        );
        set_font(group_top, font);
        let group_top_title = create_child(
            hwnd,
            windows::core::w!("STATIC"),
            Some(" Recent Files History "),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_CENTERIMAGE),
            PANEL_X + 12,
            PANEL_Y - CAPTION_TEXT_H / 2,
            160,
            CAPTION_TEXT_H,
            0,
        );
        set_font(group_top_title, font);

        // Enabled checkbox.
        let enabled = create_child(
            hwnd,
            windows::core::w!("BUTTON"),
            Some("Don't check at launch time"),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
            PANEL_X + 16,
            PANEL_Y + 24,
            300,
            22,
            IDC_PREFS_ENABLED,
        );
        state.hwnd_enabled = enabled;
        set_font(enabled, font);
        // Render inverts because the label is negative-sense:
        // the checkbox reads "Don't check at launch time" (N++
        // wording), so BST_CHECKED means the feature is OFF.
        // `sync_state_from_controls` performs the matching
        // inverse read — the two halves must stay in lockstep,
        // see the same comment there.
        set_checked(enabled, !state.prefs.recent_files_history.enabled);

        // Static "Max. number of entries:" + edit + hint.
        let lbl_max = create_child(
            hwnd,
            windows::core::w!("STATIC"),
            Some("Max. number of entries:"),
            WS_CHILD | WS_VISIBLE,
            PANEL_X + 16,
            PANEL_Y + 56,
            160,
            18,
            0,
        );
        set_font(lbl_max, font);
        let max_edit = create_child(
            hwnd,
            windows::core::w!("EDIT"),
            None,
            WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP,
            PANEL_X + 180,
            PANEL_Y + 54,
            48,
            22,
            IDC_PREFS_MAX_ENTRIES,
        );
        state.hwnd_max_entries = max_edit;
        set_font(max_edit, font);
        set_edit_text(
            max_edit,
            &state.prefs.recent_files_history.max_entries.to_string(),
        );
        let hint_max = format!("(0 - {MAX_ENTRIES_LIMIT})");
        let hint_max_hwnd = create_child(
            hwnd,
            windows::core::w!("STATIC"),
            Some(&hint_max),
            WS_CHILD | WS_VISIBLE,
            PANEL_X + 236,
            PANEL_Y + 56,
            80,
            18,
            0,
        );
        set_font(hint_max_hwnd, font);

        // 3. Display frame — same SS_ETCHEDFRAME + caption
        // treatment as the Recent Files History frame above.
        const DISPLAY_Y: i32 = PANEL_Y + GROUP_TOP_H + 12;
        const DISPLAY_H: i32 = 200;
        let group_disp = create_child(
            hwnd,
            windows::core::w!("STATIC"),
            None,
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_ETCHEDFRAME),
            PANEL_X,
            DISPLAY_Y,
            420,
            DISPLAY_H,
            0,
        );
        set_font(group_disp, font);
        let group_disp_title = create_child(
            hwnd,
            windows::core::w!("STATIC"),
            Some(" Display "),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_CENTERIMAGE),
            PANEL_X + 12,
            DISPLAY_Y - CAPTION_TEXT_H / 2,
            80,
            CAPTION_TEXT_H,
            0,
        );
        set_font(group_disp_title, font);

        let in_submenu = create_child(
            hwnd,
            windows::core::w!("BUTTON"),
            Some("In Submenu"),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
            PANEL_X + 16,
            DISPLAY_Y + 24,
            180,
            22,
            IDC_PREFS_IN_SUBMENU,
        );
        state.hwnd_in_submenu = in_submenu;
        set_font(in_submenu, font);
        set_checked(in_submenu, state.prefs.recent_files_history.in_submenu);

        // Radio group: mark the first radio with WS_GROUP so
        // arrow-key nav treats the three as one unit.
        let only_name = create_child(
            hwnd,
            windows::core::w!("BUTTON"),
            Some("Only File Name"),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_GROUP | WINDOW_STYLE(BS_AUTORADIOBUTTON as u32),
            PANEL_X + 16,
            DISPLAY_Y + 54,
            240,
            22,
            IDC_PREFS_RADIO_ONLY_NAME,
        );
        state.hwnd_only_name = only_name;
        set_font(only_name, font);

        let full_path = create_child(
            hwnd,
            windows::core::w!("BUTTON"),
            Some("Full File Name Path"),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_AUTORADIOBUTTON as u32),
            PANEL_X + 16,
            DISPLAY_Y + 82,
            240,
            22,
            IDC_PREFS_RADIO_FULL_PATH,
        );
        state.hwnd_full_path = full_path;
        set_font(full_path, font);

        let custom_len_radio = create_child(
            hwnd,
            windows::core::w!("BUTTON"),
            Some("Customize Maximum Length:"),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_AUTORADIOBUTTON as u32),
            PANEL_X + 16,
            DISPLAY_Y + 110,
            240,
            22,
            IDC_PREFS_RADIO_CUSTOM_LEN,
        );
        state.hwnd_custom_len_radio = custom_len_radio;
        set_font(custom_len_radio, font);
        let custom_len_edit = create_child(
            hwnd,
            windows::core::w!("EDIT"),
            None,
            WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP,
            PANEL_X + 260,
            DISPLAY_Y + 108,
            48,
            22,
            IDC_PREFS_CUSTOM_LEN_EDIT,
        );
        state.hwnd_custom_len_edit = custom_len_edit;
        set_font(custom_len_edit, font);
        set_edit_text(
            custom_len_edit,
            &state
                .prefs
                .recent_files_history
                .custom_max_length
                .to_string(),
        );
        let hint_len = format!("(1 - {CUSTOM_MAX_LENGTH_LIMIT})");
        let hint_len_hwnd = create_child(
            hwnd,
            windows::core::w!("STATIC"),
            Some(&hint_len),
            WS_CHILD | WS_VISIBLE,
            PANEL_X + 316,
            DISPLAY_Y + 110,
            100,
            18,
            0,
        );
        set_font(hint_len_hwnd, font);

        // Set the initial radio selection to match prefs.
        match state.prefs.recent_files_history.display_mode {
            RecentFileDisplayMode::OnlyFileName => set_checked(only_name, true),
            RecentFileDisplayMode::FullPath => set_checked(full_path, true),
            RecentFileDisplayMode::CustomMaxLength => set_checked(custom_len_radio, true),
        }
        state.pages[2] = vec![
            group_top,
            group_top_title,
            enabled,
            lbl_max,
            max_edit,
            hint_max_hwnd,
            group_disp,
            group_disp_title,
            in_submenu,
            only_name,
            full_path,
            custom_len_radio,
            custom_len_edit,
            hint_len_hwnd,
        ];

        // Security page, created hidden: shown when its row is picked.
        const SECURITY_H: i32 = GROUP_TOP_H + 12 + DISPLAY_H;
        let group_security = create_child(
            hwnd,
            windows::core::w!("STATIC"),
            None,
            WS_CHILD | WINDOW_STYLE(SS_ETCHEDFRAME),
            PANEL_X,
            PANEL_Y,
            420,
            SECURITY_H,
            0,
        );
        set_font(group_security, font);
        let group_security_title = create_child(
            hwnd,
            windows::core::w!("STATIC"),
            Some(" Plugin panels "),
            WS_CHILD | WINDOW_STYLE(SS_CENTERIMAGE),
            PANEL_X + 12,
            PANEL_Y - CAPTION_TEXT_H / 2,
            100,
            CAPTION_TEXT_H,
            0,
        );
        set_font(group_security_title, font);
        let verify = create_child(
            hwnd,
            windows::core::w!("BUTTON"),
            Some(VERIFY_PANEL_COMMANDS_LABEL),
            WS_CHILD | WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
            PANEL_X + 16,
            PANEL_Y + 24,
            388,
            22,
            IDC_PREFS_VERIFY_PANEL_COMMANDS,
        );
        state.hwnd_verify_panel_commands = verify;
        set_font(verify, font);
        set_checked(verify, state.prefs.security.verify_panel_commands);
        let verify_help = create_child(
            hwnd,
            windows::core::w!("STATIC"),
            Some(VERIFY_PANEL_COMMANDS_HELP),
            WS_CHILD,
            PANEL_X + 34,
            PANEL_Y + 54,
            370,
            SECURITY_H - 66,
            0,
        );
        set_font(verify_help, font);
        state.pages[4] = vec![group_security, group_security_title, verify, verify_help];

        // MISC. page, created hidden like the Security page.
        const MISC_H: i32 = GROUP_TOP_H + 36;
        let group_misc = create_child(
            hwnd,
            windows::core::w!("STATIC"),
            None,
            WS_CHILD | WINDOW_STYLE(SS_ETCHEDFRAME),
            PANEL_X,
            PANEL_Y,
            420,
            MISC_H,
            0,
        );
        set_font(group_misc, font);
        let group_misc_title = create_child(
            hwnd,
            windows::core::w!("STATIC"),
            Some(" Updates "),
            WS_CHILD | WINDOW_STYLE(SS_CENTERIMAGE),
            PANEL_X + 12,
            PANEL_Y - CAPTION_TEXT_H / 2,
            64,
            CAPTION_TEXT_H,
            0,
        );
        set_font(group_misc_title, font);
        let lbl_updater = create_child(
            hwnd,
            windows::core::w!("STATIC"),
            Some("Auto-updater:"),
            WS_CHILD,
            PANEL_X + 16,
            PANEL_Y + 28,
            100,
            18,
            0,
        );
        set_font(lbl_updater, font);
        // A drop-down list's window height is that of its list when
        // dropped, so it is given room for its rows.
        let updater = create_child(
            hwnd,
            windows::core::w!("COMBOBOX"),
            None,
            WS_CHILD | WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST as u32),
            PANEL_X + 120,
            PANEL_Y + 24,
            140,
            120,
            IDC_PREFS_AUTO_UPDATER,
        );
        state.hwnd_auto_updater = updater;
        set_font(updater, font);
        for (label, _) in AUTO_UPDATER_CHOICES {
            add_combo_string(updater, label);
        }
        SendMessageW(
            updater,
            CB_SETCURSEL,
            Some(WPARAM(state.prefs.misc.auto_updater_row())),
            None,
        );
        let _ = EnableWindow(updater, state.can_self_update);
        let updater_help = create_child(
            hwnd,
            windows::core::w!("STATIC"),
            Some(if state.can_self_update {
                AUTO_UPDATER_HELP
            } else {
                AUTO_UPDATER_UNAVAILABLE
            }),
            WS_CHILD,
            PANEL_X + 16,
            PANEL_Y + 58,
            388,
            MISC_H - 66,
            0,
        );
        set_font(updater_help, font);
        state.pages[5] = vec![
            group_misc,
            group_misc_title,
            lbl_updater,
            updater,
            updater_help,
        ];

        // Dark Mode page, created hidden like the others.
        let group_dark = create_child(
            hwnd,
            windows::core::w!("STATIC"),
            None,
            WS_CHILD | WINDOW_STYLE(SS_ETCHEDFRAME),
            PANEL_X,
            PANEL_Y,
            420,
            MISC_H,
            0,
        );
        set_font(group_dark, font);
        let group_dark_title = create_child(
            hwnd,
            windows::core::w!("STATIC"),
            Some(" Dark Mode "),
            WS_CHILD | WINDOW_STYLE(SS_CENTERIMAGE),
            PANEL_X + 12,
            PANEL_Y - CAPTION_TEXT_H / 2,
            72,
            CAPTION_TEXT_H,
            0,
        );
        set_font(group_dark_title, font);
        let lbl_appearance = create_child(
            hwnd,
            windows::core::w!("STATIC"),
            Some("Appearance:"),
            WS_CHILD,
            PANEL_X + 16,
            PANEL_Y + 28,
            100,
            18,
            0,
        );
        set_font(lbl_appearance, font);
        let appearance = create_child(
            hwnd,
            windows::core::w!("COMBOBOX"),
            None,
            WS_CHILD | WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST as u32),
            PANEL_X + 120,
            PANEL_Y + 24,
            140,
            120,
            IDC_PREFS_APPEARANCE,
        );
        state.hwnd_appearance = appearance;
        set_font(appearance, font);
        for (label, _) in APPEARANCE_CHOICES {
            add_combo_string(appearance, label);
        }
        SendMessageW(
            appearance,
            CB_SETCURSEL,
            Some(WPARAM(state.prefs.dark_mode.appearance_row())),
            None,
        );
        let appearance_help = create_child(
            hwnd,
            windows::core::w!("STATIC"),
            Some(APPEARANCE_HELP),
            WS_CHILD,
            PANEL_X + 16,
            PANEL_Y + 58,
            388,
            MISC_H - 66,
            0,
        );
        set_font(appearance_help, font);
        state.pages[6] = vec![
            group_dark,
            group_dark_title,
            lbl_appearance,
            appearance,
            appearance_help,
        ];

        // An owned copy, so nothing borrowed from the state is handed to
        // the page while it is built. The field takes its first text as
        // it is created, which raises no `EN_CHANGE`.
        let edge = state.prefs.edge.clone();
        state.pages[1] =
            build_margins_page(hwnd, state.prefs.margins, &edge, font, PANEL_X, PANEL_Y);
        state.hwnd_edge_columns =
            GetDlgItem(Some(hwnd), i32::from(IDC_PREFS_EDGE_COLUMNS)).unwrap_or_default();
        state.hwnd_edge_background =
            GetDlgItem(Some(hwnd), i32::from(IDC_PREFS_EDGE_BACKGROUND)).unwrap_or_default();
        state.hwnd_edge_underline =
            GetDlgItem(Some(hwnd), i32::from(IDC_PREFS_EDGE_UNDERLINE)).unwrap_or_default();

        let editing = state.prefs.editing;
        state.pages[0] = build_editing_page(hwnd, editing, font, PANEL_X, PANEL_Y);

        let highlighting = state.prefs.highlighting;
        state.pages[3] = build_highlighting_page(hwnd, highlighting, font, PANEL_X, PANEL_Y);

        // 4. Bottom-centred Close button.
        const CLOSE_W: i32 = 96;
        const CLOSE_H: i32 = 28;
        let close = create_child(
            hwnd,
            windows::core::w!("BUTTON"),
            Some("Close"),
            // `WS_GROUP` ends the group of the checkboxes before it, or the
            // arrow keys would go on to this button.
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_GROUP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
            (PAD + LIST_W + PAD + 420 - CLOSE_W) / 2 + PAD + LIST_W / 2,
            PANEL_Y + GROUP_TOP_H + 12 + DISPLAY_H + 20,
            CLOSE_W,
            CLOSE_H,
            IDC_PREFS_CLOSE,
        );
        state.hwnd_close = close;
        set_font(close, font);

        // Every page but the selected one hidden.
        show_selected_page(hwnd);
    }
}

/// The Editing 1 page: the "Current Line Indicator", the "Caret Settings" and
/// the "Line Wrap", one below the other, and beside them the checkboxes of
/// [`EDITING_CHECKS`]: laid out as Notepad++'s, but for a drop-down wide
/// enough for "Block After". Created hidden; returns its controls for
/// [`PrefsState::pages`], which are found again by their ids.
unsafe fn build_editing_page(
    hwnd: HWND,
    editing: EditingConfig,
    font: HFONT,
    panel_x: i32,
    panel_y: i32,
) -> Vec<HWND> {
    const CARET_FRAME_Y: i32 = 130;
    const LINE_WRAP_FRAME_Y: i32 = 216;
    const LINE_WRAP_FRAME_H: i32 = 95;
    unsafe {
        let mut page = build_current_line_frame(hwnd, editing, font, panel_x, panel_y);
        page.extend(build_caret_frame(
            hwnd,
            editing,
            font,
            panel_x,
            panel_y + CARET_FRAME_Y,
        ));
        let y = panel_y + LINE_WRAP_FRAME_Y;
        let title = LINE_WRAP_FRAME_TITLE;
        page.extend(editing_frame(
            hwnd,
            title,
            font,
            panel_x,
            y,
            LINE_WRAP_FRAME_H,
        ));
        page.extend(editing_radios(
            hwnd,
            LINE_WRAP_CHOICES.map(|(label, _)| label),
            IDC_PREFS_LINE_WRAP_FIRST,
            editing.line_wrap_row(),
            (panel_x, y),
        ));
        let beside = (panel_x + EDITING_FRAME_W + 12, panel_y);
        page.extend(build_editing_checks(hwnd, editing, beside));
        for &control in &page {
            set_font(control, font);
        }
        show_frame_width(hwnd, editing);
        page
    }
}

/// The checkboxes of [`EDITING_CHECKS`], one below the other from `(x, y)`.
/// One whose setting has no effect on Windows is greyed.
unsafe fn build_editing_checks(
    hwnd: HWND,
    editing: EditingConfig,
    (x, y): (i32, i32),
) -> [HWND; EDITING_CHECK_COUNT] {
    const ROW_H: i32 = 25;
    let states = editing.checks();
    std::array::from_fn(|row| {
        let spec = &EDITING_CHECKS[row];
        // The first ends the radio buttons' group before it.
        let group = if row == 0 { WS_GROUP } else { WINDOW_STYLE(0) };
        unsafe {
            let check = create_child(
                hwnd,
                windows::core::w!("BUTTON"),
                Some(spec.label),
                WS_CHILD | WS_TABSTOP | group | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
                x,
                y + ROW_H * row as i32,
                PREFS_CLIENT_W - 12 - x,
                22,
                IDC_PREFS_EDITING_CHECK_FIRST + row as u16,
            );
            set_checked(check, states[row]);
            let _ = EnableWindow(check, spec.works_on.contains(&Platform::Windows));
            check
        }
    })
}

/// The width of the Editing 1 page's frames, and of the fold margin's.
const EDITING_FRAME_W: i32 = 225;

/// A frame of [`EDITING_FRAME_W`], `height` tall, with `title` centred in its
/// top line.
unsafe fn editing_frame(
    hwnd: HWND,
    title: &str,
    font: HFONT,
    x: i32,
    y: i32,
    height: i32,
) -> [HWND; 2] {
    const CAPTION_H: i32 = 18;
    unsafe {
        let caption = format!(" {title} ");
        let caption_w = text_metrics(hwnd, font, &caption).0 + 2;
        [
            create_child(
                hwnd,
                windows::core::w!("STATIC"),
                None,
                WS_CHILD | WINDOW_STYLE(SS_ETCHEDFRAME),
                x,
                y,
                EDITING_FRAME_W,
                height,
                0,
            ),
            // As wide as its text, so the line shows on both sides of it.
            create_child(
                hwnd,
                windows::core::w!("STATIC"),
                Some(&caption),
                WS_CHILD | WINDOW_STYLE(SS_CENTER | SS_CENTERIMAGE),
                x + (EDITING_FRAME_W - caption_w) / 2,
                y - CAPTION_H / 2,
                caption_w,
                CAPTION_H,
                0,
            ),
        ]
    }
}

/// The radio buttons of an [`editing_frame`] whose corner is at
/// `(x, y)`, one below the other, the one in row `chosen` checked. Their ids
/// count up from `first`. Whatever is created after them has to have
/// `WS_GROUP`, which ends the group the arrow keys move in.
unsafe fn editing_radios<const N: usize>(
    hwnd: HWND,
    labels: [&str; N],
    first: u16,
    chosen: usize,
    (x, y): (i32, i32),
) -> [HWND; N] {
    const RADIO_Y: i32 = 16;
    const RADIO_H: i32 = 22;
    const ROW_H: i32 = 25;
    std::array::from_fn(|row| {
        // The first starts the group.
        let group = if row == 0 { WS_GROUP } else { WINDOW_STYLE(0) };
        unsafe {
            let radio = create_child(
                hwnd,
                windows::core::w!("BUTTON"),
                Some(labels[row]),
                WS_CHILD | WS_TABSTOP | group | WINDOW_STYLE(BS_AUTORADIOBUTTON as u32),
                x + 9,
                y + RADIO_Y + ROW_H * row as i32,
                EDITING_FRAME_W - 18,
                RADIO_H,
                first + row as u16,
            );
            set_checked(radio, row == chosen);
            radio
        }
    })
}

/// A slider of the Editing 1 page from `min` to `max`, at `position`. A click
/// beside its thumb moves it by `step`.
unsafe fn editing_slider(
    hwnd: HWND,
    id: u16,
    (x, y): (i32, i32),
    (min, max): (u32, u32),
    step: u32,
    position: u32,
) -> HWND {
    unsafe {
        let slider = create_child(
            hwnd,
            windows::core::w!("msctls_trackbar32"),
            None,
            WS_CHILD | WS_TABSTOP | WS_GROUP | WINDOW_STYLE(TBS_BOTH | TBS_NOTICKS),
            x,
            y,
            86,
            22,
            id,
        );
        for (msg, wparam, lparam) in [
            (crate::TBM_SETRANGE, 1, min | (max << 16)),
            (TBM_SETPAGESIZE, 0, step),
            (crate::TBM_SETPOS, 1, position),
        ] {
            SendMessageW(
                slider,
                msg,
                Some(WPARAM(wparam)),
                Some(LPARAM(lparam as isize)),
            );
        }
        slider
    }
}

/// The "Caret Settings": a drop-down of [`CARET_CHOICES`], and the blink
/// rate, a slider from "F" to "S".
unsafe fn build_caret_frame(
    hwnd: HWND,
    editing: EditingConfig,
    font: HFONT,
    x: i32,
    y: i32,
) -> Vec<HWND> {
    const FRAME_H: i32 = 76;
    const WIDTH_Y: i32 = 24;
    const BLINK_Y: i32 = 50;
    unsafe {
        let text = |text: &str, style: u32, left: i32, top: i32, width: i32| {
            create_child(
                hwnd,
                windows::core::w!("STATIC"),
                Some(text),
                WS_CHILD | WINDOW_STYLE(style),
                x + left,
                y + top,
                width,
                16,
                0,
            )
        };
        let mut page = editing_frame(hwnd, CARET_FRAME_TITLE, font, x, y, FRAME_H).to_vec();
        page.push(text(CARET_WIDTH_LABEL, SS_RIGHT, 28, WIDTH_Y, 56));
        // Its height is that of the dropped list, as the auto-updater's.
        let combo = create_child(
            hwnd,
            windows::core::w!("COMBOBOX"),
            None,
            WS_CHILD | WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST as u32),
            x + 93,
            y + WIDTH_Y - 4,
            82,
            160,
            IDC_PREFS_CARET_WIDTH,
        );
        for (label, _) in CARET_CHOICES {
            add_combo_string(combo, label);
        }
        SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(editing.caret_row())), None);
        page.push(combo);
        page.push(text(CARET_BLINK_LABEL, SS_RIGHT, 4, BLINK_Y, 80));
        page.push(text(CARET_BLINK_FAST_LABEL, SS_RIGHT, 86, BLINK_Y, 18));
        page.push(editing_slider(
            hwnd,
            IDC_PREFS_CARET_BLINK,
            (x + 105, y + BLINK_Y - 3),
            (FASTEST_CARET_BLINK_MS, SLOWEST_CARET_BLINK_MS),
            CARET_BLINK_PAGE_MS,
            editing.caret_blink_slider(),
        ));
        page.push(text(CARET_BLINK_SLOW_LABEL, 0, 194, BLINK_Y, 18));
        page
    }
}

/// The "Current Line Indicator": a radio button for each of
/// [`CURRENT_LINE_CHOICES`] and the frame's width, a slider with its label
/// and value.
unsafe fn build_current_line_frame(
    hwnd: HWND,
    editing: EditingConfig,
    font: HFONT,
    panel_x: i32,
    panel_y: i32,
) -> Vec<HWND> {
    const FRAME_H: i32 = 120;
    const WIDTH_Y: i32 = 92;
    unsafe {
        let title = CURRENT_LINE_FRAME_TITLE;
        let mut page = editing_frame(hwnd, title, font, panel_x, panel_y, FRAME_H).to_vec();
        page.extend(editing_radios(
            hwnd,
            CURRENT_LINE_CHOICES.map(|(label, _)| label),
            IDC_PREFS_CURRENT_LINE_FIRST,
            editing.current_line_row(),
            (panel_x, panel_y),
        ));
        // `WS_GROUP` ends the radio buttons' group before the label: as a
        // member of it, the label would keep the arrow keys from wrapping.
        page.push(create_child(
            hwnd,
            windows::core::w!("STATIC"),
            None,
            WS_CHILD | WS_GROUP | WINDOW_STYLE(SS_RIGHT),
            panel_x + 28,
            panel_y + WIDTH_Y,
            56,
            16,
            IDC_PREFS_FRAME_WIDTH_LABEL,
        ));
        page.push(editing_slider(
            hwnd,
            IDC_PREFS_FRAME_WIDTH,
            (panel_x + 86, panel_y + WIDTH_Y - 3),
            (MIN_CURRENT_LINE_FRAME_WIDTH, MAX_CURRENT_LINE_FRAME_WIDTH),
            1,
            editing.frame_width,
        ));
        page.push(create_child(
            hwnd,
            windows::core::w!("STATIC"),
            None,
            WS_CHILD,
            panel_x + 176,
            panel_y + WIDTH_Y,
            18,
            16,
            IDC_PREFS_FRAME_WIDTH_VALUE,
        ));
        page
    }
}

/// `TBM_SETPAGESIZE`: how far a click beside a trackbar's thumb moves it.
const TBM_SETPAGESIZE: u32 = 0x0400 + 21;

/// Where each frame of the Highlighting page sits in the panel, its width
/// and its height: Notepad++'s page, pixel for pixel. "Matching" is in
/// "Smart Highlighting".
const HIGHLIGHTING_FRAMES: [(HighlightingFrame, i32, i32, i32, i32); 4] = [
    (HighlightingFrame::StyleAll, 0, 0, 233, 66),
    (HighlightingFrame::Tags, 0, 83, 233, 88),
    (HighlightingFrame::Smart, 247, 0, 257, 171),
    (HighlightingFrame::Matching, 258, 71, 236, 88),
];

/// The Highlighting page: its frames, each caption centred on the frame's
/// top line, and in them the checkboxes of [`HIGHLIGHTING_CHECKS`]. Created
/// hidden; returns its controls for [`PrefsState::pages`]. The checkboxes
/// are found again by their ids.
unsafe fn build_highlighting_page(
    hwnd: HWND,
    config: HighlightingConfig,
    font: HFONT,
    panel_x: i32,
    panel_y: i32,
) -> Vec<HWND> {
    const CAPTION_H: i32 = 18;
    const CHECK_X: i32 = 8;
    const CHECK_Y: i32 = 12;
    const CHECK_H: i32 = 22;
    const ROW_H: i32 = 25;
    unsafe {
        let mut page = Vec::new();
        let mut first = 0;
        for (frame, x, y, w, h) in HIGHLIGHTING_FRAMES {
            let (x, y) = (panel_x + x, panel_y + y);
            page.push(create_child(
                hwnd,
                windows::core::w!("STATIC"),
                None,
                WS_CHILD | WINDOW_STYLE(SS_ETCHEDFRAME),
                x,
                y,
                w,
                h,
                0,
            ));
            // As wide as its text, so the line shows on both sides of it.
            let caption = format!(" {} ", frame.title());
            let caption_w = text_metrics(hwnd, font, &caption).0 + 2;
            page.push(create_child(
                hwnd,
                windows::core::w!("STATIC"),
                Some(&caption),
                WS_CHILD | WINDOW_STYLE(SS_CENTER | SS_CENTERIMAGE),
                x + (w - caption_w) / 2,
                y - CAPTION_H / 2,
                caption_w,
                CAPTION_H,
                0,
            ));
            let rows = HIGHLIGHTING_CHECKS[first..]
                .iter()
                .take_while(|check| check.frame == frame);
            let mut next = first;
            for check in rows {
                page.push(create_child(
                    hwnd,
                    windows::core::w!("BUTTON"),
                    Some(check.label),
                    WS_CHILD | WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
                    x + CHECK_X,
                    y + CHECK_Y + ROW_H * (next - first) as i32,
                    w - 2 * CHECK_X,
                    CHECK_H,
                    IDC_PREFS_HIGHLIGHTING_FIRST + next as u16,
                ));
                next += 1;
            }
            first = next;
        }
        for &control in &page {
            set_font(control, font);
        }
        if let Some(checks) = highlighting_checks(hwnd) {
            for (check, on) in checks.into_iter().zip(config.checks()) {
                set_checked(check, on);
            }
        }
        enable_highlighting_checks(hwnd);
        page
    }
}

/// The Margins/Border/Edge page: the "Fold Margin Style" and, right of it,
/// the vertical edge's frame. Created hidden, like every page.
unsafe fn build_margins_page(
    hwnd: HWND,
    margins: MarginsConfig,
    edge: &EdgeConfig,
    font: HFONT,
    x: i32,
    y: i32,
) -> Vec<HWND> {
    const FRAME_H: i32 = 149;
    unsafe {
        let mut page = editing_frame(hwnd, FOLD_MARGIN_FRAME_TITLE, font, x, y, FRAME_H).to_vec();
        page.extend(editing_radios(
            hwnd,
            FOLD_MARGIN_CHOICES.map(|(label, _)| label),
            IDC_PREFS_FOLD_STYLE_FIRST,
            margins.fold_style_row(),
            (x, y),
        ));
        for &control in &page {
            set_font(control, font);
        }
        let beside = x + EDITING_FRAME_W + 12;
        page.extend(build_edge_frame(hwnd, edge, font, beside, y));
        page
    }
}

/// The vertical edge's part of that page, up to the dialog's right edge: a
/// frame captioned "Vertical Edge Settings" holding a "?" whose tooltip is
/// [`EDGE_HELP`], the column field, and the "Background mode" checkbox, in
/// that order down the frame. Created hidden; returns its controls for
/// [`PrefsState::pages`]. The field and the checkbox are found again by
/// their ids.
unsafe fn build_edge_frame(
    hwnd: HWND,
    edge: &EdgeConfig,
    font: HFONT,
    panel_x: i32,
    panel_y: i32,
) -> Vec<HWND> {
    unsafe {
        const CAPTION_TEXT_H: i32 = 18;
        const HELP_SIZE: i32 = 18;
        const FIELD_Y: i32 = 50;
        const FIELD_X: i32 = 16;
        let frame_w = PREFS_CLIENT_W - 12 - panel_x;
        let caption = format!(" {EDGE_FRAME_TITLE} ");
        let (caption_w, line_h) = text_metrics(hwnd, font, &caption);
        // `EDGE_FIELD_LINES` lines of the dialog font, plus the edit's own
        // border and margins.
        let field_h = line_h * i32::try_from(EDGE_FIELD_LINES).unwrap_or(4) + 8;
        let check_y = FIELD_Y + field_h + 12;
        let frame_h = check_y + 22 + 12;
        let frame = create_child(
            hwnd,
            windows::core::w!("STATIC"),
            None,
            WS_CHILD | WINDOW_STYLE(SS_ETCHEDFRAME),
            panel_x,
            panel_y,
            frame_w,
            frame_h,
            0,
        );
        set_font(frame, font);
        // Centred on the frame's top line, as wide as its text, so the line
        // shows on both sides of it.
        let title_w = caption_w + 2;
        let title = create_child(
            hwnd,
            windows::core::w!("STATIC"),
            Some(&caption),
            WS_CHILD | WINDOW_STYLE(SS_CENTER | SS_CENTERIMAGE),
            panel_x + (frame_w - title_w) / 2,
            panel_y - CAPTION_TEXT_H / 2,
            title_w,
            CAPTION_TEXT_H,
            0,
        );
        set_font(title, font);
        // Centred below the caption. `SS_NOTIFY`, so the static takes the
        // mouse and its tooltip sees the pointer rest on it.
        let help = create_child(
            hwnd,
            windows::core::w!("STATIC"),
            Some("?"),
            WS_CHILD | WS_BORDER | WINDOW_STYLE(SS_NOTIFY | SS_CENTER | SS_CENTERIMAGE),
            panel_x + (frame_w - HELP_SIZE) / 2,
            panel_y + 22,
            HELP_SIZE,
            HELP_SIZE,
            IDC_PREFS_EDGE_HELP,
        );
        set_font(help, font);
        add_tooltip(hwnd, help, EDGE_HELP);
        let text = edge.columns_text();
        // Several lines, wrapping at the field's width. Enter starts a
        // line, which separates numbers as a space does. The text is the
        // window's own from creation, so no `EN_CHANGE` reaches the dialog
        // while `populate_controls` holds its state.
        let columns = create_child(
            hwnd,
            windows::core::w!("EDIT"),
            Some(&text),
            WS_CHILD
                | WS_BORDER
                | WS_TABSTOP
                // Ends the radio buttons' group before it.
                | WS_GROUP
                | WINDOW_STYLE(ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN),
            panel_x + FIELD_X,
            panel_y + FIELD_Y,
            frame_w - 2 * FIELD_X,
            field_h,
            IDC_PREFS_EDGE_COLUMNS,
        );
        set_font(columns, font);
        SendMessageW(
            columns,
            EM_SETLIMITTEXT,
            Some(WPARAM(MAX_EDGE_TEXT_CHARS)),
            None,
        );
        // A multiline edit asks the dialog for every key; this gives Tab
        // and Esc back, so they move on and close as everywhere else.
        let _ = SetWindowSubclass(
            columns,
            Some(edge_field_subclass_proc),
            EDGE_FIELD_SUBCLASS_ID,
            0,
        );
        // The line under the field while it has the focus: hidden until
        // `EN_SETFOCUS`, and painted in `EDGE_FIELD_FOCUS_RGB` by the
        // dialog's `WM_CTLCOLORSTATIC`. Not part of the page: the field's
        // focus alone decides whether it shows.
        create_child(
            hwnd,
            windows::core::w!("STATIC"),
            None,
            WS_CHILD,
            panel_x + FIELD_X,
            panel_y + FIELD_Y + field_h,
            frame_w - 2 * FIELD_X,
            2,
            IDC_PREFS_EDGE_UNDERLINE,
        );
        let background = create_child(
            hwnd,
            windows::core::w!("BUTTON"),
            Some(EDGE_BACKGROUND_MODE_LABEL),
            WS_CHILD | WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
            panel_x + FIELD_X,
            panel_y + check_y,
            240,
            22,
            IDC_PREFS_EDGE_BACKGROUND,
        );
        set_font(background, font);
        set_checked(background, edge.background_mode);
        let _ = EnableWindow(background, edge_background_mode_applies(&text));
        vec![frame, title, help, columns, background]
    }
}

/// `ES_MULTILINE`: an edit control with several lines.
const ES_MULTILINE: u32 = 0x0004;

/// `ES_AUTOVSCROLL`: a multiline edit scrolls up when the caret passes its
/// last line.
const ES_AUTOVSCROLL: u32 = 0x0040;

/// `ES_WANTRETURN`: Enter in a multiline edit in a dialog starts a line
/// rather than pressing the default button.
const ES_WANTRETURN: u32 = 0x1000;

/// The id of the edge field's subclass.
const EDGE_FIELD_SUBCLASS_ID: usize = 0x0ED6E;

/// The width of `text` and the height of a line, in pixels, in `font` on
/// `hwnd`'s screen.
unsafe fn text_metrics(hwnd: HWND, font: HFONT, text: &str) -> (i32, i32) {
    unsafe {
        let dc = GetDC(Some(hwnd));
        if dc.is_invalid() {
            return (i32::try_from(text.len()).unwrap_or(0) * 7, 16);
        }
        let old = SelectObject(dc, font.into());
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut size = SIZE::default();
        let _ = GetTextExtentPoint32W(dc, &wide, &raw mut size);
        let mut tm = TEXTMETRICW::default();
        let _ = GetTextMetricsW(dc, &raw mut tm);
        SelectObject(dc, old);
        ReleaseDC(Some(hwnd), dc);
        // An edit steps from line to line by the height and the external
        // leading together.
        (size.cx, (tm.tmHeight + tm.tmExternalLeading).max(1))
    }
}

/// The edge field's subclass: a multiline edit answers `WM_GETDLGCODE`
/// with `DLGC_WANTALLKEYS`, so the dialog would hand it Tab, which would
/// type a space, and Esc. For those two keys the answer drops the wish,
/// and the dialog moves the focus or closes as it does from any other
/// control. Removed as the field is destroyed.
unsafe extern "system" fn edge_field_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    unsafe {
        if msg == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(hwnd, Some(edge_field_subclass_proc), id);
            return DefSubclassProc(hwnd, msg, wparam, lparam);
        }
        let answer = DefSubclassProc(hwnd, msg, wparam, lparam);
        if msg == WM_GETDLGCODE && lparam.0 != 0 {
            // SAFETY: for `WM_GETDLGCODE` a non-null `lparam` is the `MSG`
            // the dialog manager is deciding about.
            let key = &*(lparam.0 as *const MSG);
            let navigation = key.message == WM_KEYDOWN
                && (key.wParam.0 == usize::from(VK_TAB.0)
                    || key.wParam.0 == usize::from(VK_ESCAPE.0));
            if navigation {
                return LRESULT(answer.0 & !((DLGC_WANTALLKEYS | DLGC_WANTTAB) as isize));
            }
        }
        answer
    }
}

/// Give `tool`, a child of the dialog `hwnd`, a tooltip showing `text`
/// when the pointer rests on it, wrapped to a readable width and shown
/// for as long as the pointer stays. The tooltip window is owned by the
/// dialog, which destroys it with itself.
unsafe fn add_tooltip(hwnd: HWND, tool: HWND, text: &str) {
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let Ok(tip) = CreateWindowExW(
            WS_EX_TOPMOST,
            TOOLTIPS_CLASSW,
            PCWSTR::null(),
            WS_POPUP | WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX),
            0,
            0,
            0,
            0,
            Some(hwnd),
            None,
            Some(instance.into()),
            None,
        ) else {
            tracing::warn!("Preferences: the \"?\" tooltip could not be created");
            return;
        };
        // The tooltip copies the text as the tool is added.
        let mut wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let info = TTTOOLINFOW {
            cbSize: u32::try_from(std::mem::size_of::<TTTOOLINFOW>()).unwrap_or(0),
            uFlags: TTF_IDISHWND | TTF_SUBCLASS,
            hwnd,
            uId: tool.0 as usize,
            lpszText: windows::core::PWSTR(wide.as_mut_ptr()),
            ..Default::default()
        };
        SendMessageW(
            tip,
            TTM_ADDTOOLW,
            None,
            Some(LPARAM(std::ptr::from_ref(&info) as isize)),
        );
        SendMessageW(tip, TTM_SETMAXTIPWIDTH, None, Some(LPARAM(320)));
        // Shown until the pointer leaves, rather than for the five
        // seconds a tooltip lasts by default: the text takes longer to read.
        SendMessageW(
            tip,
            TTM_SETDELAYTIME,
            Some(WPARAM(TTDT_AUTOPOP as usize)),
            Some(LPARAM(i32::from(i16::MAX) as isize)),
        );
    }
}

#[allow(clippy::too_many_arguments)] // Win32 `CreateWindowExW`
                                     // takes 9 positional args; a helper
                                     // wrapper below the natural API
                                     // shape isn't worth the extra
                                     // ceremony for an internal helper.
unsafe fn create_child(
    parent: HWND,
    class: PCWSTR,
    text: Option<&str>,
    style: WINDOW_STYLE,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    id: u16,
) -> HWND {
    unsafe {
        // Keep the HSTRING alive until CreateWindowExW returns —
        // the PCWSTR is a bare pointer into its buffer.
        let text_hstring = text.map(HSTRING::from);
        let text_pcwstr = text_hstring
            .as_ref()
            .map_or(PCWSTR::null(), |hs| PCWSTR(hs.as_ptr()));
        let instance = GetModuleHandleW(None).unwrap_or_default();
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            text_pcwstr,
            style,
            x,
            y,
            w,
            h,
            Some(parent),
            Some(HMENU(id as isize as *mut _)),
            Some(instance.into()),
            None,
        )
        .unwrap_or(HWND(std::ptr::null_mut()))
    }
}

unsafe fn set_font(control: HWND, font: HFONT) {
    unsafe {
        SendMessageW(
            control,
            WM_SETFONT,
            Some(WPARAM(font.0 as usize)),
            Some(LPARAM(1)),
        );
    }
}

unsafe fn set_checked(button: HWND, checked: bool) {
    unsafe {
        let wparam = WPARAM(usize::from(checked));
        SendMessageW(button, BM_SETCHECK, Some(wparam), None);
    }
}

unsafe fn set_edit_text(edit: HWND, text: &str) {
    unsafe {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        SendMessageW(edit, WM_SETTEXT, None, Some(LPARAM(wide.as_ptr() as isize)));
    }
}

unsafe fn add_combo_string(combo: HWND, text: &str) {
    unsafe {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        SendMessageW(
            combo,
            CB_ADDSTRING,
            None,
            Some(LPARAM(wide.as_ptr() as isize)),
        );
    }
}

unsafe fn add_listbox_string(listbox: HWND, text: &str) {
    unsafe {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        SendMessageW(
            listbox,
            LB_ADDSTRING,
            None,
            Some(LPARAM(wide.as_ptr() as isize)),
        );
    }
}
