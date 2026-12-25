//! The menu bar and its handlers.
//!
//! Wired: File (New, Open, Open Containing Folder, Open in Default Viewer,
//! Open Folder as Workspace, Reload from Disk, Save, Save As, Save All,
//! Rename, Close, Close All, Close Multiple Documents, Move to Recycle Bin,
//! Load/Save Session, Print, recent files, Exit), Edit (Undo/Redo,
//! Cut/Copy/Paste/Delete, Select All),
//! Search (Find, Replace, Find Next/Previous, Go to), View (Show Symbol
//! with Whitespace, End of Line and Indent Guide, zoom, Word Wrap, the
//! panels, the other view, folding), Encoding (UTF-8 / UTF-8 BOM / UTF-16
//! LE·BE BOM, ANSI greyed), Language (Normal Text + the ~88
//! Lexilla-backed languages, letter-grouped, plus the User-Defined
//! language submenu) and ? (About). Still to come, tracked against the
//! Win32 parity list: Settings, Tools, Macro, Run, Plugins and Window.
//!
//! Accelerators match the Win32 backend's `CreateAcceleratorTableW`
//! block, which DESIGN.md §7.5 names as the source of truth for
//! hotkeys across all three platforms.

use std::path::{Path, PathBuf};

use codepp_shell::{OpenFileOutcome, UiPlatform};
use gtk::gdk::keys::constants as key;
use gtk::glib;
use gtk::glib::prelude::ToVariant;
use gtk::{gio, prelude::*};

use crate::state::with_state;
use crate::{
    close_active_tab, drain_shell, editor_is_pristine, rebind_active_view, refresh_tab_chrome,
    sync_tab_strip,
};

/// Menu item labels paired with the accelerator each one advertises.
/// Kept next to the handler wiring so a label and its shortcut cannot
/// drift apart.
struct Entry {
    label: &'static str,
    /// `None` for an item with no application accelerator — either it has
    /// no shortcut, or the key is left to Scintilla's own keymap (Delete
    /// forward-deletes there; the menu just exposes the command).
    accel: Option<(gtk::gdk::keys::Key, gtk::gdk::ModifierType)>,
    action: fn(),
}

/// The pieces [`build`] hands back: the strip that goes into the window,
/// and the main menu bar addressed by position.
pub struct MenuBarParts {
    /// The horizontal strip packed into the window: the main menu bar
    /// (expanding to fill) followed by the right-shortcut group. The
    /// menu-hide toggle flips *this* so both groups hide together, matching
    /// Win32 where the right shortcuts live on the one menu bar.
    pub row: gtk::Box,
    /// The main menu bar (File … ?). [`connect`] / [`submenu_at`] address it
    /// by position, so it is handed out separately from the strip.
    pub bar: gtk::MenuBar,
}

/// Build the menu bar and its right-edge shortcut group. Menu handlers are
/// attached separately by [`connect`] (they need the window state installed
/// first); the right-shortcut handlers are wired here — see
/// [`build_right_shortcuts`].
pub fn build() -> MenuBarParts {
    let bar = gtk::MenuBar::new();
    // Order mirrors Notepad++/Win32: File, Edit, Search, View, Encoding,
    // Language, Settings, Plugins, ?. "?" is N++'s Help menu; kept as-is
    // for parity. The menus Win32 has that GTK doesn't build yet (Tools,
    // Macro, Run, Window) are omitted, so Plugins sits directly after
    // Settings here — their absence just leaves a gap, not a mis-order.
    for title in [
        "_File",
        "_Edit",
        "_Search",
        "_View",
        "E_ncoding",
        "_Language",
        "Se_ttings",
        "_Plugins",
        "?",
    ] {
        let root = gtk::MenuItem::with_mnemonic(title);
        root.set_submenu(Some(&gtk::Menu::new()));
        bar.append(&root);
    }

    // The main bar expands to fill; the right-shortcut bar is packed to the
    // far end so its three glyphs hug the right edge — the deterministic GTK
    // equivalent of Win32's `MFT_RIGHTJUSTIFY` group (GTK 3's
    // `set_right_justified` only ever right-anchors a single item, so it
    // cannot group three).
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    row.pack_start(&bar, true, true, 0);
    row.pack_end(&build_right_shortcuts(), false, false, 0);

    MenuBarParts { row, bar }
}

/// The `＋ ▼ X` group pinned to the far right of the menu strip, mirroring
/// Win32's "right shortcuts": new untitled, open-files switcher, close
/// active tab. Rendered as a second `gtk::MenuBar` so the three appear as
/// native menu-bar entries — in this left-to-right order — flush right.
///
/// Handlers are wired here rather than in [`connect`]: they only close over
/// [`with_state`], which resolves the installed state at click time, so
/// `connect`'s "state must be installed first" constraint does not apply.
fn build_right_shortcuts() -> gtk::MenuBar {
    let bar = gtk::MenuBar::new();

    // + new untitled: ASCII '+' at 120%, so it looks about as tall as
    // the `X` beside it. U+FF0B FULLWIDTH PLUS SIGN was used for that
    // once, but few Linux UI fonts have it, and fontconfig then maps a CJK
    // fallback font for this one glyph: 2.5 MB PSS on a Cinnamon desktop
    // (DESIGN.md §7.4). Win32 draws the same 120% ASCII '+'.
    let new_item = gtk::MenuItem::new();
    let plus = gtk::Label::new(None);
    plus.set_markup("<span size=\"120%\">+</span>");
    new_item.add(&plus);
    new_item.set_tooltip_text(Some("New"));
    new_item
        .connect_activate(|_| crate::at_callback_boundary("menu:new_item:activate", (), on_new));
    bar.append(&new_item);

    // ▼ open-files switcher. Its submenu is rebuilt from the live tab list
    // on every open (`connect_show`); each row switches to that buffer.
    let list_item = gtk::MenuItem::with_label("\u{25BC}");
    list_item.set_tooltip_text(Some("Switch to open file"));
    let list_menu = gtk::Menu::new();
    list_menu.connect_show(|menu| {
        crate::at_callback_boundary("menu:list_menu:show", (), || populate_open_files_menu(menu));
    });
    list_item.set_submenu(Some(&list_menu));
    bar.append(&list_item);

    // X close active tab — the same handler as File → Close.
    let close_item = gtk::MenuItem::with_label("X");
    close_item.set_tooltip_text(Some("Close"));
    close_item.connect_activate(|_| {
        crate::at_callback_boundary("menu:close_item:activate", (), on_close);
    });
    bar.append(&close_item);

    bar
}

/// (Re)populate the `▼` open-files switcher from the live tab list. Rebuilt
/// on every open so it always matches `Shell`. Each row switches to its
/// buffer by stable id — robust to reordering, exactly as the tab strip's
/// close buttons are keyed (see the `tabs` module docs). The active buffer's
/// row is drawn checked. An empty list shows a single greyed placeholder.
///
/// Row labels deliberately use `tab_display_name` (custom-name / untitled-seq
/// aware, and sanitized) rather than Win32 `refresh_window_menu`'s raw
/// `path.file_name()` + numeric prefix: it is the same name the tab strip
/// and title show, so the switcher stays consistent with them. This is a
/// deliberate improvement over the Win32 label, not an oversight to "fix"
/// back to parity.
fn populate_open_files_menu(menu: &gtk::Menu) {
    for child in menu.children() {
        menu.remove(&child);
    }
    let rows = with_state(|st| {
        let active = st.shell.active_tab;
        st.shell
            .tabs
            .iter()
            .enumerate()
            .map(|(i, t)| (t.id, codepp_shell::tab_display_name(t), active == Some(i)))
            .collect::<Vec<_>>()
    })
    .unwrap_or_default();
    if rows.is_empty() {
        let empty = gtk::MenuItem::with_label("(no open files)");
        empty.set_sensitive(false);
        menu.append(&empty);
    } else {
        for (id, name, is_active) in rows {
            // `tab_display_name` already sanitizes control/bidi characters
            // for display, and `with_label` does not parse mnemonics, so the
            // filename reaches the menu verbatim and inert.
            let item = gtk::CheckMenuItem::with_label(&name);
            item.set_draw_as_radio(true);
            item.set_active(is_active);
            item.connect_activate(move |_| {
                crate::at_callback_boundary("menu:populate_open_files_menu:activate", (), || {
                    crate::select_tab_by_id(id);
                    // The switch's `NPPN_BUFFERACTIVATED`, before returning.
                    crate::drain_shell();
                });
            });
            menu.append(&item);
        }
    }
    menu.show_all();
}

/// Fetch a top-level menu's submenu by its position in the bar.
///
/// `build` populates the bar in a fixed order, so position is a stable
/// handle without threading each `gtk::Menu` through the state struct.
/// Returns `None` — logged — rather than panicking if the bar is not
/// the shape `build` produced, since a menu that fails to wire is a
/// degraded UI, not a crash.
fn submenu_at(bar: &gtk::MenuBar, index: usize, name: &str) -> Option<gtk::Menu> {
    let root = bar
        .children()
        .get(index)
        .and_then(|c| c.clone().downcast::<gtk::MenuItem>().ok());
    let Some(root) = root else {
        tracing::error!(index, name, "menu bar is missing a top-level item");
        return None;
    };
    let sub = root.submenu().and_then(|m| m.downcast::<gtk::Menu>().ok());
    if sub.is_none() {
        tracing::error!(name, "top-level menu item has no submenu");
    }
    sub
}

/// Populate every top-level menu and bind its accelerators.
///
/// Split from [`build`] so the window is fully constructed and the
/// state installed before any handler can possibly fire.
///
/// Accelerators mirror the Win32 backend's `CreateAcceleratorTableW`
/// block, DESIGN.md §7.5's source of truth. The edit shortcuts
/// (Undo/Cut/Copy/…) are live GTK accelerators here rather than left to
/// Scintilla's keymap as on Win32, but they route to the identical
/// `SCI_*` command, so the user-visible behaviour matches. GTK dispatches
/// a window accelerator before the focused widget, so exactly one action
/// fires — no double-undo — and the main window's only editable widget is
/// the Scintilla view, so the routing target is never ambiguous. The
/// modeless Find/Replace and modal Goto dialogs are separate windows with
/// their own focus, so their text entries keep their own Ctrl+C/V.
pub fn connect() {
    let Some((bar, window)) = with_state(|st| (st.menu_bar.clone(), st.window.clone())) else {
        return;
    };
    let accel = gtk::AccelGroup::new();
    window.add_accel_group(&accel);

    build_file_menu(&bar, &accel);
    build_edit_menu(&bar, &accel);
    build_search_menu(&bar, &accel);
    build_view_menu(&bar, &accel);
    connect_unfold_keys(&window);
    build_encoding_menu(&bar);
    build_language_menu(&bar, &window);
    build_settings_menu(&bar, &window);
    build_plugins_menu(&bar);
    build_help_menu(&bar, &accel, &window);
}

/// Build the Plugins menu. Contents are lazy: the first open loads every
/// pending plugin (deferred load — DESIGN.md §6.4) and the menu is rebuilt
/// from the loaded set on every open. The `show` handler itself runs no
/// plugin code; it hands the load to an idle — see
/// [`crate::plugin::on_plugins_menu_shown`]. A greyed placeholder shows
/// until the first open (and whenever no plugin is installed).
fn build_plugins_menu(bar: &gtk::MenuBar) {
    let Some(menu) = submenu_at(bar, 7, "Plugins") else {
        return;
    };
    menu.connect_show(|menu| {
        crate::at_callback_boundary("menu:plugins:show", (), || {
            crate::plugin::on_plugins_menu_shown(menu);
        });
    });
    let placeholder = gtk::MenuItem::with_label("No plugins loaded");
    placeholder.set_sensitive(false);
    menu.append(&placeholder);
    menu.show_all();
}

fn build_file_menu(bar: &gtk::MenuBar, accel: &gtk::AccelGroup) {
    let ctrl = gtk::gdk::ModifierType::CONTROL_MASK;
    let ctrl_shift = ctrl | gtk::gdk::ModifierType::SHIFT_MASK;
    // MOD1 is Alt. Save As is Ctrl+Alt+S (Win32 parity), which frees
    // Ctrl+Shift+S for Save All.
    let ctrl_alt = ctrl | gtk::gdk::ModifierType::MOD1_MASK;
    // Order mirrors Win32's File menu (`build_main_menu`): New, Open, Open
    // Folder as Workspace, Reload from Disk, Save, Save As, Save All, Rename,
    // Close, Close All. Open Folder as Workspace and Rename are plain `fn()`
    // actions, so they live in this array rather than as separate appends.
    let entries = [
        Entry {
            label: "_New",
            accel: Some((key::n, ctrl)),
            action: on_new,
        },
        Entry {
            label: "_Open…",
            accel: Some((key::o, ctrl)),
            action: on_open,
        },
        Entry {
            label: "Open Folder as _Workspace…",
            accel: None,
            action: crate::workspace::open_folder_flow,
        },
        Entry {
            label: "_Reload from Disk",
            accel: Some((key::r, ctrl)),
            action: on_reload,
        },
        Entry {
            label: "_Save",
            accel: Some((key::s, ctrl)),
            action: on_save,
        },
        Entry {
            label: "Save _As…",
            accel: Some((key::s, ctrl_alt)),
            action: on_save_as,
        },
        Entry {
            label: "Sa_ve All",
            accel: Some((key::S, ctrl_shift)),
            action: on_save_all,
        },
        Entry {
            label: "Rena_me…",
            accel: None,
            action: on_rename,
        },
        Entry {
            label: "_Close",
            accel: Some((key::w, ctrl)),
            action: on_close,
        },
        Entry {
            label: "Close A_ll",
            accel: Some((key::W, ctrl_shift)),
            action: on_close_all,
        },
    ];
    let Some(menu) = submenu_at(bar, 0, "File") else {
        return;
    };
    populate(&menu, accel, &entries);
    insert_open_containing_folder(&menu);
    insert_open_in_default_viewer(&menu);
    // Appends after Close All (the current last child), matching Win32's
    // placement directly below it.
    insert_close_multiple_documents(&menu);
    // Directly below Close Multiple Documents, before the session separator —
    // Win32's placement.
    insert_move_to_recycle_bin(&menu);
    menu.append(&gtk::SeparatorMenuItem::new());
    build_file_menu_lower(&menu, accel);
    menu.show_all();
}

/// Insert "Move to Recycle Bin" below Close Multiple Documents, matching
/// Win32. Moves the active buffer's on-disk file to the desktop Trash (the
/// freedesktop analogue of the Recycle Bin) after a confirmation, then closes
/// the buffer. Greyed while the active buffer is untitled — refreshed on
/// File-menu open — so it lives here rather than in the static `entries`
/// array.
fn insert_move_to_recycle_bin(menu: &gtk::Menu) {
    // Mnemonic on `b` (free in this flat File menu).
    let item = gtk::MenuItem::with_mnemonic("Move to Recycle _Bin");
    item.connect_activate(|_| {
        crate::at_callback_boundary(
            "menu:insert_move_to_recycle_bin:activate",
            (),
            on_move_to_recycle_bin,
        );
    });
    menu.append(&item);
    menu.connect_show(move |_| {
        crate::at_callback_boundary("menu:insert_move_to_recycle_bin:show", (), || {
            let has_path = with_state(|st| st.shell.active().is_some_and(|t| t.path.is_some()))
                .unwrap_or(false);
            item.set_sensitive(has_path);
        });
    });
}

/// File → Move to Recycle Bin: after confirming, move the active buffer's
/// on-disk file to the desktop Trash (`g_file_trash`) and close the buffer —
/// the GTK analogue of Win32's `SHFileOperation(FO_DELETE | FOF_ALLOWUNDO)`.
///
/// Order: confirm → trash → close (only on trash success). This deliberately
/// reverses Win32's close-then-trash: `g_file_trash` fails on filesystems with
/// no trash support (an NTFS mount, say), and trashing first means a failure
/// leaves the buffer open and the file intact instead of closing the tab out
/// from under a file that never moved. A no-op for an untitled buffer (also
/// greyed). The buffer's unsaved edits are discarded without a save prompt —
/// the user's confirmation is that consent.
pub(crate) fn on_move_to_recycle_bin() {
    // Snapshot the active buffer's stable id + on-disk path together.
    let Some((id, path)) = with_state(|st| {
        st.shell
            .active()
            .and_then(|t| t.path.clone().map(|p| (t.id, p)))
    })
    .flatten() else {
        return;
    };

    // Confirm — this discards the buffer's unsaved edits and moves the file.
    // `message_dialog` parents itself to the main window via `with_state`.
    let body = format!(
        "The file “{}” will be moved to the Recycle Bin (Trash) and this \
         document will be closed.\nContinue?",
        codepp_shell::sanitize_path_for_display(&path)
    );
    let resp = crate::message_dialog(
        gtk::MessageType::Question,
        gtk::ButtonsType::OkCancel,
        "Move to Recycle Bin",
        &body,
    );
    if resp != gtk::ResponseType::Ok {
        return;
    }

    // Guard the destructive step against a worker wake that activated a
    // different tab while the modal was up: only proceed if the active buffer
    // is still the one we prompted about. Keyed on the stable `Tab.id` (not the
    // path — ids are never reused, so this can't be fooled by a different tab
    // that happens to share the path). Abort otherwise — closing/trashing the
    // wrong buffer would be data loss.
    if !with_state(|st| st.shell.front_is_still(id, &path)).unwrap_or(false) {
        return;
    }

    // Told before anything is done to the file. A handler can move the
    // front too, so it is looked at once more.
    if let Some(announced) = with_state(|st| st.shell.begin_file_deletion(id)) {
        crate::plugin::deliver_sync(&announced);
    }
    if !with_state(|st| st.shell.front_is_still(id, &path)).unwrap_or(false) {
        tracing::warn!(
            id,
            "a plugin moved the front as a file was to be deleted; nothing done"
        );
        deletion_done(id, false);
        return;
    }

    // Trash FIRST, then close only on success — the reverse of Win32's order,
    // deliberately: `g_file_trash` fails on filesystems with no trash support
    // (e.g. an NTFS mount from a dual-boot Windows install, which has no
    // `.Trash-1000` directory), and closing the buffer before finding that out
    // would leave the user with the file still on disk but its tab gone. This
    // way a failed trash is a clean no-op: the buffer stays open, nothing is
    // lost, and the error explains why.
    //
    // `trash()` runs synchronously on the UI thread. Accepted: a
    // same-filesystem trash is a rename (effectively instant), the common case;
    // a cross-filesystem or slow-media trash (GVfs's copy+delete fallback)
    // could stall the UI briefly, tolerable for a single, user-initiated,
    // already-confirmed delete. `g_file_trash_async` is the lever if needed.
    if let Err(err) = gio::File::for_path(&path).trash(gio::Cancellable::NONE) {
        crate::message_dialog(
            gtk::MessageType::Error,
            gtk::ButtonsType::Ok,
            "Move to Recycle Bin failed",
            &codepp_shell::sanitize_str_for_display(&err.to_string()),
        );
        deletion_done(id, false);
        return;
    }

    // The file is gone; now close the buffer. Suppress the close path's save
    // prompt — the file and its edits are being discarded, so prompting to save
    // is nonsensical (Win32 does the same via SCI_SETSAVEPOINT). Only where the
    // view shows this buffer's document: otherwise the close asks.
    with_state(|st| {
        let doc = st
            .editor()
            .send(codepp_scintilla_sys::SCI_GETDOCPOINTER, 0, 0);
        if st.shell.front_document_is(doc) {
            st.editor()
                .send(codepp_scintilla_sys::SCI_SETSAVEPOINT, 0, 0);
        }
    });
    // SCI_SETSAVEPOINT re-enters `refresh_shown_dirty` synchronously via
    // `sci-notify` while the borrow above is held, so the cached `Tab.dirty`
    // isn't refreshed there. Refresh it now, with the borrow dropped, so
    // `confirm_discard_active` — which ORs the cache with `SCI_GETMODIFY` —
    // sees the buffer clean and skips the redundant "Save changes?" prompt.
    // Same resync `on_save` does after `mark_saved`.
    refresh_tab_chrome();
    // From both views, if it is in both: the close takes the place in front,
    // and has to be the last.
    crate::panes::leave_one_view();
    if !close_active_tab() {
        // The prompt is already suppressed, so the close declines here only on
        // a re-entrant `with_state` (vanishingly rare) or when a plugin moves
        // the front from inside `NPPN_FILEBEFORECLOSE`. The file is already
        // trashed, so the tab is left pointing at a deleted path — a later
        // Save would simply recreate it. Log rather than swallow it.
        tracing::warn!(
            ?path,
            "recycle-bin close declined after trash; buffer left open on a now-deleted path"
        );
    }
    deletion_done(id, true);
}

/// Tell plugins how the deletion announced to them went.
fn deletion_done(id: i32, deleted: bool) {
    with_state(|st| st.shell.file_deletion_done(id, deleted));
    crate::deliver_queued();
}

/// Append the "Close Multiple Documents" submenu after Close All, matching
/// Win32. The five variants each close a subset of tabs through
/// [`crate::close_multiple_documents`] (per-tab dirty prompt; Cancel aborts).
/// Each item is greyed independently on File-menu open via the shared
/// `Shell::can_close_multiple`, so the greying agrees with what the
/// close loop — driven by the same crate's `pick_next_close_target` — does.
fn insert_close_multiple_documents(menu: &gtk::Menu) {
    use codepp_shell::CloseMultiKind::{
        AllButActive, AllButPinned, AllToLeft, AllToRight, AllUnchanged,
    };
    // Labels + mnemonics (A / P / L / R / U) match Win32 and are scoped to
    // this popup, so they can't clash with the top-level File-menu mnemonics.
    let rows = [
        ("Close All but _Active Document", AllButActive),
        ("Close All but _Pinned Documents", AllButPinned),
        ("Close All To the _Left", AllToLeft),
        ("Close All To the _Right", AllToRight),
        ("Close All _Unchanged", AllUnchanged),
    ];
    let submenu = gtk::Menu::new();
    let mut items: Vec<(gtk::MenuItem, codepp_shell::CloseMultiKind)> = Vec::new();
    for (label, kind) in rows {
        let item = gtk::MenuItem::with_mnemonic(label);
        item.connect_activate(move |_| {
            crate::at_callback_boundary(
                "menu:insert_close_multiple_documents:activate",
                (),
                || {
                    crate::close_multiple_documents(kind);
                },
            );
        });
        submenu.append(&item);
        items.push((item, kind));
    }

    // Mnemonic on `u` — `_M`ultiple would clash with `Rena_me`, and it is the
    // only otherwise-unclaimed letter of the label in this flat File menu.
    let parent = gtk::MenuItem::with_mnemonic("Close M_ultiple Documents");
    parent.set_submenu(Some(&submenu));
    menu.append(&parent);

    // Grey each entry per the shared predicate whenever the File menu opens.
    menu.connect_show(move |_| {
        crate::at_callback_boundary("menu:insert_close_multiple_documents:show", (), || {
            with_state(|st| {
                for (item, kind) in &items {
                    item.set_sensitive(st.shell.can_close_multiple(*kind));
                }
            });
        });
    });
}

/// Which "Open Containing Folder" action to run on the active buffer.
#[derive(Clone, Copy)]
pub(crate) enum ContainingAction {
    /// Show the file selected (and scrolled into view) in the desktop file
    /// manager.
    FileManager,
    /// Open a terminal emulator with its working directory at the folder.
    Terminal,
    /// Root the workspace panel at the folder.
    Workspace,
}

/// Insert the "Open Containing Folder" submenu directly after Open, matching
/// Win32's order. The three actions are resolved against the active buffer at
/// click time — File Explorer selects the file, Terminal and Folder as
/// Workspace act on its parent directory. The whole submenu is greyed while
/// the active buffer has no on-disk parent (untitled), refreshed on File-menu
/// open — so it lives here rather than in the static `entries` array.
///
/// Win32's submenu is Explorer / cmd / PowerShell / — / Folder as Workspace;
/// the GTK equivalents are File Explorer and Terminal (there is no single
/// Windows-shell analogue), plus the shared Folder as Workspace.
fn insert_open_containing_folder(menu: &gtk::Menu) {
    let submenu = gtk::Menu::new();
    // Submenu mnemonics (E / T / W) are scoped to this popup, so they cannot
    // clash with the top-level File-menu mnemonics.
    let explorer = gtk::MenuItem::with_mnemonic("File _Explorer");
    explorer.connect_activate(|_| {
        crate::at_callback_boundary("menu:explorer:activate", (), || {
            open_containing(ContainingAction::FileManager);
        });
    });
    submenu.append(&explorer);
    let terminal = gtk::MenuItem::with_mnemonic("_Terminal");
    terminal.connect_activate(|_| {
        crate::at_callback_boundary("menu:terminal:activate", (), || {
            open_containing(ContainingAction::Terminal);
        });
    });
    submenu.append(&terminal);
    submenu.append(&gtk::SeparatorMenuItem::new());
    let workspace = gtk::MenuItem::with_mnemonic("Folder as _Workspace");
    workspace.connect_activate(|_| {
        crate::at_callback_boundary("menu:workspace:activate", (), || {
            open_containing(ContainingAction::Workspace);
        });
    });
    submenu.append(&workspace);

    // Mnemonic on `g` — `_C`ontaining would clash with `_Close`, and every
    // other letter of the label is already claimed in this flat File menu.
    let parent = gtk::MenuItem::with_mnemonic("Open Containin_g Folder");
    parent.set_submenu(Some(&submenu));
    // Position 2: after New (0) and Open (1); the ODV insert that follows
    // lands at 3, keeping New, Open, Open Containing Folder, Open in Default
    // Viewer, Open Folder as Workspace — Win32's order.
    menu.insert(&parent, 2);
    menu.connect_show(move |_| {
        crate::at_callback_boundary("menu:insert_open_containing_folder:show", (), || {
            let has_parent = with_state(|st| {
                st.shell
                    .active()
                    .and_then(|t| t.path.as_deref())
                    .and_then(Path::parent)
                    .is_some()
            })
            .unwrap_or(false);
            parent.set_sensitive(has_parent);
        });
    });
}

/// Run an "Open Containing Folder" action against the active buffer's file
/// (resolved now, at click time). A no-op for an untitled buffer or a path
/// with no parent — the submenu is also greyed in that state. File Explorer
/// acts on the file itself (to select it); Terminal and Folder as Workspace
/// act on its parent directory.
pub(crate) fn open_containing(action: ContainingAction) {
    let file = with_state(|st| st.shell.active().and_then(|t| t.path.clone())).flatten();
    let Some(file) = file else {
        return;
    };
    let Some(dir) = file.parent().map(Path::to_path_buf) else {
        return;
    };
    match action {
        ContainingAction::FileManager => show_file_in_manager(&file),
        ContainingAction::Terminal => open_terminal_in(&dir),
        ContainingAction::Workspace => crate::workspace::open_at(&dir),
    }
}

/// Timeout (ms) for the `ShowItems` D-Bus call before its fallback runs. The
/// call is asynchronous, so the UI never blocks regardless — this only bounds
/// how long a hung or absent file manager delays the folder-open fallback.
const SHOW_ITEMS_TIMEOUT_MS: i32 = 3000;

/// Show `file` selected — and scrolled into view — in the desktop file
/// manager, the Linux analogue of Win32's `explorer /select,`. Uses the
/// freedesktop `org.freedesktop.FileManager1.ShowItems` D-Bus method, which
/// Nautilus, Dolphin, Nemo, Caja, Thunar and `PCManFM` all implement.
///
/// The `ShowItems` call is asynchronous, so the GTK thread does not block on
/// the file manager itself (which may need D-Bus activation); only the
/// one-off `bus_get_sync` session-bus handshake is synchronous — a local
/// Unix-socket round trip in the sub-millisecond range, on par with the other
/// synchronous glib calls in this file. If the interface is unavailable or
/// the call errors, fall back to opening the *containing folder* (no
/// selection) with the default handler — every file manager handles that. The
/// URI is built by `filename_to_uri` (percent-escaped) and passed as method
/// data, never to a shell.
fn show_file_in_manager(file: &Path) {
    let Ok(uri) = glib::filename_to_uri(file, None) else {
        tracing::warn!(?file, "show in file manager: filename_to_uri failed");
        return;
    };
    // Captured for the async fallback (and the no-bus fallback below).
    let parent = file.parent().map(Path::to_path_buf);
    let window = with_state(|st| st.window.clone());

    let conn = match gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) {
        Ok(conn) => conn,
        Err(e) => {
            tracing::warn!(?e, "no session bus; opening the containing folder instead");
            open_containing_folder_fallback(parent.as_deref(), window.as_ref());
            return;
        }
    };
    let params = (vec![uri.to_string()], String::new()).to_variant();
    conn.call(
        Some("org.freedesktop.FileManager1"),
        "/org/freedesktop/FileManager1",
        "org.freedesktop.FileManager1",
        "ShowItems",
        Some(&params),
        None,
        gio::DBusCallFlags::NONE,
        SHOW_ITEMS_TIMEOUT_MS,
        gio::Cancellable::NONE,
        move |res| {
            if let Err(e) = res {
                tracing::warn!(
                    ?e,
                    "FileManager1.ShowItems failed; opening the folder instead"
                );
                open_containing_folder_fallback(parent.as_deref(), window.as_ref());
            }
        },
    );
}

/// Fallback for [`show_file_in_manager`]: open the containing folder itself
/// (no file selection) through the default handler — the same primitive as
/// Open in Default Viewer, on the directory.
fn open_containing_folder_fallback(dir: Option<&Path>, window: Option<&gtk::Window>) {
    let (Some(dir), Some(window)) = (dir, window) else {
        return;
    };
    match glib::filename_to_uri(dir, None) {
        Ok(uri) => open_uri(window, &uri),
        Err(e) => tracing::warn!(
            ?e,
            "open containing folder fallback: filename_to_uri failed"
        ),
    }
}

/// Launch a terminal emulator with its working directory at `dir`. Linux has
/// no single "open a terminal here" standard, so try a prioritised list of
/// the common emulators, each spawned with `dir` as its working directory —
/// the interactive shell it starts inherits that directory. The directory is
/// never passed as a command argument, so a folder name containing shell
/// metacharacters cannot inject anything (there is no shell in the chain).
/// The child is reaped in a detached thread so a closed terminal leaves no
/// zombie.
fn open_terminal_in(dir: &Path) {
    // `x-terminal-emulator` is the Debian/Ubuntu alternatives symlink to the
    // user's chosen terminal; the rest cover the common desktops.
    const TERMINALS: &[&str] = &[
        "x-terminal-emulator",
        "gnome-terminal",
        "konsole",
        "xfce4-terminal",
        "kitty",
        "alacritty",
        "xterm",
    ];
    for term in TERMINALS {
        if let Ok(mut child) = std::process::Command::new(term).current_dir(dir).spawn() {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return;
        }
    }
    tracing::warn!(
        ?dir,
        "open terminal: no known terminal emulator found on PATH"
    );
}

/// Insert "Open in Default Viewer" directly after Open, matching Win32's
/// order. Launches the active buffer's on-disk file with its OS-associated
/// application. Greyed while the active buffer has no path (untitled), so it
/// lives here rather than in the static `entries` array — its sensitivity is
/// refreshed on every File-menu open.
fn insert_open_in_default_viewer(menu: &gtk::Menu) {
    // Mnemonic on `e` — in this flat File menu `_f` clashes with the
    // "Recent _Files" submenu (shown when the In-Submenu recent-files pref is
    // on), `_D`efault with `Loa_d Session`, and `_V`iewer with `Sa_ve All`.
    let odv = gtk::MenuItem::with_mnemonic("Open in Default Vi_ewer");
    odv.connect_activate(|_| {
        crate::at_callback_boundary("menu:odv:activate", (), on_open_in_default_viewer);
    });
    // Position 3: after New (0), Open (1) and Open Containing Folder (2),
    // before Open Folder as Workspace.
    menu.insert(&odv, 3);
    menu.connect_show(move |_| {
        crate::at_callback_boundary("menu:insert_open_in_default_viewer:show", (), || {
            let has_path = with_state(|st| st.shell.active().is_some_and(|t| t.path.is_some()))
                .unwrap_or(false);
            odv.set_sensitive(has_path);
        });
    });
}

/// File → Open in Default Viewer: hand the active buffer's on-disk file to
/// the desktop's associated application, the GTK analogue of Win32's
/// `ShellExecuteW("open", path)`. `show_uri_on_window` routes a `file://`
/// URI through the default handler for its content type — no shell is
/// involved, and `filename_to_uri` escapes the path, so a filename with
/// shell metacharacters cannot inject anything (same envelope as Win32's
/// `"open"` verb). A no-op for an untitled buffer (also greyed); a missing
/// handler surfaces as a logged warning in `open_uri`.
pub(crate) fn on_open_in_default_viewer() {
    let Some((Some(path), window)) = with_state(|st| {
        (
            st.shell.active().and_then(|t| t.path.clone()),
            st.window.clone(),
        )
    }) else {
        return;
    };
    match glib::filename_to_uri(&path, None) {
        Ok(uri) => open_uri(&window, &uri),
        Err(e) => tracing::warn!(?e, "open_in_default_viewer: filename_to_uri failed"),
    }
}

/// The lower half of the File menu, below the first separator: Load/Save
/// Session, Print, the recent-files region (with its always-on Ctrl+Shift+T
/// binding), and Exit. Split out of [`build_file_menu`] purely for length.
fn build_file_menu_lower(menu: &gtk::Menu, accel: &gtk::AccelGroup) {
    let ctrl = gtk::gdk::ModifierType::CONTROL_MASK;
    let ctrl_shift = ctrl | gtk::gdk::ModifierType::SHIFT_MASK;

    // Session interchange (Notepad++-shape XML at a user-picked path,
    // distinct from the automatic session.xml restore). Enabled at all
    // times — Load prompts regardless of what's open; Save writes even a
    // zero-tab session. No accelerators, matching Win32.
    // Mnemonic on the `d` — `_L` is already claimed by `Close A_ll`'s `l`,
    // which this File menu is careful to avoid colliding with elsewhere.
    let load_session = gtk::MenuItem::with_mnemonic("Loa_d Session…");
    load_session.connect_activate(|_| {
        crate::at_callback_boundary("menu:load_session:activate", (), on_load_session);
    });
    menu.append(&load_session);
    let save_session = gtk::MenuItem::with_mnemonic("Save Sess_ion…");
    save_session.connect_activate(|_| {
        crate::at_callback_boundary("menu:save_session:activate", (), on_save_session);
    });
    menu.append(&save_session);
    menu.append(&gtk::SeparatorMenuItem::new());

    // Print the active buffer (Ctrl+P).
    let print = gtk::MenuItem::with_mnemonic("_Print…");
    print.add_accelerator("activate", accel, *key::p, ctrl, gtk::AccelFlags::VISIBLE);
    print.connect_activate(|_| {
        crate::at_callback_boundary("menu:print:activate", (), crate::print::show);
    });
    menu.append(&print);

    // Print Now: straight to the default printer, no dialog. Placed directly
    // below Print, mirroring Win32's print cluster. No ellipsis (it never
    // prompts) and no accelerator — matching Win32, where the "just print it"
    // action is menu-only so a stray Ctrl-chord can't fire a job by accident.
    // `N` matches the key Win32 uses (`Print &Now`), and inherits the same
    // collision Win32 has: `_New` already claims `N` in this flat menu, and
    // every other letter of "Print Now" is taken too (P=Print, O=Open,
    // R=Reload, W=Close/Workspace, I=Save Session, T=Restore). So the item is
    // click-reachable but not mnemonic-reachable — an accepted parity quirk,
    // not a free key.
    let print_now = gtk::MenuItem::with_mnemonic("Print _Now");
    print_now.connect_activate(|_| {
        crate::at_callback_boundary("menu:print_now:activate", (), crate::print::print_now);
    });
    menu.append(&print_now);

    // Ctrl+Shift+T (Restore Recent Closed File) is registered directly on the
    // accel group so it works from startup — the menu item that echoes it is
    // rebuilt inside the recent region (below), and a rebuilt item's binding
    // would only exist after the File menu had first been opened. The item
    // shows the hint via a display-only accel group (see `FILE_HINT_ACCEL`),
    // which never routes the key, so there is no double binding.
    accel.connect_accel_group(
        *key::T,
        ctrl_shift,
        gtk::AccelFlags::VISIBLE,
        |_, _, _, _| {
            crate::at_callback_boundary("menu:accel:accel_group", false, || {
                restore_recent_closed();
                true
            })
        },
    );
    let hint = gtk::AccelGroup::new();
    FILE_HINT_ACCEL.with(|h| *h.borrow_mut() = Some(hint));

    // The recent-files region — the numbered file list, then Restore Recent
    // Closed File / Open All / Empty — is rebuilt on every File-menu open: its
    // contents are dynamic, and its shape follows the Preferences "In Submenu"
    // setting (inline flat by default, or nested in a "Recent Files" submenu).
    // It is inserted just above this anchor separator, which sits directly
    // above Exit; see `rebuild_recent_region`. Matches Win32's placement of
    // the recent region after Print and its Restore/Open All/Empty order.
    let anchor = gtk::SeparatorMenuItem::new();
    menu.append(&anchor);
    RECENT_ANCHOR.with(|a| *a.borrow_mut() = Some(anchor));
    menu.connect_show(|menu| {
        crate::at_callback_boundary("menu:file:show", (), || rebuild_recent_region(menu));
    });

    // Exit stays at the bottom, with two accelerators, both in its hint as
    // on Win32: Ctrl+Q, and Alt+F4, the conventional close key (the window
    // manager typically also maps it to the window's delete path, which asks
    // to quit the same way). Through `request_quit`, never `quit` itself: a
    // click or key made inside a plugin's own main loop must wait for that
    // loop, as a close does.
    let exit = hinted_menu_item("E_xit", "Ctrl+Q / Alt+F4");
    for (keyval, mods) in [(key::q, ctrl), (key::F4, gtk::gdk::ModifierType::MOD1_MASK)] {
        exit.add_accelerator("activate", accel, *keyval, mods, gtk::AccelFlags::empty());
    }
    exit.connect_activate(|_| {
        crate::at_callback_boundary("menu:exit:activate", (), crate::request_quit);
    });
    menu.append(&exit);
}

thread_local! {
    /// The persistent separator anchoring the recent-files region's lower
    /// edge; the region is rebuilt just above it on each File-menu open.
    /// Set once by [`build_file_menu`].
    static RECENT_ANCHOR: std::cell::RefCell<Option<gtk::SeparatorMenuItem>> =
        const { std::cell::RefCell::new(None) };
    /// The region items inserted at the last rebuild, removed at the next.
    /// Tracked so a rebuild removes exactly what it added, leaving the
    /// static File-menu items untouched. Same discipline as Win32's
    /// `recent_count` bookkeeping in `rebuild_file_menu_recent_region`.
    static RECENT_REGION: std::cell::RefCell<Vec<gtk::Widget>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// A display-only accel group for the rebuilt Restore Recent Closed File
    /// item's `Ctrl+Shift+T` hint. Deliberately never added to any window, so
    /// `add_accelerator` on it renders the shortcut label without routing the
    /// key — the real, always-on binding is the persistent
    /// `connect_accel_group` in [`build_file_menu`]. Set once there.
    static FILE_HINT_ACCEL: std::cell::RefCell<Option<gtk::AccelGroup>> =
        const { std::cell::RefCell::new(None) };
}

/// Rebuild the recent-files region on the File menu, respecting the
/// Preferences "In Submenu" setting. Mirror of Win32's
/// `rebuild_file_menu_recent_region`: remove the previous region, then
/// insert the fresh one just above the anchor separator. Runs on every
/// File-menu `show`.
fn rebuild_recent_region(menu: &gtk::Menu) {
    // Remove exactly the widgets the previous rebuild inserted.
    RECENT_REGION.with(|r| {
        for w in r.borrow_mut().drain(..) {
            menu.remove(&w);
        }
    });

    let Some(anchor) = RECENT_ANCHOR.with(|a| a.borrow().clone()) else {
        return;
    };
    let anchor: gtk::Widget = anchor.upcast();
    let Some(base) = menu.children().iter().position(|c| *c == anchor) else {
        return;
    };

    let items = recent_region_items();
    for (offset, item) in items.iter().enumerate() {
        // Insert above the anchor; each prior insert pushed the anchor down
        // by one, so `base + offset` keeps the region ordered and contiguous.
        menu.insert(item, i32::try_from(base + offset).unwrap_or(i32::MAX));
    }
    // Hand ownership of the freshly-inserted widgets to the tracker so the
    // next rebuild can remove exactly these.
    RECENT_REGION.with(|r| *r.borrow_mut() = items);
    menu.show_all();
}

/// Build the recent-files region items for the current state + Preferences.
///
/// Layout mirrors Win32's `rebuild_file_menu_recent_region`: when the
/// feature is inactive the region is empty (so only the anchor separator
/// sits between Print and Exit); otherwise a leading separator is followed
/// by the numbered file list (formatted per the display mode), then — after
/// an inner separator when non-empty — Restore Recent Closed File / Open All
/// / Empty. With "In Submenu" on, all of that nests inside a single "Recent
/// Files" popup; off (the default) it is inlined flat on the File menu. The
/// region owns its leading separator so an inactive region never leaves two
/// adjacent separators above Exit.
fn recent_region_items() -> Vec<gtk::Widget> {
    let (recents, cfg) = with_state(|st| {
        (
            st.shell.visible_recent_files().to_vec(),
            st.shell.preferences.recent_files_history.clone(),
        )
    })
    .unwrap_or_default();

    // Feature off (unchecked, or a zero cap): render nothing — matching
    // Win32's `!cfg.is_active()` early return.
    if !cfg.is_active() {
        return Vec::new();
    }

    // Numbered file entries. `format!("{N}: {display}")` mirrors Win32's
    // `format_recent_menu_label` (its `&`-mnemonic is a Win32 accelerator
    // detail; the on-screen text is the same "N: name"). `with_label`, not
    // `with_mnemonic`: a filename's own `_` must not become an accelerator,
    // and the display string is already sanitised against hostile chars.
    let file_items: Vec<gtk::MenuItem> = recents
        .iter()
        .enumerate()
        .map(|(index, path)| {
            let label = format!(
                "{}: {}",
                index + 1,
                codepp_shell::sanitize_str_for_display(&cfg.display_path(path))
            );
            let item = gtk::MenuItem::with_label(&label);
            item.connect_activate(move |_| {
                crate::at_callback_boundary("menu:recent_region_items:activate", (), || {
                    open_recent_at(index);
                });
            });
            item
        })
        .collect();

    let has = !recents.is_empty();
    // Restore Recent Closed File, above Open All / Empty — Win32's order. Its
    // functional Ctrl+Shift+T lives on the accel group (see `build_file_menu`);
    // here it only carries the display-only hint accel so the shortcut shows.
    // Mnemonic on `t`, not `R` (which `_Reload from Disk` claims in the same
    // flat File menu), and it echoes the Ctrl+Shift+T shortcut.
    let restore = gtk::MenuItem::with_mnemonic("Res_tore Recent Closed File");
    restore.set_sensitive(has);
    if let Some(hint) = FILE_HINT_ACCEL.with(|h| h.borrow().clone()) {
        let ctrl_shift = gtk::gdk::ModifierType::CONTROL_MASK | gtk::gdk::ModifierType::SHIFT_MASK;
        restore.add_accelerator(
            "activate",
            &hint,
            *key::T,
            ctrl_shift,
            gtk::AccelFlags::VISIBLE,
        );
    }
    restore.connect_activate(|_| {
        crate::at_callback_boundary("menu:restore:activate", (), restore_recent_closed);
    });
    // No mnemonics on these two, matching Win32 (`inline_action_labels`) — and
    // it avoids an `O` clash with `_Open…` in the same flat menu.
    let open_all = gtk::MenuItem::with_label("Open All Recent Files");
    open_all.set_sensitive(has);
    open_all.connect_activate(|_| {
        crate::at_callback_boundary("menu:open_all:activate", (), open_all_recent);
    });
    let empty = gtk::MenuItem::with_label("Empty Recent Files List");
    empty.set_sensitive(has);
    empty
        .connect_activate(|_| crate::at_callback_boundary("menu:empty:activate", (), empty_recent));

    if cfg.in_submenu {
        let submenu = gtk::Menu::new();
        for it in &file_items {
            submenu.append(it);
        }
        if has {
            submenu.append(&gtk::SeparatorMenuItem::new());
        }
        submenu.append(&restore);
        submenu.append(&open_all);
        submenu.append(&empty);
        let parent = gtk::MenuItem::with_mnemonic("Recent _Files");
        parent.set_submenu(Some(&submenu));
        // The region owns its leading separator (Print sits above it) so an
        // inactive region leaves exactly one separator before Exit, never two.
        vec![gtk::SeparatorMenuItem::new().upcast(), parent.upcast()]
    } else {
        // Leading separator first — see the submenu branch's note.
        let mut out: Vec<gtk::Widget> = vec![gtk::SeparatorMenuItem::new().upcast()];
        out.extend(file_items.into_iter().map(Cast::upcast));
        if has {
            out.push(gtk::SeparatorMenuItem::new().upcast());
        }
        out.push(restore.upcast());
        out.push(open_all.upcast());
        out.push(empty.upcast());
        out
    }
}

/// Open the recent-files entry at `index` (removing it from the list — it
/// is now open, and will re-enter on its next close).
///
/// `index` is captured when the submenu is (re)built on show; the GTK main
/// loop is single-threaded, so the list cannot change between show and
/// click, and `take_recent_file_at` re-validates the bound anyway (`None`
/// out of range, never a panic).
pub(crate) fn open_recent_at(index: usize) {
    let path = with_state(|st| st.shell.take_recent_file_at(index)).flatten();
    if let Some(path) = path {
        open_paths(vec![path]);
    }
}

/// Ctrl+Shift+T / Restore Recent Closed File: reopen the most-recently
/// closed file.
pub(crate) fn restore_recent_closed() {
    let path = with_state(|st| st.shell.pop_last_recent_file()).flatten();
    if let Some(path) = path {
        open_paths(vec![path]);
    }
}

/// Open every recent file, most-recent first, emptying the list.
pub(crate) fn open_all_recent() {
    let paths = with_state(|st| st.shell.take_all_recent_files()).unwrap_or_default();
    open_paths(paths);
}

/// Drop every tracked recent path.
pub(crate) fn empty_recent() {
    with_state(|st| st.shell.clear_recent_files());
}

/// File → Rename. A saved buffer routes to Save As (a real on-disk move to
/// the chosen path); an untitled buffer gets a display-name change through
/// a small modal, matching Win32's two-branch behaviour.
pub(crate) fn on_rename() {
    let has_path =
        with_state(|st| st.shell.active().is_some_and(|t| t.path.is_some())).unwrap_or(false);
    if has_path {
        on_save_as();
        return;
    }
    // Untitled: prompt for a display name, seeded with the current one.
    let current = with_state(|st| {
        st.shell
            .active()
            .map(|t| (t.id, codepp_shell::tab_display_name(t)))
    })
    .flatten();
    let Some((id, current)) = current else {
        return;
    };
    if let Some(new_name) = prompt_rename(&current) {
        let changed = with_state(|st| st.shell.set_custom_name(id, &new_name)).unwrap_or(false);
        if changed {
            sync_tab_strip();
            refresh_tab_chrome();
            crate::deliver_queued();
        }
    }
}

/// Modal name prompt for renaming an untitled buffer, titled "Rename
/// Current Tab" (`codepp_shell::RENAME_TAB_TITLE`), as on Win32: the
/// entry sits in a frame whose caption, "New name", is centred on its top
/// line. Returns the entered text on OK (empty string clears the name back
/// to `new N`), `None` on Cancel.
fn prompt_rename(current: &str) -> Option<String> {
    let parent = with_state(|st| st.window.clone());
    let dialog = gtk::Dialog::with_buttons(
        Some(codepp_shell::RENAME_TAB_TITLE),
        parent.as_ref(),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[
            ("_OK", gtk::ResponseType::Accept),
            ("_Cancel", gtk::ResponseType::Cancel),
        ],
    );
    dialog.set_default_response(gtk::ResponseType::Accept);
    let content = dialog.content_area();
    content.set_spacing(6);
    content.set_margin_top(8);
    content.set_margin_bottom(8);
    content.set_margin_start(8);
    content.set_margin_end(8);
    let frame = gtk::Frame::new(Some(codepp_shell::RENAME_TAB_FIELD_LABEL));
    frame.set_label_align(0.5, 0.5);
    let entry = gtk::Entry::new();
    entry.set_text(current);
    entry.set_activates_default(true);
    entry.set_width_chars(32);
    entry.set_margin_top(6);
    entry.set_margin_bottom(10);
    entry.set_margin_start(10);
    entry.set_margin_end(10);
    frame.add(&entry);
    content.pack_start(&frame, false, false, 0);
    dialog.show_all();

    let result = if dialog.run() == gtk::ResponseType::Accept {
        Some(entry.text().to_string())
    } else {
        None
    };
    // SAFETY: created here, never handed out — same as the Goto dialog.
    unsafe {
        dialog.destroy();
    }
    result
}

/// State of Notepad++'s "Begin/End Select" feature. See
/// [`on_begin_end_select`] for the state machine and [`refresh_edit_menu`]
/// for the menu-side check + grey indicator. Lives on
/// [`crate::state::GtkUiState::select_mark`]; the Win32 backend carries
/// an equivalent [`SelectMarkMode`](../../ui_win32/src/lib.rs) enum,
/// deliberately duplicated rather than shared because the whole feature
/// is UI-mode state that never leaves its own backend.
///
/// The armed variants carry the originating tab's monotonic id (from
/// [`codepp_shell::Shell::allocate_buffer_id`], never reused) alongside
/// the anchor byte position. [`resolve_begin_end_step`] verifies both
/// against the active tab and its current document length before
/// applying the selection — a stale anchor from a closed / replaced /
/// shrunk buffer resolves to [`SelectStep::Invalidated`] and disarms
/// silently instead of feeding a nonsense range to `SCI_SETSEL`.
/// Same self-healing shape the tab-arm-commit fix uses (DESIGN.md §7.4,
/// `resolve_tab_arm_commit`).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum SelectMarkMode {
    /// No selection currently armed.
    None,
    /// Stream (contiguous) selection armed. `anchor` is the caret byte
    /// position at "Begin" time; `tab_id` is the [`codepp_shell::Tab`]
    /// id that was active then.
    Stream { anchor: isize, tab_id: i32 },
    /// Rectangular (column) selection armed. As above.
    Column { anchor: isize, tab_id: i32 },
}

/// Output of the Begin/End Select state machine. Kept as a plain enum so
/// [`resolve_begin_end_step`] can be a pure function of the four inputs
/// (current mode, pressed variant, active tab id, active doc length),
/// unit-testable without an editor widget or a GTK display. The handler
/// interprets each variant against the live editor.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(crate) enum SelectStep {
    /// Fresh first press — capture the current caret and arm the given
    /// variant.
    Begin { column: bool },
    /// Matching second press — apply `SCI_SETSEL(anchor, current)` in
    /// stream / rectangular mode and disarm.
    End { anchor: isize, column: bool },
    /// Armed variant matched, but the anchor is no longer valid for the
    /// current buffer (tab closed/replaced, buffer shrunk past the
    /// anchor). Silently disarm — no selection is applied. Prevents the
    /// clamped-but-wrong `SCI_SETSEL(stale_anchor, current)` outcome
    /// the security audit flagged as data-loss adjacent.
    Invalidated,
    /// Sibling variant is armed (Stream when Column pressed, or vice
    /// versa). Leave the arm alone — the greyed menu entry already
    /// blocks this via mouse, and on Win32 the accel-table still fires
    /// the `WM_COMMAND`, so the pure step exists to make both backends
    /// no-op symmetrically.
    Ignored,
}

/// Pure state transition for Begin/End Select. See [`SelectStep`] for
/// the four outputs. Broken out from the handler so the transition can
/// be tested exhaustively without spinning up a widget — matches the
/// `ui_win32::resolve_tab_arm_commit` precedent (DESIGN.md §7.4).
#[must_use]
pub(crate) fn resolve_begin_end_step(
    current: SelectMarkMode,
    press_column: bool,
    active_tab_id: i32,
    active_doc_length: isize,
) -> SelectStep {
    match (current, press_column) {
        (SelectMarkMode::None, column) => SelectStep::Begin { column },
        (SelectMarkMode::Stream { anchor, tab_id }, false) => {
            if tab_id == active_tab_id && anchor >= 0 && anchor <= active_doc_length {
                SelectStep::End {
                    anchor,
                    column: false,
                }
            } else {
                SelectStep::Invalidated
            }
        }
        (SelectMarkMode::Column { anchor, tab_id }, true) => {
            if tab_id == active_tab_id && anchor >= 0 && anchor <= active_doc_length {
                SelectStep::End {
                    anchor,
                    column: true,
                }
            } else {
                SelectStep::Invalidated
            }
        }
        (SelectMarkMode::Stream { .. } | SelectMarkMode::Column { .. }, _) => SelectStep::Ignored,
    }
}

thread_local! {
    /// The Edit menu's "Begin/End Select" `CheckMenuItem`, stashed at
    /// build time so [`refresh_edit_menu`] can flip its check and
    /// sensitivity in place. Same pattern as [`RECENT_ANCHOR`].
    static BEGIN_END_SELECT_ITEM: std::cell::RefCell<Option<gtk::CheckMenuItem>> =
        const { std::cell::RefCell::new(None) };
    /// The column-mode sibling of [`BEGIN_END_SELECT_ITEM`].
    static BEGIN_END_SELECT_COLUMN_ITEM: std::cell::RefCell<Option<gtk::CheckMenuItem>> =
        const { std::cell::RefCell::new(None) };
    /// Reentrancy guard for [`refresh_edit_menu`]. `set_active` on a
    /// `GtkCheckMenuItem` calls `gtk_menu_item_activate()` internally
    /// when the value actually changes, which re-emits `activate` and
    /// would re-enter [`on_begin_end_select`] mid-refresh — unbounded
    /// recursion, easily triggered by a tab switch on an armed mode.
    /// The handler bails while this is set. Same pattern as
    /// [`REFRESHING_MARKS`], which exists for the same reason on the
    /// Encoding / Language menus.
    static REFRESHING_EDIT_MENU_MARKS: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// The Edit menu — Win32's minimal Scintilla-backed set. Delete carries
/// no application accelerator: the Del key stays with Scintilla for
/// normal forward-delete; the menu item just exposes `SCI_CLEAR`.
///
/// Undo and Redo advertise their dual bindings (Ctrl+Z / Alt+Backspace,
/// Ctrl+Y / Ctrl+Shift+Z) via a custom hint label — `GtkAccelLabel` only
/// renders one binding per item, so the second is shown as static text.
/// All four keys are already routed by Scintilla's built-in keymap
/// (`KeyMap.cxx`), so the menu-level accelerator only needs to bind the
/// primary one for menu-driven activation; the secondary key reaches
/// Scintilla directly. Select All sits directly below Delete with no
/// separator between them, matching Notepad++'s Edit-menu layout.
///
/// Below Select All sit the two Begin/End Select entries (Ctrl+Shift+B
/// stream, Alt+Shift+B column). Each is a [`gtk::CheckMenuItem`] whose
/// check mark reflects [`crate::state::GtkUiState::select_mark`] — the
/// currently-armed variant paints checked and its sibling greys out
/// (GTK's `set_sensitive(false)` blocks both mouse click *and*
/// accelerator dispatch, which matches the intended UX). Handles are
/// stashed in [`BEGIN_END_SELECT_ITEM`] / `_COLUMN_ITEM` so
/// [`refresh_edit_menu`] can update them from anywhere.
fn build_edit_menu(bar: &gtk::MenuBar, accel: &gtk::AccelGroup) {
    let ctrl = gtk::gdk::ModifierType::CONTROL_MASK;
    let ctrl_shift = ctrl | gtk::gdk::ModifierType::SHIFT_MASK;
    let alt_shift = gtk::gdk::ModifierType::MOD1_MASK | gtk::gdk::ModifierType::SHIFT_MASK;
    let Some(menu) = submenu_at(bar, 1, "Edit") else {
        return;
    };
    append_dual_accel_edit_item(
        &menu,
        accel,
        "_Undo",
        "Ctrl+Z / Alt+Backspace",
        (key::z, ctrl),
        on_undo,
    );
    append_dual_accel_edit_item(
        &menu,
        accel,
        "_Redo",
        "Ctrl+Y / Ctrl+Shift+Z",
        (key::y, ctrl),
        on_redo,
    );
    menu.append(&gtk::SeparatorMenuItem::new());
    let clip = [
        Entry {
            label: "Cu_t",
            accel: Some((key::x, ctrl)),
            action: on_cut,
        },
        Entry {
            label: "_Copy",
            accel: Some((key::c, ctrl)),
            action: on_copy,
        },
        Entry {
            label: "_Paste",
            accel: Some((key::v, ctrl)),
            action: on_paste,
        },
        Entry {
            label: "_Delete",
            accel: None,
            action: on_delete,
        },
        Entry {
            label: "Select _All",
            accel: Some((key::a, ctrl)),
            action: on_select_all,
        },
    ];
    populate(&menu, accel, &clip);
    // Begin/End Select — CheckMenuItem so the "armed" state renders as
    // a check mark. Connect to `activate` (fires only on user click or
    // accelerator; not on programmatic `set_active`) so the state
    // machine below is the sole driver of `select_mark`, and any
    // corrective `set_active` call is a silent visual sync.
    let begin_end = gtk::CheckMenuItem::with_mnemonic("_Begin/End Select");
    begin_end.add_accelerator(
        "activate",
        accel,
        *key::b,
        ctrl_shift,
        gtk::AccelFlags::VISIBLE,
    );
    begin_end.connect_activate(|_| {
        crate::at_callback_boundary("menu:begin_end:activate", (), || on_begin_end_select(false));
    });
    menu.append(&begin_end);
    let begin_end_column = gtk::CheckMenuItem::with_mnemonic("Begin/End Select in Column _Mode");
    begin_end_column.add_accelerator(
        "activate",
        accel,
        *key::b,
        alt_shift,
        gtk::AccelFlags::VISIBLE,
    );
    begin_end_column.connect_activate(|_| {
        crate::at_callback_boundary("menu:begin_end_column:activate", (), || {
            on_begin_end_select(true);
        });
    });
    menu.append(&begin_end_column);
    BEGIN_END_SELECT_ITEM.with(|c| *c.borrow_mut() = Some(begin_end));
    BEGIN_END_SELECT_COLUMN_ITEM.with(|c| *c.borrow_mut() = Some(begin_end_column));
    // After a separator below the selection commands, where Notepad++ puts
    // it among submenus Code++ does not have yet.
    menu.append(&gtk::SeparatorMenuItem::new());
    menu.append(&build_eol_conversion_submenu());
    menu.show_all();
}

/// Edit → EOL Conversion, its rows from
/// [`codepp_shell::EOL_CONVERSION_ROWS`]. Each row converts the active tab
/// through [`convert_active_eol`]. The rows are made sensitive afresh each
/// time the submenu shows, from [`codepp_shell::Shell::eol_conversion_offered`]:
/// the row for the kind the buffer already has is greyed, as in
/// Notepad++, and every row while the tab's file is still loading. A
/// declined state read greys them all until the next show, which errs
/// towards doing nothing.
fn build_eol_conversion_submenu() -> gtk::MenuItem {
    let sub = gtk::Menu::new();
    let mut rows = Vec::with_capacity(codepp_shell::EOL_CONVERSION_ROWS.len());
    for (label, ending) in codepp_shell::EOL_CONVERSION_ROWS {
        // Plain labels, not mnemonics, as Notepad++'s carry none.
        let item = gtk::MenuItem::with_label(label);
        item.connect_activate(move |_| {
            crate::at_callback_boundary("menu:eol_conversion:activate", (), || {
                convert_active_eol(ending);
            });
        });
        sub.append(&item);
        rows.push((ending, item));
    }
    sub.connect_show(move |_| {
        crate::at_callback_boundary("menu:eol_conversion:show", (), || {
            for (ending, item) in &rows {
                let offered =
                    with_state(|st| st.shell.eol_conversion_offered(*ending)).unwrap_or(false);
                item.set_sensitive(offered);
            }
        });
    });
    let parent = gtk::MenuItem::with_mnemonic("_EOL Conversion");
    parent.set_submenu(Some(&sub));
    parent
}

/// Convert the active tab's line endings to `ending`, from Edit → EOL
/// Conversion ([`codepp_shell::Shell::convert_active_eol`], which also
/// repaints the status bar). The tab strip is repainted once the borrow
/// has ended: the conversion's own `SCN_SAVEPOINTLEFT` arrives from inside
/// the edit, while the borrow is held, where `with_state` declines it.
pub(crate) fn convert_active_eol(ending: codepp_core::Ending) {
    let converted = with_state(|st| {
        let (shell, mut ui) = st.split();
        shell.convert_active_eol(&mut ui, ending)
    }) == Some(true);
    if converted {
        crate::refresh_tab_chrome();
    }
}

/// Edit → EOL Conversion's wiring, which only a live run could see fail:
/// the rows are greyed on every show from the shell, and a row converts
/// through the shell and repaints the tab strip once the borrow has ended.
/// A repaint moved into the borrow compiles, and the conversion's dirty
/// marker then goes stale: the `sci-notify` it rests on is declined there.
#[cfg(test)]
mod eol_conversion_guard {
    use crate::source_scan::{
        block_after, code_only, fn_body, occurs_at_depth_one, strip_test_modules,
    };

    fn menu() -> String {
        strip_test_modules(&code_only(include_str!("menu.rs")))
    }

    #[test]
    fn a_row_converts_through_the_shell_and_repaints_after_the_borrow() {
        let body = fn_body(&menu(), "convert_active_eol");
        assert_eq!(
            body.matches("with_state(").count(),
            1,
            "a row takes the state once, for the conversion"
        );
        let borrow = block_after(&body, "with_state(|st| {");
        assert!(
            borrow.contains(".convert_active_eol(&mut ui, ending)"),
            "a row no longer converts through Shell::convert_active_eol"
        );
        for by_hand in [
            "convert_doc_eols",
            "set_buffer_eol_by_id",
            "SCI_CONVERTEOLS",
        ] {
            assert!(
                !body.contains(by_hand),
                "a row converts by hand (`{by_hand}`)"
            );
        }
        assert!(
            !borrow.contains("refresh_tab_chrome"),
            "the tab strip is repainted inside the borrow, where the dirty read is declined"
        );
        assert!(
            occurs_at_depth_one(&body, "if converted {")
                && occurs_at_depth_one(
                    &block_after(&body, "if converted {"),
                    "crate::refresh_tab_chrome();"
                ),
            "a conversion no longer repaints the tab strip once the borrow has ended"
        );
    }

    #[test]
    fn the_rows_are_greyed_from_the_shell_on_every_show() {
        let body = fn_body(&menu(), "build_eol_conversion_submenu");
        assert!(
            body.contains("in codepp_shell::EOL_CONVERSION_ROWS {"),
            "the rows no longer come from the shell's table"
        );
        let show = block_after(&body, "sub.connect_show(move |_| {");
        assert!(
            show.contains(".eol_conversion_offered(*ending)") && show.contains("set_sensitive("),
            "the submenu no longer greys its rows from the shell when it shows"
        );
    }
}

/// Toggle Begin/End Select for the active view. `column = false` is
/// stream mode (Ctrl+Shift+B); `true` is rectangular mode
/// (Alt+Shift+B).
///
/// Delegates the transition to [`resolve_begin_end_step`], then
/// interprets the resulting [`SelectStep`] against the live editor.
/// The step machine's tab-id + doc-length verification means an
/// anchor from a tab that was closed / replaced / reloaded-and-shrunk
/// resolves to [`SelectStep::Invalidated`] and disarms silently
/// rather than feeding a stale byte offset to `SCI_SETSEL`.
///
/// Guarded by [`REFRESHING_EDIT_MENU_MARKS`]: `set_active` on a
/// `GtkCheckMenuItem` calls `gtk_menu_item_activate()` internally when
/// the value actually changes, which re-emits `activate` and would
/// re-enter this handler mid-refresh. The guard makes such
/// reentrancy a no-op instead of an unbounded recursion; the earlier
/// audit caught a stack overflow triggered by a tab switch on an
/// armed mode driving exactly that reentrancy path.
pub(crate) fn on_begin_end_select(column: bool) {
    if REFRESHING_EDIT_MENU_MARKS.with(std::cell::Cell::get) {
        return;
    }
    with_state(|st| {
        let editor = st.editor();
        let active_tab_id = st.shell.active().map_or(-1, |t| t.id);
        let doc_length = editor.send(codepp_scintilla_sys::SCI_GETLENGTH, 0, 0);
        let step = resolve_begin_end_step(st.select_mark, column, active_tab_id, doc_length);
        st.select_mark = match step {
            SelectStep::Begin { column } => {
                let pos = editor.send(codepp_scintilla_sys::SCI_GETCURRENTPOS, 0, 0);
                if column {
                    SelectMarkMode::Column {
                        anchor: pos,
                        tab_id: active_tab_id,
                    }
                } else {
                    SelectMarkMode::Stream {
                        anchor: pos,
                        tab_id: active_tab_id,
                    }
                }
            }
            SelectStep::End { anchor, column } => {
                let current = editor.send(codepp_scintilla_sys::SCI_GETCURRENTPOS, 0, 0);
                let mode = if column {
                    codepp_scintilla_sys::SC_SEL_RECTANGLE
                } else {
                    codepp_scintilla_sys::SC_SEL_STREAM
                };
                // Order matters: Scintilla's `SCI_SETSEL` handler
                // (`Editor.cxx:6432-6445`) unconditionally forces
                // `sel.selType = stream` before applying the new
                // range, so a preceding `SCI_SETSELECTIONMODE` is
                // silently clobbered. Set the anchor/caret first,
                // then flip the selection mode — `SCI_SETSELECTIONMODE`
                // converts the *current* selection into the requested
                // shape (`Editor::SetSelectionMode` at
                // `Editor.cxx:6232`), which is what actually produces
                // a rectangular selection for column mode.
                //
                // `anchor` was gated `>= 0` by `resolve_begin_end_step`.
                #[allow(clippy::cast_sign_loss)]
                editor.send(codepp_scintilla_sys::SCI_SETSEL, anchor as usize, current);
                editor.send(codepp_scintilla_sys::SCI_SETSELECTIONMODE, mode as usize, 0);
                SelectMarkMode::None
            }
            SelectStep::Invalidated => SelectMarkMode::None,
            SelectStep::Ignored => st.select_mark,
        };
    });
    refresh_edit_menu();
}

/// Sync the two Begin/End Select `CheckMenuItem`s' check state and
/// sensitivity to whatever [`crate::state::GtkUiState::select_mark`]
/// currently holds. Called after every state change
/// ([`on_begin_end_select`], tab-switch reset) so the menu is always up
/// to date without needing a menu-open handler.
///
/// Sets [`REFRESHING_EDIT_MENU_MARKS`] around the `set_active` /
/// `set_sensitive` calls: the former re-emits `activate` when the
/// value flips, which would re-enter [`on_begin_end_select`]
/// synchronously (GTK 3's `gtk_check_menu_item_set_active` routes
/// through `gtk_menu_item_activate()`, not just `toggled`). The
/// handler bails while the guard is set — same shape as
/// [`refresh_view_indicators`]'s use of [`REFRESHING_MARKS`].
pub(crate) fn refresh_edit_menu() {
    let mode = with_state(|st| st.select_mark).unwrap_or(SelectMarkMode::None);
    let (stream_checked, column_checked, stream_enabled, column_enabled) = match mode {
        SelectMarkMode::None => (false, false, true, true),
        SelectMarkMode::Stream { .. } => (true, false, true, false),
        SelectMarkMode::Column { .. } => (false, true, false, true),
    };
    let _refreshing = crate::FlagGuard::set(&REFRESHING_EDIT_MENU_MARKS);
    BEGIN_END_SELECT_ITEM.with(|c| {
        if let Some(item) = c.borrow().as_ref() {
            item.set_active(stream_checked);
            item.set_sensitive(stream_enabled);
        }
    });
    BEGIN_END_SELECT_COLUMN_ITEM.with(|c| {
        if let Some(item) = c.borrow().as_ref() {
            item.set_active(column_checked);
            item.set_sensitive(column_enabled);
        }
    });
}

#[cfg(test)]
mod unfold_key_tests {
    use super::{unfold_key, unfold_modifiers};
    use codepp_shell::FoldTarget::{All, Level};
    use gtk::gdk::ModifierType as Mods;

    #[test]
    fn alt_shift_and_a_digit_unfold() {
        assert_eq!(unfold_key(u32::from(b'0')), Some(All));
        for level in 1..=8 {
            assert_eq!(unfold_key(u32::from(b'0' + level)), Some(Level(level)));
        }
        for other in [b'9', b'/', b'a']
            .map(u32::from)
            .into_iter()
            .chain([0xFF09])
        {
            assert_eq!(unfold_key(other), None, "{other:#x}");
        }
        let both = Mods::MOD1_MASK | Mods::SHIFT_MASK;
        assert!(unfold_modifiers(both));
        assert!(unfold_modifiers(
            both | Mods::LOCK_MASK | Mods::MOD2_MASK | Mods::META_MASK
        ));
        for state in [Mods::MOD1_MASK, Mods::SHIFT_MASK, both | Mods::CONTROL_MASK] {
            assert!(!unfold_modifiers(state), "{state:?}");
        }
    }
}

#[cfg(test)]
mod begin_end_select_step_tests {
    //! Exhaustive coverage of [`resolve_begin_end_step`]. Needs no GTK
    //! display, no editor widget and no `with_state`, so a regression in
    //! the state machine is caught by every Linux test run, display or
    //! none. Linux is the only target the crate builds for.
    use super::{resolve_begin_end_step, SelectMarkMode, SelectStep};

    const TAB: i32 = 5;
    const OTHER_TAB: i32 = 6;
    const DOC_LEN: isize = 200;

    #[test]
    fn none_plus_stream_press_arms_stream() {
        let step = resolve_begin_end_step(SelectMarkMode::None, false, TAB, DOC_LEN);
        assert_eq!(step, SelectStep::Begin { column: false });
    }

    #[test]
    fn none_plus_column_press_arms_column() {
        let step = resolve_begin_end_step(SelectMarkMode::None, true, TAB, DOC_LEN);
        assert_eq!(step, SelectStep::Begin { column: true });
    }

    #[test]
    fn stream_armed_matching_press_ends_when_anchor_in_range() {
        let step = resolve_begin_end_step(
            SelectMarkMode::Stream {
                anchor: 100,
                tab_id: TAB,
            },
            false,
            TAB,
            DOC_LEN,
        );
        assert_eq!(
            step,
            SelectStep::End {
                anchor: 100,
                column: false
            }
        );
    }

    #[test]
    fn column_armed_matching_press_ends_when_anchor_in_range() {
        let step = resolve_begin_end_step(
            SelectMarkMode::Column {
                anchor: 42,
                tab_id: TAB,
            },
            true,
            TAB,
            DOC_LEN,
        );
        assert_eq!(
            step,
            SelectStep::End {
                anchor: 42,
                column: true
            }
        );
    }

    #[test]
    fn tab_id_mismatch_invalidates_stream() {
        // High finding: user armed on tab A, closed A, active tab is now
        // B (fresh id). Second press must NOT apply the stale anchor.
        let step = resolve_begin_end_step(
            SelectMarkMode::Stream {
                anchor: 100,
                tab_id: OTHER_TAB,
            },
            false,
            TAB,
            DOC_LEN,
        );
        assert_eq!(step, SelectStep::Invalidated);
    }

    #[test]
    fn tab_id_mismatch_invalidates_column() {
        let step = resolve_begin_end_step(
            SelectMarkMode::Column {
                anchor: 100,
                tab_id: OTHER_TAB,
            },
            true,
            TAB,
            DOC_LEN,
        );
        assert_eq!(step, SelectStep::Invalidated);
    }

    #[test]
    fn anchor_past_doc_length_invalidates() {
        // Medium finding: reload shrank the file. Same tab id, but the
        // anchor now points past EOF — a raw SCI_SETSEL(anchor, current)
        // would clamp and select "current caret to EOF".
        let step = resolve_begin_end_step(
            SelectMarkMode::Stream {
                anchor: 1000,
                tab_id: TAB,
            },
            false,
            TAB,
            500,
        );
        assert_eq!(step, SelectStep::Invalidated);
    }

    #[test]
    fn negative_anchor_invalidates() {
        // Defensive: `SCI_GETCURRENTPOS` doesn't return negatives, but
        // the type is `isize` so guard the invariant here too.
        let step = resolve_begin_end_step(
            SelectMarkMode::Stream {
                anchor: -1,
                tab_id: TAB,
            },
            false,
            TAB,
            DOC_LEN,
        );
        assert_eq!(step, SelectStep::Invalidated);
    }

    #[test]
    fn anchor_at_exactly_doc_length_is_valid() {
        // Boundary — Scintilla treats the position one past the last
        // byte as valid (that's where the caret sits at end-of-buffer).
        let step = resolve_begin_end_step(
            SelectMarkMode::Stream {
                anchor: DOC_LEN,
                tab_id: TAB,
            },
            false,
            TAB,
            DOC_LEN,
        );
        assert_eq!(
            step,
            SelectStep::End {
                anchor: DOC_LEN,
                column: false
            }
        );
    }

    #[test]
    fn stream_armed_plus_column_press_is_ignored() {
        // Sibling variant pressed while other is armed. Menu greys the
        // sibling out, but Win32 accel-table still fires WM_COMMAND —
        // must leave the arm alone.
        let step = resolve_begin_end_step(
            SelectMarkMode::Stream {
                anchor: 100,
                tab_id: TAB,
            },
            true,
            TAB,
            DOC_LEN,
        );
        assert_eq!(step, SelectStep::Ignored);
    }

    #[test]
    fn column_armed_plus_stream_press_is_ignored() {
        let step = resolve_begin_end_step(
            SelectMarkMode::Column {
                anchor: 100,
                tab_id: TAB,
            },
            false,
            TAB,
            DOC_LEN,
        );
        assert_eq!(step, SelectStep::Ignored);
    }

    // Column-arm bounds parity with the Stream side above. The
    // `(Column, true)` arm duplicates the same anchor-range guard as
    // `(Stream, false)`, so both branches need identical boundary
    // coverage — otherwise a regression on the Column-arm bounds
    // check would go uncaught.
    #[test]
    fn column_anchor_past_doc_length_invalidates() {
        let step = resolve_begin_end_step(
            SelectMarkMode::Column {
                anchor: 1000,
                tab_id: TAB,
            },
            true,
            TAB,
            500,
        );
        assert_eq!(step, SelectStep::Invalidated);
    }

    #[test]
    fn column_negative_anchor_invalidates() {
        let step = resolve_begin_end_step(
            SelectMarkMode::Column {
                anchor: -1,
                tab_id: TAB,
            },
            true,
            TAB,
            DOC_LEN,
        );
        assert_eq!(step, SelectStep::Invalidated);
    }

    #[test]
    fn column_anchor_at_exactly_doc_length_is_valid() {
        let step = resolve_begin_end_step(
            SelectMarkMode::Column {
                anchor: DOC_LEN,
                tab_id: TAB,
            },
            true,
            TAB,
            DOC_LEN,
        );
        assert_eq!(
            step,
            SelectStep::End {
                anchor: DOC_LEN,
                column: true
            }
        );
    }
}

/// Append a menu item whose right-aligned shortcut hint is arbitrary
/// text (used by Undo / Redo, which each advertise two accelerators).
/// The primary accelerator is bound with `AccelFlags::empty()` — the
/// standard `GtkAccelLabel` hint would otherwise render on top of the
/// custom label. The secondary accelerator relies on Scintilla's own
/// keymap and needs no menu-level binding.
fn append_dual_accel_edit_item(
    menu: &gtk::Menu,
    accel: &gtk::AccelGroup,
    mnemonic: &str,
    hint: &str,
    primary: (gtk::gdk::keys::Key, gtk::gdk::ModifierType),
    action: fn(),
) {
    let item = hinted_menu_item(mnemonic, hint);
    item.connect_activate(move |_| {
        crate::at_callback_boundary("menu:append_dual_accel_edit_item:activate", (), action);
    });
    item.add_accelerator(
        "activate",
        accel,
        *primary.0,
        primary.1,
        gtk::AccelFlags::empty(),
    );
    menu.append(&item);
}

/// A menu item whose right-aligned shortcut hint is the text given, for
/// an item that names two accelerators: `GtkAccelLabel` shows one. The
/// caller binds the keys with `AccelFlags::empty()`, so that no second
/// hint is drawn, and connects `activate`.
///
/// The child is a plain `GtkBox` rather than a `GtkAccelLabel`: the
/// left `GtkLabel` handles the mnemonic (`set_use_underline` +
/// `set_mnemonic_widget` back onto the item, mirroring what
/// `MenuItem::with_mnemonic` sets up internally), and the right
/// `GtkLabel` carries the free-form hint text with the `accelerator`
/// CSS class so it picks up the same styling the sibling items get
/// from `GtkAccelLabel`.
fn hinted_menu_item(mnemonic: &str, hint: &str) -> gtk::MenuItem {
    let item = gtk::MenuItem::new();
    let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 24);
    let name = gtk::Label::new(None);
    name.set_use_underline(true);
    name.set_label(mnemonic);
    name.set_xalign(0.0);
    name.set_mnemonic_widget(Some(&item));
    let hint_label = gtk::Label::new(Some(hint));
    hint_label.set_xalign(1.0);
    hint_label.style_context().add_class("accelerator");
    hbox.pack_start(&name, true, true, 0);
    hbox.pack_end(&hint_label, false, false, 0);
    item.add(&hbox);
    item
}

fn build_search_menu(bar: &gtk::MenuBar, accel: &gtk::AccelGroup) {
    let none = gtk::gdk::ModifierType::empty();
    let ctrl = gtk::gdk::ModifierType::CONTROL_MASK;
    let shift = gtk::gdk::ModifierType::SHIFT_MASK;
    let entries = [
        Entry {
            label: "_Find…",
            accel: Some((key::f, ctrl)),
            action: crate::search::show_find,
        },
        Entry {
            label: "_Replace…",
            accel: Some((key::h, ctrl)),
            action: crate::search::show_replace,
        },
        Entry {
            label: "Find in _Files…",
            accel: Some((key::f, ctrl | shift)),
            action: crate::search::show_find_in_files,
        },
        Entry {
            label: "Find _Next",
            accel: Some((key::F3, none)),
            action: crate::search::find_next_repeat,
        },
        Entry {
            label: "Find _Previous",
            accel: Some((key::F3, shift)),
            action: crate::search::find_prev_repeat,
        },
        Entry {
            label: "_Go to…",
            accel: Some((key::g, ctrl)),
            action: crate::search::show_goto,
        },
    ];
    let Some(menu) = submenu_at(bar, 2, "Search") else {
        return;
    };
    populate(&menu, accel, &entries);
    menu.append(&gtk::SeparatorMenuItem::new());
    let styles = |(title, rows): (&str, [&str; 5]), run: fn(usize)| {
        let sub = gtk::Menu::new();
        for (style, label) in rows.into_iter().enumerate() {
            append_plain(&sub, label, move || run(style));
        }
        let parent = gtk::MenuItem::with_label(title);
        parent.set_submenu(Some(&sub));
        menu.append(&parent);
        sub
    };
    let (style_all, rows) = codepp_shell::STYLE_TOKEN_MENU;
    styles((style_all, rows), style_token);
    styles((codepp_shell::STYLE_ONE_TOKEN_TITLE, rows), style_one_token);
    let clear = styles(codepp_shell::CLEAR_STYLE_MENU, |style| {
        clear_token_styles(Some(style));
    });
    append_plain(&clear, codepp_shell::CLEAR_STYLES_ROW, || {
        clear_token_styles(None);
    });
    menu.show_all();
}

/// Append an item labelled `label`, taken literally, that runs `run`.
fn append_plain(menu: &gtk::Menu, label: &str, run: impl Fn() + 'static) -> gtk::MenuItem {
    let item = gtk::MenuItem::with_label(label);
    item.connect_activate(move |_| {
        crate::at_callback_boundary("menu:plain:activate", (), &run);
    });
    menu.append(&item);
    item
}

/// View → Focus on Another View, to the other view and back. The key goes to
/// the item, so it is dead while the item is greyed.
fn add_focus_other(menu: &gtk::Menu, accel: &gtk::AccelGroup) {
    menu.append(&gtk::SeparatorMenuItem::new());
    let focus_other = gtk::MenuItem::with_mnemonic("Focus on Another Vie_w");
    focus_other.add_accelerator(
        "activate",
        accel,
        *key::F8,
        gtk::gdk::ModifierType::empty(),
        gtk::AccelFlags::VISIBLE,
    );
    focus_other.connect_activate(|_| {
        crate::at_callback_boundary(
            "menu:focus_other:activate",
            (),
            crate::panes::focus_other_view,
        );
    });
    focus_other.set_sensitive(false);
    menu.append(&focus_other);
    VIEW_INDICATORS.with(|reg| reg.borrow_mut().menu_focus_other = Some(focus_other));
}

/// Have Alt+Shift and a digit unfold, as the menu says. GTK does not tell
/// them from Alt and the digit: to its accelerators Shift is what turns the
/// key into another character, and so no longer part of the chord. So this
/// goes by the character the key has without Shift, before they are asked.
fn connect_unfold_keys(window: &gtk::Window) {
    window.connect_key_press_event(|window, ev| {
        crate::at_callback_boundary("menu:unfold_keys", glib::Propagation::Proceed, || {
            let target = unfold_modifiers(ev.state()).then(|| {
                let keymap = gtk::gdk::Keymap::for_display(&window.display())?;
                let (keyval, ..) = keymap.translate_keyboard_state(
                    u32::from(ev.hardware_keycode()),
                    ev.state() - gtk::gdk::ModifierType::SHIFT_MASK,
                    i32::from(ev.group()),
                )?;
                unfold_key(keyval)
            });
            match target.flatten() {
                Some(target) => {
                    fold(target, false);
                    glib::Propagation::Stop
                }
                None => glib::Propagation::Proceed,
            }
        })
    });
}

/// Whether Alt and Shift are held without Ctrl or Super. Alt can come with
/// Meta too, and Caps Lock and Num Lock say nothing about the chord.
fn unfold_modifiers(state: gtk::gdk::ModifierType) -> bool {
    use gtk::gdk::ModifierType as Mods;
    let wanted = Mods::MOD1_MASK | Mods::SHIFT_MASK;
    state & (wanted | Mods::CONTROL_MASK | Mods::SUPER_MASK) == wanted
}

/// What Alt+Shift and the key with that character unfold.
fn unfold_key(keyval: u32) -> Option<codepp_shell::FoldTarget> {
    use codepp_editor::folding::{FoldTarget, FOLD_LEVELS};
    match u8::try_from(keyval.checked_sub(u32::from(b'0'))?).ok()? {
        0 => Some(FoldTarget::All),
        level if level <= FOLD_LEVELS => Some(FoldTarget::Level(level)),
        _ => None,
    }
}

/// View → Show Symbol, at the top of the menu and so above the zoom entries.
fn add_show_symbol(menu: &gtk::Menu, view: codepp_core::session::ViewSettings) {
    let symbols = gtk::Menu::new();
    let whitespace = add_check(
        &symbols,
        "Show White_space",
        view.show_whitespace,
        on_show_whitespace,
    );
    let eol = add_check(&symbols, "Show _End of Line", view.show_eol, on_show_eol);
    let guides = add_check(
        &symbols,
        "Show _Indent Guide",
        view.indent_guide,
        on_indent_guide,
    );
    let parent = gtk::MenuItem::with_mnemonic("Show S_ymbol");
    parent.set_submenu(Some(&symbols));
    menu.insert(&parent, 0);
    menu.insert(&gtk::SeparatorMenuItem::new(), 1);
    VIEW_INDICATORS.with(|reg| {
        let mut reg = reg.borrow_mut();
        reg.menu_show_whitespace = Some(whitespace);
        reg.menu_show_eol = Some(eol);
        reg.menu_indent_guide = Some(guides);
    });
}

/// View → the folding commands, on Notepad++'s keys.
fn add_fold_commands(menu: &gtk::Menu, accel: &gtk::AccelGroup) {
    use codepp_editor::folding::{FoldTarget, FOLD_LEVELS};
    use gtk::gdk::ModifierType as Mods;
    let (ctrl, alt, shift) = (Mods::CONTROL_MASK, Mods::MOD1_MASK, Mods::SHIFT_MASK);
    let add = |menu: &gtk::Menu, label: &str, (key, mods), (target, contract)| {
        let item = append_plain(menu, label, move || fold(target, contract));
        item.add_accelerator("activate", accel, key, mods, gtk::AccelFlags::VISIBLE);
    };
    // A digit's key has the digit's own number.
    let digit = |n: u8| u32::from(b'0' + n);
    menu.append(&gtk::SeparatorMenuItem::new());
    let keys = [
        (digit(0), alt),
        (digit(0), alt | shift),
        (*key::f, ctrl | alt),
        (*key::f, ctrl | alt | shift),
    ];
    for ((label, target, contract), keys) in codepp_shell::FOLD_MENU.into_iter().zip(keys) {
        add(menu, label, keys, (target, contract));
    }
    for (title, contract) in codepp_shell::FOLD_LEVEL_MENUS {
        let sub = gtk::Menu::new();
        // Its keys show in it only with the group they are in.
        sub.set_accel_group(Some(accel));
        let mods = if contract { alt } else { alt | shift };
        for level in 1..=FOLD_LEVELS {
            let command = (FoldTarget::Level(level), contract);
            add(&sub, &level.to_string(), (digit(level), mods), command);
        }
        let parent = gtk::MenuItem::with_label(title);
        parent.set_submenu(Some(&sub));
        menu.append(&parent);
    }
}

/// Fold `target` in the view in front, or unfold it. On a copy of the handle,
/// with no borrow held: the view notifies as it folds.
pub(crate) fn fold(target: codepp_shell::FoldTarget, contract: bool) {
    if let Some(editor) = with_state(|st| st.editor()) {
        editor.fold(target, contract);
    }
}

fn build_view_menu(bar: &gtk::MenuBar, accel: &gtk::AccelGroup) {
    let ctrl = gtk::gdk::ModifierType::CONTROL_MASK;
    let zoom = [
        Entry {
            label: "Zoom _In",
            accel: Some((key::plus, ctrl)),
            action: on_zoom_in,
        },
        Entry {
            label: "Zoom _Out",
            accel: Some((key::minus, ctrl)),
            action: on_zoom_out,
        },
        Entry {
            label: "_Restore Default Zoom",
            accel: Some((key::_0, ctrl)),
            action: on_zoom_reset,
        },
    ];
    let Some(menu) = submenu_at(bar, 3, "View") else {
        return;
    };
    populate(&menu, accel, &zoom);
    // Ctrl+= is the same physical key as Ctrl++ on most layouts (+ is
    // Shift+=), so accept it for Zoom In too — matching how Win32 treats
    // VK_OEM_PLUS.
    if let Some(zoom_in) = menu.children().first() {
        zoom_in.add_accelerator(
            "activate",
            accel,
            *key::equal,
            ctrl,
            gtk::AccelFlags::VISIBLE,
        );
    }
    menu.append(&gtk::SeparatorMenuItem::new());
    // Seed the check items from the persisted View toggles. This runs while
    // the menu bar is built — *before* `restore_session` has loaded
    // session.xml into the shell — so `saved_view_settings` still returns
    // defaults here and these seeds are provisional. The authoritative
    // application to the live editor and the final check/toolbar state both
    // happen post-load in `apply_saved_view_settings` + `refresh_view_indicators`
    // (see `crate::run`), which is why nothing is pushed to the editor here.
    let view = with_state(|st| st.shell.saved_view_settings()).unwrap_or_default();
    let ww = add_check(&menu, "_Word Wrap", view.word_wrap, on_word_wrap);
    // Register the checks so `refresh_view_indicators` can keep them in
    // step with the toolbar toggles, and re-sync every time the menu opens
    // (a toolbar toggle may have changed a setting since it last showed).
    VIEW_INDICATORS.with(|reg| reg.borrow_mut().menu_word_wrap = Some(ww));
    add_show_symbol(&menu, view);

    // Folder as Workspace toggle. Unlike the three checks above it does
    // not track editor state, so it stays out of `VIEW_INDICATORS`; the
    // workspace module owns its own check↔toolbar↔panel sync (guarded
    // against the `set_active` feedback loop by `workspace::syncing`).
    menu.append(&gtk::SeparatorMenuItem::new());
    let workspace = gtk::CheckMenuItem::with_mnemonic("Folder as Works_pace");
    workspace.connect_toggled(|it| {
        crate::at_callback_boundary("menu:workspace:toggled", (), || {
            if crate::workspace::syncing() {
                return;
            }
            crate::workspace::set_visible(it.is_active());
        });
    });
    menu.append(&workspace);
    crate::workspace::register_menu_check(workspace);

    // Document Map toggle. Like the workspace toggle it tracks a panel's
    // visibility rather than an editor setting, so it owns its own
    // check↔toolbar↔panel sync (guarded against the `set_active` feedback
    // loop by `docmap::syncing`) and stays out of `VIEW_INDICATORS`.
    let docmap = gtk::CheckMenuItem::with_mnemonic("Document _Map");
    docmap.connect_toggled(|it| {
        crate::at_callback_boundary("menu:docmap:toggled", (), || {
            if crate::docmap::syncing() {
                return;
            }
            crate::docmap::set_visible(it.is_active());
        });
    });
    menu.append(&docmap);
    crate::docmap::register_menu_check(docmap);

    add_focus_other(&menu, accel);
    add_fold_commands(&menu, accel);

    // Recovery action: reset the window to its default size, centred and
    // un-maximized. A plain action item (not a toggle) for when the
    // window ends up in an awkward state — e.g. dragged mostly
    // off-screen, or restored onto a monitor that has since changed.
    menu.append(&gtk::SeparatorMenuItem::new());
    let reset_window = gtk::MenuItem::with_mnemonic("Restore _Default Window Size");
    reset_window.connect_activate(|_| {
        crate::at_callback_boundary(
            "menu:reset_window:activate",
            (),
            crate::restore_default_window_size,
        );
    });
    menu.append(&reset_window);

    menu.connect_show(|_| {
        crate::at_callback_boundary("menu:build_view_menu:show", (), refresh_view_indicators);
    });
    menu.show_all();
}

/// View → Show Symbol, over the state `panes`' display scenario installs.
#[cfg(test)]
pub(crate) mod symbol_display_tests {
    use codepp_scintilla_sys::{SCI_GETINDENTATIONGUIDES, SC_IV_NONE};
    use codepp_shell::Pane;

    use super::*;

    pub(crate) fn show_symbol_and_the_toolbar_agree() {
        let accel = gtk::AccelGroup::new();
        let bar = with_state(|st| {
            // The window keeps the group for as long as the items need it.
            st.window.add_accel_group(&accel);
            st.menu_bar.clone()
        });
        let bar = bar.expect("the state");
        build_view_menu(&bar, &accel);
        let rows = submenu_at(&bar, 3, "View")
            .expect("the View menu")
            .children();
        let row = |at: usize| rows[at].clone().downcast::<gtk::MenuItem>().expect("a row");
        assert_eq!(row(0).label().as_deref(), Some("Show S_ymbol"));
        assert_eq!(row(2).label().as_deref(), Some("Zoom _In"));
        let symbols = row(0).submenu().and_downcast::<gtk::Menu>();
        let checks = symbols.expect("its submenu").children().into_iter();
        let checks: Vec<_> = checks
            .map(|c| c.downcast::<gtk::CheckMenuItem>().expect("a check"))
            .collect();
        let [whitespace, eol, guides] = &checks[..] else {
            panic!("{} entries", checks.len());
        };
        whitespace.activate();
        let view = || with_state(|st| st.shell.saved_view_settings()).expect("the state");
        assert!(view().show_whitespace && !view().show_eol);
        eol.activate();
        assert!(view().show_whitespace && view().show_eol);
        on_show_all_chars(false);
        assert!(!whitespace.is_active() && !eol.is_active());
        let button = gtk::ToggleToolButton::new();
        button.connect_toggled(|b| on_indent_guide(b.is_active()));
        VIEW_INDICATORS.with(|reg| reg.borrow_mut().tb_indent_guide = Some(button.clone()));

        let shown = || {
            let of = |st: &crate::state::GtkUiState, pane| {
                let view = st.view(pane).expect("a view");
                view.send(SCI_GETINDENTATIONGUIDES, 0, 0) != SC_IV_NONE.cast_signed()
            };
            with_state(|st| Pane::BOTH.map(|pane| of(st, pane))).expect("the state")
        };
        assert_eq!((shown(), guides.is_active()), ([false; 2], false));
        guides.activate();
        assert_eq!((shown(), button.is_active()), ([true; 2], true));
        button.set_active(false);
        assert_eq!((shown(), guides.is_active()), ([false; 2], false));
        VIEW_INDICATORS.with(|reg| reg.borrow_mut().tb_indent_guide = None);
    }
}

// --- Encoding menu ----------------------------------------------------

thread_local! {
    /// True while a menu's `show` handler is re-syncing its check marks.
    /// The programmatic `set_active` used there can re-fire an item's
    /// `activate`; the apply handlers bail when this is set so a refresh
    /// never re-applies the language/encoding it is merely *reflecting*.
    ///
    /// Deliberately shared by both the Encoding and Language menus: they
    /// run on the one GTK main thread and their show/activate sequences
    /// never interleave, so one flag is enough. A future third menu reusing
    /// it must hold that same "never concurrently refreshing" property.
    static REFRESHING_MARKS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };

    /// The View-toggle indicators that must agree with the live editor:
    /// the View menu's check items and the toolbar's toggle buttons.
    /// One [`refresh_view_indicators`] reads the editor and sets all of
    /// them, so a setting reads the same whether the user toggled it from
    /// the menu or the toolbar. Populated as the View menu and the toolbar
    /// are built; empty until then.
    static VIEW_INDICATORS: std::cell::RefCell<ViewIndicators> =
        const { std::cell::RefCell::new(ViewIndicators::new()) };
}

/// Handles to every widget that reflects a View toggle. See
/// [`VIEW_INDICATORS`].
struct ViewIndicators {
    menu_word_wrap: Option<gtk::CheckMenuItem>,
    menu_show_whitespace: Option<gtk::CheckMenuItem>,
    menu_show_eol: Option<gtk::CheckMenuItem>,
    menu_indent_guide: Option<gtk::CheckMenuItem>,
    /// Focus on Another View, live while there is another view to go to.
    menu_focus_other: Option<gtk::MenuItem>,
    tb_word_wrap: Option<gtk::ToggleToolButton>,
    tb_show_all_chars: Option<gtk::ToggleToolButton>,
    tb_indent_guide: Option<gtk::ToggleToolButton>,
}

impl ViewIndicators {
    const fn new() -> Self {
        Self {
            menu_word_wrap: None,
            menu_show_whitespace: None,
            menu_show_eol: None,
            menu_indent_guide: None,
            menu_focus_other: None,
            tb_word_wrap: None,
            tb_show_all_chars: None,
            tb_indent_guide: None,
        }
    }
}

/// Register the toolbar's functional view-toggle buttons so
/// [`refresh_view_indicators`] can keep them in step with the editor and
/// the menu checks. Called by [`crate::toolbar::build_toolbar`].
pub(crate) fn register_toolbar_view_toggles(
    word_wrap: gtk::ToggleToolButton,
    show_all_chars: gtk::ToggleToolButton,
    indent_guide: gtk::ToggleToolButton,
) {
    VIEW_INDICATORS.with(|reg| {
        let mut reg = reg.borrow_mut();
        reg.tb_word_wrap = Some(word_wrap);
        reg.tb_show_all_chars = Some(show_all_chars);
        reg.tb_indent_guide = Some(indent_guide);
    });
}

/// Grey View → Focus on Another View unless both views are shown. Its key,
/// F8, goes dead with it.
pub(crate) fn refresh_focus_other() {
    let live = with_state(|st| st.shell.other_pane_to_focus().is_some()).unwrap_or(false);
    VIEW_INDICATORS.with(|reg| {
        if let Some(item) = &reg.borrow().menu_focus_other {
            item.set_sensitive(live);
        }
    });
}

/// Set every View-toggle indicator from the live editor state, so the
/// menu checks and toolbar toggles always agree regardless of which
/// surface changed a setting.
///
/// Guarded by [`REFRESHING_MARKS`]: `set_active` re-fires an item's
/// toggled/activate signal, and the toggle handlers bail while this is set
/// so a refresh never re-applies the setting it is merely reflecting. The
/// editor is the source of truth — Show All Characters is on only when
/// both whitespace and EOL display are on, matching Win32.
pub(crate) fn refresh_view_indicators() {
    use codepp_scintilla_sys::{
        SCI_GETINDENTATIONGUIDES, SCI_GETVIEWEOL, SCI_GETVIEWWS, SCI_GETWRAPMODE, SCWS_INVISIBLE,
        SC_IV_NONE, SC_WRAP_NONE,
    };
    let Some((wrap, ws, eol, indent)) = with_state(|st| {
        let e = &st.editor();
        (
            e.send(SCI_GETWRAPMODE, 0, 0) != SC_WRAP_NONE as isize,
            e.send(SCI_GETVIEWWS, 0, 0) != SCWS_INVISIBLE as isize,
            e.send(SCI_GETVIEWEOL, 0, 0) != 0,
            e.send(SCI_GETINDENTATIONGUIDES, 0, 0) != SC_IV_NONE as isize,
        )
    }) else {
        return;
    };
    let _refreshing = crate::FlagGuard::set(&REFRESHING_MARKS);
    VIEW_INDICATORS.with(|reg| {
        let reg = reg.borrow();
        if let Some(i) = &reg.menu_word_wrap {
            i.set_active(wrap);
        }
        if let Some(i) = &reg.menu_show_whitespace {
            i.set_active(ws);
        }
        if let Some(i) = &reg.menu_show_eol {
            i.set_active(eol);
        }
        if let Some(i) = &reg.menu_indent_guide {
            i.set_active(indent);
        }
        if let Some(b) = &reg.tb_word_wrap {
            b.set_active(wrap);
        }
        if let Some(b) = &reg.tb_show_all_chars {
            b.set_active(ws && eol);
        }
        if let Some(b) = &reg.tb_indent_guide {
            b.set_active(indent);
        }
    });
}

/// Build the Encoding menu: the four wired Unicode save targets plus a
/// greyed ANSI row, mirroring `ui_win32`. Selecting one flips the active
/// tab's save encoding — a metadata change realised on the next save,
/// since Scintilla always holds UTF-8 in memory — and repaints the status
/// bar. Each row is a radio-drawn `CheckMenuItem`, re-synced to the active
/// encoding every time the menu opens (`connect_show`). ANSI stays
/// disabled because `codepp_core::Encoding` has no ANSI variant yet — the
/// same reason it is greyed on Win32.
fn build_encoding_menu(bar: &gtk::MenuBar) {
    let Some(menu) = submenu_at(bar, 4, "Encoding") else {
        return;
    };
    let rows: [(&str, Option<codepp_core::Encoding>); 5] = [
        ("_ANSI", None),
        ("UTF-_8 (no BOM)", Some(codepp_core::Encoding::Utf8)),
        ("UTF-8 with _BOM", Some(codepp_core::Encoding::Utf8Bom)),
        ("UTF-16 _LE BOM", Some(codepp_core::Encoding::Utf16LeBom)),
        ("UTF-16 B_E BOM", Some(codepp_core::Encoding::Utf16BeBom)),
    ];
    let mut items: Vec<(codepp_core::Encoding, gtk::CheckMenuItem)> = Vec::new();
    for (label, enc) in rows {
        let item = gtk::CheckMenuItem::with_mnemonic(label);
        item.set_draw_as_radio(true);
        match enc {
            None => item.set_sensitive(false),
            Some(e) => {
                let apply = e.clone();
                item.connect_activate(move |_| {
                    crate::at_callback_boundary("menu:build_encoding_menu:activate", (), || {
                        apply_encoding(apply.clone());
                    });
                });
                items.push((e, item.clone()));
            }
        }
        menu.append(&item);
    }
    menu.connect_show(move |_| {
        crate::at_callback_boundary("menu:build_encoding_menu:show", (), || {
            let active = with_state(|st| st.shell.active().map(|t| t.encoding.clone())).flatten();
            set_encoding_marks(&items, active.as_ref());
        });
    });
    menu.show_all();
}

/// Apply a chosen save encoding to the active buffer, then repaint the
/// status bar. Skips the work while a `show`-driven mark refresh is in
/// flight (see [`REFRESHING_MARKS`]).
pub(crate) fn apply_encoding(encoding: codepp_core::Encoding) {
    if REFRESHING_MARKS.with(std::cell::Cell::get) {
        return;
    }
    let changed = with_state(|st| st.shell.set_buffer_encoding(encoding)).unwrap_or(false);
    if changed {
        refresh_active_status();
    }
}

/// Set the encoding menu's radio marks. Both the BOM and detected-no-BOM
/// UTF-16 encodings mark the single BOM row, matching `ui_win32`; an
/// unfamiliar `Other(_)` leaves no mark (the "unknown encoding" cue).
fn set_encoding_marks(
    items: &[(codepp_core::Encoding, gtk::CheckMenuItem)],
    active: Option<&codepp_core::Encoding>,
) {
    let _refreshing = crate::FlagGuard::set(&REFRESHING_MARKS);
    for (enc, item) in items {
        item.set_active(active.is_some_and(|a| same_encoding_family(a, enc)));
    }
}

/// Whether `active` should light up the menu row for `item` — treating the
/// detected no-BOM UTF-16 variants as the same family as their BOM rows.
fn same_encoding_family(active: &codepp_core::Encoding, item: &codepp_core::Encoding) -> bool {
    use codepp_core::Encoding::{Utf16Be, Utf16BeBom, Utf16Le, Utf16LeBom, Utf8, Utf8Bom};
    matches!(
        (active, item),
        (Utf8, Utf8)
            | (Utf8Bom, Utf8Bom)
            | (Utf16LeBom | Utf16Le, Utf16LeBom)
            | (Utf16BeBom | Utf16Be, Utf16BeBom)
    )
}

// --- Language menu ----------------------------------------------------

/// Notepad++'s community UDL collection, opened by the Language menu's
/// User-Defined-language submenu. Compile-time constant — no user string
/// reaches the URI handler. Matches `ui_win32`'s `UDL_COLLECTION_URL`.
pub(crate) const UDL_COLLECTION_URL: &str =
    "https://github.com/notepad-plus-plus/userDefinedLanguages";

/// Build the Language menu from `codepp_core::lang::LANG_TABLE`, mirroring
/// Notepad++/`ui_win32`: "Normal Text" on top, a separator, then the ~88
/// languages alphabetically — a run of two or more sharing an uppercased
/// first letter collapses into a letter submenu, a lone letter stays a
/// flat item — then a separator and the "User-Defined language" submenu.
/// Each language is a radio-drawn `CheckMenuItem` whose click applies that
/// `LangType`; the active language's mark is re-synced on menu open.
fn build_language_menu(bar: &gtk::MenuBar, window: &gtk::Window) {
    let Some(menu) = submenu_at(bar, 5, "Language") else {
        return;
    };
    let table = codepp_core::lang::LANG_TABLE;
    let mut items: Vec<(i32, gtk::CheckMenuItem)> = Vec::new();

    // [0] is pinned to Normal Text — top-level, then a separator.
    if let Some(first) = table.first() {
        items.push(add_lang_item(
            &menu,
            first.menu_label,
            first.lang.as_npp_id(),
        ));
    }
    menu.append(&gtk::SeparatorMenuItem::new());

    // [1..] is alphabetical by `menu_label`; group same-first-letter runs.
    let rest = &table[1..];
    let mut i = 0;
    while i < rest.len() {
        let letter = first_letter(rest[i].menu_label);
        let mut j = i + 1;
        while j < rest.len() && first_letter(rest[j].menu_label) == letter {
            j += 1;
        }
        if j - i == 1 {
            items.push(add_lang_item(
                &menu,
                rest[i].menu_label,
                rest[i].lang.as_npp_id(),
            ));
        } else {
            let sub = gtk::Menu::new();
            for e in &rest[i..j] {
                items.push(add_lang_item(&sub, e.menu_label, e.lang.as_npp_id()));
            }
            let parent = gtk::MenuItem::with_label(&letter.to_string());
            parent.set_submenu(Some(&sub));
            menu.append(&parent);
        }
        i = j;
    }

    menu.append(&gtk::SeparatorMenuItem::new());
    let udl_entry = build_udl_submenu(window);
    menu.append(&udl_entry);

    // Everything appended so far is the fixed prefix. Loaded UDLs are
    // spliced in below it on every open (they live in a dynamic id space
    // and are not in `LANG_TABLE`, so nothing detects them by extension —
    // the only way to select one is to pick it here). Captured rather than
    // hard-coded because the count depends on how `LANG_TABLE`'s labels
    // happen to group into letters.
    //
    // A plugin's lexer gets a row the first open after its plugin loads,
    // into its letter submenu or among the top-level rows, which moves the
    // "User-Defined language" entry down: the UDL rows start after wherever
    // it is now.
    let lexer_rows: std::rc::Rc<std::cell::RefCell<Vec<(i32, gtk::CheckMenuItem)>>> =
        std::rc::Rc::default();
    menu.connect_show(move |menu| {
        crate::at_callback_boundary("menu:build_language_menu:show", (), || {
            add_plugin_lexer_rows(menu, &mut lexer_rows.borrow_mut());
            let fixed_count = menu
                .children()
                .iter()
                .position(|c| c == udl_entry.upcast_ref::<gtk::Widget>())
                .map_or(menu.children().len(), |p| p + 1);
            // Rebuild the UDL rows first so freshly-added rows get marked in the
            // same pass — GTK marks from a captured item list, unlike Cocoa's
            // `validateMenuItem:` which reads live state per item.
            let mut all = items.clone();
            all.extend(lexer_rows.borrow().iter().cloned());
            all.extend(rebuild_udl_rows(menu, fixed_count));
            let active = with_state(|st| st.shell.active().map(|t| t.lang.as_npp_id())).flatten();
            set_language_marks(&all, active);
        });
    });
    menu.show_all();
}

/// Replace the Language menu's loaded-UDL rows, returning them paired with
/// their ids so the caller can mark the active one.
///
/// They live **flat at the top level**, below the "User-Defined language"
/// submenu after a separator, which is where Notepad++ puts them — so
/// applying a UDL is one hover-and-click rather than two. Rebuilt on every
/// open because the registry is populated by `Shell::new`, which runs after
/// the menu is built. The twin of `ui_cocoa::menu::rebuild_udl_rows`.
fn rebuild_udl_rows(menu: &gtk::Menu, fixed_count: usize) -> Vec<(i32, gtk::CheckMenuItem)> {
    let Some(rows) = crate::udl::language_rows() else {
        // Re-entrant borrow, *not* "no UDLs installed": leave whatever rows
        // are already there rather than emptying the menu. Their marks are
        // not refreshed this cycle, which is harmless — `show` never fires
        // under a `with_state` borrow, so this path is effectively dead.
        return Vec::new();
    };
    // Drop the rows a previous open appended (a separator plus one row per
    // UDL), then re-add from the current registry.
    for child in menu.children().iter().skip(fixed_count) {
        menu.remove(child);
    }
    if rows.is_empty() {
        // No trailing separator either — a lone separator under the submenu
        // reads as a menu with something missing.
        return Vec::new();
    }
    let mut items = Vec::with_capacity(rows.len());
    menu.append(&gtk::SeparatorMenuItem::new());
    for (lang_id, name) in rows {
        items.push(add_lang_item(menu, &name, lang_id));
    }
    menu.show_all();
    items
}

/// Give the Language menu a row for each lexer a plugin has given that has
/// none yet (`rows` holds those already given one), where Notepad++ puts
/// it: into the letter submenu of its first letter when there is one, else
/// among the top-level rows in alphabetical order, before the separator
/// above "User-Defined language". Names compare regardless of ASCII case.
fn add_plugin_lexer_rows(menu: &gtk::Menu, rows: &mut Vec<(i32, gtk::CheckMenuItem)>) {
    for (lang, name) in codepp_editor::external::available() {
        let lang_id = lang.as_npp_id();
        if rows.iter().any(|(id, _)| *id == lang_id) {
            continue;
        }
        let key = name.to_ascii_lowercase();
        let first = first_letter(name);
        let mut target = menu.clone();
        let mut children = target.children();
        let mut x = 2;
        let mut descended = false;
        while x < children.len() {
            let child = &children[x];
            if child.is::<gtk::SeparatorMenuItem>() {
                break;
            }
            let Some(item) = child.downcast_ref::<gtk::MenuItem>() else {
                x += 1;
                continue;
            };
            let title = item.label().map(|l| l.to_string()).unwrap_or_default();
            if !descended && title.chars().count() == 1 && title.starts_with(first) {
                if let Some(sub) = item.submenu().and_then(|s| s.downcast::<gtk::Menu>().ok()) {
                    target = sub;
                    children = target.children();
                    x = 0;
                    descended = true;
                    continue;
                }
            }
            if key < title.to_ascii_lowercase() {
                break;
            }
            x += 1;
        }
        let label = codepp_shell::sanitize_str_for_display(name);
        let row = gtk::CheckMenuItem::with_label(&label);
        row.set_draw_as_radio(true);
        row.connect_activate(move |_| {
            crate::at_callback_boundary("menu:plugin_lexer:activate", (), || {
                apply_language(lang_id);
            });
        });
        target.insert(&row, i32::try_from(x).unwrap_or(i32::MAX));
        row.show();
        rows.push((lang_id, row));
    }
}

/// Uppercased first character of a language label, for letter grouping.
/// Non-alphabetic / empty labels floor at a space, keeping them together.
fn first_letter(label: &str) -> char {
    label.chars().next().map_or(' ', |c| c.to_ascii_uppercase())
}

/// Append one language row (a radio-drawn `CheckMenuItem`) that applies
/// `lang_id` on click, and return it paired with its id for mark refresh.
/// Plain label, not mnemonic: language names carry `+`/`#`/`_` that a
/// mnemonic parse would mangle, and 88 auto-assigned mnemonics would
/// collide anyway.
fn add_lang_item(menu: &gtk::Menu, label: &str, lang_id: i32) -> (i32, gtk::CheckMenuItem) {
    let item = gtk::CheckMenuItem::with_label(label);
    item.set_draw_as_radio(true);
    item.connect_activate(move |_| {
        crate::at_callback_boundary("menu:add_lang_item:activate", (), || {
            apply_language(lang_id);
        });
    });
    menu.append(&item);
    (lang_id, item.clone())
}

/// Apply a chosen language to the active buffer. The shell records it,
/// re-lexes the editor, repaints the status bar and queues
/// `NPPN_LANGCHANGED` ([`codepp_shell::Shell::set_active_lang`]). The
/// drain this function then runs delivers it to the plugins straight
/// away, as Windows does, instead of leaving it for a later one. Skips
/// the work during a `show`-driven mark refresh (see
/// [`REFRESHING_MARKS`]).
pub(crate) fn apply_language(lang_id: i32) {
    if REFRESHING_MARKS.with(std::cell::Cell::get) {
        return;
    }
    let lang = codepp_core::LangType(lang_id);
    let changed = with_state(|st| {
        let (shell, mut ui) = st.split();
        shell.set_active_lang(&mut ui, lang)
    })
    .unwrap_or(false);
    // After the borrow has ended, so a plugin's `beNotified` can call
    // back into `NPPM_*` rather than be declined.
    if changed {
        drain_shell();
    }
}

/// A language picked from the menu reaches the plugins as soon as it is
/// made: through the shell's shared setter, which queues
/// `NPPN_LANGCHANGED`, then a drain once the state borrow has ended. Each
/// of these is a placement no runtime test here can see. A drain moved
/// into the borrow compiles and is declined; a hand-rolled re-lex
/// compiles and tells the plugins nothing, which is how this menu went
/// without the notification until Phase 5.
#[cfg(test)]
mod language_pick_guard {
    use crate::source_scan::{
        block_after, code_only, fn_body, occurs_at_depth_one, strip_test_modules,
    };

    #[test]
    fn a_language_pick_is_announced_to_plugins_at_once() {
        let menu = strip_test_modules(&code_only(include_str!("menu.rs")));
        let body = fn_body(&menu, "apply_language");
        let marks_check = "if REFRESHING_MARKS.with(std::cell::Cell::get) {";
        assert!(
            occurs_at_depth_one(&body, marks_check)
                && occurs_at_depth_one(&block_after(&body, marks_check), "return;"),
            "a mark refresh re-emits `activate`; without returning early, as a statement \
             of the handler itself, it would change the language, and announce it"
        );
        let check = body
            .find("if REFRESHING_MARKS.with(")
            .expect("checked above");
        let borrow_at = body.find("with_state(").expect("a pick takes the state");
        assert!(
            check < borrow_at,
            "the mark-refresh check must come before anything changes"
        );
        let marks = fn_body(&menu, "set_language_marks");
        // The whole binding: `let _ = …` would lower the flag at once.
        let raised = marks
            .find("let _refreshing = crate::FlagGuard::set(&REFRESHING_MARKS);")
            .expect("a mark refresh no longer holds `REFRESHING_MARKS` up while it sets marks");
        let marked = marks
            .find("set_active(")
            .expect("a mark refresh sets the marks");
        assert!(
            raised < marked,
            "`REFRESHING_MARKS` must be up before a mark is set: setting one re-emits \
             `activate`, which would change the language, and announce it"
        );
        assert_eq!(
            body.matches("with_state(").count(),
            1,
            "a pick takes the state once, for the setter; a second borrow could hold the \
             drain, where it is declined"
        );
        let borrow = block_after(&body, "with_state(|st| {");
        assert!(
            borrow.contains("set_active_lang(&mut ui"),
            "a language pick no longer goes through the shell's shared setter, \
             which is what queues NPPN_LANGCHANGED"
        );
        for own in ["apply_lang(", "update_status("] {
            assert!(
                !body.contains(own),
                "a language pick calls `{own}` itself; the shell's setter does that, \
                 and a copy here is how the notification went missing"
            );
        }
        assert_eq!(
            body.matches("drain_shell()").count(),
            1,
            "a language pick must drain once, to deliver what it queued"
        );
        assert!(
            !borrow.contains("drain_shell"),
            "a drain inside the state borrow is declined, and the plugins hear nothing"
        );
        assert!(
            occurs_at_depth_one(&body, "if changed {")
                && occurs_at_depth_one(&block_after(&body, "if changed {"), "drain_shell();"),
            "the drain must be a statement of its own once the pick has changed \
             something: inside a closure it may run under a borrow that declines it"
        );
        let set = body.find("set_active_lang(").expect("checked above");
        let drain = body.find("if changed {").expect("checked above");
        assert!(set < drain, "the drain must follow the change it delivers");
        assert!(
            !body.contains("deliver_notifications"),
            "deliver through `drain_shell`, which waits while a nested loop holds the freeze"
        );
        assert_eq!(
            crate::source_scan::production_code()
                .matches("set_active_lang(")
                .count(),
            1,
            "a second caller of the shell's setter must deliver what it queues too; \
             route it through `apply_language`"
        );
    }
}

/// Set the language menu's radio marks to the active language's id.
fn set_language_marks(items: &[(i32, gtk::CheckMenuItem)], active: Option<i32>) {
    let _refreshing = crate::FlagGuard::set(&REFRESHING_MARKS);
    for (id, item) in items {
        item.set_active(active == Some(*id));
    }
}

/// The "User-Defined language" submenu at the bottom of the Language menu.
///
/// "Define your language…" is greyed — the UDL editor modal is Phase 4.6
/// m3 and exists only on Win32 so far. The other two work: one opens the
/// `userDefineLangs` folder in the file manager, the other the N++ UDL
/// collection in the browser. The loaded UDLs themselves are listed *flat*
/// below this submenu (after a separator) by [`rebuild_udl_rows`], which
/// runs on every menu open; `apply_lang` styles a UDL buffer via the
/// container lexer (see `udl.rs`), so those rows highlight correctly.
fn build_udl_submenu(window: &gtk::Window) -> gtk::MenuItem {
    let parent = gtk::MenuItem::with_label("User-Defined language");
    let sub = gtk::Menu::new();

    let define = gtk::MenuItem::with_label("Define your language…");
    define.set_sensitive(false);
    sub.append(&define);

    let open_folder = gtk::MenuItem::with_label("Open User Defined Language folder…");
    let win = window.clone();
    open_folder.connect_activate(move |_| {
        crate::at_callback_boundary("menu:open_folder:activate", (), || open_udl_folder(&win));
    });
    sub.append(&open_folder);

    let collection = gtk::MenuItem::with_label("Notepad++ User Defined Languages Collection");
    let win = window.clone();
    collection.connect_activate(move |_| {
        crate::at_callback_boundary("menu:collection:activate", (), || {
            open_uri(&win, UDL_COLLECTION_URL);
        });
    });
    sub.append(&collection);

    parent.set_submenu(Some(&sub));
    parent
}

/// Open the `userDefineLangs` folder in the desktop file manager.
/// `create_dir_all` first — matching Win32 — so a click that races a
/// between-boots deletion still targets a valid path.
pub(crate) fn open_udl_folder(window: &gtk::Window) {
    let Some(dir) = codepp_platform::user_define_langs_dir() else {
        tracing::warn!("no config dir; cannot open the User Defined Language folder");
        return;
    };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        tracing::warn!(?e, "could not create the User Defined Language folder");
        return;
    }
    match glib::filename_to_uri(&dir, None) {
        Ok(uri) => open_uri(window, &uri),
        Err(e) => tracing::warn!(?e, "filename_to_uri failed for the UDL folder"),
    }
}

/// Open `uri` with the desktop's default handler (file manager / browser).
pub(crate) fn open_uri(window: &gtk::Window, uri: &str) {
    if let Err(e) = gtk::show_uri_on_window(Some(window), uri, gtk::current_event_time()) {
        tracing::warn!(?e, uri, "show_uri_on_window failed");
    }
}

/// Repaint the status bar's static parts (language / EOL / encoding) from
/// the active tab — used after an encoding change, which does not re-lex.
fn refresh_active_status() {
    with_state(|st| {
        let (shell, mut ui) = st.split();
        if let Some(tab) = shell.active() {
            let (l, enc, eol, blen) = (tab.lang, tab.encoding.clone(), tab.eol, tab.byte_len);
            ui.update_status(l, &enc, eol, blen);
        }
    });
}

/// Build the Settings menu, mirroring Win32's two entries.
///
/// "Preferences…" opens the GTK Preferences dialog (a category list like
/// Win32's: Recent Files History and Security). "Style Configurator…"
/// opens the GTK style editor (the Default Style + window transparency,
/// mirroring Win32's dialog scope).
fn build_settings_menu(bar: &gtk::MenuBar, window: &gtk::Window) {
    let Some(menu) = submenu_at(bar, 6, "Settings") else {
        return;
    };

    let prefs = gtk::MenuItem::with_mnemonic("_Preferences…");
    let win = window.clone();
    prefs.connect_activate(move |_| {
        crate::at_callback_boundary("menu:prefs:activate", (), || crate::preferences::show(&win));
    });
    menu.append(&prefs);

    let style = gtk::MenuItem::with_mnemonic("_Style Configurator…");
    let win = window.clone();
    style.connect_activate(move |_| {
        crate::at_callback_boundary("menu:style:activate", (), || {
            crate::style_config::show(&win);
        });
    });
    menu.append(&style);

    menu.show_all();
}

/// Build the ? (Help) menu, mirroring Win32's layout: the three external
/// links, then the greyed Online Manual placeholder, a separator, the
/// greyed Update placeholder, a separator, then About (F1). The greyed
/// entries hold N++-parity slots whose targets aren't wired yet.
fn build_help_menu(bar: &gtk::MenuBar, accel: &gtk::AccelGroup, window: &gtk::Window) {
    let Some(menu) = submenu_at(bar, 8, "?") else {
        return;
    };

    // Three external links — each opens a compile-time-fixed URL in the
    // desktop's default browser via `open_uri`; no user string is ever
    // passed to the URI handler.
    for (label, url) in [
        ("Code++ _Home", HELP_HOME_URL),
        ("Code++ _Project Page", HELP_PROJECT_URL),
        ("Code++ _Community (Forum)", HELP_COMMUNITY_URL),
    ] {
        let item = gtk::MenuItem::with_mnemonic(label);
        let win = window.clone();
        item.connect_activate(move |_| {
            crate::at_callback_boundary("menu:build_help_menu:activate", (), || {
                open_uri(&win, url);
            });
        });
        menu.append(&item);
    }

    // Online User Manual — greyed placeholder (no manual site yet), same as
    // Win32's `ID_HELP_MANUAL`. Sits between the links and the first
    // separator to match the Win32 order.
    let manual = gtk::MenuItem::with_mnemonic("Code++ Online User _Manual");
    manual.set_sensitive(false);
    menu.append(&manual);

    menu.append(&gtk::SeparatorMenuItem::new());

    // Update Code++ — greyed placeholder (no auto-update yet), Win32's
    // `ID_HELP_UPDATE`.
    let update = gtk::MenuItem::with_mnemonic("_Update Code++");
    update.set_sensitive(false);
    menu.append(&update);

    menu.append(&gtk::SeparatorMenuItem::new());

    // About — the one interactive item with an accelerator (F1).
    let about = gtk::MenuItem::with_mnemonic("_About Code++");
    about.connect_activate(|_| crate::at_callback_boundary("menu:about:activate", (), on_about));
    about.add_accelerator(
        "activate",
        accel,
        *key::F1,
        gtk::gdk::ModifierType::empty(),
        gtk::AccelFlags::VISIBLE,
    );
    menu.append(&about);

    menu.show_all();
}

/// Append each entry to `menu` as a mnemonic item bound to its
/// accelerator. Shared by every top-level menu so a label and its
/// shortcut are wired the same way everywhere.
fn populate(menu: &gtk::Menu, accel: &gtk::AccelGroup, entries: &[Entry]) {
    for e in entries {
        let item = gtk::MenuItem::with_mnemonic(e.label);
        let action = e.action;
        item.connect_activate(move |_| {
            crate::at_callback_boundary("menu:populate:activate", (), action);
        });
        if let Some((key, modifier)) = e.accel {
            item.add_accelerator("activate", accel, *key, modifier, gtk::AccelFlags::VISIBLE);
        }
        menu.append(&item);
    }
}

/// Append a checkable menu item that reflects and drives a Scintilla view
/// flag, returning it so the caller can register it for refresh. `initial`
/// seeds the check to the persisted state; `toggled` receives the item's
/// new state on every user toggle.
///
/// `set_active` runs before `connect_toggled`, so seeding the restored
/// state does not fire the handler. The item is now also re-synced from
/// the editor whenever the View menu opens (see [`build_view_menu`]), so
/// it stays correct even after a toolbar toggle changed the same setting.
fn add_check(
    menu: &gtk::Menu,
    label: &str,
    initial: bool,
    toggled: fn(bool),
) -> gtk::CheckMenuItem {
    let item = gtk::CheckMenuItem::with_mnemonic(label);
    item.set_active(initial);
    item.connect_toggled(move |it| {
        crate::at_callback_boundary("menu:item:toggled", (), || toggled(it.is_active()));
    });
    menu.append(&item);
    item
}

pub(crate) fn on_new() {
    with_state(|st| {
        let (shell, mut ui) = st.split();
        shell.new_untitled(&mut ui);
    });
    refresh_tab_chrome();
    // The new buffer's `NPPN_BUFFERACTIVATED`, delivered before the
    // command returns, as Win32 delivers it. A File → New posts no
    // worker wake, so left to the next drain it could wait indefinitely.
    drain_shell();
}

pub(crate) fn on_open() {
    // Multi-select, mirroring Win32's `OFN_ALLOWMULTISELECT` Open: the
    // user can Ctrl/Shift-click several files and they all open in one
    // dialog. Empty `Vec` on Cancel.
    open_paths(choose_open_paths());
}

/// Open every path in `paths`, in order — the shared open loop behind
/// every *user-initiated* open on this backend: File → Open,
/// drag-and-drop, the recent-files region, and the workspace tree.
///
/// The shell dedupes already-open paths and pushes fresh tabs for the
/// rest; processing them in order leaves the view on the last file, just
/// as opening that one file alone would. There is deliberately no trailing
/// rebind after a fresh open: its async load rebinds itself when its wake
/// drains, so forcing a synchronous rebind here would paint the
/// still-empty buffer for a frame before the real content lands. An empty
/// `paths` (a cancelled dialog, or a drop that carried no local files) is
/// a no-op.
///
/// # Why this one opts into replacing the scratch buffer
///
/// Notepad++ discards the `new 1` it seeds at startup the moment you open
/// a real file into an otherwise-empty workspace — one tab, not two — and
/// [`crate::editor_is_pristine`] supplies the half of that decision the
/// headless shell cannot make. **Only user-initiated opens opt in**, and
/// the distinction is not cosmetic: the gate decides whether a buffer is
/// discarded, so widening it to the wrong caller loses work.
///
/// The two callers that deliberately keep the plain
/// [`codepp_shell::Shell::open_file`] are named here so a future reader
/// does not "fix" the inconsistency: session restore (`crate::run`'s
/// `restore_session`) is *replaying a saved workspace* rather than acting
/// on a click, and the Find-in-Files result jump (`crate::fif`) is
/// navigation within a search the user already ran. Neither should
/// consume a buffer.
///
/// Only the first iteration can match in any case — after one open the
/// workspace is no longer a lone untitled tab — but the measurement is
/// per-iteration rather than hoisted, because the gate is `Shell`'s to
/// evaluate and hoisting would re-derive its model half here.
pub(crate) fn open_paths(paths: Vec<PathBuf>) {
    for path in paths {
        match with_state(|st| {
            let pristine = editor_is_pristine(&st.editor());
            st.shell.open_file_replacing_scratch(path, pristine)
        }) {
            // Already open: `Shell` moved `active_tab` with no load to
            // wake, so move the view to match — see `rebind_active_view` —
            // and deliver the switch it announced.
            Some(OpenFileOutcome::SwitchedToExisting(_)) => {
                rebind_active_view();
                drain_shell();
            }
            // Already the active tab: nothing moved, nothing to rebind.
            Some(OpenFileOutcome::AlreadyActive) => {}
            // A load was queued; its wake drains and rebinds the view.
            // Drain anyway to flush anything already sitting in the
            // channel from an earlier iteration or operation.
            _ => drain_shell(),
        }
    }
}

/// File → Save, and the toolbar's Save: [`save_active`], then deliver
/// what the save queued (`NPPN_FILEBEFORESAVE`, `NPPN_FILESAVED`) before
/// returning, as Win32 does from inside the command. A save posts no
/// worker wake of its own, so left to the next drain the plugins could
/// hear of it much later, about a buffer since closed.
///
/// The drain is counted as part of the save (`deliver_after_save`). A
/// plugin can run this command from its `NPPN_FILESAVED` handler, by
/// activating the host's accelerator, and the drain then reaches that
/// handler again: uncounted, that is a save inside a handler inside a
/// save until the stack runs out. Eight saves deep the drain is not made,
/// and what is queued waits for the next one.
pub(crate) fn on_save() {
    save_active();
    codepp_shell::deliver_after_save(drain_shell);
}

/// Save through the shell's two-phase protocol
/// ([`codepp_shell::AnnouncedSave`]), so the plugins hear
/// `NPPN_FILEBEFORESAVE` before the buffer is read: check the save under
/// one borrow, deliver with none, write under another. `None` when the
/// state cannot be reached; the save's own error otherwise.
///
/// The delivery runs plugin code, which may spin a main loop, move the tab
/// in front or close it. The shell saves the buffer it announced, by its
/// id, wherever that is by then; a caller that goes on to act on "the tab
/// in front" must look again, as the close prompt does after its Save.
///
/// Queues `NPPN_FILESAVED`, which the caller's drain delivers.
pub(crate) fn save_announced(
    request: &codepp_shell::SaveRequest,
) -> Option<Result<(), codepp_shell::ShellError>> {
    let announced = match with_state(|st| st.shell.begin_save(request))? {
        Ok(announced) => announced,
        Err(err) => return Some(Err(err)),
    };
    crate::plugin::deliver_save(&announced);
    with_state(|st| {
        let (shell, mut ui) = st.split();
        shell.finish_save(&mut ui, &announced)
    })
}

/// Save the active buffer — in place if it has a path, through Save As if
/// it is untitled — and report a failure. Of what the save queues it
/// delivers nothing; the plugins do hear `NPPN_FILEBEFORESAVE` from inside
/// it, before the write ([`save_announced`]).
///
/// `pub(crate)` because the close-confirm gate in `lib.rs` routes a dirty
/// buffer's Save through this same path, so the two never diverge. The
/// gate calls this and not [`on_save`], so that what the save queued
/// (`NPPN_FILESAVED`) is delivered by the close's own flush. The
/// `NPPN_FILEBEFORESAVE` handlers do run inside the save, between the
/// gate's prompt and the close it gates, and can move the focus, which is
/// why the gate looks at the tab in front again after this returns.
pub(crate) fn save_active() {
    // An untitled buffer has no path to save to, so Save behaves as
    // Save As — same as Notepad++. A file still loading has no path yet
    // either, but it is about to: the save below refuses it
    // (`ShellError::LoadInFlight`) with "the file is still loading",
    // where a chooser would ask where to put a file that already has a
    // place on disk.
    let untitled = with_state(|st| {
        st.shell
            .active()
            .is_some_and(|t| t.path.is_none() && t.pending_load.is_none())
    });
    if untitled == Some(true) {
        save_active_as();
        return;
    }
    let result = save_announced(&codepp_shell::SaveRequest::Active);
    if let Some(Err(err)) = result {
        // Surface, don't just log: a silent Ctrl+S failure (permission
        // denied, disk full) leaves the user believing their work is on
        // disk when it is not. Sanitized as elsewhere.
        crate::message_dialog(
            gtk::MessageType::Error,
            gtk::ButtonsType::Ok,
            "Save failed",
            &codepp_shell::sanitize_str_for_display(&err.to_string()),
        );
    }
    refresh_tab_chrome();
}

/// File → Save As, and Rename on a buffer that has a path:
/// [`save_active_as`], then deliver what it queued before returning —
/// see [`on_save`].
pub(crate) fn on_save_as() {
    save_active_as();
    // Counted, as `on_save`'s is.
    codepp_shell::deliver_after_save(drain_shell);
}

/// Save the active buffer to a path the user picks, and report a failure.
/// Delivers nothing; see [`save_active`] for why the close gate needs that.
///
/// The chooser spins a nested main loop, and three things can move the
/// active tab while it is up: a drain run by a worker's wake, a plugin's
/// own handler, and a file dropped on the window, which still arrives
/// under the modal chooser. The Save As is of the tab in front once the
/// chooser has returned, so any of them would put one buffer's text at the
/// path the user chose for another. The [`crate::DrainFreeze`] stops the
/// first, as Cocoa's Save As does; the other two are caught by checking
/// that the tab in front is still the one the chooser was opened for, as
/// Win32's `run_save_as_flow` does, and writing nothing if it is not.
/// The refusal is shown to the user, not only logged: they picked a path,
/// and would otherwise find nothing there with no word why.
fn save_active_as() {
    let _freeze = crate::DrainFreeze::new();
    // The name is noted with the id: by the time the refusal is reported,
    // the tab may have closed and taken its name with it.
    let Some((for_tab, name)) = with_state(|st| {
        st.shell
            .active()
            .map(|t| (t.id, codepp_shell::tab_display_name(t)))
    })
    .flatten() else {
        return;
    };
    let Some(path) = choose_save_path("Save As") else {
        return;
    };
    if !crate::active_tab_is(for_tab) {
        tracing::warn!(
            for_tab,
            "Save As abandoned: the tab the chooser was opened for is no longer in front"
        );
        report_save_as_refused(for_tab, &name, &path);
        return;
    }
    // The request is for the tab in front, which the check above has just
    // found to be the one the chooser was for; the save then follows that
    // buffer by its id, whatever a plugin's handler brings to the front.
    let result = save_announced(&codepp_shell::SaveRequest::ActiveAs(path));
    if let Some(Err(err)) = result {
        // Surface it rather than only logging: the standalone Save As
        // menu action and the close-confirm gate both need the user to
        // know the write did not happen. Sanitized — `ShellError`'s
        // Display can carry a path, and secondary text renders control
        // chars as real dialog lines.
        crate::message_dialog(
            gtk::MessageType::Error,
            gtk::ButtonsType::Ok,
            "Save As failed",
            &codepp_shell::sanitize_str_for_display(&err.to_string()),
        );
    }
    refresh_tab_chrome();
}

/// Tell the user that [`save_active_as`] wrote nothing, because the tab
/// its chooser was opened for is no longer the one in front. A warning,
/// not an error: nothing failed. The save was refused on purpose, so that
/// one buffer's text could not land at the path chosen for another.
fn report_save_as_refused(for_tab: i32, name: &str, path: &Path) {
    // Whether the tab is still open decides the advice: switching back to
    // a tab that has closed is not something the user can do. A read that
    // fails answers "still open", which sends the user to look for their
    // work rather than telling them it is gone.
    let still_open = with_state(|st| st.shell.tabs.iter().any(|t| t.id == for_tab)).unwrap_or(true);
    crate::message_dialog(
        gtk::MessageType::Warning,
        gtk::ButtonsType::Ok,
        codepp_shell::SAVE_AS_REFUSED_TITLE,
        &codepp_shell::save_as_refused_text(name, path, still_open),
    );
}

/// File → Save Session… — write every path-bound open tab to a
/// Notepad++-shape session XML at a user-picked path (distinct from the
/// automatic `session.xml` restore). Untitled buffers are skipped — they
/// have no path to record. Each tab carries its caret and scroll position:
/// the live view's for the tab the view shows, and the one the shell kept
/// for every other tab. The intricate build lives in the shared
/// `Shell::save_npp_session`; this only picks the path.
pub(crate) fn on_save_session() {
    let Some(path) = choose_save_path("Save Session") else {
        return;
    };
    // Build + write under one borrow taken *after* the dialog closes, so
    // the positions and the tab list they attach to are a single consistent
    // snapshot — an async load or watcher event during the chooser's nested
    // loop can't split them apart.
    let result = with_state(|st| {
        let (shell, mut ui) = st.split();
        shell.save_npp_session(&mut ui, &path)
    });
    if let Some(Err(err)) = result {
        crate::message_dialog(
            gtk::MessageType::Error,
            gtk::ButtonsType::Ok,
            "Save Session failed",
            &codepp_shell::sanitize_str_for_display(&err.to_string()),
        );
    }
}

/// File → Load Session… — open the tabs recorded in a Notepad++-shape
/// session XML at a user-picked path. The shared `Shell::load_npp_session`
/// filters empty-name / over-cap entries, opens the files, each with its
/// caret/lang/pin metadata for its landing, and restores the recorded
/// active tab; the async loads land on their own wakes, so a final
/// `drain_shell` flushes anything already queued and `rebind_active_view`
/// moves the view onto the resolved active tab.
///
/// An untouched `new 1` is consumed by the session's first entry rather
/// than left beside it, the same outcome [`open_paths`] gives File → Open:
/// the editor is measured with [`crate::editor_is_pristine`] and the
/// answer handed to `Shell::load_npp_session`, whose open loop applies
/// the same pristine-scratch gate as `open_file_replacing_scratch`.
/// All three backends reach this through that one parameter, so they
/// cannot disagree on it.
pub(crate) fn on_load_session() {
    let Some(path) = choose_open_paths().into_iter().next() else {
        return;
    };
    let doc = match codepp_shell::read_npp_session(&path) {
        Ok(doc) => doc,
        Err(err) => {
            crate::message_dialog(
                gtk::MessageType::Error,
                gtk::ButtonsType::Ok,
                "Load Session failed",
                &codepp_shell::sanitize_str_for_display(&err.to_string()),
            );
            return;
        }
    };
    if doc.uses_second_view() {
        // Without it every file goes into the main view.
        crate::plugin::ensure_second_view();
    }
    crate::capture_active_dirty();
    let report = with_state(|st| {
        let pristine = editor_is_pristine(&st.editor());
        let (shell, mut ui) = st.split();
        shell.load_npp_session(&mut ui, doc, pristine, codepp_shell::NetworkPaths::Refused)
    });
    match report {
        Some(r) => {
            // A session that was *entirely* rejected opened nothing; say
            // so rather than let it vanish silently. (Non-local paths are
            // only rejected on Windows; on Linux this count is always 0.)
            if r.opened == 0 && r.rejected_nonlocal > 0 {
                crate::message_dialog(
                    gtk::MessageType::Info,
                    gtk::ButtonsType::Ok,
                    "Load Session",
                    &format!(
                        "This session file contained {} network / UNC path(s), \
                         which Code++ does not open from session files. \
                         No local files were opened.",
                        r.rejected_nonlocal
                    ),
                );
            }
            if r.dropped_over_cap > 0 {
                tracing::warn!(
                    cap = codepp_shell::MAX_SESSION_TABS,
                    dropped = r.dropped_over_cap,
                    "Load Session: entries exceed cap; excess dropped",
                );
            }
        }
        None => return,
    }
    rebind_active_view();
    drain_shell();
}

/// File → Reload from Disk. Asks first when the buffer holds unsaved
/// work, which the reload discards — Win32's question, in Win32's words.
/// It discarded the edits without asking until Phase 5. Only the Yes is
/// consent to discard: a reload of a buffer with nothing unsaved asks
/// nothing and goes unconfirmed, so an edit typed while the load is
/// under way survives it rather than vanishing with no undo.
///
/// The tab is read with the dirty bit, before the question, and the
/// reload goes to that tab rather than to whichever tab is in front once
/// it is answered: the dialog's loop runs plugin code, a switch made there
/// moves the front, and the Yes is consent to discard the edits of the
/// tab the question was about. By the tab's id rather than its path, so a
/// tab closed meanwhile is not opened again, and the reload cannot land
/// on another tab holding the same file. The freeze holds off a worker's
/// drain while the dialog is up, as the close prompt's does, and the drain
/// after it runs on a No as well, to replay what the freeze held back.
pub(crate) fn on_reload() {
    let sample = with_state(|st| {
        let unsaved = crate::active_holds_unsaved(st);
        st.shell
            .active()
            .and_then(|t| t.path.is_some().then_some((t.id, unsaved)))
    })
    .flatten();
    let Some((tab, unsaved)) = sample else {
        // Untitled, or no tab: nothing on disk to reload from.
        return;
    };
    // Only a Yes to the question is consent to discard unsaved work. With
    // nothing unsaved nothing is asked, and the reload goes unconfirmed,
    // so an edit typed while the load is under way survives it.
    let consent = if unsaved {
        let _freeze = crate::DrainFreeze::new();
        (crate::message_dialog(
            gtk::MessageType::Question,
            gtk::ButtonsType::YesNo,
            "Reload from Disk",
            "Discard unsaved changes and reload from disk?",
        ) == gtk::ResponseType::Yes)
            .then_some(codepp_shell::ReloadConsent::Confirmed)
    } else {
        Some(codepp_shell::ReloadConsent::Unconfirmed)
    };
    if let Some(consent) = consent {
        with_state(|st| st.shell.request_reload_tab(tab, consent));
    }
    drain_shell();
}

pub(crate) fn on_close() {
    close_active_tab();
}

/// Make the save a plugin asked for with an `NPPM_SAVE*` message
/// ([`codepp_plugin_host::plugin_save`]) and answer the message: 1 when
/// the buffer was written, 0 when it was not.
///
/// The save is the announced one, so the plugins hear
/// `NPPN_FILEBEFORESAVE` before the buffer is read and `NPPN_FILESAVED`
/// once it is written, both before the plugin's `SendMessage` returns, as
/// in Notepad++ (measured, 8.9.8.1; DESIGN.md §7.4). That is why it is
/// made here and not by the dispatcher: a dispatch holds the state for
/// the whole of it, and the handlers call back into the host.
///
/// `NPPM_SAVEFILE` saves its buffer where it is, behind another tab too,
/// and `NPPM_SAVEALLFILES` is this backend's Save All, which answers 1
/// whatever was saved, as the dispatcher's does. A message sent where the
/// state cannot be had is declined with 0, as every `NPPM_*` is there.
///
/// The delivery of what the save queued is counted with the save's other
/// deliveries ([`codepp_shell::deliver_after_save`]): a plugin that saves
/// from every notification it hears stops being told eight saves down.
pub(crate) fn answer_plugin_save(save: &codepp_plugin_host::PluginSave) -> isize {
    let Some(request) = with_state(|st| st.shell.plugin_save_request(save)) else {
        return 0;
    };
    let saved = match (save, request) {
        (codepp_plugin_host::PluginSave::All, _) => {
            for (buffer_id, error) in save_all_announced() {
                tracing::warn!(
                    buffer_id,
                    ?error,
                    "a plugin's Save All: a buffer was not saved"
                );
            }
            true
        }
        (_, Some(request)) => match save_announced(&request) {
            Some(Ok(())) => true,
            Some(Err(error)) => {
                tracing::warn!(?error, "a plugin's save was not made");
                false
            }
            None => false,
        },
        (_, None) => false,
    };
    // The saved tab's glyph and, after a Save As, its name.
    refresh_tab_chrome();
    codepp_shell::deliver_after_save(crate::deliver_queued);
    // A dialog a handler queued, where the save queued nothing for the
    // delivery to present it after: a save that failed, say.
    crate::present_deferred_dialogs();
    isize::from(saved)
}

/// File → Save All: each buffer [`codepp_shell::Shell::save_all_targets`]
/// lists, through [`save_announced`], with what its save queued delivered
/// before the next begins. So the plugins hear `NPPN_FILEBEFORESAVE` and
/// then `NPPN_FILESAVED` for one buffer before the next buffer's, in tab
/// order, and the tab in front stays the current buffer throughout, as in
/// Notepad++ (measured, 8.9.8.1; DESIGN.md §7.4). Returns the saves that
/// failed.
///
/// A handler can close a buffer further down the list, or start its
/// reload; such a buffer is passed over, as Save All passes over one that
/// is loading when it starts. A Save All asked for from inside this one,
/// by a handler, is not made ([`codepp_shell::SaveAllUnderWay`]), and
/// each delivery here counts toward the depth at which saves stop being
/// announced ([`codepp_shell::deliver_after_save`]).
fn save_all_announced() -> Vec<(i32, codepp_shell::ShellError)> {
    let Some(_under_way) = codepp_shell::SaveAllUnderWay::enter() else {
        return Vec::new();
    };
    let targets = with_state(|st| st.shell.save_all_targets()).unwrap_or_default();
    let mut failures = Vec::new();
    for id in targets {
        match save_announced(&codepp_shell::SaveRequest::Tab(id)) {
            // The state is out of reach, for this buffer and for the
            // rest.
            None => break,
            Some(Ok(())) => {}
            Some(Err(e)) if codepp_shell::Shell::save_all_passes_over(&e) => {}
            Some(Err(e)) => failures.push((id, e)),
        }
        // This buffer's `NPPN_FILESAVED`, before the next buffer's
        // `NPPN_FILEBEFORESAVE`.
        codepp_shell::deliver_after_save(crate::deliver_queued);
    }
    failures
}

pub(crate) fn on_save_all() {
    let errors = save_all_announced();
    refresh_tab_chrome();
    // Whatever is still queued, and what the workers brought meanwhile,
    // before the command returns — see `on_save`. Ahead of the error
    // summary, so a modal on screen does not hold back the news of what
    // did save. Counted, as `on_save`'s is.
    codepp_shell::deliver_after_save(drain_shell);
    if errors.is_empty() {
        return;
    }
    // List the failures by buffer name. `tab_display_name` sanitizes the
    // name and the error text is sanitized here; the `\n` joiners are
    // ours, added after sanitization (which would otherwise strip them).
    let body = with_state(|st| {
        errors
            .iter()
            .map(|(id, err)| {
                let name = st
                    .shell
                    .tabs
                    .iter()
                    .find(|t| t.id == *id)
                    .map_or_else(|| format!("buffer {id}"), codepp_shell::tab_display_name);
                format!(
                    "{name}: {}",
                    codepp_shell::sanitize_str_for_display(&err.to_string())
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    })
    .unwrap_or_default();
    crate::message_dialog(
        gtk::MessageType::Error,
        gtk::ButtonsType::Ok,
        "Save All — some files were not saved",
        &body,
    );
}

pub(crate) fn on_close_all() {
    // Loop the single-tab close so each dirty buffer gets its own
    // Save / Don't Save / Cancel prompt and a Cancel stops the rest —
    // matching Win32's `close_multiple_documents`. `close_active_tab`
    // returns `false` when the user aborts.
    loop {
        let before = with_state(|st| st.shell.places()).unwrap_or(0);
        if before == 0 {
            break;
        }
        if !close_active_tab() {
            break;
        }
        // Defensive: never spin if a close somehow made no progress.
        if with_state(|st| st.shell.places()).unwrap_or(0) >= before {
            break;
        }
    }
}

/// Mark both views anew after a change of the preferences. With no borrow of
/// the state held: marks notify the other view of the same document.
pub(crate) fn refresh_highlights() {
    let views = with_state(|st| (st.editor(), st.shown_beside(st.shell.front_pane())));
    if let Some((front, other)) = views {
        front.refresh_highlights(other.as_ref());
    }
}

/// Search → Style All Occurrences of Token. As above, with no borrow held.
pub(crate) fn style_token(style: usize) {
    if let Some(editor) = with_state(|st| st.editor()) {
        editor.style_token(style);
    }
}

/// Search → Style One Token. As above.
pub(crate) fn style_one_token(style: usize) {
    if let Some(editor) = with_state(|st| st.editor()) {
        editor.style_one_token(style);
    }
}

/// Search → Clear Style, of one style or of every one. As above.
pub(crate) fn clear_token_styles(style: Option<usize>) {
    if let Some(editor) = with_state(|st| st.editor()) {
        editor.clear_token_styles(style);
    }
}

/// Send a parameterless command to the active Scintilla view. The `SCI_*`
/// edit and zoom commands all take this shape.
fn editor_cmd(msg: u32) {
    with_state(|st| {
        st.editor().send(msg, 0, 0);
    });
}

pub(crate) fn on_undo() {
    editor_cmd(codepp_scintilla_sys::SCI_UNDO);
    refresh_tab_chrome();
}

pub(crate) fn on_redo() {
    editor_cmd(codepp_scintilla_sys::SCI_REDO);
    refresh_tab_chrome();
}

pub(crate) fn on_cut() {
    clipboard(
        "cut-clipboard",
        codepp_editor::EditorHandle::cut,
        codepp_scintilla_sys::SCI_CUT,
    );
    refresh_tab_chrome();
}

pub(crate) fn on_copy() {
    clipboard(
        "copy-clipboard",
        codepp_editor::EditorHandle::copy,
        codepp_scintilla_sys::SCI_COPY,
    );
}

/// Cut or Copy, whose keys the main window takes wherever its keyboard focus
/// is. Only a view with the focus gives its caret's line, if the user wants
/// that. A text field with the focus is sent its own `signal`, and with the
/// focus elsewhere, in the workspace tree say, the editor gives what is
/// selected and nothing else (`selection_only`).
fn clipboard(signal: &str, in_editor: fn(&codepp_editor::EditorHandle), selection_only: u32) {
    let Some((focus, in_view)) = with_state(|st| {
        let focus = st.window.focused_widget();
        let in_view = focus.is_some()
            && codepp_shell::Pane::BOTH
                .into_iter()
                .any(|pane| st.view_widget(pane) == focus.as_ref());
        (focus, in_view)
    }) else {
        return;
    };
    let field = focus.filter(|w| w.is::<gtk::Entry>() || w.is::<gtk::TextView>());
    if let Some(field) = field {
        field.emit_by_name::<()>(signal, &[]);
    } else if in_view {
        with_state(|st| in_editor(&st.editor()));
    } else {
        editor_cmd(selection_only);
    }
}

pub(crate) fn on_paste() {
    editor_cmd(codepp_scintilla_sys::SCI_PASTE);
    refresh_tab_chrome();
}

pub(crate) fn on_delete() {
    editor_cmd(codepp_scintilla_sys::SCI_CLEAR);
    refresh_tab_chrome();
}

pub(crate) fn on_select_all() {
    editor_cmd(codepp_scintilla_sys::SCI_SELECTALL);
}

pub(crate) fn on_zoom_in() {
    editor_cmd(codepp_scintilla_sys::SCI_ZOOMIN);
}

pub(crate) fn on_zoom_out() {
    editor_cmd(codepp_scintilla_sys::SCI_ZOOMOUT);
}

pub(crate) fn on_zoom_reset() {
    with_state(|st| {
        st.editor().send(codepp_scintilla_sys::SCI_SETZOOM, 0, 0);
    });
}

/// Push the four GTK-exposed view toggles into the live editor. Shared
/// by cold-start restore ([`build_view_menu`]) and — via each handler's
/// read-modify-write — every user toggle, so the editor and `Shell`'s
/// persisted copy never disagree.
fn apply_view_settings(
    editor: &codepp_editor::EditorHandle,
    view: codepp_core::session::ViewSettings,
) {
    let wrap = if view.word_wrap {
        codepp_scintilla_sys::SC_WRAP_WORD
    } else {
        codepp_scintilla_sys::SC_WRAP_NONE
    };
    let ws = if view.show_whitespace {
        codepp_scintilla_sys::SCWS_VISIBLEALWAYS
    } else {
        codepp_scintilla_sys::SCWS_INVISIBLE
    };
    // Indent guides: `SC_IV_LOOKBOTH` (guides drawn through blank lines too)
    // when on, `SC_IV_NONE` when off — the exact pair Win32's toggle uses.
    // The guide colour (`STYLE_INDENTGUIDE`) is seeded once at startup by
    // `apply_indent_guide_style`, so flipping the mode alone makes it appear.
    editor.send(
        codepp_scintilla_sys::SCI_SETINDENTATIONGUIDES,
        if view.indent_guide {
            codepp_scintilla_sys::SC_IV_LOOKBOTH
        } else {
            codepp_scintilla_sys::SC_IV_NONE
        },
        0,
    );
    editor.send(codepp_scintilla_sys::SCI_SETWRAPMODE, wrap, 0);
    // Clear the tracking-mode horizontal scroll high-water mark
    // (`view.lineWidthMaxSeen`) so it recomputes for the current — possibly
    // newly-unwrapped — content. That mark never shrinks on its own and is
    // shared across every tab of the view, so a long line seen earlier (or the
    // full-view-width wrapped layout itself) would otherwise leave a
    // phantom horizontal scroll into empty space every time wrap is toggled
    // back off. `SCI_SETSCROLLWIDTH(1)` zeroes it; the re-layout re-measures
    // the visible lines. See the setup in `crate::run`.
    //
    // This also fires for the whitespace / EOL toggles, which share this
    // function — harmless there: it just forces a same-content re-measure.
    editor.send(codepp_scintilla_sys::SCI_SETSCROLLWIDTH, 1, 0);
    editor.send(codepp_scintilla_sys::SCI_SETVIEWWS, ws, 0);
    editor.send(
        codepp_scintilla_sys::SCI_SETVIEWEOL,
        usize::from(view.show_eol),
        0,
    );
}

/// Push the persisted View settings onto the live editor at cold start,
/// then sync every indicator (menu checks + toolbar toggles) to match.
///
/// Called from [`crate::run`] **after** `restore_session` has loaded
/// session.xml into the shell — the point at which `saved_view_settings`
/// finally returns the user's stored choices rather than defaults. This is
/// the GTK analogue of Win32's `apply_saved_view_settings`. Without it the
/// editor keeps Scintilla's built-in off-defaults, and the first user
/// toggle would resurface every stored setting at once via
/// [`toggle_view_setting`]'s full re-apply — the "toggling indent guide also
/// turned word wrap on after a restart" bug.
///
/// Safe to run before `restore_session`'s async `OpenFile` loads land: wrap
/// mode, whitespace, EOL and indent guides are Scintilla *view* properties,
/// not per-document, so the `SCI_SETDOCPOINTER` rebinds those loads perform
/// later do not reset them — one application covers every tab. A second view
/// made later takes them over from the main one.
pub(crate) fn apply_saved_view_settings() {
    with_state(|st| {
        let saved = st.shell.saved_view_settings();
        // Both, in a session that comes back with a second one.
        for view in codepp_shell::Pane::BOTH
            .into_iter()
            .filter_map(|p| st.view(p))
        {
            apply_view_settings(&view, saved);
        }
    });
    refresh_view_indicators();
}

/// Mutate the persisted View settings with `f`, apply them to the editor,
/// then re-sync every indicator. Bails while a refresh is in flight (see
/// [`refresh_view_indicators`]) so a programmatic `set_active` cannot
/// re-apply the setting it is only reflecting. Shared by every View
/// toggle, from either the menu or the toolbar.
pub(crate) fn toggle_view_setting(f: impl FnOnce(&mut codepp_core::session::ViewSettings)) {
    if REFRESHING_MARKS.with(std::cell::Cell::get) {
        return;
    }
    with_state(|st| {
        let mut view = st.shell.saved_view_settings();
        f(&mut view);
        let editor = st.editor();
        apply_view_settings(&editor, view);
        // Both views share them, as in Notepad++.
        if let Some(other) = st.view(st.shell.front_pane().other()) {
            other.mirror_view_settings(&editor);
        }
        // Persist so the choice survives to the next session save.
        st.shell.set_view_settings(view);
    });
    refresh_view_indicators();
}

pub(crate) fn on_word_wrap(active: bool) {
    toggle_view_setting(|v| v.word_wrap = active);
}

fn on_show_whitespace(active: bool) {
    toggle_view_setting(|v| v.show_whitespace = active);
}

fn on_show_eol(active: bool) {
    toggle_view_setting(|v| v.show_eol = active);
}

/// The toolbar's "Show All Characters" toggle — whitespace *and* EOL
/// together, matching Win32's combined button.
pub(crate) fn on_show_all_chars(active: bool) {
    toggle_view_setting(|v| {
        v.show_whitespace = active;
        v.show_eol = active;
    });
}

/// View → Show Symbol → Show Indent Guide and the toolbar's toggle — the
/// vertical guide lines drawn through leading whitespace. Persisted on
/// `ViewSettings` so the choice survives to the next launch, exactly like
/// the siblings.
pub(crate) fn on_indent_guide(active: bool) {
    toggle_view_setting(|v| v.indent_guide = active);
}

/// Code++ home page, the About dialog's website link and the ? →
/// "Code++ Home" entry. Mirrors `ui_win32`'s `HELP_HOME_URL`; the two
/// backends must agree.
pub(crate) const HELP_HOME_URL: &str = "https://code-plus-plus.org/";
/// ? → "Code++ Project Page". Mirrors `ui_win32`'s `HELP_PROJECT_URL`.
pub(crate) const HELP_PROJECT_URL: &str = "https://github.com/TheFlipside/code-plus-plus";
/// ? → "Code++ Community (Forum)". Mirrors `ui_win32`'s `HELP_COMMUNITY_URL`.
pub(crate) const HELP_COMMUNITY_URL: &str = "https://community.code-plus-plus.org/";

pub(crate) fn on_about() {
    let parent = with_state(|st| st.window.clone());
    let dialog = gtk::AboutDialog::new();
    dialog.set_program_name("Code++");
    dialog.set_version(Some(codepp_core::VERSION));
    dialog.set_comments(Some(
        "A fast, cross-platform code and text editor built on Scintilla.",
    ));
    dialog.set_website(Some(HELP_HOME_URL));
    dialog.set_website_label(Some("code-plus-plus.org"));
    dialog.set_license_type(gtk::License::MitX11);
    if let Some(parent) = parent.as_ref() {
        dialog.set_transient_for(Some(parent));
    }
    dialog.set_modal(true);
    dialog.run();
    // SAFETY: created here and never handed out — see `message_dialog`.
    unsafe {
        dialog.destroy();
    }
}

/// Run a native Open chooser with multi-selection enabled and return
/// every path the user picked (empty on Cancel).
///
/// The GTK counterpart of Win32's
/// [`prompt_open_paths`](../../ui_win32/index.html) — `set_select_multiple(true)`
/// is the `OFN_ALLOWMULTISELECT` analogue, and `filenames()` returns the
/// whole selection already decoded to `PathBuf`s, so there is no
/// double-NUL buffer to parse. Save stays single-select via
/// [`choose_save_path`].
fn choose_open_paths() -> Vec<PathBuf> {
    let parent = with_state(|st| st.window.clone());
    let chooser = gtk::FileChooserNative::new(
        Some("Open"),
        parent.as_ref(),
        gtk::FileChooserAction::Open,
        Some("_Open"),
        Some("_Cancel"),
    );
    chooser.set_select_multiple(true);
    let paths = if chooser.run() == gtk::ResponseType::Accept {
        chooser.filenames()
    } else {
        Vec::new()
    };
    // `FileChooserNative` keeps the dialog alive until destroyed
    // explicitly; without this a cancelled chooser leaks its window.
    chooser.destroy();
    paths
}

/// Run a native Save chooser and return the chosen path (None on Cancel).
///
/// `FileChooserNative` rather than `FileChooserDialog` so the dialog is
/// the desktop's own — the GTK counterpart of Win32's
/// `GetSaveFileNameW`, and what a portal-based desktop expects. Open is a
/// separate function ([`choose_open_paths`]) because it is multi-select
/// and returns a `Vec`; keeping this save-only avoids a dead Open branch.
fn choose_save_path(title: &str) -> Option<PathBuf> {
    let parent = with_state(|st| st.window.clone());
    let chooser = gtk::FileChooserNative::new(
        Some(title),
        parent.as_ref(),
        gtk::FileChooserAction::Save,
        Some("_Save"),
        Some("_Cancel"),
    );
    // Offer to overwrite rather than silently clobbering.
    chooser.set_do_overwrite_confirmation(true);
    let path = if chooser.run() == gtk::ResponseType::Accept {
        chooser.filename()
    } else {
        None
    };
    // `FileChooserNative` keeps the dialog alive until it is destroyed
    // explicitly; without this a cancelled chooser leaks its window.
    chooser.destroy();
    path
}
