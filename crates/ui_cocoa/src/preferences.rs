//! The Preferences dialog for the Cocoa backend.
//!
//! Mirrors `ui_gtk::preferences` and the Win32 `preferences` module, and
//! edits the same categories: **Editing 1**
//! ([`codepp_core::preferences::EditingConfig`]), the "Current Line
//! Indicator", the "Caret Settings" and the "Line Wrap" so far;
//! **Margins/Border/Edge**, the "Fold Margin Style"
//! ([`codepp_core::preferences::MarginsConfig`]) and the "Vertical Edge
//! Settings" ([`codepp_core::preferences::EdgeConfig`]): the columns the
//! editor marks, and "Background mode";
//! **Recent Files History**
//! ([`codepp_core::preferences::RecentFilesHistoryConfig`]), which shapes
//! the File menu's recent-files region; **Highlighting**
//! ([`codepp_core::preferences::HighlightingConfig`]), laid out as
//! Notepad++'s page is; **Security**
//! ([`codepp_core::preferences::SecurityConfig`]), the guard on plugin
//! panels' startup commands; and **MISC.**
//! ([`codepp_core::preferences::MiscConfig`]), the "Auto-updater"
//! pop-up (DESIGN.md §11.5); and, here alone, **Dark Mode**
//! ([`codepp_core::preferences::DarkModeConfig`]), the "Appearance" pop-up,
//! which only this platform can honour in all three choices (DESIGN.md
//! §7.4, the dark-mode entry). On Close the controls are read back and
//! written through `Shell::set_preferences`, which clamps and persists
//! them; the File menu picks the change up the next time it opens, since
//! that region is rebuilt on every open, and the guard is consulted at
//! the next start.
//!
//! **It stays open beside the editor**, as Notepad++'s does, so a change
//! can be tried there: a floating panel, like the Find panel. The Editing 1
//! page's settings, the fold margin and the edge are shown at once; everything is stored as
//! the panel closes ([`should_close`]), or as Code++ quits with it open
//! ([`store_open`]). The categories are a list beside the page it picks
//! ([`CategoryList`]), as on Win32 and GTK.
//!
//! It lives in the **application menu** as "Settings…" with ⌘, — the
//! placement and shortcut macOS mandates — rather than under a Settings
//! menu, per the m1 convention decision.

use std::cell::RefCell;
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::{ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSBorderType, NSBox, NSButton, NSButtonType, NSColor, NSControl,
    NSControlTextEditingDelegate, NSFont, NSPanel, NSPopUpButton, NSScrollView, NSSlider,
    NSTabView, NSTabViewType, NSTableCellView, NSTableColumn, NSTableView, NSTableViewDataSource,
    NSTableViewDelegate, NSTextAlignment, NSTextField, NSTextFieldBezelStyle, NSView, NSWindow,
    NSWindowStyleMask,
};
use objc2_foundation::{
    MainThreadMarker, NSIndexSet, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRange,
    NSRect, NSSize, NSString,
};

use codepp_core::preferences::{
    edge_background_mode_applies, filter_edge_text, EdgeConfig, EditingConfig, HighlightingConfig,
    HighlightingFrame, MarginsConfig, Platform, Preferences, RecentFileDisplayMode,
    RecentFilesHistoryConfig, APPEARANCE_CHOICES, APPEARANCE_HELP, AUTO_UPDATER_CHOICES,
    AUTO_UPDATER_HELP, AUTO_UPDATER_UNAVAILABLE, CARET_BLINK_FAST_LABEL, CARET_BLINK_LABEL,
    CARET_BLINK_SLOW_LABEL, CARET_CHOICES, CARET_FRAME_TITLE, CARET_WIDTH_LABEL,
    CURRENT_LINE_CHOICES, CURRENT_LINE_FRAME_TITLE, CURRENT_LINE_WIDTH_LABEL,
    CUSTOM_MAX_LENGTH_LIMIT, EDGE_BACKGROUND_MODE_LABEL, EDGE_CATEGORY, EDGE_FIELD_LINES,
    EDGE_FRAME_TITLE, EDGE_HELP, EDITING_CATEGORY, EDITING_CHECKS, EDITING_CHECK_COUNT,
    FASTEST_CARET_BLINK_MS, FOLD_MARGIN_CHOICES, FOLD_MARGIN_FRAME_TITLE, HIGHLIGHTING_CATEGORY,
    HIGHLIGHTING_CHECKS, HIGHLIGHTING_CHECK_COUNT, LINE_WRAP_CHOICES, LINE_WRAP_FRAME_TITLE,
    MAX_CURRENT_LINE_FRAME_WIDTH, MAX_ENTRIES_LIMIT, MIN_CURRENT_LINE_FRAME_WIDTH,
    SLOWEST_CARET_BLINK_MS,
};

use crate::menu::Actions;
use crate::state::with_state;

/// Page geometry. The Recent Files History rows are laid out top-down
/// from the page's real height, one row at a time, so they cannot
/// collide — the same discipline m4a's Find panel had to be corrected to
/// after its Replace field overlapped its buttons. `HISTORY_HEIGHT` is
/// what those rows need; the pages are made at least that tall.
/// Wide enough for the Editing 1 page's checkboxes beside its boxes.
const WIDTH: f64 = 680.0;
const HISTORY_HEIGHT: f64 = 210.0;
const ROW: f64 = 24.0;
const GAP: f64 = 4.0;
const INDENT: f64 = 12.0;
/// Width of the category list, as on Win32 and GTK.
const LIST_WIDTH: f64 = 180.0;
/// Padding inside the Security page's "Plugin panels" box.
const BOX_PAD: f64 = 10.0;
/// What a titled `NSBox` takes around its content — the title row and the
/// borders: measured at 24 pt on macOS 26, plus 4 pt of margin.
const BOX_CHROME: f64 = 28.0;
/// How much narrower than [`WIDTH`] the help text is measured before the
/// page exists, to size the page: more than the tab view's and the box's
/// insets together, so the real width is never narrower than the one the
/// height was taken at — and the text, re-fitted to it, only gets shorter.
const HELP_WIDTH_ALLOWANCE: f64 = 64.0;

/// The Security page's checkbox: what the switch does, in the Win32
/// pane's words.
const VERIFY_PANEL_COMMANDS_LABEL: &str = "Run only signed plugin panel commands at startup";

/// What the checkbox means, below it — the Win32 pane's text, with how
/// this platform keeps the key in place of DPAPI (an owner-only file, as
/// on Linux; see `codepp_platform::panel_key`), the same words `ui_gtk`
/// uses.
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

/// Space around the panel's content, and below the pages.
const MARGIN: f64 = 16.0;
const BUTTON_HEIGHT: f64 = 32.0;
const BUTTON_WIDTH: f64 = 90.0;

/// The controls the read-back needs, every page's.
pub(crate) struct Controls {
    editing: EditingControls,
    /// The Margins/Border/Edge page's "Fold Margin Style" radio buttons.
    fold_style: [Retained<NSButton>; FOLD_MARGIN_CHOICES.len()],
    /// The Margins/Border/Edge page's column field.
    edge_columns: Retained<NSTextField>,
    /// The Margins/Border/Edge page's "Background mode" checkbox.
    edge_background: Retained<NSButton>,
    history: HistoryControls,
    highlighting: HighlightingChecks,
    /// The Security page's one switch.
    verify_panel_commands: Retained<NSButton>,
    /// The MISC. page's "Auto-updater" pop-up, one item for each row of
    /// [`AUTO_UPDATER_CHOICES`].
    auto_updater: Retained<NSPopUpButton>,
    /// The Dark Mode page's "Appearance" pop-up, one item for each row of
    /// [`APPEARANCE_CHOICES`].
    appearance: Retained<NSPopUpButton>,
    /// Held because the table refers to its data source weakly.
    _categories: Retained<CategoryList>,
}

/// The Editing 1 page's controls.
struct EditingControls {
    /// The "Current Line Indicator" radio buttons, in
    /// [`CURRENT_LINE_CHOICES`]' order.
    current_line: [Retained<NSButton>; CURRENT_LINE_CHOICES.len()],
    /// The caret, in [`CARET_CHOICES`]' order, and its blink rate.
    caret: Retained<NSPopUpButton>,
    caret_blink: Retained<NSSlider>,
    /// The frame's width, and the labels before and after it.
    frame_width: Retained<NSSlider>,
    width_label: Retained<NSTextField>,
    width_value: Retained<NSTextField>,
    /// The "Line Wrap" radio buttons, in [`LINE_WRAP_CHOICES`]' order.
    line_wrap: [Retained<NSButton>; LINE_WRAP_CHOICES.len()],
    /// The checkboxes, in [`EDITING_CHECKS`]' order.
    checks: [Retained<NSButton>; EDITING_CHECK_COUNT],
}

/// The Highlighting page's checkboxes, in [`HIGHLIGHTING_CHECKS`]' order.
type HighlightingChecks = [Retained<NSButton>; HIGHLIGHTING_CHECK_COUNT];

/// The Recent Files History page's controls.
struct HistoryControls {
    dont_check: Retained<NSButton>,
    in_submenu: Retained<NSButton>,
    max_entries: Retained<NSTextField>,
    custom_length: Retained<NSTextField>,
    only_name: Retained<NSButton>,
    custom: Retained<NSButton>,
}

/// The panel, from [`show`] on. It is kept once closed, since closing is
/// still at work in it then, and replaced the next time it opens.
struct Open {
    panel: Retained<NSPanel>,
    controls: Rc<Controls>,
    /// The settings it was opened on.
    current: Preferences,
    /// Closed, and stored.
    closed: bool,
}

thread_local! {
    static OPEN: RefCell<Option<Open>> = const { RefCell::new(None) };
}

/// Open the Preferences panel on the current settings, or bring the open one
/// to the front.
pub(crate) fn show() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let open = OPEN.with(|open| {
        open.borrow()
            .as_ref()
            .filter(|open| !open.closed)
            .map(|open| open.panel.clone())
    });
    if let Some(panel) = open {
        panel.makeKeyAndOrderFront(None);
        return;
    }
    let Some((current, can_self_update, actions)) = with_state(|st| {
        (
            st.shell.preferences.clone(),
            st.shell.can_self_update(),
            st.actions.clone(),
        )
    }) else {
        return;
    };
    let (panel, controls) = build_dialog(&current, can_self_update, &actions, mtm);
    let open = Open {
        panel: panel.clone(),
        controls: Rc::new(controls),
        current,
        closed: false,
    };
    let previous = OPEN.with(|slot| slot.borrow_mut().replace(open));
    drop(previous);
    panel.makeKeyAndOrderFront(None);
}

/// Whether `window` may close, if it is the open Preferences panel: once
/// what it shows is stored. It stays open if that cannot be done now, so
/// that nothing is lost.
pub(crate) fn should_close(window: &NSWindow) -> Option<bool> {
    let ours = OPEN.with(|open| {
        open.borrow().as_ref().is_some_and(|open| {
            !open.closed && std::ptr::eq(Retained::as_ptr(&open.panel).cast(), window)
        })
    });
    ours.then(store_open)
}

/// Close the panel if it has the keyboard. Whether it had.
pub(crate) fn close_if_key() -> bool {
    let key = OPEN.with(|open| {
        open.borrow()
            .as_ref()
            .filter(|open| !open.closed && open.panel.isKeyWindow())
            .map(|open| open.panel.clone())
    });
    let Some(panel) = key else {
        return false;
    };
    panel.performClose(None);
    true
}

/// Store what the open panel shows, as it closes or Code++ quits. Whether
/// there is nothing left to store.
pub(crate) fn store_open() -> bool {
    // Taken out of the cell first: what follows can send the panel messages.
    let open = OPEN.with(|open| {
        open.borrow()
            .as_ref()
            .filter(|open| !open.closed)
            .map(|open| (open.controls.clone(), open.current.clone()))
    });
    let Some((controls, current)) = open else {
        return true;
    };
    let stored = store(&controls, &current);
    if stored {
        OPEN.with(|open| {
            if let Some(open) = open.borrow_mut().as_mut() {
                open.closed = true;
            }
        });
    }
    stored
}

/// Read `controls` back and store what changed from `current`. `false` if
/// the state could not be had.
fn store(controls: &Controls, current: &Preferences) -> bool {
    let mut updated = current.clone();
    updated.recent_files_history = read_back(&controls.history, &current.recent_files_history);
    updated.editing = editing_of(&controls.editing);
    updated.highlighting = highlighting_of(&controls.highlighting);
    updated.security.verify_panel_commands = controls.verify_panel_commands.state() != 0;
    // No item selected (-1) is no choice, and changes nothing.
    if let Ok(row) = usize::try_from(controls.auto_updater.indexOfSelectedItem()) {
        updated.misc.set_auto_updater_row(row);
    }
    if let Ok(row) = usize::try_from(controls.appearance.indexOfSelectedItem()) {
        updated.dark_mode.set_appearance_row(row);
    }
    // The checkbox keeps its state while it is greyed, so the choice comes
    // back with a single column; `EdgeConfig::mode` decides whether it
    // takes effect.
    updated
        .edge
        .set_columns_text(&controls.edge_columns.stringValue().to_string());
    updated.edge.background_mode = controls.edge_background.state() != 0;
    if let Some(row) = controls.fold_style.iter().position(|r| r.state() != 0) {
        updated.margins.set_fold_style_row(row);
    }
    let changed = updated != *current;
    let appearance = updated.dark_mode.appearance;
    let stored = with_state(|st| {
        let (shell, mut ui) = st.split();
        if changed {
            shell.set_preferences(&mut ui, updated);
        }
        // The Editing 1 page's preview ends.
        shell.apply_editor_preferences(&mut ui);
    });
    if stored.is_none() {
        return false;
    }
    crate::refresh_highlights();
    if changed {
        // "Enable" takes effect now, not at the next hour.
        crate::updater::preferences_changed();
        if appearance != current.dark_mode.appearance {
            // Every window follows at once. The editor follows from the
            // content view's appearance notification, and from this
            // check, which costs nothing when nothing changed.
            if let Some(mtm) = MainThreadMarker::new() {
                crate::scheme::apply_appearance(appearance, mtm);
            }
            crate::scheme::queue_check();
        }
    }
    // The recent-files region is rebuilt on the next File-menu open, so
    // nothing else has to be told. Matches `ui_gtk`.
    true
}

/// Build the panel and its controls.
///
/// `can_self_update` is `Shell::can_self_update`: while it is false the
/// "Auto-updater" pop-up is disabled, showing the stored choice.
pub(crate) fn build_dialog(
    prefs: &Preferences,
    can_self_update: bool,
    actions: &Actions,
    mtm: MainThreadMarker,
) -> (Retained<NSPanel>, Controls) {
    // The Security and MISC. pages' help texts decide their heights, so
    // they are measured before the tab view is sized: every page gets
    // the tallest of the three.
    let help = help_label(VERIFY_PANEL_COMMANDS_HELP, mtm);
    let updater_help = help_label(updater_help_text(can_self_update), mtm);
    let appearance_help = help_label(APPEARANCE_HELP, mtm);
    let required =
        |help: &NSTextField| security_page_height(fit_to_width(help, WIDTH - HELP_WIDTH_ALLOWANCE));
    let tabs = NSTabView::initWithFrame(
        NSTabView::alloc(mtm),
        NSRect::new(
            NSPoint::new(
                MARGIN + LIST_WIDTH + MARGIN,
                MARGIN + BUTTON_HEIGHT + MARGIN,
            ),
            NSSize::new(
                WIDTH,
                HISTORY_HEIGHT
                    .max(EDITING_PAGE_HEIGHT)
                    .max(EDGE_PAGE_HEIGHT)
                    .max(HIGHLIGHTING_PAGE_HEIGHT)
                    .max(required(&help))
                    .max(required(&updater_help))
                    .max(required(&appearance_help)),
            ),
        ),
    );
    // Before the pages are added: they are as large as it leaves them.
    tabs.setTabViewType(NSTabViewType::NoTabsNoBorder);

    let (editing_page, editing_height) = crate::search::tab_page(EDITING_CATEGORY, &tabs, mtm);
    let editing = build_editing_page(&editing_page, editing_height, prefs.editing, actions, mtm);

    let (edge_page, edge_height) = crate::search::tab_page(EDGE_CATEGORY, &tabs, mtm);
    let (fold_style, edge_columns, edge_background) =
        build_margins_page(&edge_page, edge_height, prefs, actions, mtm);

    let (history_page, history_height) =
        crate::search::tab_page("Recent Files History", &tabs, mtm);
    let history = build_history_page(
        &history_page,
        history_height,
        &prefs.recent_files_history,
        mtm,
    );
    let (highlighting_page, highlighting_height) =
        crate::search::tab_page(HIGHLIGHTING_CATEGORY, &tabs, mtm);
    let highlighting = build_highlighting_page(
        &highlighting_page,
        highlighting_height,
        prefs.highlighting,
        actions,
        mtm,
    );
    let (security_page, security_height) = crate::search::tab_page("Security", &tabs, mtm);
    let verify_panel_commands = build_security_page(
        &security_page,
        security_height,
        &help,
        prefs.security.verify_panel_commands,
        mtm,
    );

    let (misc_page, misc_height) = crate::search::tab_page("MISC.", &tabs, mtm);
    let auto_updater = build_popup_page(
        &misc_page,
        misc_height,
        &updater_help,
        PopupPage {
            title: "Updates",
            label: "Auto-updater:",
            items: &AUTO_UPDATER_CHOICES.map(|(title, _)| title),
            row: prefs.misc.auto_updater_row(),
            enabled: can_self_update,
        },
        mtm,
    );

    let (dark_mode_page, dark_mode_height) = crate::search::tab_page("Dark Mode", &tabs, mtm);
    let appearance = build_popup_page(
        &dark_mode_page,
        dark_mode_height,
        &appearance_help,
        PopupPage {
            title: "Appearance",
            label: "Appearance:",
            items: &APPEARANCE_CHOICES.map(|(title, _)| title),
            row: prefs.dark_mode.appearance_row(),
            enabled: true,
        },
        mtm,
    );

    let (list, categories) = build_category_list(&tabs, mtm);
    let panel = build_panel(&tabs, &list, actions, mtm);
    (
        panel,
        Controls {
            editing,
            fold_style,
            edge_columns,
            edge_background,
            history,
            highlighting,
            verify_panel_commands,
            auto_updater,
            appearance,
            _categories: categories,
        },
    )
}

define_class!(
    /// The category list's rows, one for each page of the tab view it holds,
    /// and what a selected row does: bring its page up.
    ///
    /// SAFETY: a plain `NSObject` subclass. `NSTableView` calls it on the
    /// main thread.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "CodeppPrefsCategoryList"]
    #[ivars = Retained<NSTabView>]
    struct CategoryList;

    unsafe impl NSObjectProtocol for CategoryList {}

    unsafe impl NSTableViewDataSource for CategoryList {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn number_of_rows(&self, _table: &NSTableView) -> isize {
            crate::at_callback_boundary("preferences:numberOfRows", 0, || {
                self.ivars().numberOfTabViewItems()
            })
        }
    }

    unsafe impl NSControlTextEditingDelegate for CategoryList {}

    unsafe impl NSTableViewDelegate for CategoryList {
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn view_for_column_row(
            &self,
            table: &NSTableView,
            _column: Option<&NSTableColumn>,
            row: isize,
        ) -> Option<Retained<NSView>> {
            crate::at_callback_boundary("preferences:viewForRow", None, || {
                let name = self.ivars().tabViewItemAtIndex(row).label();
                let label = NSTextField::labelWithString(&name, self.mtm());
                // Centred: a label draws its text at its top. The cell gives
                // it the selected row's colour.
                let y = ((table.rowHeight() - label.frame().size.height) / 2.0).round();
                label.setFrameOrigin(NSPoint::new(0.0, y));
                let cell = NSTableCellView::new(self.mtm());
                cell.addSubview(&label);
                // SAFETY: not retained, but the cell holds the label as its
                // subview for as long as it lives.
                unsafe { cell.setTextField(Some(&label)) };
                Some(Retained::into_super(cell))
            })
        }

        #[unsafe(method(tableViewSelectionDidChange:))]
        fn selection_did_change(&self, notification: &NSNotification) {
            crate::at_callback_boundary("preferences:categorySelected", (), || {
                let table = notification
                    .object()
                    .and_then(|object| object.downcast::<NSTableView>().ok());
                // -1 is no selection, and leaves the page as it is.
                if let Some(row) = table.map(|t| t.selectedRow()).filter(|&row| row >= 0) {
                    self.ivars().selectTabViewItemAtIndex(row);
                }
            });
        }
    }
);

/// The list of `tabs`' pages, to the left of them and as tall, the first one
/// selected. The object is the table's data source and delegate, which it
/// refers to weakly.
fn build_category_list(
    tabs: &Retained<NSTabView>,
    mtm: MainThreadMarker,
) -> (Retained<NSScrollView>, Retained<CategoryList>) {
    let source = CategoryList::alloc(mtm).set_ivars(tabs.clone());
    // SAFETY: `init` on a fresh instance of our own class, its ivar set.
    let source: Retained<CategoryList> = unsafe { msg_send![super(source), init] };

    let pages = tabs.frame();
    let scroll = NSScrollView::initWithFrame(
        NSScrollView::alloc(mtm),
        NSRect::new(
            NSPoint::new(MARGIN, pages.origin.y),
            NSSize::new(LIST_WIDTH, pages.size.height),
        ),
    );
    scroll.setBorderType(NSBorderType::BezelBorder);
    scroll.setHasVerticalScroller(true);
    scroll.setAutohidesScrollers(true);

    let table = NSTableView::new(mtm);
    let column = NSTableColumn::initWithIdentifier(
        NSTableColumn::alloc(mtm),
        &NSString::from_str("category"),
    );
    table.addTableColumn(&column);
    table.setHeaderView(None);
    table.setAllowsEmptySelection(false);
    // SAFETY: both are weak, and `Controls` holds `source` for as long as the
    // panel can be used.
    unsafe {
        table.setDataSource(Some(ProtocolObject::from_ref(&*source)));
        table.setDelegate(Some(ProtocolObject::from_ref(&*source)));
    }
    scroll.setDocumentView(Some(&table));
    table.sizeLastColumnToFit();
    table.reloadData();
    table.selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(0), false);
    (scroll, source)
}

/// What the MISC. page says beside its pop-up.
fn updater_help_text(can_self_update: bool) -> &'static str {
    if can_self_update {
        AUTO_UPDATER_HELP
    } else {
        AUTO_UPDATER_UNAVAILABLE
    }
}

/// The height of the "Current Line Indicator" box: a row for each radio
/// button and one for the frame's width.
const EDITING_BOX_HEIGHT: f64 = checks_box_height(CURRENT_LINE_CHOICES.len() as u8 + 1);

/// The height of the "Caret Settings" box: a row for the caret's width and
/// one for its blink rate.
const CARET_BOX_HEIGHT: f64 = checks_box_height(2);

/// The height of the "Line Wrap" box: a row for each radio button.
const LINE_WRAP_BOX_HEIGHT: f64 = checks_box_height(LINE_WRAP_CHOICES.len() as u8);

/// The Editing 1 page's height: its three boxes, one below the other.
const EDITING_PAGE_HEIGHT: f64 =
    EDITING_BOX_HEIGHT + GAP + CARET_BOX_HEIGHT + GAP + LINE_WRAP_BOX_HEIGHT;

/// The width of the Editing 1 page's boxes.
const EDITING_BOX_WIDTH: f64 = 260.0;

/// The tags of the Editing 1 page's controls: the first radio button's, the
/// others following, the frame width's slider's and its two labels', the
/// caret's pop-up's and slider's, and the "Line Wrap" radio buttons' and the
/// checkboxes', which count up from the first's too.
const CURRENT_LINE_TAG: isize = 0x0E_D800;
const FRAME_WIDTH_TAG: isize = 0x0E_D810;
const FRAME_WIDTH_LABEL_TAG: isize = 0x0E_D811;
const FRAME_WIDTH_VALUE_TAG: isize = 0x0E_D812;
const CARET_TAG: isize = 0x0E_D813;
const CARET_BLINK_TAG: isize = 0x0E_D814;
const LINE_WRAP_TAG: isize = 0x0E_D820;
const EDITING_CHECK_TAG: isize = 0x0E_D830;

/// The panel around `tabs` and the category `list`, with a Close button below
/// them. A tool window like the Find panel: it floats above the editor, which
/// keeps working beside it, and hides while Code++ is not in front. The list
/// has the keyboard first, so the arrow keys pick a category.
fn build_panel(
    tabs: &NSTabView,
    list: &NSScrollView,
    actions: &Actions,
    mtm: MainThreadMarker,
) -> Retained<NSPanel> {
    let pages = tabs.frame();
    let size = NSSize::new(
        pages.origin.x + pages.size.width + MARGIN,
        pages.origin.y + pages.size.height + MARGIN,
    );
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        NSPanel::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), size),
        NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::UtilityWindow,
        NSBackingStoreType::Buffered,
        false,
    );
    panel.setTitle(&NSString::from_str("Preferences"));
    // SAFETY: `OPEN` owns the panel; without this, closing it would release
    // it a second time.
    unsafe { panel.setReleasedWhenClosed(false) };
    // It asks `should_close` before every close. The state holds `actions`
    // for the process's life, so the weak reference stays good.
    panel.setDelegate(Some(ProtocolObject::from_ref(actions)));
    // SAFETY: `performClose:` is a method of the target, which outlives the
    // button in it.
    let close = unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str("Close"),
            Some(&panel),
            Some(sel!(performClose:)),
            mtm,
        )
    };
    close.setFrame(NSRect::new(
        NSPoint::new(size.width - MARGIN - BUTTON_WIDTH, MARGIN),
        NSSize::new(BUTTON_WIDTH, BUTTON_HEIGHT),
    ));
    if let Some(content) = panel.contentView() {
        content.addSubview(list);
        content.addSubview(tabs);
        content.addSubview(&close);
    }
    panel.setInitialFirstResponder(list.documentView().as_deref());
    // Setting that keeps AppKit from linking the controls itself, and Tab
    // would never leave the list. Twice: after the first, the page that is up
    // still leads back into itself and not to the list.
    panel.recalculateKeyViewLoop();
    panel.recalculateKeyViewLoop();
    panel.center();
    panel
}

/// The Editing 1 page: a box with "Current Line Indicator" centred in its
/// title, holding a radio button for each of [`CURRENT_LINE_CHOICES`] and the
/// frame's width, a slider between its label and its value, enabled only
/// while the frame is chosen; below it the "Caret Settings"
/// ([`build_caret_box`]); and below that the "Line Wrap", a radio button for
/// each of [`LINE_WRAP_CHOICES`]. Beside the boxes are the checkboxes of
/// [`EDITING_CHECKS`]. Each control sends `actions`
/// `codeppPrefsEditing:`, which runs [`editing_clicked`]; that shared action
/// is also what makes the radio buttons of one box a group (see
/// [`build_history_page`]).
fn build_editing_page(
    page: &NSView,
    height: f64,
    config: EditingConfig,
    actions: &Actions,
    mtm: MainThreadMarker,
) -> EditingControls {
    const LABEL_X: f64 = 24.0;
    const LABEL_WIDTH: f64 = 50.0;
    const SLIDER_WIDTH: f64 = 110.0;
    let inside = titled_box(
        CURRENT_LINE_FRAME_TITLE,
        page,
        NSRect::new(
            NSPoint::new(0.0, height - EDITING_BOX_HEIGHT),
            NSSize::new(EDITING_BOX_WIDTH, EDITING_BOX_HEIGHT),
        ),
        mtm,
    );
    let current_line = editing_radios(
        CURRENT_LINE_CHOICES.map(|(title, _)| title),
        config.current_line_row(),
        CURRENT_LINE_TAG,
        &inside,
        (actions, sel!(codeppPrefsEditing:)),
        mtm,
    );

    let y = editing_row_y(&inside, CURRENT_LINE_CHOICES.len());
    let width_label = label(CURRENT_LINE_WIDTH_LABEL, LABEL_X, y, LABEL_WIDTH, mtm);
    width_label.setTag(FRAME_WIDTH_LABEL_TAG);
    inside.addSubview(&width_label);
    let slider_x = LABEL_X + LABEL_WIDTH;
    let frame_width = editing_slider(
        NSRect::new(
            NSPoint::new(slider_x, y),
            NSSize::new(SLIDER_WIDTH, ROW - GAP),
        ),
        (MIN_CURRENT_LINE_FRAME_WIDTH, MAX_CURRENT_LINE_FRAME_WIDTH),
        config.frame_width,
        FRAME_WIDTH_TAG,
        actions,
        mtm,
    );
    inside.addSubview(&frame_width);
    let width_value = label("", slider_x + SLIDER_WIDTH + GAP, y, 24.0, mtm);
    width_value.setTag(FRAME_WIDTH_VALUE_TAG);
    inside.addSubview(&width_value);

    let caret_y = height - EDITING_BOX_HEIGHT - GAP - CARET_BOX_HEIGHT;
    let (caret, caret_blink) = build_caret_box(page, caret_y, config, actions, mtm);
    let inside = titled_box(
        LINE_WRAP_FRAME_TITLE,
        page,
        NSRect::new(
            NSPoint::new(0.0, caret_y - GAP - LINE_WRAP_BOX_HEIGHT),
            NSSize::new(EDITING_BOX_WIDTH, LINE_WRAP_BOX_HEIGHT),
        ),
        mtm,
    );
    let line_wrap = editing_radios(
        LINE_WRAP_CHOICES.map(|(title, _)| title),
        config.line_wrap_row(),
        LINE_WRAP_TAG,
        &inside,
        (actions, sel!(codeppPrefsEditing:)),
        mtm,
    );
    let checks = build_editing_checks(page, height, config, actions, mtm);

    let controls = EditingControls {
        current_line,
        caret,
        caret_blink,
        frame_width,
        width_label,
        width_value,
        line_wrap,
        checks,
    };
    show_frame_width(&controls);
    controls
}

/// The checkboxes of [`EDITING_CHECKS`], from the top of the page down, right
/// of its boxes. One whose setting has no effect on macOS is greyed.
fn build_editing_checks(
    page: &NSView,
    height: f64,
    config: EditingConfig,
    actions: &Actions,
    mtm: MainThreadMarker,
) -> [Retained<NSButton>; EDITING_CHECK_COUNT] {
    let x = EDITING_BOX_WIDTH + MARGIN;
    let width = page.frame().size.width - x;
    let states = config.checks();
    std::array::from_fn(|i| {
        let spec = &EDITING_CHECKS[i];
        #[allow(clippy::cast_precision_loss)] // a row of nine
        let y = height - ROW * (i + 1) as f64;
        let check = check_box(spec.label, x, y, width, mtm);
        check.setState(isize::from(states[i]));
        check.setTag(EDITING_CHECK_TAG + isize::try_from(i).unwrap_or(0));
        check.setEnabled(spec.works_on.contains(&Platform::MacOs));
        // SAFETY: as in `editing_radios`.
        unsafe {
            check.setTarget(Some(actions));
            check.setAction(Some(sel!(codeppPrefsEditing:)));
        }
        page.addSubview(&check);
        check
    })
}

/// The bottom of row `row` in a box of the Editing 1 page, counted from its
/// top.
#[allow(clippy::cast_precision_loss)] // a row of four
fn editing_row_y(inside: &NSView, row: usize) -> f64 {
    inside.frame().size.height - GAP - ROW * (row + 1) as f64
}

/// The radio buttons of a box, one for each of `titles`, from the top of
/// `inside`, the one in row `chosen` on. Their tags count up from
/// `first_tag`. `action`, which `Actions` implements, makes them a group.
fn editing_radios<const N: usize>(
    titles: [&str; N],
    chosen: usize,
    first_tag: isize,
    inside: &NSView,
    (actions, action): (&Actions, Sel),
    mtm: MainThreadMarker,
) -> [Retained<NSButton>; N] {
    std::array::from_fn(|row| {
        let radio = radio(titles[row], GAP, editing_row_y(inside, row), mtm);
        radio.setState(isize::from(row == chosen));
        radio.setTag(first_tag + isize::try_from(row).unwrap_or(0));
        // SAFETY: a selector that `Actions` implements, on a target the
        // state holds for the process's life.
        unsafe {
            radio.setTarget(Some(actions));
            radio.setAction(Some(action));
        }
        inside.addSubview(&radio);
        radio
    })
}

/// A slider of the Editing 1 page over `range`, at `value`.
fn editing_slider(
    frame: NSRect,
    range: (u32, u32),
    value: u32,
    tag: isize,
    actions: &Actions,
    mtm: MainThreadMarker,
) -> Retained<NSSlider> {
    let slider = NSSlider::initWithFrame(NSSlider::alloc(mtm), frame);
    slider.setMinValue(f64::from(range.0));
    slider.setMaxValue(f64::from(range.1));
    slider.setDoubleValue(f64::from(value));
    slider.setTag(tag);
    // SAFETY: a compile-time `sel!` literal that `Actions` implements, on a
    // target the state holds for the process's life.
    unsafe {
        slider.setTarget(Some(actions));
        slider.setAction(Some(sel!(codeppPrefsEditing:)));
    }
    slider
}

/// The Editing 1 page's "Caret Settings" box, its bottom edge at `y`: a pop-up
/// of [`CARET_CHOICES`], and the blink rate, a slider from "F" to "S".
fn build_caret_box(
    page: &NSView,
    y: f64,
    config: EditingConfig,
    actions: &Actions,
    mtm: MainThreadMarker,
) -> (Retained<NSPopUpButton>, Retained<NSSlider>) {
    /// Width of the labels ahead of the controls.
    const LABEL_WIDTH: f64 = 70.0;
    const CONTROL_X: f64 = GAP + LABEL_WIDTH + GAP;
    /// Width of the "F" and the "S".
    const END_WIDTH: f64 = 14.0;
    const SLIDER_WIDTH: f64 = 110.0;
    let inside = titled_box(
        CARET_FRAME_TITLE,
        page,
        NSRect::new(
            NSPoint::new(0.0, y),
            NSSize::new(EDITING_BOX_WIDTH, CARET_BOX_HEIGHT),
        ),
        mtm,
    );
    let width_y = inside.frame().size.height - GAP - ROW;
    let blink_y = width_y - ROW;
    let text = |text, x, y, width| inside.addSubview(&label(text, x, y, width, mtm));

    text(CARET_WIDTH_LABEL, GAP, width_y, LABEL_WIDTH);
    let caret = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(mtm),
        // Raised less than its label, as `build_popup_page` has it.
        NSRect::new(
            NSPoint::new(CONTROL_X, width_y - GAP / 2.0),
            NSSize::new(SLIDER_WIDTH, ROW),
        ),
        false,
    );
    for (title, _) in CARET_CHOICES {
        caret.addItemWithTitle(&NSString::from_str(title));
    }
    caret.selectItemAtIndex(isize::try_from(config.caret_row()).unwrap_or(0));
    caret.setTag(CARET_TAG);
    // SAFETY: as in `editing_slider`.
    unsafe {
        caret.setTarget(Some(actions));
        caret.setAction(Some(sel!(codeppPrefsEditing:)));
    }
    inside.addSubview(&caret);

    text(CARET_BLINK_LABEL, GAP, blink_y, LABEL_WIDTH);
    text(CARET_BLINK_FAST_LABEL, CONTROL_X, blink_y, END_WIDTH);
    let slider_x = CONTROL_X + END_WIDTH;
    let caret_blink = editing_slider(
        NSRect::new(
            NSPoint::new(slider_x, blink_y),
            NSSize::new(SLIDER_WIDTH, ROW - GAP),
        ),
        (FASTEST_CARET_BLINK_MS, SLOWEST_CARET_BLINK_MS),
        config.caret_blink_slider(),
        CARET_BLINK_TAG,
        actions,
        mtm,
    );
    inside.addSubview(&caret_blink);
    let end_x = slider_x + SLIDER_WIDTH + GAP;
    text(CARET_BLINK_SLOW_LABEL, end_x, blink_y, END_WIDTH);
    (caret, caret_blink)
}

/// The settings `controls` show, the sliders at the nearest whole number.
fn editing_of(controls: &EditingControls) -> EditingConfig {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    // the slider's range is 1 to 6
    let frame_width = controls.frame_width.doubleValue().round() as u32;
    let mut config = EditingConfig {
        frame_width,
        ..EditingConfig::default()
    };
    let chosen = |radios: &[Retained<NSButton>]| radios.iter().position(|r| r.state() != 0);
    if let Some(row) = chosen(&controls.current_line) {
        config.set_current_line_row(row);
    }
    if let Some(row) = chosen(&controls.line_wrap) {
        config.set_line_wrap_row(row);
    }
    // No item selected is -1, which is no row.
    if let Ok(row) = usize::try_from(controls.caret.indexOfSelectedItem()) {
        config.set_caret_row(row);
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    // the slider's range is 50 to 2500
    config.set_caret_blink_slider(controls.caret_blink.doubleValue().round() as u32);
    config.set_checks(controls.checks.each_ref().map(|check| check.state() != 0));
    config.clamp();
    config
}

/// Show the frame's width beside its slider, the slider on that whole number,
/// all of it greyed while the frame is not chosen.
fn show_frame_width(controls: &EditingControls) -> EditingConfig {
    let config = editing_of(controls);
    let applies = config.frame_width_applies();
    controls
        .frame_width
        .setDoubleValue(f64::from(config.frame_width));
    controls.frame_width.setEnabled(applies);
    controls
        .width_value
        .setStringValue(&NSString::from_str(&config.frame_width.to_string()));
    let colour = if applies {
        NSColor::controlTextColor()
    } else {
        NSColor::disabledControlTextColor()
    };
    for text in [&controls.width_label, &controls.width_value] {
        text.setTextColor(Some(&colour));
    }
    config
}

/// A control of the Editing 1 page was changed: show what that means on the
/// page, and give the editor the settings at once, without storing them, as
/// [`preview_edge`] does the edge. The controls are found in the dialog by
/// their tags.
pub(crate) fn editing_clicked(control: &NSControl) {
    let Some(root) = control.window().and_then(|window| window.contentView()) else {
        return;
    };
    let text = |tag| root.viewWithTag(tag)?.downcast::<NSTextField>().ok();
    let slider = |tag| root.viewWithTag(tag)?.downcast::<NSSlider>().ok();
    let caret = root
        .viewWithTag(CARET_TAG)
        .and_then(|view| view.downcast::<NSPopUpButton>().ok());
    let (
        Some(current_line),
        Some(caret),
        Some(caret_blink),
        Some(frame_width),
        Some(width_label),
        Some(width_value),
        Some(line_wrap),
        Some(checks),
    ) = (
        tagged_buttons(&root, CURRENT_LINE_TAG),
        caret,
        slider(CARET_BLINK_TAG),
        slider(FRAME_WIDTH_TAG),
        text(FRAME_WIDTH_LABEL_TAG),
        text(FRAME_WIDTH_VALUE_TAG),
        tagged_buttons(&root, LINE_WRAP_TAG),
        tagged_buttons(&root, EDITING_CHECK_TAG),
    )
    else {
        return;
    };
    let config = show_frame_width(&EditingControls {
        current_line,
        caret,
        caret_blink,
        frame_width,
        width_label,
        width_value,
        line_wrap,
        checks,
    });
    with_state(|st| {
        let (shell, mut ui) = st.split();
        shell.preview_editing(&mut ui, config);
    });
}

/// The buttons under `root` whose tags count up from `first`, if all of them
/// are there.
fn tagged_buttons<const N: usize>(root: &NSView, first: isize) -> Option<[Retained<NSButton>; N]> {
    let buttons: Vec<_> = (first..)
        .take(N)
        .filter_map(|tag| root.viewWithTag(tag)?.downcast::<NSButton>().ok())
        .collect();
    buttons.try_into().ok()
}

/// The height of a box with `rows` checkboxes on the Highlighting page.
const fn checks_box_height(rows: u8) -> f64 {
    BOX_CHROME + GAP * 2.0 + ROW * rows as f64
}

/// The Highlighting page's height: its two boxes on the left, a gap
/// between. "Smart Highlighting" on the right is as tall: two rows, and the
/// box "Matching" with three.
const HIGHLIGHTING_PAGE_HEIGHT: f64 = checks_box_height(2) + GAP * 2.0 + checks_box_height(3);

/// The tag of the Highlighting page's first checkbox; the others follow.
const HIGHLIGHTING_TAG: isize = 0x0E_D700;

/// The Highlighting page: Notepad++'s frames, "Style All Occurrences of
/// Token" above "Highlight Matching Tags" on the left, and "Smart
/// Highlighting" with "Matching" in it on the right, each caption centred.
/// Checkboxes that have no effect with the others as they are are greyed.
fn build_highlighting_page(
    page: &NSView,
    height: f64,
    config: HighlightingConfig,
    actions: &Actions,
    mtm: MainThreadMarker,
) -> HighlightingChecks {
    let column = (page.frame().size.width - GAP * 2.0) / 2.0;
    let right = column + GAP * 2.0;
    let below = height - checks_box_height(2) - GAP * 2.0 - checks_box_height(3);
    let framed = |frame, parent: &NSView, x, y, width, height| {
        titled_box(
            HighlightingFrame::title(frame),
            parent,
            NSRect::new(NSPoint::new(x, y), NSSize::new(width, height)),
            mtm,
        )
    };
    let style_all = framed(
        HighlightingFrame::StyleAll,
        page,
        0.0,
        height - checks_box_height(2),
        column,
        checks_box_height(2),
    );
    let tags = framed(
        HighlightingFrame::Tags,
        page,
        0.0,
        below,
        column,
        checks_box_height(3),
    );
    let smart = framed(
        HighlightingFrame::Smart,
        page,
        right,
        below,
        column,
        height - below,
    );
    let inside = smart.frame().size;
    let matching = framed(
        HighlightingFrame::Matching,
        &smart,
        GAP,
        GAP,
        inside.width - GAP * 2.0,
        checks_box_height(3),
    );

    let states = config.checks();
    let checks: HighlightingChecks = std::array::from_fn(|i| {
        let spec = &HIGHLIGHTING_CHECKS[i];
        let inside = match spec.frame {
            HighlightingFrame::StyleAll => &style_all,
            HighlightingFrame::Tags => &tags,
            HighlightingFrame::Smart => &smart,
            HighlightingFrame::Matching => &matching,
        };
        let row = HIGHLIGHTING_CHECKS[..i]
            .iter()
            .filter(|other| other.frame == spec.frame)
            .count();
        let size = inside.frame().size;
        #[allow(clippy::cast_precision_loss)] // a row of three
        let y = size.height - GAP - ROW * (row + 1) as f64;
        let check = check_box(spec.label, GAP, y, size.width - GAP * 2.0, mtm);
        check.setState(isize::from(states[i]));
        check.setTag(HIGHLIGHTING_TAG + isize::try_from(i).unwrap_or(0));
        // SAFETY: a compile-time `sel!` literal that `Actions` implements,
        // on a target the state holds for the process's life.
        unsafe {
            check.setTarget(Some(actions));
            check.setAction(Some(sel!(codeppPrefsHighlighting:)));
        }
        inside.addSubview(&check);
        check
    });
    grey_highlighting(&checks);
    checks
}

/// A box titled `title`, its title centred, at `frame` in `parent`. Returns
/// its content view.
fn titled_box(
    title: &str,
    parent: &NSView,
    frame: NSRect,
    mtm: MainThreadMarker,
) -> Retained<NSView> {
    let frame = NSBox::initWithFrame(NSBox::alloc(mtm), frame);
    frame.setTitle(&NSString::from_str(title));
    let cell = frame.titleCell();
    // SAFETY: `NSBox`'s title cell is an `NSCell`, which responds to
    // `setAlignment:` taking an `NSTextAlignment`.
    unsafe {
        let _: () = objc2::msg_send![&*cell, setAlignment: NSTextAlignment::Center];
    }
    parent.addSubview(&frame);
    // As in `build_security_page`: the box is the fallback only so that
    // there is no panic path in a dialog.
    frame
        .contentView()
        .unwrap_or_else(|| Retained::into_super(frame.clone()))
}

/// The settings `checks` stand for.
fn highlighting_of(checks: &HighlightingChecks) -> HighlightingConfig {
    HighlightingConfig::from_checks(checks.each_ref().map(|check| check.state() != 0))
}

/// Grey the checkboxes that have no effect with the others as they are.
fn grey_highlighting(checks: &HighlightingChecks) {
    let enabled = highlighting_of(checks).checks_enabled();
    for (check, on) in checks.iter().zip(enabled) {
        check.setEnabled(on);
    }
}

/// A checkbox of the Highlighting page was clicked. The others are found in
/// the dialog by their tags.
pub(crate) fn highlighting_clicked(checkbox: &NSButton) {
    let Some(root) = checkbox.window().and_then(|window| window.contentView()) else {
        return;
    };
    let checks: Vec<Retained<NSButton>> = (HIGHLIGHTING_TAG..)
        .take(HIGHLIGHTING_CHECK_COUNT)
        .filter_map(|tag| root.viewWithTag(tag)?.downcast::<NSButton>().ok())
        .collect();
    if let Ok(checks) = HighlightingChecks::try_from(checks) {
        grey_highlighting(&checks);
    }
}

/// The column field's height: [`EDGE_FIELD_LINES`] lines of the system
/// font (about 16 pt each at its default size) and the bezel's insets.
#[allow(clippy::cast_precision_loss)] // a small constant
const EDGE_FIELD_HEIGHT: f64 = 16.0 * EDGE_FIELD_LINES as f64 + 8.0;

/// The height of the "Vertical Edge Settings" box, which holds, top-down, the
/// "?", the column field and the checkbox. The Margins/Border/Edge page is as
/// tall: the "Fold Margin Style" beside it is shorter, which a test checks.
const EDGE_PAGE_HEIGHT: f64 =
    BOX_CHROME + 2.0 * BOX_PAD + 2.0 * ROW + EDGE_FIELD_HEIGHT + 2.0 * GAP;

/// The height of the "Fold Margin Style" box: a row for each radio button.
const FOLD_STYLE_BOX_HEIGHT: f64 = checks_box_height(FOLD_MARGIN_CHOICES.len() as u8);

/// The first "Fold Margin Style" radio button's tag. The others' follow.
const FOLD_STYLE_TAG: isize = 0x0E_D6F0;

/// The "?"'s width on the Margins/Border/Edge page, centred in the box:
/// wider than the glyph, so that the pointer finds its tooltip.
const HELP_WIDTH: f64 = 48.0;

/// Tags of the Margins/Border/Edge page's field and checkbox, by which
/// [`edge_field_changed`] tells its field from any other and finds the
/// checkbox beside it.
const EDGE_COLUMNS_TAG: isize = 0x0E_D6E1;
const EDGE_BACKGROUND_TAG: isize = 0x0E_D6E2;

/// The Margins/Border/Edge page: the "Fold Margin Style" and, right of it,
/// the "Vertical Edge Settings". Returns the style's radio buttons, the
/// column field and the checkbox.
fn build_margins_page(
    page: &NSView,
    height: f64,
    prefs: &Preferences,
    actions: &Actions,
    mtm: MainThreadMarker,
) -> (
    [Retained<NSButton>; FOLD_MARGIN_CHOICES.len()],
    Retained<NSTextField>,
    Retained<NSButton>,
) {
    let fold_style = build_fold_style_box(page, height, prefs.margins, actions, mtm);
    let (columns, background) = build_edge_box(page, height, &prefs.edge, actions, mtm);
    (fold_style, columns, background)
}

/// The Margins/Border/Edge page's "Fold Margin Style" box, at its left edge,
/// `height` being the page's: a radio button for each of
/// [`FOLD_MARGIN_CHOICES`]. Returns them.
fn build_fold_style_box(
    page: &NSView,
    height: f64,
    margins: MarginsConfig,
    actions: &Actions,
    mtm: MainThreadMarker,
) -> [Retained<NSButton>; FOLD_MARGIN_CHOICES.len()] {
    let inside = titled_box(
        FOLD_MARGIN_FRAME_TITLE,
        page,
        NSRect::new(
            NSPoint::new(0.0, height - FOLD_STYLE_BOX_HEIGHT),
            NSSize::new(EDITING_BOX_WIDTH, FOLD_STYLE_BOX_HEIGHT),
        ),
        mtm,
    );
    editing_radios(
        FOLD_MARGIN_CHOICES.map(|(title, _)| title),
        margins.fold_style_row(),
        FOLD_STYLE_TAG,
        &inside,
        (actions, sel!(codeppPrefsFoldStyle:)),
        mtm,
    )
}

/// A "Fold Margin Style" was chosen: draw the editor's margin in it, without
/// storing it.
pub(crate) fn fold_style_clicked(radio: &NSButton) {
    let Ok(row) = usize::try_from(radio.tag() - FOLD_STYLE_TAG) else {
        return;
    };
    let mut margins = MarginsConfig::default();
    margins.set_fold_style_row(row);
    with_state(|st| {
        let (shell, mut ui) = st.split();
        shell.preview_margins(&mut ui, margins);
    });
}

/// The rest of the Margins/Border/Edge page, right of the "Fold Margin
/// Style": a box with "Vertical Edge Settings" in its title, holding, top-down, a centred "?" whose tooltip is
/// [`EDGE_HELP`], the column field, [`EDGE_FIELD_LINES`] lines tall and
/// wrapping, and the "Background mode" checkbox, seeded from `cfg`. The
/// field's delegate is `actions`, whose `controlTextDidChange:` runs
/// [`edge_field_changed`] on every change and which makes Return start a
/// line; the checkbox's target is `actions` too, which runs
/// [`edge_background_clicked`]. The field shows AppKit's own blue focus
/// ring while it has the focus. Returns the field and the checkbox.
fn build_edge_box(
    page: &NSView,
    height: f64,
    cfg: &EdgeConfig,
    actions: &Actions,
    mtm: MainThreadMarker,
) -> (Retained<NSTextField>, Retained<NSButton>) {
    let x = EDITING_BOX_WIDTH + 2.0 * GAP;
    let inside = titled_box(
        EDGE_FRAME_TITLE,
        page,
        NSRect::new(
            NSPoint::new(x, 0.0),
            NSSize::new(page.frame().size.width - x, height),
        ),
        mtm,
    );
    let inner = inside.frame().size;
    let row_width = inner.width - 2.0 * BOX_PAD;
    let (help_y, field_y, check_y) = edge_rows(inner.height);
    let help = label(
        "?",
        (inner.width - HELP_WIDTH) / 2.0,
        help_y,
        HELP_WIDTH,
        mtm,
    );
    help.setAlignment(NSTextAlignment::Center);
    help.setToolTip(Some(&NSString::from_str(EDGE_HELP)));
    inside.addSubview(&help);

    let text = cfg.columns_text();
    let columns = NSTextField::initWithFrame(
        NSTextField::alloc(mtm),
        NSRect::new(
            NSPoint::new(BOX_PAD, field_y),
            NSSize::new(row_width, EDGE_FIELD_HEIGHT),
        ),
    );
    columns.setStringValue(&NSString::from_str(&text));
    columns.setBezelStyle(NSTextFieldBezelStyle::SquareBezel);
    // Several lines, wrapping at the field's width.
    columns.setUsesSingleLineMode(false);
    columns.setMaximumNumberOfLines(0);
    if let Some(cell) = columns.cell() {
        cell.setWraps(true);
        cell.setScrollable(false);
    }
    columns.setTag(EDGE_COLUMNS_TAG);
    // SAFETY: `Actions` outlives the dialog: the state holds it for the
    // process's life, and the delegate is a weak property besides.
    unsafe {
        columns.setDelegate(Some(ProtocolObject::from_ref(actions)));
    }
    inside.addSubview(&columns);

    let background = check_box(EDGE_BACKGROUND_MODE_LABEL, BOX_PAD, check_y, row_width, mtm);
    background.setState(isize::from(cfg.background_mode));
    background.setEnabled(edge_background_mode_applies(&text));
    background.setTag(EDGE_BACKGROUND_TAG);
    // SAFETY: a compile-time `sel!` literal that `Actions` implements, on
    // a target the state holds for the process's life.
    unsafe {
        background.setTarget(Some(actions));
        background.setAction(Some(sel!(codeppPrefsEdgeBackground:)));
    }
    inside.addSubview(&background);
    (columns, background)
}

/// Where the "?", the field and the checkbox sit in the edge box's
/// content view, `inner_height` tall: top-down a row each, a gap between,
/// as bottom edges in the content view's unflipped coordinates.
fn edge_rows(inner_height: f64) -> (f64, f64, f64) {
    let help_y = inner_height - BOX_PAD - ROW;
    let field_y = help_y - GAP - EDGE_FIELD_HEIGHT;
    (help_y, field_y, field_y - GAP - ROW)
}

/// Whether `control` is the edge field: the delegate's
/// `control:textView:doCommandBySelector:` makes Return start a line in it
/// only, a line break separating numbers as a space does.
pub(crate) fn is_edge_field(control: &NSControl) -> bool {
    control.tag() == EDGE_COLUMNS_TAG
}

/// "Background mode" was clicked: show the edge the page now holds.
pub(crate) fn edge_background_clicked(checkbox: &NSButton) {
    // SAFETY: as in `edge_field_changed`: the box's content view outlives
    // the click.
    let parent = unsafe { checkbox.superview() };
    let field = parent
        .and_then(|v| v.viewWithTag(EDGE_COLUMNS_TAG))
        .and_then(|v| v.downcast::<NSTextField>().ok());
    if let Some(field) = field {
        preview_edge(&field.stringValue().to_string(), checkbox.state() != 0);
    }
}

/// Show `columns` and `background_mode` on the editor at once; closing the
/// panel stores them.
fn preview_edge(columns: &str, background_mode: bool) {
    let mut edge = EdgeConfig::default();
    edge.set_columns_text(columns);
    edge.background_mode = background_mode;
    with_state(|st| {
        let (shell, mut ui) = st.split();
        shell.preview_vertical_edge(&mut ui, &edge);
    });
}

/// The column field's text changed: keep only what it takes
/// ([`filter_edge_text`]), with the caret after the same characters it
/// followed, and enable "Background mode" only while it names one column.
/// Putting the filtered text back changes nothing a second time. Any other
/// field whose delegate `Actions` is passes through untouched.
pub(crate) fn edge_field_changed(notification: &NSNotification) {
    let Some(field) = notification
        .object()
        .and_then(|o| o.downcast::<NSTextField>().ok())
    else {
        return;
    };
    if field.tag() != EDGE_COLUMNS_TAG {
        return;
    }
    let text = field.stringValue().to_string();
    let filtered = filter_edge_text(&text);
    if filtered != text {
        let editor = field.currentEditor();
        // The caret, in UTF-16 units as `NSText` counts them.
        let caret = editor
            .as_ref()
            .map_or(text.encode_utf16().count(), |e| e.selectedRange().location);
        let before =
            String::from_utf16_lossy(&text.encode_utf16().take(caret).collect::<Vec<u16>>());
        let at = filter_edge_text(&before).encode_utf16().count();
        field.setStringValue(&NSString::from_str(&filtered));
        if let Some(editor) = field.currentEditor() {
            editor.setSelectedRange(NSRange::new(at, 0));
        }
    }
    // SAFETY: `superview` is unsafe because the parent is not retained by
    // the child. The field is in the edge box's content view, which
    // holds it while it sends this notification, and the result is retained on return.
    let parent = unsafe { field.superview() };
    let checkbox = parent
        .and_then(|v| v.viewWithTag(EDGE_BACKGROUND_TAG))
        .and_then(|v| v.downcast::<NSButton>().ok());
    let background_mode = checkbox.as_ref().is_some_and(|c| c.state() != 0);
    if let Some(checkbox) = checkbox {
        checkbox.setEnabled(edge_background_mode_applies(&filtered));
    }
    preview_edge(&filtered, background_mode);
}

/// The Recent Files History page's rows, laid out top-down in `page`,
/// whose height is `height`.
fn build_history_page(
    page: &NSView,
    height: f64,
    cfg: &RecentFilesHistoryConfig,
    mtm: MainThreadMarker,
) -> HistoryControls {
    let width = page.frame().size.width;
    // Laid out top-down in *description*, bottom-up in coordinates:
    // `y` walks downward from the top edge, one row at a time.
    let mut y = height - ROW;

    // Negative-sense checkbox: checked means the feature is OFF
    // (`enabled == false`), matching N++'s and Win32's "Don't check at
    // launch time" wording. `read_back` inverts it symmetrically.
    let dont_check = check_box("Don't check at launch time", 0.0, y, width, mtm);
    dont_check.setState(isize::from(!cfg.enabled));
    page.addSubview(&dont_check);
    y -= ROW + GAP;

    let max_label = label(
        &format!("Max. number of entries (0 - {MAX_ENTRIES_LIMIT}):"),
        INDENT,
        y,
        240.0,
        mtm,
    );
    page.addSubview(&max_label);
    let max_entries = number_field(cfg.max_entries, INDENT + 248.0, y, mtm);
    page.addSubview(&max_entries);
    y -= ROW + GAP * 3.0;

    let display_label = label("Display:", 0.0, y, width, mtm);
    page.addSubview(&display_label);
    y -= ROW;

    let in_submenu = check_box("In Submenu", INDENT, y, width - INDENT, mtm);
    in_submenu.setState(isize::from(cfg.in_submenu));
    page.addSubview(&in_submenu);
    y -= ROW;

    // The three modes are radio buttons, and all three carry
    // [`Actions::codeppPrefsDisplayMode`] purely so AppKit groups them:
    // the click needs no handling, since the states are read back at
    // Close.
    //
    // **The shared action is load-bearing, not decoration**, and it was
    // measured rather than assumed after a reviewer read it as dead
    // wiring — a plausible reading, since `radio` sets no target, and
    // AppKit's headers document the grouping mechanism nowhere. Three
    // radio buttons in one superview, one pre-selected, then a click on
    // another: with the action they end `[0, 0, 1]`, without it
    // `[1, 0, 1]`. So a shared superview alone does *not* group them,
    // and dropping the action would let the dialog hold two modes at
    // once — which `read_back` would then resolve by precedence rather
    // than by what the user sees selected.
    let only_name = radio("Only File Name", INDENT, y, mtm);
    page.addSubview(&only_name);
    y -= ROW;
    let full_path = radio("Full File Name Path", INDENT, y, mtm);
    page.addSubview(&full_path);
    y -= ROW;
    let custom = radio("Customize Maximum Length:", INDENT, y, mtm);
    page.addSubview(&custom);
    let custom_length = number_field(cfg.custom_max_length, INDENT + 248.0, y, mtm);
    page.addSubview(&custom_length);
    y -= ROW;
    let hint = label(
        &format!("(1 - {CUSTOM_MAX_LENGTH_LIMIT})"),
        INDENT + 248.0,
        y,
        160.0,
        mtm,
    );
    page.addSubview(&hint);

    match cfg.display_mode {
        RecentFileDisplayMode::OnlyFileName => only_name.setState(1),
        RecentFileDisplayMode::FullPath => full_path.setState(1),
        RecentFileDisplayMode::CustomMaxLength => custom.setState(1),
    }

    HistoryControls {
        dont_check,
        in_submenu,
        max_entries,
        custom_length,
        only_name,
        custom,
    }
}

/// The Security page: one "Plugin panels" box holding the switch and what
/// it means — the Win32 pane's frame and wording. Returns the switch.
fn build_security_page(
    page: &NSView,
    height: f64,
    help: &NSTextField,
    verify: bool,
    mtm: MainThreadMarker,
) -> Retained<NSButton> {
    let width = page.frame().size.width;
    let frame = NSBox::initWithFrame(
        NSBox::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(width, height)),
    );
    frame.setTitle(&NSString::from_str("Plugin panels"));
    page.addSubview(&frame);
    // A titled box always has a content view; the box itself is the
    // fallback only so there is no panic path in a dialog.
    let inside: Retained<NSView> = frame
        .contentView()
        .unwrap_or_else(|| Retained::into_super(frame.clone()));
    let inner = inside.frame().size;
    let help_height = fit_to_width(help, inner.width - 2.0 * BOX_PAD);
    let (switch_y, help_y) = security_rows(inner.height, help_height);
    let switch = check_box(
        VERIFY_PANEL_COMMANDS_LABEL,
        BOX_PAD,
        switch_y,
        inner.width - 2.0 * BOX_PAD,
        mtm,
    );
    switch.setState(isize::from(verify));
    inside.addSubview(&switch);
    help.setFrameOrigin(NSPoint::new(BOX_PAD, help_y));
    inside.addSubview(help);
    switch
}

/// What a page with one pop-up shows: its box's title, the pop-up's
/// label, its items, which is selected, and whether it can be changed.
#[derive(Clone, Copy)]
struct PopupPage<'a> {
    title: &'a str,
    label: &'a str,
    items: &'a [&'a str],
    row: usize,
    enabled: bool,
}

/// A page with one box holding a labelled pop-up and what the field means
/// below it: the MISC. page's "Auto-updater" (disabled, showing the stored
/// choice, while this copy of Code++ cannot update itself) and the Dark
/// Mode page's "Appearance". Returns the pop-up.
fn build_popup_page(
    page: &NSView,
    height: f64,
    help: &NSTextField,
    spec: PopupPage<'_>,
    mtm: MainThreadMarker,
) -> Retained<NSPopUpButton> {
    /// Width of the label ahead of the pop-up.
    const LABEL_WIDTH: f64 = 100.0;
    /// Width of the pop-up, enough for its longest item.
    const POPUP_WIDTH: f64 = 140.0;

    let width = page.frame().size.width;
    let frame = NSBox::initWithFrame(
        NSBox::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(width, height)),
    );
    frame.setTitle(&NSString::from_str(spec.title));
    page.addSubview(&frame);
    // As in `build_security_page`: the box is the fallback only so that
    // there is no panic path in a dialog.
    let inside: Retained<NSView> = frame
        .contentView()
        .unwrap_or_else(|| Retained::into_super(frame.clone()));
    let inner = inside.frame().size;
    let help_height = fit_to_width(help, inner.width - 2.0 * BOX_PAD);
    // The pop-up's row takes the switch's place in the Security page's
    // layout, and the help text sits below it the same way.
    let (row_y, help_y) = security_rows(inner.height, help_height);
    // A label is `GAP` shorter than the pop-up's row, so it is raised by
    // half of that to sit level with the pop-up's text.
    inside.addSubview(&label(
        spec.label,
        BOX_PAD,
        row_y + GAP / 2.0,
        LABEL_WIDTH,
        mtm,
    ));
    let popup = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(mtm),
        NSRect::new(
            NSPoint::new(BOX_PAD + LABEL_WIDTH, row_y),
            NSSize::new(POPUP_WIDTH, ROW),
        ),
        false,
    );
    for title in spec.items {
        popup.addItemWithTitle(&NSString::from_str(title));
    }
    popup.selectItemAtIndex(isize::try_from(spec.row).unwrap_or(0));
    popup.setEnabled(spec.enabled);
    inside.addSubview(&popup);
    help.setFrameOrigin(NSPoint::new(BOX_PAD, help_y));
    inside.addSubview(help);
    popup
}

/// Where the switch and the help text sit in the box's content view,
/// `inner_height` tall: the switch a padding below the top, the text a
/// gap below the switch. Each is the bottom edge, in the content view's
/// unflipped coordinates. A box too short for the text puts it at the
/// bottom rather than below it — [`security_page_height`] sizes the page
/// so that does not happen.
fn security_rows(inner_height: f64, help_height: f64) -> (f64, f64) {
    let switch_y = inner_height - BOX_PAD - ROW;
    (switch_y, (switch_y - GAP - help_height).max(0.0))
}

/// A wrapping label of `text` in the small system font.
fn help_label(text: &str, mtm: MainThreadMarker) -> Retained<NSTextField> {
    let help = NSTextField::wrappingLabelWithString(&NSString::from_str(text), mtm);
    help.setFont(Some(&NSFont::systemFontOfSize(
        NSFont::smallSystemFontSize(),
    )));
    help
}

/// Wrap `label` at `width` and make it as tall as its text then needs;
/// returns that height.
fn fit_to_width(label: &NSTextField, width: f64) -> f64 {
    label.setPreferredMaxLayoutWidth(width);
    let height = label.fittingSize().height.ceil();
    label.setFrameSize(NSSize::new(width, height));
    height
}

/// The Security page's height for help text `help_height` tall: the
/// box's title and borders, its padding, the switch, a gap, the text.
fn security_page_height(help_height: f64) -> f64 {
    BOX_CHROME + 2.0 * BOX_PAD + ROW + GAP + help_height
}

/// Read the controls back into a config.
///
/// `previous` supplies any field the dialog does not edit, so a pane
/// that grows later cannot silently reset what it does not show.
/// Out-of-range and unparseable numbers fall back to the previous value
/// rather than to a constant: a user who typed nonsense meant to change
/// nothing, and `Shell::set_preferences` clamps again regardless.
fn read_back(
    controls: &HistoryControls,
    previous: &RecentFilesHistoryConfig,
) -> RecentFilesHistoryConfig {
    let mut out = previous.clone();
    out.enabled = controls.dont_check.state() == 0;
    out.in_submenu = controls.in_submenu.state() != 0;
    out.max_entries = parse_bounded(
        &controls.max_entries.stringValue().to_string(),
        0,
        MAX_ENTRIES_LIMIT,
    )
    .unwrap_or(previous.max_entries);
    out.custom_max_length = parse_bounded(
        &controls.custom_length.stringValue().to_string(),
        1,
        CUSTOM_MAX_LENGTH_LIMIT,
    )
    .unwrap_or(previous.custom_max_length);
    out.display_mode = display_mode_of(
        controls.only_name.state() != 0,
        controls.custom.state() != 0,
    );
    out
}

/// Which display mode two of the three radio states describe.
///
/// Pure, and tested, because it encodes the one thing about this dialog
/// that can be silently wrong: the third state is *implied*, so a
/// mis-ordered check reports Full Path for a Customize selection and the
/// user's max-length value is quietly ignored.
fn display_mode_of(only_name: bool, custom: bool) -> RecentFileDisplayMode {
    if only_name {
        RecentFileDisplayMode::OnlyFileName
    } else if custom {
        RecentFileDisplayMode::CustomMaxLength
    } else {
        RecentFileDisplayMode::FullPath
    }
}

/// Parse a decimal in `min..=max`, or `None` for anything else —
/// including a value out of range, which is not the same as a value to
/// be clamped: clamping a typo silently applies a number the user never
/// chose.
fn parse_bounded(text: &str, min: u32, max: u32) -> Option<u32> {
    let value: u32 = text.trim().parse().ok()?;
    (min..=max).contains(&value).then_some(value)
}

// --- small control constructors ---------------------------------------

fn label(text: &str, x: f64, y: f64, width: f64, mtm: MainThreadMarker) -> Retained<NSTextField> {
    let field = NSTextField::labelWithString(&NSString::from_str(text), mtm);
    field.setFrame(NSRect::new(
        NSPoint::new(x, y),
        NSSize::new(width, ROW - GAP),
    ));
    field
}

fn check_box(title: &str, x: f64, y: f64, width: f64, mtm: MainThreadMarker) -> Retained<NSButton> {
    let button = NSButton::initWithFrame(
        NSButton::alloc(mtm),
        NSRect::new(NSPoint::new(x, y), NSSize::new(width, ROW - GAP)),
    );
    button.setButtonType(NSButtonType::Switch);
    button.setTitle(&NSString::from_str(title));
    button
}

fn radio(title: &str, x: f64, y: f64, mtm: MainThreadMarker) -> Retained<NSButton> {
    let button = NSButton::initWithFrame(
        NSButton::alloc(mtm),
        NSRect::new(NSPoint::new(x, y), NSSize::new(236.0, ROW - GAP)),
    );
    button.setButtonType(NSButtonType::Radio);
    button.setTitle(&NSString::from_str(title));
    // Grouping only — see the call site for why this is required
    // rather than decorative.
    //
    // SAFETY: a compile-time `sel!` literal that `Actions` implements.
    // No target is set, so nothing is dispatched; AppKit reads the
    // selector to decide which buttons form one exclusive group.
    unsafe {
        button.setAction(Some(sel!(codeppPrefsDisplayMode:)));
    }
    button
}

fn number_field(value: u32, x: f64, y: f64, mtm: MainThreadMarker) -> Retained<NSTextField> {
    let field = NSTextField::initWithFrame(
        NSTextField::alloc(mtm),
        NSRect::new(NSPoint::new(x, y), NSSize::new(80.0, ROW - GAP)),
    );
    field.setStringValue(&NSString::from_str(&value.to_string()));
    field.setBezelStyle(NSTextFieldBezelStyle::RoundedBezel);
    field
}

/// Referenced so the grouping selector cannot be renamed out from under
/// [`radio`] without a compile error.
const _: fn(MainThreadMarker) -> Retained<Actions> = Actions::new;

/// The display-gated check `tests/cocoa_smoke.rs` runs.
#[cfg(debug_assertions)]
pub(crate) mod smoke {
    use super::{
        build_dialog, Actions, MainThreadMarker, NSIndexSet, NSTabView, NSTableCellView,
        NSTableView, NSView, Preferences, Retained,
    };

    /// The views Tab goes through from `table` until it is back there.
    fn tab_stops(table: &NSTableView) -> Vec<Retained<NSView>> {
        let mut stops: Vec<Retained<NSView>> = Vec::new();
        let mut from: &NSView = table;
        // More than the panel has, so a loop past the list ends as well.
        while stops.len() < 200 {
            // SAFETY: a view of the panel, which the caller holds.
            let next = unsafe { from.nextKeyView() }.expect("Tab goes nowhere");
            if std::ptr::eq(Retained::as_ptr(&next), &raw const ***table) {
                return stops;
            }
            stops.push(next);
            from = &stops[stops.len() - 1];
        }
        panic!("Tab does not come back to the category list");
    }

    /// See `crate::plugin::smoke_support::every_preferences_category_can_be_read`.
    pub(crate) fn every_category_can_be_read() {
        let mtm = MainThreadMarker::new().expect("the smoke binary owns the main thread");
        let actions = Actions::new(mtm);
        let (panel, controls) = build_dialog(&Preferences::default(), false, &actions, mtm);
        for check in &controls.editing.checks {
            assert!(
                check.intrinsicContentSize().width <= check.frame().size.width,
                "\"{}\" is cut off",
                check.title()
            );
        }
        let table = panel
            .initialFirstResponder()
            .and_then(|view| view.downcast::<NSTableView>().ok())
            .expect("the category list has the keyboard first");
        let tabs = panel
            .contentView()
            .and_then(|content| {
                let views = content.subviews();
                views
                    .iter()
                    .find_map(|view| view.downcast::<NSTabView>().ok())
            })
            .expect("the pages are in the panel");
        assert!(table.numberOfRows() > 0, "no categories");
        assert_eq!(table.numberOfRows(), tabs.numberOfTabViewItems());
        for row in 0..table.numberOfRows() {
            let name = tabs.tabViewItemAtIndex(row).label();
            let cell = table
                .viewAtColumn_row_makeIfNecessary(0, row, true)
                .and_then(|view| view.downcast::<NSTableCellView>().ok())
                .expect("a row has a cell");
            // SAFETY: the cell holds its label as a subview.
            let label = unsafe { cell.textField() }.expect("a cell has its label");
            assert_eq!(label.stringValue(), name);
            assert!(
                label.intrinsicContentSize().width <= label.frame().size.width
                    && label.frame().size.width <= cell.frame().size.width,
                "\"{name}\" is cut off"
            );
            table.selectRowIndexes_byExtendingSelection(
                &NSIndexSet::indexSetWithIndex(row.unsigned_abs()),
                false,
            );
            assert_eq!(
                tabs.selectedTabViewItem().map(|item| item.label()),
                Some(name.clone()),
                "row {row} brings up another page"
            );
            let page = tabs
                .selectedTabViewItem()
                .and_then(|item| item.view(mtm))
                .expect("a category has its page");
            let stops = tab_stops(&table);
            assert!(
                stops.iter().any(|view| view.isDescendantOf(&page)),
                "Tab does not reach \"{name}\""
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page as tall as [`security_page_height`] asks for keeps the help
    /// text clear of the switch and inside the box's padding, for any
    /// height of text rather than only today's — so the two functions
    /// cannot drift apart. What this cannot check is AppKit's own chrome;
    /// the box's is [`BOX_CHROME`], and the running dialog's frames were
    /// read back in-process: the switch and the text inside the box, apart.
    #[test]
    fn the_security_rows_fit_the_page_they_size() {
        for help_height in [0.0, 14.0, 42.0, 120.0] {
            let inner = security_page_height(help_height) - BOX_CHROME;
            let (switch_y, help_y) = security_rows(inner, help_height);
            assert!(
                help_y >= BOX_PAD,
                "{help_height} pt of text runs into the box's bottom padding"
            );
            assert!(
                help_y + help_height + GAP <= switch_y + 1e-9,
                "{help_height} pt of text runs into the switch"
            );
            assert!(
                switch_y + ROW + BOX_PAD <= inner + 1e-9,
                "the switch runs into the box's title"
            );
        }
    }

    /// The edge page's rows fit the box [`EDGE_PAGE_HEIGHT`] sizes, top
    /// to bottom without overlapping.
    #[test]
    fn the_edge_rows_fit_the_page_they_size() {
        let inner = EDGE_PAGE_HEIGHT - BOX_CHROME;
        let (help_y, field_y, check_y) = edge_rows(inner);
        assert!(help_y + ROW + BOX_PAD <= inner + 1e-9, "into the title");
        assert!(
            field_y + EDGE_FIELD_HEIGHT <= help_y + 1e-9,
            "the field into the \"?\""
        );
        const { assert!(EDGE_FIELD_HEIGHT >= 16.0 * 4.0, "four lines") };
        assert!(
            check_y + ROW <= field_y + 1e-9,
            "the checkbox into the field"
        );
        assert!(check_y >= BOX_PAD - 1e-9, "into the bottom padding");
        const { assert!(FOLD_STYLE_BOX_HEIGHT <= EDGE_PAGE_HEIGHT) };
    }

    #[test]
    fn display_mode_reads_the_implied_third_state() {
        assert_eq!(
            display_mode_of(true, false),
            RecentFileDisplayMode::OnlyFileName
        );
        assert_eq!(
            display_mode_of(false, true),
            RecentFileDisplayMode::CustomMaxLength
        );
        // Neither set is Full Path — the implied one.
        assert_eq!(
            display_mode_of(false, false),
            RecentFileDisplayMode::FullPath
        );
        // Both set cannot happen through the radio group, but if it ever
        // did, "Only File Name" wins rather than the answer depending on
        // evaluation order somewhere else.
        assert_eq!(
            display_mode_of(true, true),
            RecentFileDisplayMode::OnlyFileName
        );
    }

    #[test]
    fn out_of_range_and_nonsense_are_rejected_not_clamped() {
        assert_eq!(parse_bounded("5", 0, 30), Some(5));
        assert_eq!(parse_bounded("  7  ", 0, 30), Some(7));
        assert_eq!(parse_bounded("0", 0, 30), Some(0));
        assert_eq!(parse_bounded("30", 0, 30), Some(30));
        // Past the cap: rejected, so the caller keeps the old value.
        assert_eq!(parse_bounded("31", 0, 30), None);
        // Below the floor.
        assert_eq!(parse_bounded("0", 1, 40), None);
        // Not a number at all.
        assert_eq!(parse_bounded("", 0, 30), None);
        assert_eq!(parse_bounded("twelve", 0, 30), None);
        assert_eq!(parse_bounded("-1", 0, 30), None);
        assert_eq!(parse_bounded("3.5", 0, 30), None);
    }
}
