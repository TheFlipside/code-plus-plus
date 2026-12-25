//! The menu bar, and the Objective-C target that receives its actions.
//!
//! # Why an action target class exists
//!
//! AppKit dispatches a menu item by sending a selector, either to an
//! explicit target or — for a nil target — down the responder chain.
//! The Edit menu uses the nil-target form, because the selectors it
//! sends (`undo:`, `selectAll:`, …) are ones Scintilla's content view
//! already implements, so they land on the editor with no code of ours
//! in between. That is why m1 got working undo/redo/clipboard for free.
//!
//! Code++'s own commands have no such pre-existing implementor, so they
//! need a receiver: [`Actions`], a small `NSObject` subclass whose
//! methods hop straight into the Rust handlers. It also owns the
//! auto-save timer's callback, since `NSTimer` likewise wants a
//! target/selector pair.
//!
//! # Menu layout
//!
//! Per the platform-conventions decision recorded in the Phase 5 plan:
//! macOS-native where the platform mandates it, Notepad++ everywhere
//! else. So About / Settings / Quit live in the application menu rather
//! than under `?` / `Settings` / `File`, and the accelerators are ⌘-based
//! equivalents of the Ctrl bindings in `ui_win32`'s accelerator table.
//! The right-justified `＋ ▼ X` group has no `NSMenu` expression and is
//! dropped.
//!
//! The full Notepad++ menu tree (Search, View, Encoding, Language,
//! Tools, Macro, Run, Plugins, Window) arrives in m3 with the tab strip
//! and the dialogs it drives.

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, AnyThread, MainThreadOnly};
use objc2_app_kit::{
    NSAboutPanelOptionApplicationIcon, NSAboutPanelOptionApplicationName,
    NSAboutPanelOptionApplicationVersion, NSAboutPanelOptionCredits, NSAboutPanelOptionKey,
    NSAboutPanelOptionVersion, NSApplication, NSButton, NSControl, NSControlTextEditingDelegate,
    NSEventModifierFlags, NSImage, NSMenu, NSMenuDelegate, NSMenuItem,
    NSStandardKeyBindingResponding, NSTableView, NSTextFieldDelegate, NSTextView, NSWindow,
    NSWindowDelegate, NSWorkspace,
};
use objc2_foundation::{
    MainThreadMarker, NSAttributedString, NSData, NSDictionary, NSNotification, NSObject,
    NSObjectProtocol, NSSize, NSString, NSTimer, NSURL,
};

use codepp_editor::folding::FOLD_LEVELS;
use codepp_shell::FoldTarget;

use crate::state::with_state;
use crate::AUTOSAVE_INTERVAL_SECS;

define_class!(
    // SAFETY: plain `NSObject` subclass with no ivars; every method
    // below is invoked by AppKit on the main thread, which is also
    // where the `thread_local` state it reaches lives.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "CodeppMenuActions"]
    pub struct Actions;

    unsafe impl NSObjectProtocol for Actions {}

    unsafe impl NSControlTextEditingDelegate for Actions {
        /// A text field whose delegate this is changed: today only the
        /// Preferences dialog's vertical-edge column field, which keeps
        /// only digits and spaces and greys "Background mode" unless it
        /// names one column (`preferences::edge_field_changed`).
        #[unsafe(method(controlTextDidChange:))]
        fn control_text_did_change(&self, notification: &NSNotification) {
            crate::at_callback_boundary("prefs:edgeFieldChanged", (), || {
                crate::preferences::edge_field_changed(notification);
            });
        }

        /// In the edge field, Return starts a line rather than ending the
        /// edit, as in the other backends' several-line field; every other
        /// command, and every other field, goes on as AppKit would. Not yet
        /// run on AppKit.
        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn control_do_command(
            &self,
            control: &NSControl,
            text_view: &NSTextView,
            command: Sel,
        ) -> bool {
            crate::at_callback_boundary("prefs:edgeFieldCommand", false, || {
                if command == sel!(insertNewline:) && crate::preferences::is_edge_field(control) {
                    // SAFETY: the field editor is live while it sends this.
                    unsafe { text_view.insertNewlineIgnoringFieldEditor(None) };
                    return true;
                }
                false
            })
        }
    }

    unsafe impl NSTextFieldDelegate for Actions {}

    unsafe impl NSWindowDelegate for Actions {
        /// Re-lay the tab strip when the window changes size.
        ///
        /// **Nothing else does.** The strip's container is
        /// `ViewWidthSizable` so it tracks the window for free, but the
        /// tab buttons inside carry no autoresizing mask — they are
        /// positioned by `TabStrip::sync`, which only runs on tab-list
        /// events. Without this hook, narrowing a window until the tabs
        /// overflow produced no arrows (silently reproducing the bug they
        /// exist to fix) and widening one left the strip scrolled, with
        /// early tabs stranded off the left edge, until some unrelated
        /// edit or save happened to refresh the chrome.
        ///
        /// On every resize step rather than only at
        /// `windowDidEndLiveResize:`: the arrows should appear as the
        /// window narrows past the overflow point, not a moment after the
        /// user lets go. The strip is a few dozen small controls and is
        /// rebuilt wholesale anyway.
        /// It also re-lays the chrome bands, which matters only once the
        /// Find-in-Files dock is open: the dock is a fixed-height strip,
        /// so autoresizing gives the whole vertical delta to the editor
        /// and a window shrunk far enough would starve it while the dock
        /// kept its old height. `relayout_chrome` re-derives every band
        /// and re-clamps the dock, which is what `ui_win32` does from its
        /// own `WM_SIZE`.
        #[unsafe(method(windowDidResize:))]
        fn window_did_resize(&self, _notification: &NSNotification) {
            crate::at_callback_boundary("window:didResize", (), || {
                crate::relayout_chrome_bands();
                crate::refresh_tab_chrome();
            });
        }

        /// The Preferences window's close, which stores what it shows,
        /// or the main window's close button: on this single-window
        /// editor, the user quitting — answered by quitting rather than
        /// closing. See [`crate::main_window_should_close`]. A panic lets
        /// the window close, which still quits, the old way round.
        #[unsafe(method(windowShouldClose:))]
        fn window_should_close(&self, sender: &NSWindow) -> bool {
            crate::at_callback_boundary("window:shouldClose", true, || {
                crate::preferences::should_close(sender)
                    .unwrap_or_else(|| crate::main_window_should_close(sender))
            })
        }

        /// A window closed without being asked first: the Preferences
        /// panel stores what it shows, if it has not.
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, notification: &NSNotification) {
            crate::at_callback_boundary("window:willClose", (), || {
                let window = notification
                    .object()
                    .and_then(|object| object.downcast::<NSWindow>().ok());
                if let Some(window) = window {
                    crate::preferences::should_close(&window);
                }
            });
        }
    }

    unsafe impl NSMenuDelegate for Actions {
        /// Regenerate a menu whose contents depend on live model state,
        /// just before it is shown.
        ///
        /// Four menus need it. The Window menu's buffer list changes
        /// with every open, close and reorder, and the File menu's
        /// recent-files rows with every open and close; the Language
        /// menu's loaded-UDL rows cannot be built at construction at
        /// all, because [`build_language_menu`] runs before `Shell::new`
        /// and so before any UDL registry exists. In each case
        /// rebuilding on demand beats pushing an update from every path
        /// that could invalidate the list — the same reasoning that
        /// makes `TabStrip::sync` total rather than incremental.
        ///
        /// The Plugins menu is here for a different reason: this is the
        /// **lazy-load trigger**. Nothing is `dlopen`ed until the menu is
        /// first opened (DESIGN.md §6.4), so the rebuild both maps the
        /// plugins and builds their items from what came back.
        ///
        /// Each menu is identified by its **title** ([`is_file_menu`],
        /// [`is_window_menu`], [`is_language_menu`], [`is_plugins_menu`]),
        /// so one delegate serves all four and any future menu with the
        /// same need.
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            crate::at_callback_boundary("menu:needsUpdate", (), || {
                if is_file_menu(menu) {
                    rebuild_recent_region(menu, self);
                } else if is_window_menu(menu) {
                    rebuild_window_menu(menu, self);
                } else if is_language_menu(menu) {
                    add_plugin_lexer_rows(menu, self);
                    rebuild_udl_rows(menu, self);
                    // After the rebuild, so a UDL row added just now can
                    // carry the mark on the pass that created it.
                    mark_language_letter_groups(menu);
                } else if let Some(pane) = crate::editor_menu::pane_of(menu) {
                    crate::editor_menu::rebuild(menu, pane, self);
                } else if is_plugins_menu(menu) {
                    crate::plugin::ensure_loaded_and_rebuild(menu, self);
                }
            });
        }
    }

    impl Actions {
        #[unsafe(method(codeppNewFile:))]
        fn new_file(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:new_file", (), crate::action_new_file);
        }

        #[unsafe(method(codeppOpenFile:))]
        fn open_file(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:open_file", (), crate::action_open_file);
        }

        #[unsafe(method(codeppSaveFile:))]
        fn save_file(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:save_file", (), crate::action_save_file);
        }

        #[unsafe(method(codeppSaveFileAs:))]
        fn save_file_as(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:save_file_as", (), crate::action_save_file_as);
        }

        #[unsafe(method(codeppSaveAll:))]
        fn save_all(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:save_all", (), crate::action_save_all);
        }

        #[unsafe(method(codeppReload:))]
        fn reload(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:reload", (), crate::action_reload);
        }

        /// Close the tab the sender's `tag` names, in its view.
        #[unsafe(method(codeppCloseTab:))]
        fn close_tab(&self, sender: Option<&NSControl>) {
            crate::at_callback_boundary("menu:closeTab", (), || {
                if let Some(sender) = sender {
                    let (pane, id) = crate::tabs::tab_of_close_tag(sender.tag());
                    crate::close_tab_in(pane, id);
                }
            });
        }

        #[unsafe(method(codeppCloseCurrentTab:))]
        fn close_current_tab(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:close_current_tab", (), || {
                // ⌘W closes the window that has the keys, not a tab behind it.
                if crate::preferences::close_if_key() {
                    return;
                }
                crate::action_close_tab();
            });
        }

        /// The 7-second session auto-save. Win32 uses `SetTimer` +
        /// `WM_TIMER` and GTK `g_timeout_add_seconds`; `NSTimer` is the
        /// direct Cocoa analogue and fires on the main run loop, so it
        /// can touch the editor safely.
        #[unsafe(method(codeppAutosaveTick:))]
        fn autosave_tick(&self, _timer: Option<&NSObject>) {
            crate::at_callback_boundary("menu:autosaveTick", (), crate::save_session_now);
        }

        #[unsafe(method(codeppCut:))]
        fn cut(&self, sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:cut", (), || {
                clipboard(sel!(cut:), sender, crate::command::cut);
            });
        }

        #[unsafe(method(codeppCopy:))]
        fn copy(&self, sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:copy", (), || {
                clipboard(sel!(copy:), sender, crate::command::copy);
            });
        }

        // ---- m3d: the rest of the Notepad++ menu tree ----------------

        #[unsafe(method(codeppCloseAll:))]
        fn close_all(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:closeAll", (), crate::action_close_all);
        }

        #[unsafe(method(codeppZoomIn:))]
        fn zoom_in(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:zoomIn", (), || {
                crate::editor_cmd(codepp_scintilla_sys::SCI_ZOOMIN);
            });
        }

        #[unsafe(method(codeppZoomOut:))]
        fn zoom_out(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:zoomOut", (), || {
                crate::editor_cmd(codepp_scintilla_sys::SCI_ZOOMOUT);
            });
        }

        #[unsafe(method(codeppZoomReset:))]
        fn zoom_reset(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:zoomReset", (), crate::reset_zoom);
        }

        /// One selector for all four View toggles, keyed by the item's
        /// `tag`. Four near-identical methods would be four places to
        /// forget to update; the tag is already how every other item here
        /// carries its parameter.
        #[unsafe(method(codeppToggleView:))]
        fn toggle_view(&self, sender: Option<&NSMenuItem>) {
            crate::at_callback_boundary("menu:toggleView", (), || {
                if let Some(sender) = sender {
                    crate::toggle_view_setting_by_tag(sender.tag());
                }
            });
        }

        /// The toolbar's Word Wrap toggle.
        ///
        /// Separate selectors from the View menu's single
        /// `codeppToggleView:` because these are `PushOnPushOff` buttons:
        /// AppKit has already flipped the button's own state by the time
        /// the action fires, so the handler must *apply* that state rather
        /// than invert the model — inverting would fight the button and
        /// land on the wrong value every other click.
        #[unsafe(method(codeppToolbarWordWrap:))]
        fn toolbar_word_wrap(&self, sender: Option<&NSButton>) {
            crate::at_callback_boundary("toolbar:wordWrap", (), || {
                if let Some(sender) = sender {
                    crate::set_view_setting(0, sender.state() != 0);
                }
            });
        }

        /// The toolbar's Show All Characters toggle — whitespace *and*
        /// EOL together, matching Win32's combined button.
        #[unsafe(method(codeppToolbarShowAllChars:))]
        fn toolbar_show_all_chars(&self, sender: Option<&NSButton>) {
            crate::at_callback_boundary("toolbar:showAllChars", (), || {
                if let Some(sender) = sender {
                    crate::set_show_all_chars(sender.state() != 0);
                }
            });
        }

        /// The toolbar's Show Indent Guide toggle.
        #[unsafe(method(codeppToolbarIndentGuide:))]
        fn toolbar_indent_guide(&self, sender: Option<&NSButton>) {
            crate::at_callback_boundary("toolbar:indentGuide", (), || {
                if let Some(sender) = sender {
                    crate::set_view_setting(3, sender.state() != 0);
                }
            });
        }

        // ---- m4c: the Document Map ---------------------------------

        /// The View menu's Document Map entry. The mark is resolved in
        /// `validateMenuItem:` from the live panel state, so this only
        /// has to flip it.
        #[unsafe(method(codeppToggleDocMap:))]
        fn toggle_doc_map(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("view:toggleDocMap", (), crate::docmap::toggle_from_menu);
        }

        /// The toolbar's Document Map toggle. `PushOnPushOff`, so AppKit
        /// has already flipped the button by the time this fires — apply
        /// its state rather than inverting the model, or the two land on
        /// opposite values every other click.
        #[unsafe(method(codeppToolbarDocMap:))]
        fn toolbar_doc_map(&self, sender: Option<&NSButton>) {
            crate::at_callback_boundary("toolbar:docMap", (), || {
                if let Some(sender) = sender {
                    crate::docmap::set_from_toolbar(sender.state() != 0);
                }
            });
        }

        // ---- the docking subsystem -----------------------------------

        /// The ✕ on a dock group's caption. The button's tag carries the
        /// group id; the dock resolves that to the group's *active* panel
        /// and routes through that panel's own hide path, so the ✕
        /// behaves exactly like the View toggle's hide half.
        #[unsafe(method(codeppDockClose:))]
        fn dock_close(&self, sender: Option<&NSButton>) {
            crate::at_callback_boundary("dock:close", (), || {
                if let Some(sender) = sender {
                    if let Ok(id) = u32::try_from(sender.tag()) {
                        crate::dock::close_active_panel(id);
                    }
                }
            });
        }

        /// View → Focus on Another View.
        #[unsafe(method(codeppFocusOtherView:))]
        fn focus_other_view(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary(
                "view:focusOtherView",
                (),
                crate::panes::focus_other_view,
            );
        }

        /// View → a folding command, the one `fold_command` gives the
        /// item's tag.
        #[unsafe(method(codeppFold:))]
        fn fold(&self, sender: Option<&NSMenuItem>) {
            crate::at_callback_boundary("view:fold", (), || {
                if let Some((target, contract)) = sender.and_then(|s| fold_command(s.tag())) {
                    fold(target, contract);
                }
            });
        }

        // ---- m4d: the workspace tree -------------------------------

        /// The View menu's "Folder as Workspace" entry. With no folder
        /// open yet this routes to the picker rather than showing an
        /// empty panel — see `workspace::set_visible`.
        #[unsafe(method(codeppToggleWorkspace:))]
        fn toggle_workspace(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("view:toggleWorkspace", (), || {
                crate::workspace::set_visible(!crate::workspace::is_visible());
            });
        }

        /// File → Open Folder as Workspace…
        #[unsafe(method(codeppOpenFolderAsWorkspace:))]
        fn open_folder_as_workspace(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary(
                "file:openFolderAsWorkspace",
                (),
                crate::workspace::open_folder_flow,
            );
        }

        /// The toolbar's toggle. `PushOnPushOff`, so apply the button's
        /// state rather than inverting the model.
        #[unsafe(method(codeppToolbarWorkspace:))]
        fn toolbar_workspace(&self, sender: Option<&NSButton>) {
            crate::at_callback_boundary("toolbar:workspace", (), || {
                if let Some(sender) = sender {
                    crate::workspace::set_visible(sender.state() != 0);
                }
            });
        }

        #[unsafe(method(codeppWorkspaceFoldAll:))]
        fn workspace_fold_all(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("workspace:foldAll", (), crate::workspace::fold_all);
        }

        #[unsafe(method(codeppWorkspaceUnfoldAll:))]
        fn workspace_unfold_all(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("workspace:unfoldAll", (), crate::workspace::unfold_all);
        }

        #[unsafe(method(codeppWorkspaceLocate:))]
        fn workspace_locate(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary(
                "workspace:locate",
                (),
                crate::workspace::locate_current,
            );
        }

        /// A double-clicked tree row.
        #[unsafe(method(codeppWorkspaceActivate:))]
        fn workspace_activate(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary(
                "workspace:activate",
                (),
                crate::workspace::activate_selected_row,
            );
        }

        // The context menu. Each item carries its row's node id in its
        // `tag`, never a row index — a row index would address a
        // different file if the tree changed between opening the menu and
        // clicking it, which is the same class of bug DESIGN.md §7.4
        // records for the Win32 tab strip's arm/commit race.
        #[unsafe(method(codeppWorkspaceOpen:))]
        fn workspace_open(&self, sender: Option<&NSMenuItem>) {
            workspace_command(sender, crate::workspace::Command::Open);
        }

        #[unsafe(method(codeppWorkspaceCopyPath:))]
        fn workspace_copy_path(&self, sender: Option<&NSMenuItem>) {
            workspace_command(sender, crate::workspace::Command::CopyPath);
        }

        #[unsafe(method(codeppWorkspaceCopyName:))]
        fn workspace_copy_name(&self, sender: Option<&NSMenuItem>) {
            workspace_command(sender, crate::workspace::Command::CopyName);
        }

        #[unsafe(method(codeppWorkspaceRunBySystem:))]
        fn workspace_run_by_system(&self, sender: Option<&NSMenuItem>) {
            workspace_command(sender, crate::workspace::Command::RunBySystem);
        }

        #[unsafe(method(codeppWorkspaceRevealInFinder:))]
        fn workspace_reveal(&self, sender: Option<&NSMenuItem>) {
            workspace_command(sender, crate::workspace::Command::RevealInFinder);
        }

        #[unsafe(method(codeppWorkspaceFindInFiles:))]
        fn workspace_find_in_files(&self, sender: Option<&NSMenuItem>) {
            workspace_command(sender, crate::workspace::Command::FindInFiles);
        }

        #[unsafe(method(codeppWorkspaceRemoveRoot:))]
        fn workspace_remove_root(&self, sender: Option<&NSMenuItem>) {
            workspace_command(sender, crate::workspace::Command::RemoveRoot);
        }

        // ---- m4a: search -------------------------------------------

        #[unsafe(method(codeppShowFind:))]
        fn show_find(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:showFind", (), crate::search::show_find);
        }

        #[unsafe(method(codeppShowReplace:))]
        fn show_replace(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:showReplace", (), crate::search::show_replace);
        }

        #[unsafe(method(codeppShowGoto:))]
        fn show_goto(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:showGoto", (), crate::search::show_goto);
        }

        #[unsafe(method(codeppFindNext:))]
        fn find_next(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("search:findNext", (), || crate::search::do_find(true));
        }

        #[unsafe(method(codeppFindPrevious:))]
        fn find_previous(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("search:findPrev", (), || crate::search::do_find(false));
        }

        /// Find Next from the *menu*, which must work with the panel
        /// closed — so it repeats the shell's remembered query rather than
        /// reading the panel's field. See `search::find_next_repeat`.
        #[unsafe(method(codeppFindNextRepeat:))]
        fn find_next_repeat(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:findNext", (), crate::search::find_next_repeat);
        }

        #[unsafe(method(codeppFindPrevRepeat:))]
        fn find_prev_repeat(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:findPrev", (), crate::search::find_prev_repeat);
        }

        #[unsafe(method(codeppCount:))]
        fn count_matches(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("search:count", (), crate::search::do_count);
        }

        #[unsafe(method(codeppReplace:))]
        fn replace_one(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("search:replace", (), crate::search::do_replace_one);
        }

        #[unsafe(method(codeppReplaceAll:))]
        fn replace_all(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("search:replaceAll", (), crate::search::do_replace_all);
        }

        // ---- m4b: find in files ------------------------------------

        #[unsafe(method(codeppShowFindInFiles:))]
        fn show_find_in_files(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary(
                "menu:showFindInFiles",
                (),
                crate::search::show_find_in_files,
            );
        }

        #[unsafe(method(codeppFifFindAll:))]
        fn fif_find_all(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("fif:findAll", (), crate::search::do_find_all);
        }

        #[unsafe(method(codeppFifReplaceInFiles:))]
        fn fif_replace_in_files(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary(
                "fif:replaceInFiles",
                (),
                crate::search::do_replace_in_files,
            );
        }

        #[unsafe(method(codeppFifBrowse:))]
        fn fif_browse(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("fif:browse", (), crate::search::browse_fif_directory);
        }

        #[unsafe(method(codeppFifCancel:))]
        fn fif_cancel(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("fif:cancel", (), crate::fif::cancel_job);
        }

        #[unsafe(method(codeppFifClose:))]
        fn fif_close(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("fif:close", (), crate::fif::close_dock);
        }

        /// A results row was double-clicked.
        ///
        /// The row index comes from the *sender* rather than from the
        /// table's selection: `clickedRow` is what the double-click
        /// actually hit, and it is `-1` for a click on the header or on
        /// empty space below the last row, which the handler rejects.
        #[unsafe(method(codeppFifRowActivated:))]
        fn fif_row_activated(&self, sender: Option<&NSTableView>) {
            crate::at_callback_boundary("fif:rowActivated", (), || {
                if let Some(table) = sender {
                    crate::fif::row_activated(table.clickedRow());
                }
            });
        }

        /// Every entry of a tab's context menu. Records the choice only;
        /// `tab_menu::show` carries it out once the menu has returned.
        /// Carries the command's index in `tab_menu`'s table as the tag.
        #[unsafe(method(codeppTabMenuCommand:))]
        fn tab_menu_command(&self, sender: Option<&NSMenuItem>) {
            crate::at_callback_boundary("tabs:contextMenu", (), || {
                if let Some(sender) = sender {
                    crate::tab_menu::choose(sender.tag());
                }
            });
        }

        /// The overflow arrows of a tab strip, whose tag is its view.
        #[unsafe(method(codeppScrollTabsLeft:))]
        fn scroll_tabs_left(&self, sender: Option<&NSControl>) {
            crate::at_callback_boundary("tabs:scrollLeft", (), || {
                crate::scroll_tabs(false, sender.map_or(0, NSControl::tag));
            });
        }

        #[unsafe(method(codeppScrollTabsRight:))]
        fn scroll_tabs_right(&self, sender: Option<&NSControl>) {
            crate::at_callback_boundary("tabs:scrollRight", (), || {
                crate::scroll_tabs(true, sender.map_or(0, NSControl::tag));
            });
        }

        #[unsafe(method(codeppSetEncoding:))]
        fn set_encoding(&self, sender: Option<&NSMenuItem>) {
            crate::at_callback_boundary("menu:setEncoding", (), || {
                if let Some(sender) = sender {
                    crate::apply_encoding_by_tag(sender.tag());
                }
            });
        }

        /// Edit → EOL Conversion. Carries its row's index in
        /// [`codepp_shell::EOL_CONVERSION_ROWS`] as the tag.
        #[unsafe(method(codeppConvertEol:))]
        fn convert_eol(&self, sender: Option<&NSMenuItem>) {
            crate::at_callback_boundary("menu:convertEol", (), || {
                if let Some(sender) = sender {
                    crate::convert_active_eol_by_tag(sender.tag());
                }
            });
        }

        /// Search → Style All Occurrences of Token; the tag is the style.
        #[unsafe(method(codeppStyleToken:))]
        fn style_token(&self, sender: Option<&NSMenuItem>) {
            crate::at_callback_boundary("menu:styleToken", (), || {
                if let Some(style) = sender.and_then(|s| usize::try_from(s.tag()).ok()) {
                    crate::style_token(style);
                }
            });
        }

        /// Search → Style One Token; the tag is the style.
        #[unsafe(method(codeppStyleOneToken:))]
        fn style_one_token(&self, sender: Option<&NSMenuItem>) {
            crate::at_callback_boundary("menu:styleOneToken", (), || {
                if let Some(style) = sender.and_then(|s| usize::try_from(s.tag()).ok()) {
                    crate::style_one_token(style);
                }
            });
        }

        /// An entry of an editor's context menu; the tag is its place among
        /// the commands of that menu.
        #[unsafe(method(codeppEditorMenuCommand:))]
        fn editor_menu_command(&self, sender: Option<&NSMenuItem>) {
            crate::at_callback_boundary("editor:contextMenu", (), || {
                if let Some(sender) = sender {
                    crate::editor_menu::choose(sender.tag());
                }
            });
        }

        /// Search → Clear Style; the tag is the style, and the one after the
        /// last stands for every style.
        #[unsafe(method(codeppClearTokenStyle:))]
        fn clear_token_style(&self, sender: Option<&NSMenuItem>) {
            crate::at_callback_boundary("menu:clearTokenStyle", (), || {
                if let Some(style) = sender.and_then(|s| usize::try_from(s.tag()).ok()) {
                    let one = style < codepp_editor::occurrences::TOKEN_STYLES;
                    crate::clear_token_styles(one.then_some(style));
                }
            });
        }

        #[unsafe(method(codeppSetLanguage:))]
        fn set_language(&self, sender: Option<&NSMenuItem>) {
            crate::at_callback_boundary("menu:setLanguage", (), || {
                if let Some(sender) = sender {
                    crate::apply_language(sender.tag() as i32);
                }
            });
        }

        #[unsafe(method(codeppShowPreferences:))]
        fn show_preferences(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:showPreferences", (), crate::preferences::show);
        }

        #[unsafe(method(codeppPrint:))]
        fn print(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:print", (), crate::print::show);
        }

        #[unsafe(method(codeppShowStyleConfig:))]
        fn show_style_config(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:showStyleConfig", (), crate::style_config::show);
        }

        /// Exists only so AppKit groups the Preferences dialog's three
        /// display-mode radio buttons — the shared superview is not
        /// enough on its own, measured; see the call site in
        /// `preferences::build_dialog`. No target is set, so this is
        /// never actually dispatched; the states are read back when the
        /// dialog closes.
        #[unsafe(method(codeppPrefsDisplayMode:))]
        fn prefs_display_mode(&self, _sender: Option<&NSObject>) {}

        /// A checkbox of the Preferences dialog's Highlighting page: grey
        /// those that have no effect now.
        #[unsafe(method(codeppPrefsHighlighting:))]
        fn prefs_highlighting(&self, sender: Option<&NSButton>) {
            crate::at_callback_boundary("menu:prefsHighlighting", (), || {
                if let Some(checkbox) = sender {
                    crate::preferences::highlighting_clicked(checkbox);
                }
            });
        }

        /// A control of the Preferences dialog's Editing 1 page. Sharing it
        /// groups the radio buttons too.
        #[unsafe(method(codeppPrefsEditing:))]
        fn prefs_editing(&self, sender: Option<&NSControl>) {
            crate::at_callback_boundary("menu:prefsEditing", (), || {
                if let Some(control) = sender {
                    crate::preferences::editing_clicked(control);
                }
            });
        }

        /// A "Fold Margin Style" radio button of the Preferences dialog.
        /// Sharing it groups them.
        #[unsafe(method(codeppPrefsFoldStyle:))]
        fn prefs_fold_style(&self, sender: Option<&NSButton>) {
            crate::at_callback_boundary("menu:prefsFoldStyle", (), || {
                if let Some(radio) = sender {
                    crate::preferences::fold_style_clicked(radio);
                }
            });
        }

        /// The Find panel's "Match case" or "Whole word".
        #[unsafe(method(codeppFindOption:))]
        fn find_option(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("search:option", (), crate::search::options_changed);
        }

        /// The Preferences dialog's "Background mode" checkbox: show the
        /// edge at once (`preferences::edge_background_clicked`).
        #[unsafe(method(codeppPrefsEdgeBackground:))]
        fn prefs_edge_background(&self, sender: Option<&NSButton>) {
            crate::at_callback_boundary("menu:prefsEdgeBackground", (), || {
                if let Some(checkbox) = sender {
                    crate::preferences::edge_background_clicked(checkbox);
                }
            });
        }

        /// Open a recent file. Carries its index in the list as the
        /// tag; see [`crate::open_recent_at`] for why an index is safe
        /// here where a tab would need an id.
        #[unsafe(method(codeppOpenRecentAt:))]
        fn open_recent_at(&self, sender: Option<&NSMenuItem>) {
            crate::at_callback_boundary("menu:openRecentAt", (), || {
                if let Some(index) = sender.and_then(|s| usize::try_from(s.tag()).ok()) {
                    crate::open_recent_at(index);
                }
            });
        }

        #[unsafe(method(codeppRestoreRecentClosed:))]
        fn restore_recent_closed(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary(
                "menu:restoreRecentClosed",
                (),
                crate::restore_recent_closed,
            );
        }

        #[unsafe(method(codeppOpenAllRecent:))]
        fn open_all_recent(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:openAllRecent", (), crate::open_all_recent);
        }

        #[unsafe(method(codeppEmptyRecentFiles:))]
        fn empty_recent_files(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:emptyRecentFiles", (), crate::empty_recent_files);
        }

        /// Reveal the `userDefineLangs` folder in Finder, so a user can
        /// drop a `.udl.xml` in without leaving the app.
        #[unsafe(method(codeppOpenUdlFolder:))]
        fn open_udl_folder(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:openUdlFolder", (), open_udl_folder);
        }

        /// Open the N++ community UDL collection in the browser.
        #[unsafe(method(codeppOpenUdlCollection:))]
        fn open_udl_collection(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:openUdlCollection", (), open_udl_collection);
        }

        /// Window-menu buffer switch. Carries `Tab.id`, like every other
        /// tab-addressing control in this backend.
        #[unsafe(method(codeppSelectTabMenu:))]
        fn select_tab_menu(&self, sender: Option<&NSMenuItem>) {
            crate::at_callback_boundary("menu:selectTab", (), || {
                if let Some(sender) = sender {
                    crate::select_tab_by_id(sender.tag() as i32);
                    // The switch's `NPPN_BUFFERACTIVATED`, before
                    // returning.
                    crate::drain_shell();
                }
            });
        }

        #[unsafe(method(codeppOpenHelpUrl:))]
        fn open_help_url(&self, sender: Option<&NSMenuItem>) {
            crate::at_callback_boundary("menu:openHelpUrl", (), || {
                if let Some(sender) = sender {
                    open_help_url(sender.tag());
                }
            });
        }

        /// "?" → "Update Code++": check for a new version now, with the
        /// updater's own window (DESIGN.md §11.5).
        #[unsafe(method(codeppCheckForUpdates:))]
        fn check_for_updates(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:checkForUpdates", (), crate::updater::check_now);
        }

        /// Run one plugin's menu command. Carries the host-allocated
        /// `FuncItem.cmd_id` in its tag — an **id**, not an index, so a
        /// rebuild between opening the menu and clicking it resolves to
        /// "gone" rather than to a different command.
        #[unsafe(method(codeppPluginCommand:))]
        fn plugin_command(&self, sender: Option<&NSMenuItem>) {
            crate::at_callback_boundary("menu:pluginCommand", (), || {
                if let Some(sender) = sender {
                    crate::plugin::on_plugin_command(sender.tag() as i32);
                }
            });
        }

        /// A plugin's toolbar button (`NPPM_ADDTOOLBARICON`): run the
        /// command its tag names — a command id, like a menu item's —
        /// then show the plugin's mark for it. The button is push-on
        /// push-off so it can show that mark, which means AppKit has
        /// already flipped its state for the click by now; the mark is
        /// the plugin's to set, as the menu item's is, so it is put back
        /// from the plugin's record once the command has run.
        #[unsafe(method(codeppPluginToolbarCommand:))]
        fn plugin_toolbar_command(&self, sender: Option<&NSButton>) {
            crate::at_callback_boundary("toolbar:pluginCommand", (), || {
                let Some(sender) = sender else {
                    return;
                };
                let Ok(cmd_id) = i32::try_from(sender.tag()) else {
                    return;
                };
                crate::plugin::on_plugin_command(cmd_id);
                sender.setState(isize::from(crate::plugin::menu_mark(cmd_id)));
            });
        }

        #[unsafe(method(codeppPluginManager:))]
        fn plugin_manager(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary(
                "menu:pluginManager",
                (),
                crate::plugin::show_plugin_manager,
            );
        }

        #[unsafe(method(codeppOpenPluginFolder:))]
        fn open_plugin_folder(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary(
                "menu:openPluginFolder",
                (),
                crate::plugin::open_plugin_folder,
            );
        }

        #[unsafe(method(codeppAbout:))]
        fn about(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary("menu:about", (), || show_about(self.mtm()));
        }

        #[unsafe(method(codeppRestoreWindowSize:))]
        fn restore_window_size(&self, _sender: Option<&NSObject>) {
            crate::at_callback_boundary(
                "menu:restoreWindowSize",
                (),
                crate::restore_default_window_size,
            );
        }

        /// AppKit's per-item enable/disable hook, which is also where a
        /// check or radio mark belongs.
        ///
        /// **This runs only because automatic menu enabling is left on.**
        /// AppKit drives the whole validation protocol from that flag, so
        /// a `setAutoenablesItems(false)` anywhere in this file would
        /// silently stop every check and radio mark below from ever being
        /// painted — the menus would still open and every command would
        /// still work, which is what makes it worth stating. It is also
        /// what greys the not-yet-implemented placeholders: they carry no
        /// action, so AppKit finds no implementor. See [`add_disabled`].
        ///
        /// **Why state is set here rather than when the item is built.**
        /// A language, encoding or View toggle can change from somewhere
        /// other than its own menu item — a tab switch, a plugin, the
        /// toolbar — so a mark written once at build time drifts. AppKit
        /// calls this for every item just before its menu is displayed,
        /// which is exactly the refresh point `ui_gtk` gets from a
        /// `connect_show` handler per menu. Doing it here means one place
        /// instead of three, and no `REFRESHING_MARKS`-style re-entrancy
        /// flag: setting `state` does not fire the item's action, whereas
        /// GTK's `set_active` does.
        /// Keeps AppKit from greying the items while a dialog is up, for
        /// the sake of Cut and Copy in its fields; [`validate`] greys the
        /// others then.
        #[unsafe(method(worksWhenModal))]
        fn works_when_modal(&self) -> bool {
            true
        }

        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> bool {
            crate::at_callback_boundary("menu:validate", true, || validate(item))
        }
    }
);

/// Run one workspace context-menu command, reading the row's node id out
/// of the sender's tag.
///
/// A **node id**, not a row index: ids are allocated monotonically and
/// never reused, so a tree that changed between opening the menu and
/// clicking it resolves to "gone" rather than to a different file. The
/// same rule the tab strip follows, and for the same reason — DESIGN.md
/// §7.4 records the index-keyed version of this bug on Win32.
fn workspace_command(sender: Option<&NSMenuItem>, command: crate::workspace::Command) {
    crate::at_callback_boundary("workspace:contextCommand", (), || {
        if let Some(sender) = sender {
            if let Ok(id) = u64::try_from(sender.tag()) {
                crate::workspace::context_command(command, id);
            }
        }
    });
}

/// Cut or Copy: `in_editor` where one of the user's editor views has the
/// keyboard, and otherwise the `standard` action, for whatever has it, as a
/// menu item without a target would send it.
fn clipboard(standard: Sel, sender: Option<&NSObject>, in_editor: fn()) {
    if crate::panes::editor_has_keyboard() {
        in_editor();
    } else if let Some(mtm) = MainThreadMarker::new() {
        let sender = sender.map(AsRef::as_ref);
        // SAFETY: a standard action, which takes the sender alone.
        unsafe {
            NSApplication::sharedApplication(mtm).sendAction_to_from(standard, None, sender);
        }
    }
}

/// Whether Cut or Copy can be chosen, as [`clipboard`] would carry it out.
/// What is not an editor view of the user's is asked about an item with the
/// `standard` action, the one it knows.
fn clipboard_works(standard: Sel, title: &NSString) -> bool {
    if crate::panes::editor_has_keyboard() {
        return crate::state::with_state(|st| {
            let can = st.editor().can_do();
            if standard == sel!(cut:) {
                can.cut
            } else {
                can.copy
            }
        })
        .unwrap_or(false);
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    // SAFETY: plain queries on the main thread. Both validating methods take
    // the item and answer a BOOL, and each is asked for first.
    unsafe {
        let Some(target) = NSApplication::sharedApplication(mtm).targetForAction(standard) else {
            return false;
        };
        let item = NSMenuItem::new(mtm);
        item.setTitle(title);
        item.setAction(Some(standard));
        let answers = |sel: Sel| -> bool { msg_send![&*target, respondsToSelector: sel] };
        if answers(sel!(validateMenuItem:)) {
            msg_send![&*target, validateMenuItem: &*item]
        } else if answers(sel!(validateUserInterfaceItem:)) {
            msg_send![&*target, validateUserInterfaceItem: &*item]
        } else {
            true
        }
    }
}

/// Compute (and apply) the display state of one menu item.
///
/// Returns whether the item is enabled. Items with no action, or with an
/// action this does not recognise, are left alone and enabled — that
/// covers the Edit menu's responder-chain items, whose enabling AppKit
/// resolves against the Scintilla view rather than against us.
fn validate(item: &NSMenuItem) -> bool {
    // Open above a run loop a plugin runs inside a notification of
    // Scintilla's document, the menu offers nothing: a command could take
    // that document off the view.
    if codepp_plugin_host::sci_relay::document_is_notifying() {
        return false;
    }
    let Some(action) = item.action() else {
        return true;
    };
    let clipboard = action == sel!(codeppCut:) || action == sel!(codeppCopy:);
    let modal = MainThreadMarker::new().is_some_and(|mtm| {
        NSApplication::sharedApplication(mtm)
            .modalWindow()
            .is_some()
    });
    if modal && !clipboard {
        return false;
    }
    let tag = item.tag();
    if action == sel!(codeppSetLanguage:) {
        let active = crate::active_lang_id();
        item.setState(isize::from(active == Some(tag as i32)));
    } else if action == sel!(codeppSetEncoding:) {
        item.setState(isize::from(crate::active_encoding_tag() == Some(tag)));
    } else if action == sel!(codeppToggleView:) {
        item.setState(isize::from(crate::view_setting_by_tag(tag)));
    } else if action == sel!(codeppSelectTabMenu:) {
        item.setState(isize::from(crate::active_tab_id() == Some(tag as i32)));
    } else if action == sel!(codeppToggleWorkspace:) {
        item.setState(isize::from(crate::workspace::is_visible()));
    } else if action == sel!(codeppToggleDocMap:) {
        // A panel rather than a persisted editor setting, so it carries
        // no `VIEW_TOGGLES` tag and is matched on its selector. The mark
        // still comes from live state, like every other one here.
        item.setState(isize::from(crate::docmap::is_visible()));
    } else if action == sel!(codeppPluginCommand:) {
        // The plugin's own mark (`NPPM_SETMENUITEMCHECK`, `_init2Check`),
        // recorded by command id because the Plugins menu is rebuilt on
        // every open. Read from the plugin module's record, never through
        // `with_state`: AppKit validates while menus track, which can be
        // inside a borrow.
        item.setState(isize::from(crate::plugin::menu_mark(tag as i32)));
    } else if action == sel!(codeppFocusOtherView:) {
        return crate::panes::can_focus_other_view();
    } else if action == sel!(codeppCut:) {
        return clipboard_works(sel!(cut:), &item.title());
    } else if action == sel!(codeppCopy:) {
        return clipboard_works(sel!(copy:), &item.title());
    } else if action == sel!(codeppConvertEol:) {
        // Enabled rather than marked: the row for the kind the buffer
        // already has is greyed, as Notepad++ greys it, and every row
        // while the tab's file is still loading. A declined state read
        // greys it too, until the next validation.
        return crate::eol_conversion_offered_by_tag(tag);
    } else if action == sel!(codeppRestoreRecentClosed:)
        || action == sel!(codeppOpenAllRecent:)
        || action == sel!(codeppEmptyRecentFiles:)
    {
        // The only items here that resolve to *enabled* rather than to a
        // mark: all three act on the recent-files list, so all three are
        // dead while it is empty or the feature is off. `ui_gtk` sets
        // `sensitive` when it builds the region; AppKit asks instead,
        // which means the state cannot go stale between a rebuild and a
        // click — and these three are static, so nothing rebuilds them.
        return crate::has_recent_files();
    } else if action == sel!(codeppCheckForUpdates:) {
        // Greyed until the updater has established, after the first
        // paint, that this copy can update itself, and for good on one
        // that cannot (DESIGN.md §11.5). Read without the window's state.
        return crate::updater::available();
    }
    true
}

/// Reveal the `userDefineLangs` folder in Finder.
///
/// `create_dir_all` first — matching `ui_gtk` and Win32 — so a click
/// that races a between-boots deletion still targets a valid path
/// rather than silently doing nothing.
pub(crate) fn open_udl_folder() {
    let Some(dir) = codepp_platform::user_define_langs_dir() else {
        tracing::warn!("no config dir; cannot open the User Defined Language folder");
        return;
    };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        tracing::warn!(?e, "could not create the User Defined Language folder");
        return;
    }
    let Some(path) = dir.to_str() else {
        tracing::warn!(?dir, "UDL folder path is not valid UTF-8");
        return;
    };
    let url = NSURL::fileURLWithPath(&NSString::from_str(path));
    NSWorkspace::sharedWorkspace().openURL(&url);
}

/// Open the Notepad++ community's User Defined Language collection.
pub(crate) fn open_udl_collection() {
    if let Some(url) = NSURL::URLWithString(&NSString::from_str(UDL_COLLECTION_URL)) {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

/// Open one of the fixed help URLs in the default browser.
///
/// The URL is chosen by tag from a compile-time table — no user- or
/// plugin-supplied string ever reaches `NSWorkspace`, which is the same
/// property `ui_gtk::open_uri`'s call sites hold.
pub(crate) fn open_help_url(tag: isize) {
    let Some(url) = HELP_URLS.get(usize::try_from(tag).unwrap_or(usize::MAX)) else {
        return;
    };
    let Some(url) = NSURL::URLWithString(&NSString::from_str(url.1)) else {
        return;
    };
    NSWorkspace::sharedWorkspace().openURL(&url);
}

impl Actions {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm);
        // SAFETY: `init` on a freshly allocated instance of our own
        // class, which adds no ivars needing other initialisation.
        unsafe { msg_send![this, init] }
    }

    /// Start the repeating session auto-save.
    ///
    /// The returned timer is retained by the run loop, so the caller
    /// does not have to keep it alive; `self` must outlive it, which the
    /// caller guarantees by holding [`Actions`] in the window state.
    pub fn start_autosave(&self, mtm: MainThreadMarker) -> Retained<NSTimer> {
        let _ = mtm;
        // SAFETY: `self` implements `codeppAutosaveTick:` — declared by
        // the `define_class!` block above, so the selector cannot be
        // stale. `NSTimer` strongly retains its target, and the caller
        // additionally holds `Actions` for the process lifetime, so the
        // target outlives every firing.
        unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                AUTOSAVE_INTERVAL_SECS,
                self,
                sel!(codeppAutosaveTick:),
                None,
                true,
            )
        }
    }
}

/// Build and install the whole menu bar.
///
/// `actions` receives every Code++ command; the Edit menu deliberately
/// uses a nil target so its items reach Scintilla through the responder
/// chain (see the module docs).
pub fn install(app: &NSApplication, actions: &Actions, mtm: MainThreadMarker) -> Retained<NSMenu> {
    let main_menu = NSMenu::new(mtm);
    main_menu.addItem(&build_app_menu(actions, mtm));
    main_menu.addItem(&build_file_menu(actions, mtm));
    main_menu.addItem(&build_edit_menu(actions, mtm));
    main_menu.addItem(&build_search_menu(actions, mtm));
    main_menu.addItem(&build_view_menu(actions, mtm));
    main_menu.addItem(&build_encoding_menu(actions, mtm));
    main_menu.addItem(&build_language_menu(actions, mtm));
    main_menu.addItem(&build_plugins_menu(actions, mtm));
    main_menu.addItem(&build_window_menu(actions, mtm));
    main_menu.addItem(&build_help_menu(actions, mtm));
    app.setMainMenu(Some(&main_menu));
    debug_assert!(
        duplicate_key_equivalent(&main_menu).is_none(),
        "two menu items share a key equivalent: {:?} — the earlier menu wins and \
         the later item's shortcut is dead",
        duplicate_key_equivalent(&main_menu)
    );
    main_menu
}

/// The application menu.
///
/// macOS mandates this menu and gives it the process name. The first
/// item of the main menu is *always* treated as the application menu
/// regardless of its title, so the title here is never displayed.
fn build_app_menu(actions: &Actions, mtm: MainThreadMarker) -> Retained<NSMenuItem> {
    let app_item = NSMenuItem::new(mtm);
    let app_menu = NSMenu::new(mtm);
    add(
        &app_menu,
        mtm,
        "About Code++",
        sel!(codeppAbout:),
        "",
        Some(actions),
    );
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));
    // ⌘, and the application menu, which is where macOS mandates
    // Settings live — Notepad++ puts Preferences under a Settings menu,
    // and this is one of the three places the platform overrides that
    // (the m1 convention decision).
    add(
        &app_menu,
        mtm,
        "Settings…",
        sel!(codeppShowPreferences:),
        ",",
        Some(actions),
    );
    // Notepad++ puts this under Settings, which on this platform is the
    // application menu — so it sits beside Settings… rather than under a
    // Settings menu of its own. Same m1 convention decision.
    add(
        &app_menu,
        mtm,
        "Style Configurator…",
        sel!(codeppShowStyleConfig:),
        "",
        Some(actions),
    );
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));
    add(&app_menu, mtm, "Hide Code++", sel!(hide:), "h", None);
    add(
        &app_menu,
        mtm,
        "Hide Others",
        sel!(hideOtherApplications:),
        "",
        None,
    );
    add(
        &app_menu,
        mtm,
        "Show All",
        sel!(unhideAllApplications:),
        "",
        None,
    );
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));
    add(&app_menu, mtm, "Quit Code++", sel!(terminate:), "q", None);
    app_item.setSubmenu(Some(&app_menu));
    app_item
}

/// The File menu — the subset m2 implements.
///
/// Notepad++'s ordering and wording, with ⌘ equivalents of
/// `ui_win32`'s Ctrl accelerators. Close/Close All need the tab strip
/// and arrive in m3; Exit lives in the application menu on this
/// platform.
fn build_file_menu(actions: &Actions, mtm: MainThreadMarker) -> Retained<NSMenuItem> {
    let file_item = NSMenuItem::new(mtm);
    let file_menu = NSMenu::new(mtm);
    file_menu.setTitle(&NSString::from_str("File"));
    add(
        &file_menu,
        mtm,
        "New",
        sel!(codeppNewFile:),
        "n",
        Some(actions),
    );
    add(
        &file_menu,
        mtm,
        "Open…",
        sel!(codeppOpenFile:),
        "o",
        Some(actions),
    );
    // Notepad++'s own File-menu entry, and the discoverable way in to the
    // workspace panel — the View toggle and the toolbar button both route
    // to the same picker when no root is set, but neither reads as "open
    // a folder".
    add(
        &file_menu,
        mtm,
        "Open Folder as Workspace…",
        sel!(codeppOpenFolderAsWorkspace:),
        "",
        Some(actions),
    );
    add(
        &file_menu,
        mtm,
        "Reload from Disk",
        sel!(codeppReload:),
        "r",
        Some(actions),
    );
    file_menu.addItem(&NSMenuItem::separatorItem(mtm));
    add(
        &file_menu,
        mtm,
        "Save",
        sel!(codeppSaveFile:),
        "s",
        Some(actions),
    );
    // ⇧⌘S. An uppercase key equivalent implies Shift by AppKit
    // convention, which is why no explicit modifier mask is set.
    add(
        &file_menu,
        mtm,
        "Save As…",
        sel!(codeppSaveFileAs:),
        "S",
        Some(actions),
    );
    add(
        &file_menu,
        mtm,
        "Save All",
        sel!(codeppSaveAll:),
        "",
        Some(actions),
    );
    file_menu.addItem(&NSMenuItem::separatorItem(mtm));
    add(
        &file_menu,
        mtm,
        "Close",
        sel!(codeppCloseCurrentTab:),
        "w",
        Some(actions),
    );
    add(
        &file_menu,
        mtm,
        "Close All",
        sel!(codeppCloseAll:),
        "W",
        Some(actions),
    );
    file_menu.addItem(&NSMenuItem::separatorItem(mtm));
    add(
        &file_menu,
        mtm,
        "Print…",
        sel!(codeppPrint:),
        "p",
        Some(actions),
    );

    add_recent_files_tail(&file_menu, actions, mtm);
    // SAFETY: `Actions` implements `NSMenuDelegate` and AppKit's
    // delegate reference is weak, while the window state owns `actions`
    // for the process lifetime.
    file_menu.setDelegate(Some(ProtocolObject::from_ref(actions)));
    file_item.setSubmenu(Some(&file_menu));
    file_item
}

/// The static tail of the File menu: the anchor separator the dynamic
/// recent-files rows are spliced above, and the three commands that act
/// on the list.
///
/// The numbered list is dynamic and is spliced in just above this
/// separator on every menu open; the three commands below it are
/// **static**, and that split is forced rather than chosen.
///
/// `menuNeedsUpdate:` is not called when AppKit searches for a key
/// equivalent — measured, with a control: with the region populated,
/// ⇧⌘T resolves and opens a file; with it unpopulated the same
/// synthetic event resolves to nothing, on `NSMenu`'s own
/// `performKeyEquivalent:`, on `NSApp::sendEvent` and when posted to
/// the queue. So a shortcut on a delegate-built item is dead until
/// the user happens to open the menu once, which is exactly the kind
/// of silently half-working state this backend keeps having to fix.
/// `NSMenuDelegate`'s documentation says the menu *is* populated for
/// that search; it is not.
///
/// The documented alternative —
/// `menuHasKeyEquivalent:forEvent:target:action:` — is worse here: it
/// *replaces* AppKit's own search for every menu sharing this
/// delegate, so answering "no" on behalf of the Window menu would
/// kill ⌘M as a side effect.
///
/// Consequence: with "In Submenu" on, Notepad++ nests these three
/// inside the popup and Code++ leaves them flat below it. Recorded
/// rather than hidden — it is three rows against a dead shortcut.
fn add_recent_files_tail(file_menu: &NSMenu, actions: &Actions, mtm: MainThreadMarker) {
    file_menu.addItem(&NSMenuItem::separatorItem(mtm));
    FILE_MENU_RECENT_ANCHOR.with(|c| c.set(file_menu.numberOfItems() - 1));
    add(
        file_menu,
        mtm,
        "Restore Recent Closed File",
        sel!(codeppRestoreRecentClosed:),
        "T",
        Some(actions),
    );
    add(
        file_menu,
        mtm,
        "Open All Recent Files",
        sel!(codeppOpenAllRecent:),
        "",
        Some(actions),
    );
    add(
        file_menu,
        mtm,
        "Empty Recent Files List",
        sel!(codeppEmptyRecentFiles:),
        "",
        Some(actions),
    );
}

/// Title identifying the File menu to the shared menu delegate.
const FILE_MENU_TITLE: &str = "File";

/// True if `menu` is the one [`build_file_menu`] built.
fn is_file_menu(menu: &NSMenu) -> bool {
    menu.title().to_string() == FILE_MENU_TITLE
}

thread_local! {
    /// Index of the separator the dynamic recent-files rows are spliced
    /// in *above*. Zero until [`build_file_menu`] runs, which makes a
    /// rebuild a no-op rather than a splice into a menu it does not
    /// understand.
    static FILE_MENU_RECENT_ANCHOR: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
    /// How many rows the last rebuild inserted, so the next one removes
    /// exactly those and leaves every static File-menu item alone. The
    /// same bookkeeping Win32's `recent_count` does, and `ui_gtk`'s
    /// `RECENT_REGION` widget list.
    static FILE_MENU_RECENT_COUNT: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

/// Rebuild the File menu's dynamic recent-files rows.
///
/// Only the numbered list is dynamic — Restore / Open All / Empty are
/// static, for the key-equivalent reason [`build_file_menu`] records.
/// The rows are spliced in above the anchor separator, giving:
///
/// ```text
/// Print…
/// ──────────                     (only while the list is non-empty)
/// 1: notes.txt                   the dynamic rows: either these, or
/// 2: main.rs                     one "Recent Files" submenu holding them
/// ──────────                     (the static anchor)
/// Restore Recent Closed File  ⇧⌘T
/// Open All Recent Files
/// Empty Recent Files List
/// ```
///
/// With the feature switched off the whole tail is hidden, so the menu
/// ends at Print rather than at a dangling separator. Hidden rather than
/// removed, so the static items and their indices stay put; the shell
/// gates the commands independently anyway.
fn rebuild_recent_region(menu: &NSMenu, actions: &Actions) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let anchor = FILE_MENU_RECENT_ANCHOR.with(std::cell::Cell::get);
    if anchor == 0 {
        // The menu was never built by us. Splicing into it would
        // corrupt something we do not understand.
        //
        // Zero doubles as the sentinel because a real anchor can never
        // be 0: `add_recent_files_tail` runs last, after a dozen
        // File-menu items. Asserted rather than assumed, since a future
        // reordering could silently make the sentinel a valid index.
        return;
    }
    debug_assert!(
        anchor > 0,
        "the recent-files anchor is also the unbuilt sentinel; \
         `add_recent_files_tail` must not be the first thing in the File menu"
    );
    // Remove exactly what the previous rebuild inserted. Each removal
    // shifts the rest down, so the same index serves every time.
    //
    // **Before** reading the state, deliberately. The read can be
    // declined (a re-entrant borrow), and unlike the Window and Language
    // menus — which leave their rows in place on a decline — these rows
    // have to go: their tag is a *list index*, and `open_recent_at`
    // resolves it against the live list at click time, so a row left
    // behind could open a file other than the one it names. The Window
    // menu's tag is a `Tab.id` and the Language menu's a language id;
    // both stay meaningful, which is why only this one clears.
    for _ in 0..FILE_MENU_RECENT_COUNT.with(std::cell::Cell::get) {
        menu.removeItemAtIndex(anchor);
    }
    FILE_MENU_RECENT_COUNT.with(|c| c.set(0));

    let Some((rows, cfg)) = crate::recent_file_rows() else {
        // Declined borrow, not "no recent files" — the rows are gone
        // rather than stale, and the next open rebuilds them.
        return;
    };

    // The anchor separator and the three static commands below it.
    let active = cfg.is_active();
    for i in anchor..menu.numberOfItems() {
        if let Some(item) = menu.itemAtIndex(i) {
            item.setHidden(!active);
        }
    }
    if !active || rows.is_empty() {
        return;
    }

    // Built into a scratch menu first, so the flat and nested layouts
    // share one construction.
    let region = NSMenu::new(mtm);
    for (index, label) in rows.into_iter().enumerate() {
        let item = add(
            &region,
            mtm,
            &label,
            sel!(codeppOpenRecentAt:),
            "",
            Some(actions),
        );
        item.setTag(isize::try_from(index).unwrap_or(isize::MAX));
    }

    let mut inserted: Vec<Retained<NSMenuItem>> = vec![NSMenuItem::separatorItem(mtm)];
    if cfg.in_submenu {
        let parent = NSMenuItem::new(mtm);
        parent.setTitle(&NSString::from_str("Recent Files"));
        parent.setSubmenu(Some(&region));
        inserted.push(parent);
    } else {
        // An `NSMenuItem` belongs to at most one menu, so each has to
        // leave `region` before it can join the File menu.
        while region.numberOfItems() > 0 {
            let Some(item) = region.itemAtIndex(0) else {
                break;
            };
            region.removeItemAtIndex(0);
            inserted.push(item);
        }
    }

    for (offset, item) in inserted.iter().enumerate() {
        menu.insertItem_atIndex(item, anchor + isize::try_from(offset).unwrap_or(0));
    }
    FILE_MENU_RECENT_COUNT.with(|c| c.set(isize::try_from(inserted.len()).unwrap_or(0)));
}

/// The Edit menu.
///
/// Every item targets a **standard AppKit action selector with a nil
/// target**, so AppKit sends it down the responder chain and it lands on
/// whichever view is first responder. Scintilla's content view
/// implements all of them (`cocoa/ScintillaView.mm:909` `selectAll:`,
/// `:924` `copy:`, `:939` `undo:`, and the rest alongside) plus
/// `validateUserInterfaceItem:` (`:962`), so the items also grey
/// themselves out correctly with no work on our side.
///
/// The exceptions target `actions` and are greyed by [`validate`]. Cut and
/// Copy can take the caret's whole line in the editor, which the view's own
/// do not; anywhere else they are the standard ones ([`clipboard`]). And
/// below a separator, as Notepad++ has it, EOL Conversion, whose rows are
/// Code++ commands.
fn build_edit_menu(actions: &Actions, mtm: MainThreadMarker) -> Retained<NSMenuItem> {
    let edit_item = NSMenuItem::new(mtm);
    let edit_menu = NSMenu::new(mtm);
    edit_menu.setTitle(&NSString::from_str("Edit"));
    add(&edit_menu, mtm, "Undo", sel!(undo:), "z", None);
    add(&edit_menu, mtm, "Redo", sel!(redo:), "Z", None);
    edit_menu.addItem(&NSMenuItem::separatorItem(mtm));
    let (cut, copy) = (sel!(codeppCut:), sel!(codeppCopy:));
    add(&edit_menu, mtm, "Cut", cut, "x", Some(actions));
    add(&edit_menu, mtm, "Copy", copy, "c", Some(actions));
    add(&edit_menu, mtm, "Paste", sel!(paste:), "v", None);
    add(&edit_menu, mtm, "Delete", sel!(delete:), "", None);
    add(&edit_menu, mtm, "Select All", sel!(selectAll:), "a", None);
    edit_menu.addItem(&NSMenuItem::separatorItem(mtm));
    let (eol_item, eol_menu) = submenu("EOL Conversion", mtm);
    for (tag, (label, _)) in codepp_shell::EOL_CONVERSION_ROWS.iter().enumerate() {
        let row = add(
            &eol_menu,
            mtm,
            label,
            sel!(codeppConvertEol:),
            "",
            Some(actions),
        );
        row.setTag(isize::try_from(tag).unwrap_or(isize::MAX));
    }
    edit_menu.addItem(&eol_item);
    edit_item.setSubmenu(Some(&edit_menu));
    edit_item
}

// --- m3d: the rest of the tree ----------------------------------------

/// The `?` menu's external links, indexed by the menu item's tag.
///
/// Compile-time table rather than a per-item string, so
/// [`open_help_url`] can never be handed a URL that came from a file, a
/// plugin or a user. The URLs themselves must agree with `ui_win32`'s
/// and `ui_gtk`'s `HELP_*_URL` constants.
const HELP_URLS: &[(&str, &str)] = &[
    ("Code++ Home", "https://code-plus-plus.org/"),
    (
        "Code++ Project Page",
        "https://github.com/TheFlipside/code-plus-plus",
    ),
    (
        "Code++ Community (Forum)",
        "https://community.code-plus-plus.org/",
    ),
];

/// The Encoding menu's rows, indexed by the item's tag.
///
/// `None` is ANSI, which Code++ does not offer as a *save* encoding —
/// listed and disabled so the menu reads the same as Notepad++'s rather
/// than silently omitting a row users look for. Same treatment `ui_gtk`
/// gives it.
fn encoding_rows() -> [(&'static str, Option<codepp_core::Encoding>); 5] {
    [
        ("ANSI", None),
        ("UTF-8 (no BOM)", Some(codepp_core::Encoding::Utf8)),
        ("UTF-8 with BOM", Some(codepp_core::Encoding::Utf8Bom)),
        ("UTF-16 LE BOM", Some(codepp_core::Encoding::Utf16LeBom)),
        ("UTF-16 BE BOM", Some(codepp_core::Encoding::Utf16BeBom)),
    ]
}

/// The Search menu.
///
/// Every item is present but disabled: each one needs a dialog, and the
/// dialogs are m4. Listing them greyed rather than omitting the menu is
/// deliberate and matches how both other backends handle a
/// not-yet-implemented command (Win32's `MF_GRAYED` File-menu
/// placeholders, `ui_gtk`'s greyed "Online User Manual"): the tree a user
/// navigates stays the one Notepad++ has, and the gap is visible instead
/// of looking like a missing feature.
fn build_search_menu(actions: &Actions, mtm: MainThreadMarker) -> Retained<NSMenuItem> {
    let (item, menu) = submenu("Search", mtm);
    add(
        &menu,
        mtm,
        "Find…",
        sel!(codeppShowFind:),
        "f",
        Some(actions),
    );
    // **⌥⌘F, not Notepad++'s Ctrl+H.** ⌘H is taken by "Hide Code++" in
    // the application menu, which macOS mandates — and the App menu is
    // installed first, so `performKeyEquivalent:` finds Hide and never
    // reaches here: the shortcut would be advertised in the menu and
    // silently do nothing but hide the app. ⌥⌘F is what macOS editors use
    // for find-and-replace, so it is both free and the expected chord.
    add_with_modifiers(
        &menu,
        mtm,
        "Replace…",
        sel!(codeppShowReplace:),
        "f",
        NSEventModifierFlags::Command | NSEventModifierFlags::Option,
        Some(actions),
    );
    // ⇧⌘F — the chord macOS editors use for a project-wide search, and
    // free here (⌘F is Find, ⌥⌘F is Replace).
    add_with_modifiers(
        &menu,
        mtm,
        "Find in Files…",
        sel!(codeppShowFindInFiles:),
        "f",
        NSEventModifierFlags::Command | NSEventModifierFlags::Shift,
        Some(actions),
    );
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    // ⌘G / ⇧⌘G — the macOS convention for find-again, in place of
    // Notepad++'s F3. These repeat the *shell's* query so they work with
    // the panel closed.
    add(
        &menu,
        mtm,
        "Find Next",
        sel!(codeppFindNextRepeat:),
        "g",
        Some(actions),
    );
    add(
        &menu,
        mtm,
        "Find Previous",
        sel!(codeppFindPrevRepeat:),
        "G",
        Some(actions),
    );
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    // ⌘L, not Notepad++'s Ctrl+G: ⌘G is taken by find-again on this
    // platform, and ⌘L is what macOS editors use for go-to-line.
    add(
        &menu,
        mtm,
        "Go to…",
        sel!(codeppShowGoto:),
        "l",
        Some(actions),
    );
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    let clear_all = [codepp_shell::CLEAR_STYLES_ROW];
    for ((title, rows), action, last) in [
        (
            codepp_shell::STYLE_TOKEN_MENU,
            sel!(codeppStyleToken:),
            &[][..],
        ),
        (
            (
                codepp_shell::STYLE_ONE_TOKEN_TITLE,
                codepp_shell::STYLE_TOKEN_MENU.1,
            ),
            sel!(codeppStyleOneToken:),
            &[][..],
        ),
        (
            codepp_shell::CLEAR_STYLE_MENU,
            sel!(codeppClearTokenStyle:),
            &clear_all[..],
        ),
    ] {
        let (parent, styles) = submenu(title, mtm);
        // A row's tag is its style; "Clear all Styles" follows the last.
        for (tag, label) in rows.iter().chain(last).enumerate() {
            let row = add(&styles, mtm, label, action, "", Some(actions));
            row.setTag(isize::try_from(tag).unwrap_or(isize::MAX));
        }
        menu.addItem(&parent);
    }
    item
}

/// F8 as a key equivalent: `NSF8FunctionKey`.
const F8_KEY: &str = "\u{F70B}";
/// The arrow keys' (`NSLeftArrowFunctionKey`, `NSRightArrowFunctionKey`).
const LEFT_ARROW_KEY: &str = "\u{F702}";
const RIGHT_ARROW_KEY: &str = "\u{F703}";

/// The tags of the folding commands: `FOLD_MENU`'s rows from 0, and the
/// levels of the two submenus from here.
const FOLD_LEVEL_TAG: isize = 100;
const UNFOLD_LEVEL_TAG: isize = 200;

/// Append the folding commands to the View menu. Their keys are Notepad++'s
/// with ⌥⌘ for its Alt and ⌃ for its Shift, but for the current level's,
/// which are Xcode's: ⌥⌘F is Replace.
fn add_fold_commands(menu: &NSMenu, actions: &Actions, mtm: MainThreadMarker) {
    use NSEventModifierFlags as Mods;
    let fold = Mods::Command | Mods::Option;
    let unfold = fold | Mods::Control;
    let add = |menu: &NSMenu, label: &str, key: &str, mods: Mods, tag: isize| {
        let item = add(menu, mtm, label, sel!(codeppFold:), key, Some(actions));
        item.setKeyEquivalentModifierMask(mods);
        item.setTag(tag);
    };
    let keys = [
        ("0", fold),
        ("0", unfold),
        (LEFT_ARROW_KEY, fold),
        (RIGHT_ARROW_KEY, fold),
    ];
    for ((tag, (label, ..)), (key, mods)) in (0..).zip(codepp_shell::FOLD_MENU).zip(keys) {
        add(menu, label, key, mods, tag);
    }
    let submenus = [(FOLD_LEVEL_TAG, fold), (UNFOLD_LEVEL_TAG, unfold)];
    for ((title, _), (first, mods)) in codepp_shell::FOLD_LEVEL_MENUS.into_iter().zip(submenus) {
        let (item, sub) = submenu(title, mtm);
        for (tag, level) in (first..).zip(1..=FOLD_LEVELS) {
            let level = level.to_string();
            add(&sub, &level, &level, mods, tag);
        }
        menu.addItem(&item);
    }
}

/// What the folding command with that tag folds, and whether it folds or
/// unfolds it.
fn fold_command(tag: isize) -> Option<(FoldTarget, bool)> {
    if let Some(row) = usize::try_from(tag)
        .ok()
        .filter(|&row| row < codepp_shell::FOLD_MENU.len())
    {
        let (_, target, contract) = codepp_shell::FOLD_MENU[row];
        return Some((target, contract));
    }
    [(FOLD_LEVEL_TAG, true), (UNFOLD_LEVEL_TAG, false)]
        .into_iter()
        .find_map(|(first, contract)| {
            let level = u8::try_from(tag - first + 1).ok()?;
            (1..=FOLD_LEVELS)
                .contains(&level)
                .then_some((FoldTarget::Level(level), contract))
        })
}

/// Fold `target` in the view in front, or unfold it. On a copy of the handle,
/// with no borrow held: the view notifies as it folds.
pub(crate) fn fold(target: FoldTarget, contract: bool) {
    if let Some(editor) = with_state(|st| st.editor()) {
        editor.fold(target, contract);
    }
}

/// The View menu: the Show Symbol submenu, zoom, the display toggles, the
/// other view, the folding commands, and a window-size reset.
fn build_view_menu(actions: &Actions, mtm: MainThreadMarker) -> Retained<NSMenuItem> {
    let (item, menu) = submenu("View", mtm);
    // Tags index `crate::VIEW_TOGGLES`; the mark is written by
    // `validateMenuItem:` from the live setting rather than tracked here.
    let add_toggle = |menu: &NSMenu, tag: usize, label: &str| {
        let action = sel!(codeppToggleView:);
        let entry = add(menu, mtm, label, action, "", Some(actions));
        entry.setTag(isize::try_from(tag).unwrap_or(0));
    };
    let toggles = crate::VIEW_TOGGLES.iter().enumerate();
    let (symbol_item, symbols) = submenu("Show Symbol", mtm);
    for (tag, label) in toggles.clone().skip(crate::FIRST_SYMBOL_TOGGLE) {
        add_toggle(&symbols, tag, label);
    }
    menu.addItem(&symbol_item);
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    add(
        &menu,
        mtm,
        "Zoom In",
        sel!(codeppZoomIn:),
        "+",
        Some(actions),
    );
    add(
        &menu,
        mtm,
        "Zoom Out",
        sel!(codeppZoomOut:),
        "-",
        Some(actions),
    );
    add(
        &menu,
        mtm,
        "Restore Default Zoom",
        sel!(codeppZoomReset:),
        "0",
        Some(actions),
    );
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    for (tag, label) in toggles.take(crate::FIRST_SYMBOL_TOGGLE) {
        add_toggle(&menu, tag, label);
    }
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    // The Document Map's own check mark is resolved in
    // `validateMenuItem:` like every other mark in this backend, but from
    // the panel's live visibility rather than from `VIEW_TOGGLES` — it is
    // a panel, not a persisted editor setting, so it carries no tag and
    // is matched on its selector.
    add(
        &menu,
        mtm,
        "Folder as Workspace",
        sel!(codeppToggleWorkspace:),
        "",
        Some(actions),
    );
    add(
        &menu,
        mtm,
        "Document Map",
        sel!(codeppToggleDocMap:),
        "",
        Some(actions),
    );
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    // To the other view and back. Greyed by `validateMenuItem:` while there
    // is no other view, and its key is dead with it.
    add_with_modifiers(
        &menu,
        mtm,
        "Focus on Another View",
        sel!(codeppFocusOtherView:),
        F8_KEY,
        NSEventModifierFlags::empty(),
        Some(actions),
    );
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    add_fold_commands(&menu, actions, mtm);
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    add(
        &menu,
        mtm,
        "Restore Default Window Size",
        sel!(codeppRestoreWindowSize:),
        "",
        Some(actions),
    );
    item
}

/// The Encoding menu.
fn build_encoding_menu(actions: &Actions, mtm: MainThreadMarker) -> Retained<NSMenuItem> {
    let (item, menu) = submenu("Encoding", mtm);
    for (tag, (label, encoding)) in encoding_rows().into_iter().enumerate() {
        if encoding.is_none() {
            add_disabled(&menu, mtm, label);
            continue;
        }
        let entry = add(
            &menu,
            mtm,
            label,
            sel!(codeppSetEncoding:),
            "",
            Some(actions),
        );
        entry.setTag(isize::try_from(tag).unwrap_or(0));
    }
    item
}

/// The Language menu: every entry in `core`'s language table.
///
/// Laid out exactly as `ui_gtk` lays it out, because the table is the
/// same and users move between the two: Normal Text pinned at the top,
/// then a separator, then the rest alphabetically with same-initial runs
/// collapsed into a lettered submenu. ~88 flat items would be a menu
/// taller than the screen.
fn build_language_menu(actions: &Actions, mtm: MainThreadMarker) -> Retained<NSMenuItem> {
    let (item, menu) = submenu(LANGUAGE_MENU_TITLE, mtm);
    // The letter groups are marked on open rather than at build time: the
    // active language changes with every tab switch, and a submenu item
    // is not something `validateMenuItem:` is asked about. See
    // [`mark_language_letter_groups`].
    //
    // SAFETY: as for the Window menu — `Actions` implements
    // `NSMenuDelegate` and AppKit's delegate reference is weak, while the
    // window state owns `actions` for the process lifetime.
    menu.setDelegate(Some(ProtocolObject::from_ref(actions)));
    let table = codepp_core::lang::LANG_TABLE;

    if let Some(first) = table.first() {
        add_language(
            &menu,
            first.menu_label,
            first.lang.as_npp_id(),
            actions,
            mtm,
        );
    }
    menu.addItem(&NSMenuItem::separatorItem(mtm));

    let rest = &table[1..];
    let mut i = 0;
    while i < rest.len() {
        let letter = first_letter(rest[i].menu_label);
        let mut j = i + 1;
        while j < rest.len() && first_letter(rest[j].menu_label) == letter {
            j += 1;
        }
        if j - i == 1 {
            add_language(
                &menu,
                rest[i].menu_label,
                rest[i].lang.as_npp_id(),
                actions,
                mtm,
            );
        } else {
            let (parent, sub) = submenu(&letter.to_string(), mtm);
            for entry in &rest[i..j] {
                add_language(&sub, entry.menu_label, entry.lang.as_npp_id(), actions, mtm);
            }
            menu.addItem(&parent);
        }
        i = j;
    }

    menu.addItem(&NSMenuItem::separatorItem(mtm));
    menu.addItem(&build_udl_submenu(actions, mtm));
    // Everything past here is regenerated on open — see
    // [`rebuild_udl_rows`]. Captured rather than hardcoded because the
    // prefix is ~90 items whose count depends on how `LANG_TABLE`'s
    // labels happen to group into letters; a constant would drift the
    // first time a language is added, and drift here means the rebuild
    // eats built-in rows.
    LANGUAGE_MENU_FIXED_ITEMS.with(|c| c.set(menu.numberOfItems()));

    item
}

/// The N++ community UDL collection. Compile-time constant — no user- or
/// UDL-supplied string ever reaches `NSWorkspace`, the same property
/// [`open_help_url`] holds.
const UDL_COLLECTION_URL: &str = "https://github.com/notepad-plus-plus/userDefinedLanguages";

thread_local! {
    /// Number of items [`build_language_menu`] leaves behind, i.e. the
    /// index at which [`rebuild_udl_rows`] starts replacing. Zero until
    /// the menu is built, which makes the rebuild a no-op rather than a
    /// truncation of a menu it does not understand.
    static LANGUAGE_MENU_FIXED_ITEMS: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

/// The "User-Defined language" submenu at the bottom of the Language
/// menu, matching `ui_gtk`'s and Notepad++'s.
///
/// "Define your language…" is greyed: the UDL editor modal (Phase 4.6
/// m3) exists only on Win32. It carries no action rather than an
/// explicit `setEnabled(false)`, which is what AppKit's automatic menu
/// enabling greys for free — see [`add_disabled`].
fn build_udl_submenu(actions: &Actions, mtm: MainThreadMarker) -> Retained<NSMenuItem> {
    let (item, sub) = submenu("User-Defined language", mtm);
    add_disabled(&sub, mtm, "Define your language…");
    add(
        &sub,
        mtm,
        "Open User Defined Language folder…",
        sel!(codeppOpenUdlFolder:),
        "",
        Some(actions),
    );
    add(
        &sub,
        mtm,
        "Notepad++ User Defined Languages Collection",
        sel!(codeppOpenUdlCollection:),
        "",
        Some(actions),
    );
    item
}

/// Replace the Language menu's loaded-UDL rows.
///
/// They live **flat at the top level**, below the "User-Defined
/// language" submenu after a separator, which is where Notepad++ puts
/// them — so applying a UDL is one hover-and-click rather than two.
///
/// Rebuilt on open rather than at build time for a structural reason:
/// `build_language_menu` runs *before* `Shell::new`, so no registry
/// exists yet when the menu is constructed. Same shape as
/// [`rebuild_window_menu`], including its refusal to rebuild when the
/// state borrow is declined.
fn rebuild_udl_rows(menu: &NSMenu, actions: &Actions) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let fixed = LANGUAGE_MENU_FIXED_ITEMS.with(std::cell::Cell::get);
    if fixed == 0 {
        // The menu was never built by us. Touching it would truncate
        // something we do not understand.
        return;
    }
    let Some(rows) = crate::udl::language_rows() else {
        // Re-entrant borrow, not "no UDLs installed" — leave the rows
        // that are already there. See `udl::language_rows`.
        return;
    };
    while menu.numberOfItems() > fixed {
        menu.removeItemAtIndex(menu.numberOfItems() - 1);
    }
    if rows.is_empty() {
        // No separator either: a lone trailing separator under the
        // submenu reads as a menu with something missing.
        return;
    }
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    for (lang_id, name) in rows {
        add_language(menu, &name, lang_id, actions, mtm);
    }
}

/// Give the Language menu a row for each lexer a plugin has given that
/// has none yet, tagged with its language number, `L_EXTERNAL` and up,
/// where Notepad++ puts it: into the letter submenu of its first letter
/// when there is one, else among the top-level rows in alphabetical order,
/// before the separator above "User-Defined language". Names compare
/// regardless of ASCII case. A top-level row moves where
/// [`rebuild_udl_rows`] starts, which [`LANGUAGE_MENU_FIXED_ITEMS`]
/// follows.
fn add_plugin_lexer_rows(menu: &NSMenu, actions: &Actions) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    if LANGUAGE_MENU_FIXED_ITEMS.with(std::cell::Cell::get) == 0 {
        return;
    }
    for (lang, name) in codepp_editor::external::available() {
        let tag = lang.as_npp_id() as isize;
        if menu.itemWithTag(tag).is_some()
            || (0..menu.numberOfItems()).any(|i| {
                menu.itemAtIndex(i)
                    .and_then(|it| it.submenu())
                    .is_some_and(|sub| sub.itemWithTag(tag).is_some())
            })
        {
            continue;
        }
        let label = codepp_shell::sanitize_str_for_display(name);
        let key = name.to_ascii_lowercase();
        let first = first_letter(name);
        let mut target: Retained<NSMenu> = objc2::Message::retain(menu);
        let mut x: isize = 2;
        let mut descended = false;
        while x < target.numberOfItems() {
            let Some(item) = target.itemAtIndex(x) else {
                break;
            };
            if item.isSeparatorItem() {
                break;
            }
            let title = item.title().to_string();
            if let (false, Some(sub)) = (descended, item.submenu()) {
                if title.chars().count() == 1 && title.starts_with(first) {
                    target = sub;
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
        let row = add(
            &target,
            mtm,
            &label,
            sel!(codeppSetLanguage:),
            "",
            Some(actions),
        );
        row.setTag(tag);
        // `add` appended it; move it to its place.
        target.removeItem(&row);
        target.insertItem_atIndex(&row, x);
        if !descended {
            LANGUAGE_MENU_FIXED_ITEMS.with(|c| c.set(c.get() + 1));
        }
    }
}

/// Uppercased first character of a language label, for letter grouping.
/// Non-alphabetic or empty labels floor at a space, keeping them
/// together — same rule `ui_gtk` uses so the two menus group identically.
fn first_letter(label: &str) -> char {
    label.chars().next().map_or(' ', |c| c.to_ascii_uppercase())
}

/// One language row, carrying its Notepad++ language id in the tag.
fn add_language(
    menu: &NSMenu,
    label: &str,
    lang_id: i32,
    actions: &Actions,
    mtm: MainThreadMarker,
) {
    let entry = add(
        menu,
        mtm,
        label,
        sel!(codeppSetLanguage:),
        "",
        Some(actions),
    );
    entry.setTag(lang_id as isize);
}

/// The Window menu: the standard macOS items plus one row per open
/// buffer.
///
/// The buffer rows are rebuilt every time the menu opens rather than
/// tracked as tabs change — see [`Actions`]'s `menuNeedsUpdate:`. On this
/// platform the Window menu is where a user expects to find the list of
/// what is open, which is also where Notepad++ puts it.
fn build_window_menu(actions: &Actions, mtm: MainThreadMarker) -> Retained<NSMenuItem> {
    let (item, menu) = submenu(WINDOW_MENU_TITLE, mtm);
    add(&menu, mtm, "Minimize", sel!(performMiniaturize:), "m", None);
    add(&menu, mtm, "Zoom", sel!(performZoom:), "", None);
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    // Everything past this separator is regenerated on open.
    // SAFETY: `Actions` implements `NSMenuDelegate`, and the delegate
    // reference AppKit holds is weak — the window state owns `actions`
    // for the process lifetime, so it cannot dangle.
    menu.setDelegate(Some(ProtocolObject::from_ref(actions)));
    item
}

/// Title identifying the Plugins menu to the shared menu delegate.
/// Same title-match reasoning as [`WINDOW_MENU_TITLE`].
const PLUGINS_MENU_TITLE: &str = "Plugins";

/// True if `menu` is the one [`build_plugins_menu`] built.
fn is_plugins_menu(menu: &NSMenu) -> bool {
    menu.title().to_string() == PLUGINS_MENU_TITLE
}

/// The Plugins menu in the menu bar `main`, found by the same title the
/// delegate matches on.
pub(crate) fn plugins_menu(main: &NSMenu) -> Option<Retained<NSMenu>> {
    main.itemArray()
        .iter()
        .filter_map(|item| item.submenu())
        .find(|menu| is_plugins_menu(menu))
}

/// The Plugins menu.
///
/// Built **empty** but for a placeholder: its whole contents are
/// regenerated by [`crate::plugin::ensure_loaded_and_rebuild`] on the
/// first open, which is also when the plugin DLLs are actually mapped
/// (DESIGN.md §6.4 — nothing is `dlopen`ed at startup). So the
/// placeholder is what a user sees only if no plugin is installed.
///
/// Notepad++ puts this menu between Run and Window; Code++ has neither
/// Settings, Tools, Macro nor Run yet on this backend, so it lands
/// directly after Language — i.e. after the last built-in menu and
/// before Window and `?`. `ui_gtk` places it after Language too, though
/// the comparison stops there: that backend has no Window menu.
fn build_plugins_menu(actions: &Actions, mtm: MainThreadMarker) -> Retained<NSMenuItem> {
    let (item, menu) = submenu(PLUGINS_MENU_TITLE, mtm);
    add_disabled(&menu, mtm, "No plugins loaded");
    // SAFETY: `Actions` implements `NSMenuDelegate`, and AppKit's
    // delegate reference is weak — the window state owns `actions` for
    // the process lifetime, so it cannot dangle.
    menu.setDelegate(Some(ProtocolObject::from_ref(actions)));
    item
}

/// The `?` menu.
///
/// About lives in the application menu on macOS (the platform mandates
/// it), so this carries the links and the two placeholders Win32 and GTK
/// also grey out.
fn build_help_menu(actions: &Actions, mtm: MainThreadMarker) -> Retained<NSMenuItem> {
    let (item, menu) = submenu("?", mtm);
    for (tag, (label, _)) in HELP_URLS.iter().enumerate() {
        let entry = add(
            &menu,
            mtm,
            label,
            sel!(codeppOpenHelpUrl:),
            "",
            Some(actions),
        );
        entry.setTag(isize::try_from(tag).unwrap_or(0));
    }
    add_disabled(&menu, mtm, "Code++ Online User Manual");
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    add(
        &menu,
        mtm,
        "Update Code++",
        sel!(codeppCheckForUpdates:),
        "",
        Some(actions),
    );
    item
}

/// Replace the Window menu's buffer rows with the current tab list.
///
/// Everything up to and including the separator that `build_window_menu`
/// installed is fixed; everything after it is ours to regenerate. The
/// count is recomputed rather than remembered so this stays correct if
/// the fixed part grows.
fn rebuild_window_menu(menu: &NSMenu, actions: &Actions) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(rows) = crate::open_buffer_rows() else {
        // Unreachable state (a re-entrant call). Leave the rows that are
        // already there rather than rebuilding the menu into an empty
        // list — see `open_buffer_rows`.
        return;
    };
    // The fixed prefix is stated, not inferred. An earlier version
    // located it by finding the first separator, which is correct today
    // but fails open: remove or reorder that separator and `fixed` drops
    // to 0, so the rebuild silently deletes Minimize and Zoom as well.
    let fixed = WINDOW_MENU_FIXED_ITEMS;
    debug_assert!(
        menu.numberOfItems() >= fixed
            && menu
                .itemArray()
                .iter()
                .nth(usize::try_from(fixed - 1).unwrap_or(0))
                .is_some_and(|item| item.isSeparatorItem()),
        "the Window menu's fixed prefix changed shape; update WINDOW_MENU_FIXED_ITEMS"
    );
    while menu.numberOfItems() > fixed {
        menu.removeItemAtIndex(menu.numberOfItems() - 1);
    }
    for (id, name) in rows {
        let entry = add(
            menu,
            mtm,
            &name,
            sel!(codeppSelectTabMenu:),
            "",
            Some(actions),
        );
        entry.setTag(id as isize);
    }
}

/// Title identifying the Language menu to the shared menu delegate.
const LANGUAGE_MENU_TITLE: &str = "Language";

/// True if `menu` is the one [`build_language_menu`] built.
fn is_language_menu(menu: &NSMenu) -> bool {
    menu.title().to_string() == LANGUAGE_MENU_TITLE
}

/// Mark the lettered group that contains the active language.
///
/// **Why this is needed at all.** The leaf language rows get their radio
/// mark from `validateMenuItem:`, but ~80 of them live inside a lettered
/// submenu, and a closed submenu shows nothing — so a buffer detected as
/// C++ gave the user no way to see that without opening "C" and looking.
/// Marking the group itself is the hint.
///
/// **Why on menu-open rather than from `validateMenuItem:`.** AppKit does
/// not validate an item that owns a submenu: validation resolves an
/// item's *action* against the responder chain, and a submenu item has no
/// action. So the mark has to be pushed, and menu-open is the point at
/// which it is both cheap and guaranteed current.
///
/// The mark is cleared from every group first, so a language change that
/// moves the active buffer from one letter to another leaves no stale
/// tick behind. Only items that own a submenu are touched; the leaf rows
/// at the top level (Normal Text and the single-language letters) keep
/// the mark `validateMenuItem:` gives them.
fn mark_language_letter_groups(menu: &NSMenu) {
    let Some(active) = crate::active_lang_id() else {
        // Unreadable state, or no active buffer. Leave the marks alone
        // rather than clearing them from a read that never happened —
        // the same distinction `open_buffer_rows` draws.
        return;
    };
    for item in &menu.itemArray() {
        let Some(sub) = item.submenu() else {
            continue;
        };
        // Matched on the *action* as well as the tag, not the tag alone.
        // A tag defaults to 0, which is `L_TEXT`'s own id, so a submenu
        // whose children are not language rows — the "User-Defined
        // language" submenu, whose three items carry no tag — would be
        // marked for every buffer whose language is Normal Text, i.e.
        // every untitled one. Measured on the real app before this
        // clause existed: `active_lang=Some(0)` and the UDL submenu came
        // up ticked. Checking the selector states the actual intent
        // ("the group holding the active language row") and stays
        // correct if another non-language submenu is ever added here.
        let contains = sub.itemArray().iter().any(|child| {
            child.tag() == active as isize && child.action() == Some(sel!(codeppSetLanguage:))
        });
        item.setState(isize::from(contains));
    }
}

/// The application icon, embedded rather than read from disk.
///
/// Needed because there is no `.app` bundle for AppKit to take an icon
/// from, so the About panel falls back to a generic document icon —
/// measured, not assumed: the first version of this panel rendered a blue
/// folder. The same source PNG `ui_gtk` loads and `ui_win32` compiles
/// into `code++.ico`, so all three show one icon. §9.2 schedules a real
/// bundle for macOS distribution; this keeps `cargo run` — the documented
/// development workflow — looking right in the meantime.
const PNG_APP_ICON: &[u8] = include_bytes!("../../../assets/code++.png");

/// Logical edge length the About panel's icon is drawn at. AppKit's panel
/// reserves a 64-point square; the source art is far larger, so pinning
/// the logical size lets it downsample rather than overflow.
const ABOUT_ICON_PX: f64 = 64.0;

/// Architecture suffix for the About panel, matching `ui_win32`'s
/// `ABOUT_ARCH`. Compile-time, so the two backends report the same thing
/// for the same build.
///
/// Passed as `NSAboutPanelOptionVersion`, which AppKit documents as the
/// *build* version and renders parenthesised after the marketing
/// version. Using it for the architecture is deliberately off-label: it
/// puts the panel's first line at "Version 0.1.0 (64-bit)", which is the
/// same shape `ui_win32`'s About title has ("Code++ v0.1.0  (64-bit)"),
/// and Code++ has no build number to put there instead. If one is ever
/// introduced, it takes this key and the arch moves into the credits
/// block.
const ABOUT_ARCH: &str = if cfg!(target_pointer_width = "64") {
    "64-bit"
} else {
    "32-bit"
};

/// The one-line description, verbatim from `ui_gtk`'s About dialog so the
/// two do not drift.
const ABOUT_SUMMARY: &str = "A fast, cross-platform code and text editor built on Scintilla.";

/// Copyright and licence line. The full MIT text is what `ui_win32`'s
/// About shows in a group box; here it is named rather than reproduced,
/// because macOS's About panel is a compact one and `LICENSE` at the repo
/// root is the authoritative copy either way.
const ABOUT_COPYRIGHT: &str =
    "Copyright (c) 2026 Max Fiedler and Code++ contributors. MIT licensed.";

/// Show the About panel.
///
/// Uses AppKit's own About panel with our content substituted, rather
/// than a hand-built window. That is the same call the m1 convention
/// decision makes for every other App-menu item: About is one of the
/// three macOS *mandates* there, so the panel should look like the one
/// users get from every other application — while carrying the
/// information `ui_win32` and `ui_gtk` show, which is what this exists to
/// fix. The bare `orderFrontStandardAboutPanel:` it replaces showed only
/// a process name and nothing else, because there is no `.app` bundle
/// `Info.plist` for AppKit to read any of this out of.
///
/// The credits block carries what does not fit the panel's fixed fields:
/// the summary line, the home page, and the upstream acknowledgement
/// DESIGN.md's own README considers due.
pub(crate) fn show_about(mtm: MainThreadMarker) {
    let credits = format!(
        "{ABOUT_SUMMARY}\n\n{}\n\nBuilt on Scintilla and Lexilla by Neil Hodgson and \
         contributors.\n\n{ABOUT_COPYRIGHT}",
        HELP_URLS[0].1
    );
    let credits = NSAttributedString::initWithString(
        NSAttributedString::alloc(),
        &NSString::from_str(&credits),
    );
    let version = NSString::from_str(codepp_core::VERSION);
    let arch = NSString::from_str(ABOUT_ARCH);
    let name = NSString::from_str("Code++");

    // The icon is optional: a decode failure costs the panel its artwork
    // and nothing else, which is the same way the tab strip degrades.
    let icon = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(PNG_APP_ICON));
    if let Some(icon) = icon.as_deref() {
        icon.setSize(NSSize::new(ABOUT_ICON_PX, ABOUT_ICON_PX));
    }

    // SAFETY: every key is one of AppKit's own `extern "C"` statics, and
    // every value has the type its key documents — `NSAttributedString`
    // for Credits, `NSImage` for ApplicationIcon, `NSString` for the
    // rest. `AnyObject` is what the dictionary is declared over, so each
    // is upcast to it.
    let (keys, values): (Vec<&NSAboutPanelOptionKey>, Vec<&AnyObject>) = unsafe {
        let mut keys = vec![
            NSAboutPanelOptionApplicationName,
            NSAboutPanelOptionApplicationVersion,
            NSAboutPanelOptionVersion,
            NSAboutPanelOptionCredits,
        ];
        let mut values = vec![
            name.as_ref() as &AnyObject,
            version.as_ref() as &AnyObject,
            arch.as_ref() as &AnyObject,
            credits.as_ref() as &AnyObject,
        ];
        // **The key is omitted, not defaulted, when the icon is missing.**
        // The tempting shortcut is to pass some other object and rely on
        // AppKit ignoring a wrong-typed value, but the header documents
        // only what happens when the key is *absent* (fall back to
        // `imageNamed:`, then to a generic icon) and says nothing about a
        // present-but-wrong value — which could as easily mean an
        // `NSImage`-only selector sent to an `NSString` and an
        // `NSInvalidArgumentException`. Absent is the documented path, so
        // take it rather than assert something unverified.
        if let Some(icon) = icon.as_deref() {
            keys.push(NSAboutPanelOptionApplicationIcon);
            values.push(icon as &AnyObject);
        }
        (keys, values)
    };
    let options = NSDictionary::from_slices::<NSAboutPanelOptionKey>(&keys, &values);
    // SAFETY: main-thread-only AppKit call, proven by `mtm`, with a
    // well-formed options dictionary.
    unsafe {
        NSApplication::sharedApplication(mtm).orderFrontStandardAboutPanelWithOptions(&options);
    }
}

/// How many items at the head of the Window menu are fixed: Minimize,
/// Zoom, and the separator that closes the group. Everything after them
/// is regenerated per open by [`rebuild_window_menu`], which asserts this
/// still describes what [`build_window_menu`] built.
const WINDOW_MENU_FIXED_ITEMS: isize = 3;

/// Title identifying the Window menu to the shared menu delegate.
///
/// `NSMenu` has no `tag`, unlike `NSMenuItem` — hence a title match
/// rather than the tag-keying used everywhere else in this file. Safe
/// because the delegate is installed on exactly one menu and the title
/// is set from this same constant.
const WINDOW_MENU_TITLE: &str = "Window";

/// True if `menu` is the one [`build_window_menu`] built.
fn is_window_menu(menu: &NSMenu) -> bool {
    menu.title().to_string() == WINDOW_MENU_TITLE
}

/// Build an empty submenu and the bar item that owns it.
fn submenu(title: &str, mtm: MainThreadMarker) -> (Retained<NSMenuItem>, Retained<NSMenu>) {
    let item = NSMenuItem::new(mtm);
    let menu = NSMenu::new(mtm);
    // **Both** titles, and both are needed. A menu-bar item takes its
    // label from the *submenu*'s title, but a nested submenu item — the
    // Language menu's letter groups — takes it from the *item*'s, and
    // setting only the menu leaves those rendering blank.
    menu.setTitle(&NSString::from_str(title));
    item.setTitle(&NSString::from_str(title));
    item.setSubmenu(Some(&menu));
    (item, menu)
}

/// Append a permanently disabled item — a command that belongs in the
/// tree but is not implemented yet. See [`build_search_menu`].
///
/// Disabled by having **no action**, not by `setEnabled(false)`. Under
/// AppKit's automatic menu enabling — which this file relies on, see
/// [`validate`] — an item with no action has no implementor to find and
/// is greyed for us, while an explicit `setEnabled` would simply be
/// overwritten on the next validation pass.
pub(crate) fn add_disabled(menu: &NSMenu, mtm: MainThreadMarker, title: &str) {
    let item = NSMenuItem::new(mtm);
    item.setTitle(&NSString::from_str(title));
    menu.addItem(&item);
}

/// The first key equivalent claimed by two different items, if any.
///
/// **Why this is worth asserting.** `performKeyEquivalent:` walks the bar
/// in order and stops at the first match, so a duplicate does not
/// conflict loudly — the later item simply never fires while still
/// advertising the shortcut next to its name. That is invisible until
/// someone presses it and gets the wrong command. It shipped once: ⌘H was
/// given to Replace while the application menu, which macOS mandates and
/// which is installed first, already had it for Hide.
///
/// Walks submenus recursively, so a shortcut buried in the Language
/// menu's letter groups is covered too. Returns the offending key and the
/// two titles, which is what a developer needs to fix it.
fn duplicate_key_equivalent(menu: &NSMenu) -> Option<(String, String, String)> {
    let mut seen: Vec<(String, usize, String)> = Vec::new();
    collect_key_equivalents(menu, &mut seen);
    for (index, (key, mask, title)) in seen.iter().enumerate() {
        if let Some((_, _, other)) = seen[..index].iter().find(|(k, m, _)| k == key && m == mask) {
            return Some((key.clone(), other.clone(), title.clone()));
        }
    }
    None
}

/// Depth-first walk collecting `(key, modifier mask, title)` for every
/// item that claims a key equivalent.
fn collect_key_equivalents(menu: &NSMenu, out: &mut Vec<(String, usize, String)>) {
    for item in &menu.itemArray() {
        if let Some(sub) = item.submenu() {
            collect_key_equivalents(&sub, out);
            continue;
        }
        let key = item.keyEquivalent().to_string();
        if key.is_empty() {
            continue;
        }
        out.push((
            key,
            item.keyEquivalentModifierMask().bits(),
            item.title().to_string(),
        ));
    }
}

/// Append a menu item whose key equivalent needs modifiers other than
/// the implicit ⌘ (or ⇧⌘ via an uppercase letter).
///
/// [`add`] covers the common cases; this exists for chords like ⌥⌘F,
/// where the modifier set has to be stated because there is no spelling
/// of it in the key string.
fn add_with_modifiers(
    menu: &NSMenu,
    mtm: MainThreadMarker,
    title: &str,
    action: Sel,
    key: &str,
    modifiers: NSEventModifierFlags,
    target: Option<&Actions>,
) {
    let item = add(menu, mtm, title, action, key, target);
    item.setKeyEquivalentModifierMask(modifiers);
}

/// Append one menu item.
///
/// `target: None` requests responder-chain dispatch — AppKit walks from
/// the first responder outwards looking for something implementing
/// `action`. That is what lets the Edit menu reach the Scintilla view.
/// `Some(actions)` pins the item to our own receiver instead.
///
/// `key` is the key equivalent without the ⌘; an empty string means no
/// shortcut. An uppercase letter implies Shift by AppKit convention.
pub(crate) fn add(
    menu: &NSMenu,
    mtm: MainThreadMarker,
    title: &str,
    action: Sel,
    key: &str,
    target: Option<&Actions>,
) -> Retained<NSMenuItem> {
    // SAFETY: standard `NSMenuItem` designated initialiser. The selector
    // is a compile-time `sel!` literal, and a nil target is explicitly
    // supported — it is what requests responder-chain dispatch.
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            Some(action),
            &NSString::from_str(key),
        )
    };
    if let Some(target) = target {
        // `setTarget:` holds a weak (unowned) reference, so `Actions`
        // must outlive the menu — the window state owns it for the life
        // of the process.
        unsafe { item.setTarget(Some(target)) };
    }
    menu.addItem(&item);
    item
}

#[cfg(test)]
mod tests {
    use super::{fold_command, FOLD_LEVEL_TAG, UNFOLD_LEVEL_TAG};
    use codepp_shell::FoldTarget::{All, Current, Level};

    #[test]
    fn a_folding_items_tag_names_its_command() {
        for (tag, command) in [
            (0, (All, true)),
            (1, (All, false)),
            (2, (Current, true)),
            (3, (Current, false)),
            (FOLD_LEVEL_TAG, (Level(1), true)),
            (FOLD_LEVEL_TAG + 7, (Level(8), true)),
            (UNFOLD_LEVEL_TAG, (Level(1), false)),
            (UNFOLD_LEVEL_TAG + 7, (Level(8), false)),
        ] {
            assert_eq!(fold_command(tag), Some(command), "{tag}");
        }
        for tag in [-1, 4, 99, FOLD_LEVEL_TAG + 8, 199, UNFOLD_LEVEL_TAG + 8] {
            assert_eq!(fold_command(tag), None, "{tag}");
        }
    }
}
