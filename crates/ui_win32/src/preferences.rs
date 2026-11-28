//! Settings → Preferences… dialog.
//!
//! N++-style modal Preferences window built on the standard
//! `#32770` dialog class via [`crate::dlgtemplate`]. Layout matches
//! N++'s Preferences box: left-side category listbox + right-side
//! per-category panel + bottom Close button.
//!
//! Four categories today: **Recent Files History**; **Security**,
//! which Notepad++ does not have — it holds the switch for the check
//! on plugin panels' startup commands (`codepp_core::dock::CommandSeal`);
//! **MISC.**, which holds the "Auto-updater" drop-down
//! (DESIGN.md §11.5); and **Dark Mode**, which holds the "Appearance"
//! drop-down: light, dark, or the system's (DESIGN.md §7.4, the
//! dark-mode entry). Every other N++ Preferences pane (General,
//! Toolbar, Tab Bar, Editing 1/2, Margins/Border/Edge, New
//! Document, Default Directory, File Association, Language,
//! Indentation, Highlighting, Print, Searching, Backup,
//! Auto-Completion, Multi-Instance & Date, Delimiter, Performance,
//! Cloud & Link, Search Engine, and the rest of MISC.) is a future
//! commit — each adds a listbox row, a page of controls, and an entry
//! in [`PrefsState::pages`], which the listbox selection switches
//! between.
//!
//! **Return value.** [`show_preferences_dialog`] returns
//! `Some(Preferences)` when the user closed via the Close button
//! or Esc *after* changing something (or even without changing;
//! we always emit the read-back), and `None` if the dialog
//! couldn't be created (window-class register failure, alloc
//! failure). The Shell's `set_preferences` handles the persist
//! + side-effects; this module never touches disk directly.

use std::ffi::c_void;

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetStockObject, GetSysColor, SetBkColor, COLOR_3DFACE, DEFAULT_GUI_FONT, HDC, HFONT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, EndDialog, GetWindowLongPtrW, GetWindowTextW, SendMessageW, SetWindowLongPtrW,
    ShowWindow, BM_GETCHECK, BM_SETCHECK, BN_CLICKED, BS_AUTOCHECKBOX, BS_AUTORADIOBUTTON,
    BS_DEFPUSHBUTTON, CBS_DROPDOWNLIST, CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, GWLP_USERDATA,
    HMENU, IDCANCEL, LBN_SELCHANGE, LBS_HASSTRINGS, LBS_NOTIFY, LB_ADDSTRING, LB_GETCURSEL,
    LB_SETCURSEL, SW_HIDE, SW_SHOW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND, WM_CTLCOLORBTN,
    WM_CTLCOLORSTATIC, WM_INITDIALOG, WM_NCDESTROY, WM_SETFONT, WM_SETTEXT, WS_BORDER, WS_CHILD,
    WS_EX_CONTROLPARENT, WS_GROUP, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

use codepp_core::preferences::{
    Preferences, RecentFileDisplayMode, APPEARANCE_CHOICES, APPEARANCE_HELP, AUTO_UPDATER_CHOICES,
    AUTO_UPDATER_HELP, AUTO_UPDATER_UNAVAILABLE, CUSTOM_MAX_LENGTH_LIMIT, MAX_ENTRIES_LIMIT,
};

use crate::{dialog_face_brush, dlgtemplate, SS_CENTERIMAGE, SS_ETCHEDFRAME};

/// Client-area size of the Preferences dialog, in pixels. Matches
/// N++'s Preferences proportions — left listbox, right per-category
/// panel, bottom Close.
const PREFS_CLIENT_W: i32 = 720;
const PREFS_CLIENT_H: i32 = 440;

/// Control ids. Kept in the 900..=999 block so they never
/// collide with the main window's menu ids or the other modal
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

/// The category list's rows, in order. A row's index is its page's
/// index in [`PrefsState::pages`].
const CATEGORIES: [&str; 4] = ["Recent Files History", "Security", "MISC.", "Dark Mode"];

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
    /// Snapshot the caller handed us; the "as it was when we
    /// opened" baseline. Mutated in place by control callbacks
    /// so the read-back on Close is trivially "just return
    /// prefs".
    prefs: Preferences,
    /// The window the dialog is centred on, read by
    /// `populate_controls` during `WM_INITDIALOG`.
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
    /// Every control of each category's page, indexed like
    /// [`CATEGORIES`]. Only the selected page's are shown; the dialog
    /// manager skips hidden controls when tabbing, so the others are
    /// out of the way entirely.
    pages: [Vec<HWND>; 4],
}

/// Show the Preferences dialog modally. On close returns the
/// updated [`Preferences`] snapshot; the caller (`Shell`) is
/// responsible for persistence and any side-effect actions
/// (e.g. clearing the recent-files list when the feature was
/// disabled).
///
/// Returns `None` when the dialog could not be created
/// (`DialogBoxIndirectParamW` failure, allocation failure). Every
/// other close path — Close button, Esc, or System Menu → Close —
/// returns `Some(prefs)` with whatever values the controls held at
/// close time.
pub fn show_preferences_dialog(
    main_hwnd: HWND,
    current: Preferences,
    can_self_update: bool,
) -> Option<Preferences> {
    unsafe {
        let instance = GetModuleHandleW(None).ok()?;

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
            pages: [Vec::new(), Vec::new(), Vec::new(), Vec::new()],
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

        let _ = dlgtemplate::run_modal(
            instance,
            &template,
            main_hwnd,
            Some(prefs_dlg_proc),
            state_ptr as isize,
        );

        // Read back the mutated Prefs before dropping the Box.
        let result = state_ptr.as_ref().map(|state_ref| state_ref.prefs.clone());
        // Reclaim + drop the state box. Ownership was never handed
        // off — GWLP_USERDATA is a bare pointer.
        drop(Box::from_raw(state_ptr));
        result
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
                // `DialogBoxIndirectParamW` param straight through
                // as `lparam`; park it in GWLP_USERDATA for every
                // subsequent callback.
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, lparam.0);
                if lparam.0 == 0 {
                    let _ = EndDialog(hwnd, IDCANCEL.0 as isize);
                    return 1;
                }
                // Populate the child controls, cache their HWNDs,
                // and prime their values from the current
                // Preferences snapshot.
                populate_controls(hwnd);
                // Focus goes to the category listbox so the initial
                // Tab order feels natural (Tab -> panel controls,
                // Shift-Tab -> Close). Focusing Close would look
                // strange for a dialog the user just opened.
                if let Some(state_ptr) = state_from(hwnd) {
                    let _ = SetFocus(Some((*state_ptr).hwnd_category));
                }
                // FALSE: focus was assigned above.
                0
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
                dialog_face_brush().0 as isize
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
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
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
                sync_state_from_controls(hwnd);
                // `EndDialog` unwinds the dialog manager's modal
                // loop and hands activation back to the owner. The
                // pre-migration `close_prefs` had to do the
                // `SetForegroundWindow(owner)` half by hand,
                // because destroying an owned popup that holds the
                // foreground could leave the app behind another
                // window.
                let _ = EndDialog(hwnd, IDCANCEL.0 as isize);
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
        // Open on the first row, whose page is the one created visible
        // below.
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
        state.pages[0] = vec![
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
        state.pages[1] = vec![group_security, group_security_title, verify, verify_help];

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
        state.pages[2] = vec![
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
        state.pages[3] = vec![
            group_dark,
            group_dark_title,
            lbl_appearance,
            appearance,
            appearance_help,
        ];

        // 4. Bottom-centred Close button.
        const CLOSE_W: i32 = 96;
        const CLOSE_H: i32 = 28;
        let close = create_child(
            hwnd,
            windows::core::w!("BUTTON"),
            Some("Close"),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
            (PAD + LIST_W + PAD + 420 - CLOSE_W) / 2 + PAD + LIST_W / 2,
            PANEL_Y + GROUP_TOP_H + 12 + DISPLAY_H + 20,
            CLOSE_W,
            CLOSE_H,
            IDC_PREFS_CLOSE,
        );
        state.hwnd_close = close;
        set_font(close, font);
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
