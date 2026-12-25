//! Settings → Preferences… dialog for the GTK backend.
//!
//! Mirrors the Win32 `preferences` module, layout included: a category
//! list on the left and the selected category's page on the right. Six
//! categories today, in the Win32 list's order and with its names —
//! **Editing 1** ([`codepp_core::preferences::EditingConfig`]), the
//! "Current Line Indicator", the "Caret Settings", the "Line Wrap" and nine
//! checkboxes;
//! **Margins/Border/Edge**, the "Fold Margin Style"
//! ([`codepp_core::preferences::MarginsConfig`]) and the "Vertical Edge
//! Settings" ([`codepp_core::preferences::EdgeConfig`]): the columns the
//! editor marks, and "Background mode"; **Recent Files History**
//! ([`codepp_core::preferences::RecentFilesHistoryConfig`]),
//! **Highlighting** ([`codepp_core::preferences::HighlightingConfig`]), laid
//! out as Notepad++'s page is,
//! **Security** ([`codepp_core::preferences::SecurityConfig`]), the guard
//! on plugin panels' startup commands, and **MISC.**
//! ([`codepp_core::preferences::MiscConfig`]), the "Auto-updater"
//! drop-down, greyed while `Shell::can_self_update` is false, which on
//! this platform it stays, since a package manager updates Code++ here
//! (DESIGN.md §11). The pages sit in a `GtkStack`,
//! and the list is a `GtkListBox` in a bordered scrolled window, like the
//! Win32 list box, with a row made from each of the stack's pages, so a
//! page cannot lack a row or a row a page. The dialog opens with keyboard
//! focus in the list, as the Win32 one does, so the arrow keys pick a
//! category straight away. (`GtkStackSidebar` would bind a list to the
//! stack by itself, but themes style it as a sidebar with an edge of its
//! own, which doubles the border.)
//!
//! A page the stack is not showing keeps its controls, so Close reads
//! every page back, not only the one on screen, and writes the result
//! through [`codepp_shell::Shell`]'s `set_preferences`, which clamps and
//! persists it. The File menu's Recent Files region picks up the change
//! the next time it opens, and the guard is consulted at the next start.
//!
//! Control labels and frame captions match the Win32 pages exactly,
//! including the negative-sense "Don't check at launch time" checkbox.

use std::cell::RefCell;

use codepp_core::preferences::{
    edge_background_mode_applies, filter_edge_text, EdgeConfig, EditingConfig, HighlightingConfig,
    HighlightingFrame, MarginsConfig, Platform, Preferences, RecentFileDisplayMode,
    RecentFilesHistoryConfig, AUTO_UPDATER_CHOICES, AUTO_UPDATER_HELP, AUTO_UPDATER_UNAVAILABLE,
    CARET_BLINK_FAST_LABEL, CARET_BLINK_LABEL, CARET_BLINK_PAGE_MS, CARET_BLINK_SLOW_LABEL,
    CARET_CHOICES, CARET_FRAME_TITLE, CARET_WIDTH_LABEL, CURRENT_LINE_CHOICES,
    CURRENT_LINE_FRAME_TITLE, CURRENT_LINE_WIDTH_LABEL, CUSTOM_MAX_LENGTH_LIMIT,
    EDGE_BACKGROUND_MODE_LABEL, EDGE_CATEGORY, EDGE_FIELD_FOCUS_RGB, EDGE_FIELD_LINES,
    EDGE_FRAME_TITLE, EDGE_HELP, EDITING_CATEGORY, EDITING_CHECKS, EDITING_CHECK_COUNT,
    FASTEST_CARET_BLINK_MS, FOLD_MARGIN_CHOICES, FOLD_MARGIN_FRAME_TITLE, HIGHLIGHTING_CATEGORY,
    HIGHLIGHTING_CHECKS, HIGHLIGHTING_CHECK_COUNT, LINE_WRAP_CHOICES, LINE_WRAP_FRAME_TITLE,
    MAX_CURRENT_LINE_FRAME_WIDTH, MAX_EDGE_TEXT_CHARS, MAX_ENTRIES_LIMIT,
    MIN_CURRENT_LINE_FRAME_WIDTH, SLOWEST_CARET_BLINK_MS,
};
use gtk::prelude::*;

use crate::state::with_state;

/// The dialog's initial size, in pixels: the Win32 dialog's client area,
/// so the list and the pages keep its proportions. GTK makes it larger
/// if a theme's fonts need more room.
const DIALOG_W: i32 = 756;
const DIALOG_H: i32 = 440;

/// Width of the category list, the Win32 list box's.
const LIST_W: i32 = 180;

/// The Win32 dialog's padding, used here as the margin around the body,
/// the gap between the list and the page, and the gap between a page's
/// frames.
const PAD: i32 = 12;

/// The Security page's checkbox: what the switch does, in the Win32
/// pane's words.
const VERIFY_PANEL_COMMANDS_LABEL: &str = "Run only signed plugin panel commands at startup";

/// What the checkbox means, below it — the Win32 pane's text, with how
/// this platform keeps the key in place of DPAPI (see
/// `codepp_platform::panel_key`).
const VERIFY_PANEL_COMMANDS_HELP: &str = "\
Code++ reopens a plugin's panel at startup the way Notepad++ does: \
by running the plugin's own command for it. It signs each command it \
records from the panel's own plugin, with a key kept in your Code++ \
settings folder that no other account can read.\n\n\
With this on, Code++ neither runs a command it did not sign nor loads \
its plugin at startup. That covers a command from an edited or copied \
session file, and one set by a plugin that is not the panel's own. \
The panel keeps its place until you open it from its plugin's menu.\n\n\
With this off, every saved command runs, as in Notepad++.";

/// The Recent Files History page's controls.
struct HistoryControls {
    /// "Don't check at launch time". Negative sense: checked means the
    /// feature is off.
    dont_check: gtk::CheckButton,
    max_entries: gtk::SpinButton,
    in_submenu: gtk::CheckButton,
    only_name: gtk::RadioButton,
    custom: gtk::RadioButton,
    custom_length: gtk::SpinButton,
}

/// The Editing 1 page's controls.
#[derive(Clone)]
struct EditingControls {
    /// The "Current Line Indicator" radio buttons, in
    /// [`CURRENT_LINE_CHOICES`]' order.
    current_line: [gtk::RadioButton; CURRENT_LINE_CHOICES.len()],
    /// The frame's width.
    frame_width: gtk::Scale,
    /// The caret, in [`CARET_CHOICES`]' order.
    caret: gtk::ComboBoxText,
    /// The caret's blink rate.
    caret_blink: gtk::Scale,
    /// The "Line Wrap" radio buttons, in [`LINE_WRAP_CHOICES`]' order.
    line_wrap: [gtk::RadioButton; LINE_WRAP_CHOICES.len()],
    /// The checkboxes, in [`EDITING_CHECKS`]' order.
    checks: [gtk::CheckButton; EDITING_CHECK_COUNT],
}

/// The Margins/Border/Edge page's controls.
struct EdgeControls {
    /// The "Fold Margin Style" radio buttons, in [`FOLD_MARGIN_CHOICES`]'
    /// order.
    fold_style: [gtk::RadioButton; FOLD_MARGIN_CHOICES.len()],
    /// The column field, [`EDGE_FIELD_LINES`] lines tall, which takes
    /// digits, spaces and line breaks only.
    columns: gtk::TextView,
    /// "Background mode", sensitive only while the field names exactly
    /// one column.
    background: gtk::CheckButton,
}

/// The Highlighting page's checkboxes, in [`HIGHLIGHTING_CHECKS`]' order.
type HighlightingChecks = [gtk::CheckButton; HIGHLIGHTING_CHECK_COUNT];

/// Every control [`read_back`] reads, from every page. Held so
/// [`build_content`] can build the pages while [`read_back`] later reads
/// them, keeping [`show`] short.
struct Controls {
    editing: EditingControls,
    /// The Margins/Border/Edge page's controls.
    edge: EdgeControls,
    history: HistoryControls,
    highlighting: HighlightingChecks,
    /// The Security page's checkbox.
    verify: gtk::CheckButton,
    /// The MISC. page's "Auto-updater" drop-down, one row for each of
    /// [`AUTO_UPDATER_CHOICES`].
    auto_updater: gtk::ComboBoxText,
}

/// What [`build_content`] builds.
struct Body {
    /// The category list beside the page stack: the dialog's content.
    root: gtk::Box,
    /// The category list, whose selected row has keyboard focus when the
    /// dialog opens.
    list: gtk::ListBox,
    /// Every page's controls, for [`read_back`].
    controls: Controls,
}

/// The dialog while it is open.
struct Open {
    dialog: gtk::Dialog,
    controls: Controls,
    /// The settings it was opened on.
    current: Preferences,
}

thread_local! {
    static OPEN: RefCell<Option<Open>> = const { RefCell::new(None) };
}

/// Open the Preferences dialog on the current settings, or bring the open
/// one to the front. It is not modal: as Notepad++'s, it stays open beside
/// the editor, where a change can be tried.
pub(crate) fn show(window: &gtk::Window) {
    let open = OPEN.with(|open| open.borrow().as_ref().map(|open| open.dialog.clone()));
    if let Some(open) = open {
        open.present();
        return;
    }
    let Some((current, can_self_update)) =
        with_state(|st| (st.shell.preferences.clone(), st.shell.can_self_update()))
    else {
        return;
    };
    let (dialog, controls) = build_dialog(window, &current, can_self_update);
    dialog.connect_response(|_, _| {
        crate::at_callback_boundary("preferences:response", (), close);
    });
    // Esc and the window's own close. `Stop`: `close` destroys the dialog,
    // or keeps it.
    dialog.connect_delete_event(|_, _| {
        crate::at_callback_boundary(
            "preferences:delete_event",
            gtk::glib::Propagation::Stop,
            || {
                close();
                gtk::glib::Propagation::Stop
            },
        )
    });
    let open = Open {
        dialog,
        controls,
        current,
    };
    OPEN.with(|slot| *slot.borrow_mut() = Some(open));
}

/// Close the dialog, if it is open, and store what it shows. It stays open
/// if that cannot be done now, so that nothing is lost. A quit calls this
/// too, since it can come with the dialog open.
pub(crate) fn close() {
    let Some(open) = OPEN.with(|open| open.borrow_mut().take()) else {
        return;
    };
    let updated = read_back(&open.controls, &open.current);
    // Written only on an actual change (the next Recent-Files-menu open
    // reflects it, and the next start's restore reads the guard).
    // `set_preferences` clamps and writes through to the config file.
    let stored = with_state(|st| {
        let (shell, mut ui) = st.split();
        if updated != open.current {
            shell.set_preferences(&mut ui, updated);
        }
        // The Editing 1 page's preview ends.
        shell.apply_editor_preferences(&mut ui);
    });
    if stored.is_none() {
        OPEN.with(|slot| *slot.borrow_mut() = Some(open));
        return;
    }
    let dialog = open.dialog;
    // SAFETY: built by `build_dialog` and held by `OPEN` alone, which no
    // longer has it.
    unsafe {
        dialog.destroy();
    }
    crate::menu::refresh_highlights();
}

/// Build the dialog over `window`, seeded from `current`, and show it with
/// keyboard focus on the category list's selected row. Returns the dialog
/// and the [`Controls`] [`read_back`] reads.
fn build_dialog(
    window: &gtk::Window,
    current: &Preferences,
    can_self_update: bool,
) -> (gtk::Dialog, Controls) {
    let dialog = gtk::Dialog::with_buttons(
        Some("Preferences"),
        Some(window),
        gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[("_Close", gtk::ResponseType::Close)],
    );
    dialog.set_default_size(DIALOG_W, DIALOG_H);
    let content = dialog.content_area();
    content.set_margin_top(PAD);
    content.set_margin_bottom(PAD);
    content.set_margin_start(PAD);
    content.set_margin_end(PAD);
    let body = build_content(current, can_self_update);
    content.pack_start(&body.root, true, true, 0);

    dialog.show_all();
    // The Win32 dialog sets focus on its list when it opens. GTK would
    // pick the first focusable widget, which is the list only while
    // nothing focusable is packed ahead of it, so set it here too.
    if let Some(row) = body.list.selected_row() {
        row.grab_focus();
    }
    (dialog, body.controls)
}

/// Build the dialog's content, seeded from `current`: the category list
/// beside a stack holding one page per category. `can_self_update` is
/// `Shell::can_self_update`: while it is false the "Auto-updater"
/// drop-down is greyed.
fn build_content(current: &Preferences, can_self_update: bool) -> Body {
    let (editing_page, editing) = editing_page(current.editing);
    let (edge_page, edge) = edge_page(current.margins, &current.edge);
    let (recent_files, history) = recent_files_page(&current.recent_files_history);
    let (highlighting_page, highlighting) = highlighting_page(current.highlighting);
    let (security, verify) = security_page(current.security.verify_panel_commands);
    let (misc, auto_updater) = misc_page(current.misc.auto_updater_row(), can_self_update);

    // Titled and ordered as the Win32 list's rows: `category_list` makes
    // its rows from these. Each page is shown before it is added, because
    // a stack never shows a hidden child. A page's name in the stack is its
    // title, since nothing looks a page up by name.
    let stack = gtk::Stack::new();
    for (page, title) in [
        (&editing_page, EDITING_CATEGORY),
        (&edge_page, EDGE_CATEGORY),
        (&recent_files, "Recent Files History"),
        (&highlighting_page, HIGHLIGHTING_CATEGORY),
        (&security, "Security"),
        (&misc, "MISC."),
    ] {
        page.show_all();
        stack.add_titled(page, title, title);
    }

    let (scroll, list) = category_list(&stack);
    let root = gtk::Box::new(gtk::Orientation::Horizontal, PAD);
    root.pack_start(&scroll, false, false, 0);
    root.pack_start(&stack, true, true, 0);
    Body {
        root,
        list,
        controls: Controls {
            editing,
            edge,
            history,
            highlighting,
            verify,
            auto_updater,
        },
    }
}

/// The category list: a row for each of `stack`'s pages, in order and
/// showing the page's title, and picking a row shows its page. Opens on
/// the first row, as the Win32 list does. Returns the list in its
/// bordered scrolled window, and the list itself.
fn category_list(stack: &gtk::Stack) -> (gtk::ScrolledWindow, gtk::ListBox) {
    let list = gtk::ListBox::new();
    // Browse: a row is always selected, and the arrow keys move the
    // selection, as in the Win32 list box.
    list.set_selection_mode(gtk::SelectionMode::Browse);
    for page in stack.children() {
        let label = gtk::Label::new(stack.child_title(&page).as_deref());
        label.set_xalign(0.0);
        label.set_margin_top(4);
        label.set_margin_bottom(4);
        label.set_margin_start(6);
        label.set_margin_end(6);
        list.add(&label);
    }
    let pages = stack.clone();
    list.connect_row_selected(move |_, row| {
        crate::at_callback_boundary("preferences:category:selected", (), || {
            // The rows were made in page order, and a stack keeps its
            // pages in the order they were added, so a row's index is its
            // page's.
            let page = row
                .and_then(|r| usize::try_from(r.index()).ok())
                .and_then(|i| pages.children().get(i).cloned());
            if let Some(page) = page {
                pages.set_visible_child(&page);
            }
        });
    });
    list.select_row(list.row_at_index(0).as_ref());

    // The scrolled window draws the border; the viewport draws none of its
    // own, whatever the theme's default.
    let viewport = gtk::Viewport::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    viewport.set_shadow_type(gtk::ShadowType::None);
    viewport.add(&list);
    let scroll = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_shadow_type(gtk::ShadowType::In);
    scroll.set_size_request(LIST_W, -1);
    scroll.add(&viewport);
    (scroll, list)
}

/// A slider over the whole numbers from `min` to `max`, at `value`, which the
/// arrow keys move by one and Page Up and Down by `page`.
fn whole_number_scale(min: u32, max: u32, page: u32, value: u32) -> gtk::Scale {
    let (min, max) = (f64::from(min), f64::from(max));
    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, min, max, 1.0);
    scale.set_increments(1.0, f64::from(page));
    // Whole numbers only, said last: `set_draw_value(false)` switches the
    // rounding of a drag off again.
    scale.set_draw_value(false);
    scale.set_round_digits(0);
    scale.set_size_request(100, -1);
    scale.set_value(f64::from(value));
    scale
}

/// The "Caret Settings" frame of the Editing 1 page: a drop-down of
/// [`CARET_CHOICES`], and the blink rate, a slider from "F" to "S". Returns
/// the frame, the drop-down and the slider.
fn caret_frame(config: EditingConfig) -> (gtk::Frame, gtk::ComboBoxText, gtk::Scale) {
    let caret = gtk::ComboBoxText::new();
    for (label, _) in CARET_CHOICES {
        caret.append_text(label);
    }
    caret.set_active(u32::try_from(config.caret_row()).ok());
    let blink = whole_number_scale(
        FASTEST_CARET_BLINK_MS,
        SLOWEST_CARET_BLINK_MS,
        CARET_BLINK_PAGE_MS,
        config.caret_blink_slider(),
    );
    let ends = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let end = |text| gtk::Label::new(Some(text));
    ends.pack_start(&end(CARET_BLINK_FAST_LABEL), false, false, 0);
    ends.pack_start(&blink, false, false, 0);
    ends.pack_start(&end(CARET_BLINK_SLOW_LABEL), false, false, 0);

    let grid = gtk::Grid::new();
    grid.set_column_spacing(6);
    grid.set_row_spacing(6);
    for (row, text) in (0..).zip([CARET_WIDTH_LABEL, CARET_BLINK_LABEL]) {
        let label = gtk::Label::new(Some(text));
        label.set_xalign(1.0);
        grid.attach(&label, 0, row, 1, 1);
    }
    caret.set_halign(gtk::Align::Start);
    grid.attach(&caret, 1, 0, 1, 1);
    grid.attach(&ends, 1, 1, 1, 1);
    let section = section_box();
    section.pack_start(&grid, false, false, 0);
    (editing_frame(CARET_FRAME_TITLE, &section), caret, blink)
}

/// A frame of the Editing 1 page, `title` centred in its top line.
fn editing_frame(title: &str, section: &gtk::Box) -> gtk::Frame {
    let frame = framed(title, section);
    frame.set_label_align(0.5, 0.5);
    frame
}

/// A radio button for each of `labels`, added to `section`, the one in row
/// `chosen` on.
fn radio_buttons<const N: usize>(
    labels: [&str; N],
    chosen: usize,
    section: &gtk::Box,
) -> [gtk::RadioButton; N] {
    let mut first = None;
    let radios = labels.map(|label| {
        let radio = match &first {
            None => gtk::RadioButton::with_label(label),
            Some(first) => gtk::RadioButton::with_label_from_widget(first, label),
        };
        first.get_or_insert_with(|| radio.clone());
        section.pack_start(&radio, false, false, 0);
        radio
    });
    radios[chosen].set_active(true);
    radios
}

/// The Editing 1 page: a frame "Current Line Indicator", holding a radio
/// button for each of [`CURRENT_LINE_CHOICES`] and the frame's width, a
/// slider with its value beside it, sensitive only while the frame is chosen;
/// below it the "Caret Settings" ([`caret_frame`]), and below that the "Line
/// Wrap", a radio button for each of [`LINE_WRAP_CHOICES`]. Beside them are
/// the checkboxes of [`EDITING_CHECKS`], greyed where they have no effect on
/// Linux. Every change is given to the editor at once ([`preview_editing`]).
/// Returns the page and its controls.
fn editing_page(config: EditingConfig) -> (gtk::Box, EditingControls) {
    let section = section_box();
    let current_line = radio_buttons(
        CURRENT_LINE_CHOICES.map(|(label, _)| label),
        config.current_line_row(),
        &section,
    );

    let frame_width = whole_number_scale(
        MIN_CURRENT_LINE_FRAME_WIDTH,
        MAX_CURRENT_LINE_FRAME_WIDTH,
        1,
        config.frame_width,
    );
    let value = gtk::Label::new(Some(&config.frame_width.to_string()));
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    row.set_margin_start(24);
    row.pack_start(
        &gtk::Label::new(Some(CURRENT_LINE_WIDTH_LABEL)),
        false,
        false,
        0,
    );
    row.pack_start(&frame_width, false, false, 0);
    row.pack_start(&value, false, false, 0);
    row.set_sensitive(config.frame_width_applies());
    section.pack_start(&row, false, false, 0);

    let (caret_frame, caret, caret_blink) = caret_frame(config);
    let line_wrap_section = section_box();
    let line_wrap = radio_buttons(
        LINE_WRAP_CHOICES.map(|(label, _)| label),
        config.line_wrap_row(),
        &line_wrap_section,
    );
    let states = config.checks();
    let checks = std::array::from_fn(|i| {
        let spec = &EDITING_CHECKS[i];
        let check = gtk::CheckButton::with_label(spec.label);
        check.set_active(states[i]);
        check.set_sensitive(spec.works_on.contains(&Platform::Linux));
        check
    });

    let controls = EditingControls {
        current_line,
        frame_width,
        caret,
        caret_blink,
        line_wrap,
        checks,
    };
    connect_editing(&controls, row, value);

    // One below the other and equally wide, at the page's left.
    let frames = gtk::Box::new(gtk::Orientation::Vertical, 12);
    frames.set_halign(gtk::Align::Start);
    let current_line = editing_frame(CURRENT_LINE_FRAME_TITLE, &section);
    frames.pack_start(&current_line, false, false, 0);
    frames.pack_start(&caret_frame, false, false, 0);
    let line_wrap = editing_frame(LINE_WRAP_FRAME_TITLE, &line_wrap_section);
    frames.pack_start(&line_wrap, false, false, 0);
    let beside = gtk::Box::new(gtk::Orientation::Vertical, 6);
    for check in &controls.checks {
        beside.pack_start(check, false, false, 0);
    }
    let columns = gtk::Box::new(gtk::Orientation::Horizontal, PAD);
    columns.pack_start(&frames, false, false, 0);
    columns.pack_start(&beside, false, false, 0);
    let page = page_box();
    page.pack_start(&columns, false, false, 0);
    (page, controls)
}

/// Give the editor what the Editing 1 page shows with every change of its
/// `controls`, and show the frame's width in `value`, sensitive with its
/// `row` only while the frame is chosen.
fn connect_editing(controls: &EditingControls, row: gtk::Box, value: gtk::Label) {
    let current_line = controls
        .current_line
        .each_ref()
        .map(gtk::RadioButton::downgrade);
    let line_wrap = controls
        .line_wrap
        .each_ref()
        .map(gtk::RadioButton::downgrade);
    let checks = controls.checks.each_ref().map(gtk::CheckButton::downgrade);
    let scale = controls.frame_width.downgrade();
    let caret = controls.caret.downgrade();
    let caret_blink = controls.caret_blink.downgrade();
    let changed = move || {
        if let (
            Some(current_line),
            Some(frame_width),
            Some(caret),
            Some(caret_blink),
            Some(line_wrap),
            Some(checks),
        ) = (
            upgraded(&current_line),
            scale.upgrade(),
            caret.upgrade(),
            caret_blink.upgrade(),
            upgraded(&line_wrap),
            upgraded(&checks),
        ) {
            let config = editing_of(&EditingControls {
                current_line,
                frame_width,
                caret,
                caret_blink,
                line_wrap,
                checks,
            });
            row.set_sensitive(config.frame_width_applies());
            value.set_text(&config.frame_width.to_string());
            preview_editing(config);
        }
    };
    for radio in controls.current_line.iter().chain(&controls.line_wrap) {
        let changed = changed.clone();
        radio.connect_toggled(move |radio| {
            crate::at_callback_boundary("preferences:editing:toggled", (), || {
                // A choice toggles two buttons; the one switched on tells.
                if radio.is_active() {
                    changed();
                }
            });
        });
    }
    for check in &controls.checks {
        let changed = changed.clone();
        check.connect_toggled(move |_| {
            crate::at_callback_boundary("preferences:editing:check", (), &changed);
        });
    }
    for scale in [&controls.frame_width, &controls.caret_blink] {
        let changed = changed.clone();
        scale.connect_value_changed(move |_| {
            crate::at_callback_boundary("preferences:editing:scale", (), &changed);
        });
    }
    controls.caret.connect_changed(move |_| {
        crate::at_callback_boundary("preferences:editing:caret", (), &changed);
    });
}

/// The buttons `weak` refers to, while all of them are there.
fn upgraded<B: IsA<gtk::Widget>, const N: usize>(
    weak: &[gtk::glib::WeakRef<B>; N],
) -> Option<[B; N]> {
    let buttons: Vec<_> = weak
        .iter()
        .filter_map(gtk::glib::WeakRef::upgrade)
        .collect();
    buttons.try_into().ok()
}

/// The settings the Editing 1 page's controls show.
fn editing_of(controls: &EditingControls) -> EditingConfig {
    let mut config = EditingConfig {
        // The scale's range holds it to the bounds.
        frame_width: controls.frame_width.value().round() as u32,
        ..EditingConfig::default()
    };
    let active = |radios: &[gtk::RadioButton]| radios.iter().position(ToggleButtonExt::is_active);
    if let Some(row) = active(&controls.current_line) {
        config.set_current_line_row(row);
    }
    if let Some(row) = active(&controls.line_wrap) {
        config.set_line_wrap_row(row);
    }
    if let Some(row) = controls.caret.active() {
        config.set_caret_row(row as usize);
    }
    config.set_caret_blink_slider(controls.caret_blink.value().round() as u32);
    config.set_checks(controls.checks.each_ref().map(ToggleButtonExt::is_active));
    config
}

/// Give the editor what `config` asks for at once, as [`preview_edge`] does
/// the edge.
fn preview_editing(config: EditingConfig) {
    with_state(|st| {
        let (shell, mut ui) = st.split();
        shell.preview_editing(&mut ui, config);
    });
}

/// The Margins/Border/Edge page: the "Fold Margin Style", a radio button for
/// each of [`FOLD_MARGIN_CHOICES`], and right of it a frame with "Vertical
/// Edge Settings" centred in its top line, holding, down the frame, a centred "?" whose
/// tooltip is [`EDGE_HELP`], the column field, [`EDGE_FIELD_LINES`] lines
/// tall with a blue line under it while it has the focus, and the
/// "Background mode" checkbox, seeded from `cfg`. The field keeps only
/// digits, spaces and line breaks, whether typed or pasted
/// ([`filter_edge_text`]), and the checkbox is sensitive only while the
/// field names exactly one column. Every change is shown on the editor at
/// once ([`preview_edge`]). Returns the page and its controls.
fn edge_page(margins: MarginsConfig, cfg: &EdgeConfig) -> (gtk::Box, EdgeControls) {
    let fold_section = section_box();
    let fold_style = radio_buttons(
        FOLD_MARGIN_CHOICES.map(|(label, _)| label),
        margins.fold_style_row(),
        &fold_section,
    );
    for (row, radio) in fold_style.iter().enumerate() {
        radio.connect_toggled(move |radio| {
            crate::at_callback_boundary("preferences:fold-style:toggled", (), || {
                // The one that is switched off says so as well.
                if radio.is_active() {
                    preview_fold_style(row);
                }
            });
        });
    }

    let section = section_box();
    let help = gtk::Label::new(Some("?"));
    help.set_tooltip_text(Some(EDGE_HELP));
    help.set_halign(gtk::Align::Center);
    section.pack_start(&help, false, false, 0);

    let columns = gtk::TextView::new();
    columns.set_wrap_mode(gtk::WrapMode::WordChar);
    // Tab moves the focus on, as from every other control in the dialog.
    columns.set_accepts_tab(false);
    columns.set_left_margin(4);
    columns.set_right_margin(4);
    let buffer = columns.buffer().expect("a text view has a buffer");
    let text = cfg.columns_text();
    buffer.set_text(&text);
    // What is inserted, typed or pasted, goes in filtered and held to the
    // field's length. The filtered text is inserted through the same
    // signal, which lets it pass, so no handler needs blocking.
    buffer.connect_insert_text(|buf, at, inserted| {
        crate::at_callback_boundary("preferences:edge:insert", (), || {
            let room =
                MAX_EDGE_TEXT_CHARS.saturating_sub(usize::try_from(buf.char_count()).unwrap_or(0));
            let filtered: String = filter_edge_text(inserted).chars().take(room).collect();
            if filtered != inserted {
                buf.stop_signal_emission_by_name("insert-text");
                if !filtered.is_empty() {
                    buf.insert(at, &filtered);
                }
            }
        });
    });
    let line_height = columns.create_pango_layout(Some("0")).pixel_size().1.max(1);
    let scroll = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_shadow_type(gtk::ShadowType::In);
    scroll.set_min_content_height(line_height * i32::try_from(EDGE_FIELD_LINES).unwrap_or(4) + 4);
    scroll.add(&columns);

    let focus_line = focus_line_under(&columns);
    // Right under the field: no gap from the section's spacing.
    let field = gtk::Box::new(gtk::Orientation::Vertical, 0);
    field.pack_start(&scroll, false, false, 0);
    field.pack_start(&focus_line, false, false, 0);
    section.pack_start(&field, false, false, 0);

    let background = gtk::CheckButton::with_label(EDGE_BACKGROUND_MODE_LABEL);
    background.set_active(cfg.background_mode);
    background.set_sensitive(edge_background_mode_applies(&text));
    section.pack_start(&background, false, false, 0);
    // Weak: the view owns the buffer, so a strong reference from the
    // buffer's handler back to the view would keep both alive until the
    // dialog is destroyed.
    let (view, check) = (columns.downgrade(), background.clone());
    buffer.connect_changed(move |_| {
        crate::at_callback_boundary("preferences:edge:changed", (), || {
            if let Some(view) = view.upgrade() {
                check.set_sensitive(edge_background_mode_applies(&field_text(&view)));
                preview_edge(&view, &check);
            }
        });
    });
    let view = columns.clone();
    background.connect_toggled(move |check| {
        crate::at_callback_boundary("preferences:edge:toggled", (), || {
            preview_edge(&view, check);
        });
    });

    let columns_of_frames = gtk::Box::new(gtk::Orientation::Horizontal, PAD);
    let fold_frame = editing_frame(FOLD_MARGIN_FRAME_TITLE, &fold_section);
    fold_frame.set_valign(gtk::Align::Start);
    columns_of_frames.pack_start(&fold_frame, false, false, 0);
    let frame = editing_frame(EDGE_FRAME_TITLE, &section);
    columns_of_frames.pack_start(&frame, true, true, 0);
    let page = page_box();
    page.pack_start(&columns_of_frames, false, false, 0);
    (
        page,
        EdgeControls {
            fold_style,
            columns,
            background,
        },
    )
}

/// The 2-pixel line under `field`, drawn in [`EDGE_FIELD_FOCUS_RGB`] while
/// `field` has the keyboard focus and transparent otherwise. It keeps its
/// height either way, so nothing moves when the focus comes and goes.
fn focus_line_under(field: &gtk::TextView) -> gtk::DrawingArea {
    let line = gtk::DrawingArea::new();
    line.set_size_request(-1, 2);
    let focused = std::rc::Rc::new(std::cell::Cell::new(false));
    let shown = focused.clone();
    line.connect_draw(move |area, cr| {
        crate::at_callback_boundary(
            "preferences:edge:focus-line",
            gtk::glib::Propagation::Proceed,
            || {
                if shown.get() {
                    let [r, g, b] = [16, 8, 0]
                        .map(|shift| f64::from((EDGE_FIELD_FOCUS_RGB >> shift) & 0xFF) / 255.0);
                    cr.set_source_rgb(r, g, b);
                    cr.rectangle(
                        0.0,
                        0.0,
                        f64::from(area.allocated_width()),
                        f64::from(area.allocated_height()),
                    );
                    // A failed fill leaves the line undrawn, and a paint
                    // handler has nowhere better to report it.
                    let _ = cr.fill();
                }
                gtk::glib::Propagation::Proceed
            },
        )
    });
    let (on, area) = (focused.clone(), line.clone());
    field.connect_focus_in_event(move |_, _| {
        crate::at_callback_boundary(
            "preferences:edge:focus-in",
            gtk::glib::Propagation::Proceed,
            || {
                on.set(true);
                area.queue_draw();
                gtk::glib::Propagation::Proceed
            },
        )
    });
    let area = line.clone();
    field.connect_focus_out_event(move |_, _| {
        crate::at_callback_boundary(
            "preferences:edge:focus-out",
            gtk::glib::Propagation::Proceed,
            || {
                focused.set(false);
                area.queue_draw();
                gtk::glib::Propagation::Proceed
            },
        )
    });
    line
}

/// The text in the edge field.
fn field_text(view: &gtk::TextView) -> String {
    view.buffer()
        .and_then(|b| {
            let (start, end) = b.bounds();
            b.text(&start, &end, false)
        })
        .map(String::from)
        .unwrap_or_default()
}

/// Draw the editor's fold margin in the style of row `row`, without storing
/// it.
fn preview_fold_style(row: usize) {
    let mut margins = MarginsConfig::default();
    margins.set_fold_style_row(row);
    with_state(|st| {
        let (shell, mut ui) = st.split();
        shell.preview_margins(&mut ui, margins);
    });
}

/// Show the edge the page holds on the editor at once; closing the dialog
/// stores it. With no state, as in the display tests, nothing happens.
fn preview_edge(view: &gtk::TextView, check: &gtk::CheckButton) {
    let mut edge = EdgeConfig::default();
    edge.set_columns_text(&field_text(view));
    edge.background_mode = check.is_active();
    with_state(|st| {
        let (shell, mut ui) = st.split();
        shell.preview_vertical_edge(&mut ui, &edge);
    });
}

/// The Recent Files History page: the Win32 page's two frames, "Recent
/// Files History" and "Display", seeded from `cfg`. Returns the page and
/// its controls.
fn recent_files_page(cfg: &RecentFilesHistoryConfig) -> (gtk::Box, HistoryControls) {
    let history = section_box();
    // Negative-sense checkbox: checked means the feature is OFF
    // (`enabled == false`), matching N++/Win32's "Don't check at launch
    // time" wording. `read_back` inverts it symmetrically.
    let dont_check = gtk::CheckButton::with_label("Don't check at launch time");
    dont_check.set_active(!cfg.enabled);
    history.pack_start(&dont_check, false, false, 0);

    let max_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    max_row.pack_start(
        &gtk::Label::new(Some("Max. number of entries:")),
        false,
        false,
        0,
    );
    let max_entries = gtk::SpinButton::with_range(0.0, f64::from(MAX_ENTRIES_LIMIT), 1.0);
    max_entries.set_value(f64::from(cfg.max_entries));
    max_row.pack_start(&max_entries, false, false, 0);
    max_row.pack_start(
        &gtk::Label::new(Some(&format!("(0 - {MAX_ENTRIES_LIMIT})"))),
        false,
        false,
        0,
    );
    history.pack_start(&max_row, false, false, 0);

    let display = section_box();
    let in_submenu = gtk::CheckButton::with_label("In Submenu");
    in_submenu.set_active(cfg.in_submenu);
    display.pack_start(&in_submenu, false, false, 0);

    let only_name = gtk::RadioButton::with_label("Only File Name");
    let full_path = gtk::RadioButton::with_label_from_widget(&only_name, "Full File Name Path");
    let custom = gtk::RadioButton::with_label_from_widget(&only_name, "Customize Maximum Length:");
    display.pack_start(&only_name, false, false, 0);
    display.pack_start(&full_path, false, false, 0);

    let custom_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    custom_row.pack_start(&custom, false, false, 0);
    let custom_length = gtk::SpinButton::with_range(1.0, f64::from(CUSTOM_MAX_LENGTH_LIMIT), 1.0);
    custom_length.set_value(f64::from(cfg.custom_max_length));
    custom_row.pack_start(&custom_length, false, false, 0);
    custom_row.pack_start(
        &gtk::Label::new(Some(&format!("(1 - {CUSTOM_MAX_LENGTH_LIMIT})"))),
        false,
        false,
        0,
    );
    display.pack_start(&custom_row, false, false, 0);

    // Seed the radio group from the stored display mode.
    match cfg.display_mode {
        RecentFileDisplayMode::OnlyFileName => only_name.set_active(true),
        RecentFileDisplayMode::FullPath => full_path.set_active(true),
        RecentFileDisplayMode::CustomMaxLength => custom.set_active(true),
    }
    // The custom-length field is only meaningful for the "Customize" mode;
    // grey it out otherwise, and keep that in step as the radio changes.
    custom_length.set_sensitive(custom.is_active());
    let spin = custom_length.clone();
    custom.connect_toggled(move |r| {
        crate::at_callback_boundary("preferences:custom:toggled", (), || {
            spin.set_sensitive(r.is_active());
        });
    });

    let page = page_box();
    page.pack_start(&framed("Recent Files History", &history), false, false, 0);
    page.pack_start(&framed("Display", &display), false, false, 0);
    let controls = HistoryControls {
        dont_check,
        max_entries,
        in_submenu,
        only_name,
        custom,
        custom_length,
    };
    (page, controls)
}

/// The Highlighting page: Notepad++'s frames, "Style All Occurrences of
/// Token" above "Highlight Matching Tags" on the left, and "Smart
/// Highlighting" with "Matching" in it on the right, each caption centred.
/// Checkboxes that have no effect with the others as they are are greyed.
/// Returns the page and its checkboxes.
fn highlighting_page(config: HighlightingConfig) -> (gtk::Box, HighlightingChecks) {
    let states = config.checks();
    let checks: HighlightingChecks = std::array::from_fn(|i| {
        let check = gtk::CheckButton::with_label(HIGHLIGHTING_CHECKS[i].label);
        check.set_active(states[i]);
        check
    });
    grey_highlighting(&checks);
    let weak = checks.each_ref().map(gtk::CheckButton::downgrade);
    for check in &checks {
        let weak = weak.clone();
        check.connect_toggled(move |_| {
            crate::at_callback_boundary("preferences:highlighting:toggled", (), || {
                let checks: Vec<_> = weak
                    .iter()
                    .filter_map(gtk::glib::WeakRef::upgrade)
                    .collect();
                if let Ok(checks) = HighlightingChecks::try_from(checks) {
                    grey_highlighting(&checks);
                }
            });
        });
    }

    let section = |frame: HighlightingFrame| {
        let section = section_box();
        for (check, _) in checks
            .iter()
            .zip(&HIGHLIGHTING_CHECKS)
            .filter(|(_, spec)| spec.frame == frame)
        {
            section.pack_start(check, false, false, 0);
        }
        section
    };
    let centred = |frame: HighlightingFrame, child: &gtk::Box| {
        let framed = framed(frame.title(), child);
        framed.set_label_align(0.5, 0.5);
        framed
    };
    let left = gtk::Box::new(gtk::Orientation::Vertical, PAD);
    for frame in [HighlightingFrame::StyleAll, HighlightingFrame::Tags] {
        left.pack_start(&centred(frame, &section(frame)), false, false, 0);
    }
    let smart = section(HighlightingFrame::Smart);
    let matching = HighlightingFrame::Matching;
    smart.pack_start(&centred(matching, &section(matching)), false, false, 0);
    let columns = gtk::Box::new(gtk::Orientation::Horizontal, PAD);
    columns.set_homogeneous(true);
    columns.pack_start(&left, true, true, 0);
    columns.pack_start(&centred(HighlightingFrame::Smart, &smart), true, true, 0);

    let page = page_box();
    page.pack_start(&columns, false, false, 0);
    (page, checks)
}

/// The settings `checks` stand for.
fn highlighting_of(checks: &HighlightingChecks) -> HighlightingConfig {
    HighlightingConfig::from_checks(checks.each_ref().map(ToggleButtonExt::is_active))
}

/// Grey the checkboxes that have no effect with the others as they are.
fn grey_highlighting(checks: &HighlightingChecks) {
    let enabled = highlighting_of(checks).checks_enabled();
    for (check, on) in checks.iter().zip(enabled) {
        check.set_sensitive(on);
    }
}

/// The Security page: the startup-command guard's checkbox, seeded with
/// `verify`, and what it means below it, in a frame captioned as the Win32
/// page's is. Returns the page and the checkbox.
fn security_page(verify: bool) -> (gtk::Box, gtk::CheckButton) {
    let section = section_box();
    let check = gtk::CheckButton::with_label(VERIFY_PANEL_COMMANDS_LABEL);
    check.set_active(verify);
    section.pack_start(&check, false, false, 0);
    let help = gtk::Label::new(Some(VERIFY_PANEL_COMMANDS_HELP));
    help.set_xalign(0.0);
    help.set_line_wrap(true);
    help.set_max_width_chars(60);
    help.style_context().add_class("dim-label");
    section.pack_start(&help, false, false, 0);

    let page = page_box();
    page.pack_start(&framed("Plugin panels", &section), false, false, 0);
    (page, check)
}

/// The MISC. page: the "Auto-updater" drop-down with the rows of
/// [`AUTO_UPDATER_CHOICES`], showing row `row`, and what it means below
/// it, in a frame captioned as the Win32 page's is. While this copy of
/// Code++ cannot update itself the drop-down is greyed: it shows the
/// stored choice and cannot change it. Returns the page and the
/// drop-down.
fn misc_page(row: usize, can_self_update: bool) -> (gtk::Box, gtk::ComboBoxText) {
    let section = section_box();
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    line.pack_start(&gtk::Label::new(Some("Auto-updater:")), false, false, 0);
    let combo = gtk::ComboBoxText::new();
    for (label, _) in AUTO_UPDATER_CHOICES {
        combo.append_text(label);
    }
    combo.set_active(u32::try_from(row).ok());
    combo.set_sensitive(can_self_update);
    line.pack_start(&combo, false, false, 0);
    section.pack_start(&line, false, false, 0);
    let help = gtk::Label::new(Some(if can_self_update {
        AUTO_UPDATER_HELP
    } else {
        AUTO_UPDATER_UNAVAILABLE
    }));
    help.set_xalign(0.0);
    help.set_line_wrap(true);
    help.set_max_width_chars(60);
    help.style_context().add_class("dim-label");
    section.pack_start(&help, false, false, 0);

    let page = page_box();
    page.pack_start(&framed("Updates", &section), false, false, 0);
    (page, combo)
}

/// Read every page's controls back into a copy of `prior`, whichever page
/// is showing. `SpinButton` ranges already clamp, and
/// `Shell::set_preferences` clamps again defensively, so `as u32` here is
/// never lossy for a value the widget could produce.
fn read_back(c: &Controls, prior: &Preferences) -> Preferences {
    let h = &c.history;
    // A spin button takes a typed value only when it loses focus, and
    // Esc or the window's own close leaves it with focus: take the value
    // now, as the Win32 dialog reads its edit fields' text on every close.
    h.max_entries.update();
    h.custom_length.update();

    let mut updated = prior.clone();
    let out = &mut updated.recent_files_history;
    // Inverts the seeding in `recent_files_page`. The two must stay in
    // step: otherwise opening and closing the dialog flips the feature,
    // and turning it off clears the recent-files list.
    out.enabled = !h.dont_check.is_active();
    out.in_submenu = h.in_submenu.is_active();
    out.max_entries = h.max_entries.value_as_int().max(0) as u32;
    out.custom_max_length = h.custom_length.value_as_int().max(1) as u32;
    out.display_mode = if h.only_name.is_active() {
        RecentFileDisplayMode::OnlyFileName
    } else if h.custom.is_active() {
        RecentFileDisplayMode::CustomMaxLength
    } else {
        RecentFileDisplayMode::FullPath
    };
    updated.editing = editing_of(&c.editing);
    updated.highlighting = highlighting_of(&c.highlighting);
    updated.security.verify_panel_commands = c.verify.is_active();
    // The checkbox keeps its state while it is greyed, so the choice comes
    // back with a single column; `EdgeConfig::mode` decides whether it
    // takes effect.
    updated.edge.set_columns_text(&field_text(&c.edge.columns));
    if let Some(row) = c
        .edge
        .fold_style
        .iter()
        .position(ToggleButtonExt::is_active)
    {
        updated.margins.set_fold_style_row(row);
    }
    updated.edge.background_mode = c.edge.background.is_active();
    // No row selected is no choice, and changes nothing.
    if let Some(row) = c.auto_updater.active() {
        updated.misc.set_auto_updater_row(row as usize);
    }
    updated
}

/// A page of the stack: its frames, stacked from the top as the Win32
/// page lays them out.
fn page_box() -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, PAD)
}

/// A vertical box with the padding shared by the pages' framed sections.
fn section_box() -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 6);
    b.set_margin_top(6);
    b.set_margin_bottom(6);
    b.set_margin_start(8);
    b.set_margin_end(8);
    b
}

/// Wrap `child` in a titled `GtkFrame`.
fn framed(title: &str, child: &impl IsA<gtk::Widget>) -> gtk::Frame {
    let frame = gtk::Frame::new(Some(title));
    frame.add(child);
    frame
}

/// The category list, the dialog's focus and the read-back. Display-gated,
/// because they build real widgets: driven by `crate::display_tests`,
/// which owns the invocation and explains why these cannot be `#[test]`s
/// of their own.
#[cfg(test)]
pub(crate) mod dialog_tests {
    use super::{build_content, build_dialog, read_back, Body};
    use codepp_core::preferences::{
        CaretShape, CurrentLineIndicator, EditingConfig, FoldMarginStyle, LineWrap, Preferences,
        RecentFileDisplayMode, AUTO_UPDATER_CHOICES, AUTO_UPDATER_HELP, AUTO_UPDATER_UNAVAILABLE,
        CUSTOM_MAX_LENGTH_LIMIT, EDGE_FIELD_LINES, EDGE_FRAME_TITLE, EDGE_HELP,
        FOLD_MARGIN_CHOICES, MAX_EDGE_TEXT_CHARS, MAX_ENTRIES_LIMIT,
    };
    use gtk::prelude::*;

    /// The list has the Win32 list's rows, in its order, and each row shows
    /// the page holding its own controls. The dialog opens on the first.
    pub(crate) fn the_category_list_shows_the_page_it_names() {
        gtk::init().expect("gtk::init failed — no display?");
        let body = build_content(&Preferences::default(), true);
        body.root.show_all();
        let stack = stack_of(&body);
        let list = &body.list;

        let titles: Vec<String> = list.children().iter().map(row_title).collect();
        assert_eq!(
            titles,
            [
                "Editing 1",
                "Margins/Border/Edge",
                "Recent Files History",
                "Highlighting",
                "Security",
                "MISC."
            ]
        );

        let edge = body.controls.edge.columns.upcast_ref::<gtk::Widget>();
        let history = body.controls.history.dont_check.upcast_ref::<gtk::Widget>();
        let guard = body.controls.verify.upcast_ref::<gtk::Widget>();
        let updater = body.controls.auto_updater.upcast_ref::<gtk::Widget>();
        assert_eq!(list.selected_row().map(|r| r.index()), Some(0));
        let editing = body
            .controls
            .editing
            .frame_width
            .upcast_ref::<gtk::Widget>();
        assert!(showing(&stack, editing), "opens on Editing 1");
        select(list, 1);
        assert!(showing(&stack, edge), "the second row shows the edge");
        select(list, 2);
        assert!(showing(&stack, history), "the third row shows the history");
        select(list, 3);
        let marks = body.controls.highlighting[0].upcast_ref::<gtk::Widget>();
        assert!(
            showing(&stack, marks),
            "the Highlighting row shows its page"
        );
        select(list, 4);
        assert!(showing(&stack, guard), "the Security row shows the guard");
        select(list, 5);
        assert!(showing(&stack, updater), "the MISC. row shows the updater");
        // Back to the first row as well, so its page is shown by the row and
        // not only by being where the dialog opens.
        select(list, 0);
        assert!(showing(&stack, editing), "the first row shows its page");
    }

    /// The dialog opens with keyboard focus on the list's selected row,
    /// where the Win32 dialog puts it, so the arrow keys pick a category
    /// straight away.
    pub(crate) fn the_dialog_opens_with_focus_in_the_category_list() {
        gtk::init().expect("gtk::init failed — no display?");
        let parent = gtk::Window::new(gtk::WindowType::Toplevel);
        let (dialog, _) = build_dialog(&parent, &Preferences::default(), true);
        let list: gtk::ListBox =
            find(dialog.upcast_ref()).expect("the dialog holds a category list");
        let row = list.selected_row().expect("a row is selected");
        assert_eq!(dialog.focused_widget(), Some(row.upcast()));
        assert!(!dialog.is_modal(), "the editor stays usable beside it");
        // SAFETY: both built for this test and never handed out.
        unsafe {
            dialog.destroy();
            parent.destroy();
        }
    }

    /// Closing an untouched dialog changes nothing, whatever was stored:
    /// the negative-sense checkbox is seeded and read back inverted, and
    /// the two must cancel. And every page is read back as the user left
    /// it, the one not showing included, down to a number typed into a
    /// spin button and never committed, which is what Esc leaves behind.
    pub(crate) fn read_back_takes_every_page_as_the_user_left_it() {
        gtk::init().expect("gtk::init failed — no display?");
        for prefs in samples() {
            // Greyed or not, an untouched drop-down is read back as it
            // was seeded.
            for can_self_update in [false, true] {
                let body = build_content(&prefs, can_self_update);
                body.root.show_all();
                assert_eq!(
                    read_back(&body.controls, &prefs),
                    prefs,
                    "an untouched dialog changes nothing"
                );
            }
        }

        let prior = Preferences::default();
        let body = build_content(&prior, true);
        body.root.show_all();
        let stack = stack_of(&body);
        let (c, list) = (&body.controls, &body.list);
        // Changed on the Security page, which is then left.
        select(list, 4);
        c.verify.set_active(!prior.security.verify_panel_commands);
        // And on the Highlighting page, where switching a frame off greys
        // the rest of it.
        let marks = &c.highlighting;
        assert!(marks.iter().all(gtk::CheckButton::is_sensitive));
        marks[0].set_active(true);
        marks[5].set_active(false);
        let greyed: Vec<usize> = (0..marks.len())
            .filter(|i| !marks[*i].is_sensitive())
            .collect();
        assert_eq!(greyed, [6, 7, 8, 9]);
        // And on the MISC. page: the other row of the drop-down.
        select(list, 5);
        let other_row = (prior.misc.auto_updater_row() + 1) % AUTO_UPDATER_CHOICES.len();
        c.auto_updater.set_active(u32::try_from(other_row).ok());
        // And on the Editing 1 page.
        select(list, 0);
        c.editing.current_line[2].set_active(true);
        c.editing.frame_width.set_value(5.0);
        c.editing.caret.set_active(Some(4));
        c.editing.caret_blink.set_value(2500.0);
        c.editing.line_wrap[2].set_active(true);
        let greyed: Vec<usize> = (0..c.editing.checks.len())
            .filter(|i| !c.editing.checks[*i].is_sensitive())
            .collect();
        assert_eq!(greyed, [0, 7], "what does nothing on Linux");
        for check in &c.editing.checks {
            check.set_active(!check.is_active());
        }
        // And on the Margins/Border/Edge page.
        select(list, 1);
        c.edge.columns.buffer().expect("a buffer").set_text("80");
        c.edge.background.set_active(true);
        select(list, 2);
        assert!(
            !showing(&stack, c.verify.upcast_ref()),
            "the Security page must not be showing"
        );
        assert!(
            !showing(&stack, c.auto_updater.upcast_ref()),
            "the MISC. page must not be showing"
        );
        let h = &c.history;
        h.dont_check.set_active(prior.recent_files_history.enabled);
        h.in_submenu
            .set_active(!prior.recent_files_history.in_submenu);
        h.custom.set_active(true);
        h.custom_length.set_value(42.0);
        h.max_entries.set_text("7");
        assert_ne!(
            h.max_entries.value_as_int(),
            7,
            "the typed value must still be uncommitted"
        );

        let mut editing = EditingConfig {
            current_line: CurrentLineIndicator::Frame,
            frame_width: 5,
            caret: CaretShape::Block,
            caret_blink_ms: 0,
            line_wrap: LineWrap::Indent,
            ..EditingConfig::default()
        };
        editing.set_checks(prior.editing.checks().map(|on| !on));
        let got = read_back(c, &prior);
        let out = &got.recent_files_history;
        assert_eq!(out.enabled, !prior.recent_files_history.enabled);
        assert_eq!(out.in_submenu, !prior.recent_files_history.in_submenu);
        assert_eq!(out.display_mode, RecentFileDisplayMode::CustomMaxLength);
        assert_eq!(out.custom_max_length, 42);
        assert_eq!(out.max_entries, 7);
        assert_eq!(
            got.security.verify_panel_commands,
            !prior.security.verify_panel_commands
        );
        assert_eq!(got.misc.auto_updater, !prior.misc.auto_updater);
        assert!(got.highlighting.style_all.match_case && !got.highlighting.smart.enabled);
        assert_eq!(got.editing, editing);
        assert_eq!(got.edge.columns, [80]);
        assert!(got.edge.background_mode);

        // A drop-down with no row selected is no choice.
        c.auto_updater.set_active(None);
        assert_eq!(
            read_back(c, &prior).misc.auto_updater,
            prior.misc.auto_updater
        );
    }

    /// The drop-down has the shared table's rows in its order and shows
    /// the stored choice. On a copy that cannot update itself it is
    /// greyed and the page says so; on one that can, it is not, and the
    /// page says what the field means.
    pub(crate) fn the_auto_updater_field_follows_what_the_copy_can_do() {
        gtk::init().expect("gtk::init failed — no display?");
        for (row, &(_, enabled)) in AUTO_UPDATER_CHOICES.iter().enumerate() {
            let mut prefs = Preferences::default();
            prefs.misc.auto_updater = enabled;
            for can_self_update in [false, true] {
                let body = build_content(&prefs, can_self_update);
                body.root.show_all();
                let combo = &body.controls.auto_updater;
                let rows = combo.model().map_or(0, |m| m.iter_n_children(None));
                assert_eq!(usize::try_from(rows).ok(), Some(AUTO_UPDATER_CHOICES.len()));
                assert_eq!(combo.active().map(|r| r as usize), Some(row));
                assert_eq!(
                    combo.active_text().as_deref(),
                    Some(AUTO_UPDATER_CHOICES[row].0)
                );
                assert_eq!(combo.is_sensitive(), can_self_update);
                let page = combo
                    .ancestor(gtk::Frame::static_type())
                    .expect("the drop-down is in a frame");
                let mut texts = Vec::new();
                labels_of(&page, &mut texts);
                let (shown, hidden) = if can_self_update {
                    (AUTO_UPDATER_HELP, AUTO_UPDATER_UNAVAILABLE)
                } else {
                    (AUTO_UPDATER_UNAVAILABLE, AUTO_UPDATER_HELP)
                };
                assert!(texts.iter().any(|t| t == shown), "{texts:?}");
                assert!(!texts.iter().any(|t| t == hidden), "{texts:?}");
            }
        }
    }

    /// The frame's width can be changed only while the frame is chosen,
    /// takes whole numbers in its range, and its value is shown beside it.
    pub(crate) fn the_frame_width_applies_to_the_frame_alone() {
        gtk::init().expect("gtk::init failed — no display?");
        let mut prefs = Preferences::default();
        prefs.editing.frame_width = 4;
        let body = build_content(&prefs, true);
        body.root.show_all();
        let c = &body.controls.editing;
        let active = |i: usize| c.current_line[i].is_active();
        assert!(active(1) && !active(0) && !active(2));
        assert!(!c.frame_width.is_sensitive(), "a background has no width");
        assert!(c.caret.is_sensitive() && c.caret_blink.is_sensitive());
        assert_eq!((c.caret.active(), c.caret_blink.value()), (Some(1), 600.0));
        assert_eq!(
            c.frame_width.round_digits(),
            0,
            "a drag stops at whole widths"
        );
        c.current_line[2].set_active(true);
        assert!(c.frame_width.is_sensitive());
        for (set, got) in [(2.6, "3"), (9.0, "6"), (0.0, "1")] {
            c.frame_width.set_value(set);
            assert_eq!(super::editing_of(c).frame_width.to_string(), got);
            let frame = c
                .frame_width
                .ancestor(gtk::Frame::static_type())
                .expect("the slider is in a frame");
            let mut texts = Vec::new();
            labels_of(&frame, &mut texts);
            assert!(texts.iter().any(|text| text == got), "{texts:?}");
        }
        c.current_line[0].set_active(true);
        assert!(!c.frame_width.is_sensitive());
    }

    /// The column field takes digits, spaces and line breaks only, typed
    /// or pasted, held to its length, and "Background mode" is sensitive
    /// only while it names one column. The title and the "?" are centred,
    /// the field is four lines tall, and the line under it shows only while
    /// it has the focus.
    pub(crate) fn the_edge_field_takes_numbers_and_gates_background_mode() {
        gtk::init().expect("gtk::init failed — no display?");
        let mut prefs = Preferences::default();
        prefs.edge.set_columns_text("80 90");
        prefs.edge.background_mode = true;
        let body = build_content(&prefs, true);
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.add(&body.root);
        window.show_all();
        // On its own page, since a page not showing is not laid out.
        select(&body.list, 1);
        let edge = &body.controls.edge;
        // A window manager maps the window in its own time, and nothing is
        // laid out before.
        crate::dock::notice_tests::spin_until("the page was never laid out", || {
            edge.columns.is_mapped() && edge.columns.allocated_height() > 1
        });
        let buffer = edge.columns.buffer().expect("a buffer");
        assert_eq!(super::field_text(&edge.columns), "80 90");
        assert!(edge.background.is_active(), "the stored choice is shown");
        assert!(!edge.background.is_sensitive(), "two columns: greyed");

        buffer.set_text("");
        buffer.insert(&mut buffer.end_iter(), "8a0,\t");
        assert_eq!(
            super::field_text(&edge.columns),
            "80 ",
            "only digits and spaces"
        );
        assert!(edge.background.is_sensitive(), "one column");
        buffer.insert(&mut buffer.end_iter(), "x85y\n9.0");
        assert_eq!(
            super::field_text(&edge.columns),
            "80 85\n90",
            "a line break stays"
        );
        assert!(!edge.background.is_sensitive());
        buffer.set_text("abc");
        assert_eq!(super::field_text(&edge.columns), "", "nothing it takes");
        assert!(!edge.background.is_sensitive(), "no column");
        buffer.set_text(&"1".repeat(MAX_EDGE_TEXT_CHARS + 20));
        assert_eq!(
            buffer.char_count(),
            i32::try_from(MAX_EDGE_TEXT_CHARS).unwrap()
        );
        buffer.insert(&mut buffer.end_iter(), "2");
        assert_eq!(
            buffer.char_count(),
            i32::try_from(MAX_EDGE_TEXT_CHARS).unwrap(),
            "full: nothing more goes in"
        );
        assert!(!edge.columns.accepts_tab(), "Tab moves the focus on");

        // The "Fold Margin Style" is beside the edge's frame, at its left.
        let styles = &edge.fold_style;
        let titles: Vec<_> = styles.iter().filter_map(ButtonExt::label).collect();
        assert_eq!(titles, FOLD_MARGIN_CHOICES.map(|(title, _)| title));
        let frame_of = |widget: &gtk::Widget| widget.ancestor(gtk::Frame::static_type());
        let fold_frame = frame_of(styles[0].upcast_ref()).expect("in a frame");
        let edge_frame = frame_of(edge.columns.upcast_ref()).expect("in a frame");
        let (left, right) = (fold_frame.allocation(), edge_frame.allocation());
        assert!(left.x() + left.width() <= right.x(), "{left:?} {right:?}");
        assert_eq!(left.y(), right.y());

        // The frame's title and the "?" are centred, and the "?" carries
        // the help as its tooltip.
        let page = edge
            .columns
            .ancestor(gtk::Frame::static_type())
            .expect("the field is in a frame");
        let frame = page.downcast_ref::<gtk::Frame>().expect("a frame");
        assert_eq!(frame.label().as_deref(), Some(EDGE_FRAME_TITLE));
        assert_eq!(frame.label_align(), (0.5, 0.5));
        let mut labels = Vec::new();
        labels_widgets(&page, &mut labels);
        let help = labels
            .iter()
            .find(|l| l.text() == "?")
            .expect("a \"?\" label");
        assert_eq!(help.tooltip_text().as_deref(), Some(EDGE_HELP));
        assert_eq!(help.halign(), gtk::Align::Center);

        // Four lines tall.
        let line = edge.columns.create_pango_layout(Some("0")).pixel_size().1;
        let lines = i32::try_from(EDGE_FIELD_LINES).unwrap();
        let scroll = edge
            .columns
            .ancestor(gtk::ScrolledWindow::static_type())
            .expect("the field scrolls");
        assert!(
            scroll.allocated_height() >= line * lines,
            "{} px for {lines} lines of {line} px",
            scroll.allocated_height()
        );

        // The focus line, right under the field: blue while the field has
        // the focus, nothing otherwise, at the same height either way.
        let field_box = scroll
            .parent()
            .and_then(|p| p.downcast::<gtk::Box>().ok())
            .expect("the field sits in a box with its line");
        let focus_line: gtk::DrawingArea =
            find(field_box.upcast_ref()).expect("the line under the field");
        assert_eq!(focus_line.allocated_height(), 2);
        let focus = gtk::gdk::Event::new(gtk::gdk::EventType::FocusChange);
        assert!(!focus_line_is_blue(&focus_line), "no focus yet");
        let _: bool = edge.columns.emit_by_name("focus-in-event", &[&focus]);
        assert!(focus_line_is_blue(&focus_line), "focused");
        let _: bool = edge.columns.emit_by_name("focus-out-event", &[&focus]);
        assert!(!focus_line_is_blue(&focus_line), "focus gone");
        assert_eq!(focus_line.allocated_height(), 2);

        // SAFETY: built for this test and never handed out.
        unsafe {
            window.destroy();
        }
    }

    /// Whether `line` draws itself in the focus colour, read back from an
    /// image it is drawn into.
    fn focus_line_is_blue(line: &gtk::DrawingArea) -> bool {
        let (width, height) = (
            line.allocated_width().max(1),
            line.allocated_height().max(1),
        );
        let mut surface =
            gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, width, height)
                .expect("an image surface");
        {
            let cr = gtk::cairo::Context::new(&surface).expect("a context");
            line.draw(&cr);
        }
        surface.flush();
        let data = surface.data().expect("the pixels");
        // ARGB32 in native (little-endian) order: B, G, R, A.
        let (blue, green, red, alpha) = (data[0], data[1], data[2], data[3]);
        let want = codepp_core::preferences::EDGE_FIELD_FOCUS_RGB;
        alpha == 0xFF
            && u32::from(red) == (want >> 16) & 0xFF
            && u32::from(green) == (want >> 8) & 0xFF
            && u32::from(blue) == want & 0xFF
    }

    /// Every label under `widget`.
    fn labels_widgets(widget: &gtk::Widget, out: &mut Vec<gtk::Label>) {
        if let Some(label) = widget.downcast_ref::<gtk::Label>() {
            out.push(label.clone());
        }
        if let Some(container) = widget.downcast_ref::<gtk::Container>() {
            for child in container.children() {
                labels_widgets(&child, out);
            }
        }
    }

    /// The text of every label under `widget`.
    fn labels_of(widget: &gtk::Widget, out: &mut Vec<String>) {
        if let Some(label) = widget.downcast_ref::<gtk::Label>() {
            out.push(label.text().to_string());
        }
        if let Some(container) = widget.downcast_ref::<gtk::Container>() {
            for child in container.children() {
                labels_of(&child, out);
            }
        }
    }

    /// Stored preferences covering each display mode, each switch both
    /// ways, and both ends of each number's range.
    fn samples() -> Vec<Preferences> {
        let mut flipped = Preferences::default();
        let h = &mut flipped.recent_files_history;
        h.enabled = !h.enabled;
        h.in_submenu = !h.in_submenu;
        h.display_mode = RecentFileDisplayMode::OnlyFileName;
        h.max_entries = 0;
        h.custom_max_length = 1;
        flipped.security.verify_panel_commands = !flipped.security.verify_panel_commands;
        flipped.misc.auto_updater = !flipped.misc.auto_updater;
        flipped.editing.current_line = CurrentLineIndicator::Frame;
        flipped.editing.frame_width = 6;
        flipped.editing.caret = CaretShape::BlockAfter;
        flipped.editing.caret_blink_ms = 0;
        flipped.editing.line_wrap = LineWrap::Indent;
        let checks = flipped.editing.checks().map(|on| !on);
        flipped.editing.set_checks(checks);
        flipped.edge.set_columns_text("72 80 100");
        flipped.edge.background_mode = true;
        flipped.margins.fold_style = FoldMarginStyle::Simple;

        let mut one_edge = Preferences::default();
        one_edge.edge.set_columns_text("80");
        one_edge.edge.background_mode = true;

        let mut limits = Preferences::default();
        limits.editing.current_line = CurrentLineIndicator::None;
        limits.editing.caret = CaretShape::Hidden;
        limits.editing.caret_blink_ms = 50;
        limits.editing.line_wrap = LineWrap::LeftEdge;
        limits.margins.fold_style = FoldMarginStyle::None;
        let h = &mut limits.recent_files_history;
        h.display_mode = RecentFileDisplayMode::CustomMaxLength;
        h.max_entries = MAX_ENTRIES_LIMIT;
        h.custom_max_length = CUSTOM_MAX_LENGTH_LIMIT;

        let default = Preferences::default();
        assert_eq!(
            default.recent_files_history.display_mode,
            RecentFileDisplayMode::FullPath,
            "the third display mode is covered by the default"
        );
        vec![default, flipped, limits, one_edge]
    }

    /// The page stack in `body`.
    fn stack_of(body: &Body) -> gtk::Stack {
        find(body.root.upcast_ref()).expect("the body holds a page stack")
    }

    /// Whether `widget` is on the page `stack` is showing.
    fn showing(stack: &gtk::Stack, widget: &gtk::Widget) -> bool {
        stack
            .visible_child()
            .is_some_and(|page| widget.is_ancestor(&page))
    }

    /// The first widget of type `T` at or below `widget`, depth first.
    fn find<T: IsA<gtk::Widget>>(widget: &gtk::Widget) -> Option<T> {
        if let Ok(found) = widget.clone().downcast::<T>() {
            return Some(found);
        }
        widget
            .downcast_ref::<gtk::Container>()?
            .children()
            .iter()
            .find_map(find::<T>)
    }

    /// What a row of the category list shows.
    fn row_title(row: &gtk::Widget) -> String {
        row.downcast_ref::<gtk::ListBoxRow>()
            .and_then(gtk::prelude::BinExt::child)
            .and_then(|label| label.downcast::<gtk::Label>().ok())
            .expect("a row holds a label")
            .text()
            .into()
    }

    /// Pick row `i`, as a click or an arrow key does.
    fn select(list: &gtk::ListBox, i: usize) {
        let row = list
            .row_at_index(i32::try_from(i).expect("a small index"))
            .expect("the row exists");
        list.select_row(Some(&row));
    }
}
