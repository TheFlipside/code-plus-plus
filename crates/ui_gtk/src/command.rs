//! The menu commands a plugin asks for, carried out on GTK.
//!
//! A plugin drives the editor by Notepad++'s menu command ids: it sends
//! the npp handle `NPPM_MENUCOMMAND`, or a `WM_COMMAND` with the id, and
//! in Notepad++ the command has run by the time its `SendMessage` returns
//! (measured, 8.9.9.1; DESIGN.md §7.4). `plugin::dispatch_nppm` hands both
//! here before it takes the window's state ([`answer`]): a command runs
//! the plugins' handlers and can put up a dialog, neither of which works
//! below a borrow.
//!
//! What an id means is `codepp_shell::host_command`'s to say, for all
//! three backends; a plugin's own id, its menu item's or one it allocated
//! with `NPPM_ALLOCATECMDID`, is `plugin::on_plugin_command`'s. This
//! module calls the function behind the menu item for each command.
//!
//! # A command asked for below a borrow waits
//!
//! Some `NPPM_*` messages run a plugin's code while the dispatch holds the
//! state: a signal handler or a view's method the dispatch's own work
//! raises. A command asked for from there is kept, and run from the main
//! loop once the state is free. So is one of the host's asked for from
//! inside a notification of Scintilla's document, which a command that
//! switches or closes a tab would pull from under it.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use codepp_core::dock::DockPanel;
use codepp_plugin_host::sci_relay::document_is_notifying;
use codepp_shell::{host_command, CommandUnderWay, HostCommand, TabTarget, ViewToggle};
use gtk::glib;

use crate::state::{state_is_free, with_state};

/// How many commands may wait. A plugin would have to ask for this many
/// from inside one message.
const MAX_WAITING: usize = 64;

/// How long a run that found the state borrowed waits before it tries
/// again: not at once, since a main loop that runs below the borrow would
/// be handed it at every turn.
const RETRY: std::time::Duration = std::time::Duration::from_millis(50);

thread_local! {
    /// The commands that wait for the state to be free.
    static WAITING: RefCell<VecDeque<i32>> = const { RefCell::new(VecDeque::new()) };
    /// Set while a run of them is scheduled.
    static SCHEDULED: Cell<bool> = const { Cell::new(false) };
}

/// Run the command `id` for a plugin, and answer its message: 1 whatever
/// the id, as Notepad++ answers, and 0 off the main thread, where every
/// `NPPM_*` message is declined.
pub(crate) fn answer(id: i32) -> isize {
    if !crate::plugin::on_main_thread() {
        return 0;
    }
    if host_command(id).is_none() && !codepp_plugin_host::is_plugin_cmd_id(id) {
        tracing::debug!(id, "a plugin asked for a command Code++ does not have");
        return 1;
    }
    let in_notification = document_is_notifying() && !codepp_plugin_host::is_plugin_cmd_id(id);
    if !state_is_free() || in_notification {
        wait(id);
        return 1;
    }
    run(id);
    1
}

/// Keep `id` until the state is free.
fn wait(id: i32) {
    let kept = WAITING.with_borrow_mut(|waiting| {
        let room = waiting.len() < MAX_WAITING;
        if room {
            waiting.push_back(id);
        }
        room
    });
    if kept {
        schedule();
    } else {
        tracing::warn!(
            id,
            "too many commands asked for while the host was busy; dropped"
        );
    }
}

/// Schedule [`run_waiting`], from a timeout: the state is borrowed now, so
/// an idle could find it borrowed still.
fn schedule() {
    if SCHEDULED.with(|scheduled| scheduled.replace(true)) {
        return;
    }
    glib::timeout_add_local(RETRY, || {
        crate::at_callback_boundary("command:waiting", glib::ControlFlow::Break, || {
            run_waiting();
            glib::ControlFlow::Break
        })
    });
}

/// What [`schedule`] scheduled does, once: run what waited, unless the
/// state is still borrowed.
fn run_waiting() {
    // Cleared first, so a command asked for meanwhile schedules a run.
    SCHEDULED.with(|scheduled| scheduled.set(false));
    if crate::quitting() {
        WAITING.with_borrow_mut(VecDeque::clear);
        return;
    }
    if !state_is_free() || document_is_notifying() {
        schedule();
        return;
    }
    for id in WAITING.take() {
        run(id);
    }
}

/// Run the command `id`, with nothing borrowed. Nothing runs once the quit
/// has begun, and one asked for from inside too many others is dropped
/// ([`CommandUnderWay`]).
fn run(id: i32) {
    if crate::quitting() {
        return;
    }
    let Some(_under_way) = CommandUnderWay::enter() else {
        tracing::warn!(
            id,
            "a command asked for from inside {} others was not run",
            codepp_shell::MAX_NESTED_COMMANDS
        );
        return;
    };
    match host_command(id) {
        Some(command) => crate::at_callback_boundary("plugin:menu_command", (), || {
            carry_out(&command);
        }),
        None => crate::plugin::on_plugin_command(id),
    }
    // What the command did to the editor, Scintilla notified below a
    // borrow, where no plugin could be told; and a dialog a plugin's
    // handler queued. Both before the plugin's message returns.
    crate::plugin::flush_sci_notifications();
    crate::present_deferred_dialogs();
}

/// Call what the menu item for `command` calls.
#[allow(clippy::too_many_lines)] // one arm for each command
pub(crate) fn carry_out(command: &HostCommand) {
    use crate::{docmap, menu, plugin, print, search, workspace};
    use HostCommand as H;
    match command {
        H::New => menu::on_new(),
        H::Open => menu::on_open(),
        H::CloseAll => menu::on_close_all(),
        H::SaveAll => menu::on_save_all(),
        H::LoadSession => menu::on_load_session(),
        H::SaveSession => menu::on_save_session(),
        H::PrintNow => print::print_now(),
        H::Exit => crate::request_quit(),
        H::OpenFolderAsWorkspace => workspace::open_folder_flow(),
        H::RestoreRecentFile => menu::restore_recent_closed(),
        H::OpenAllRecentFiles => menu::open_all_recent(),
        H::EmptyRecentFiles => menu::empty_recent(),
        H::OpenRecentFile(index) => menu::open_recent_at(*index),
        H::Undo => menu::on_undo(),
        H::Redo => menu::on_redo(),
        // The editor's, wherever the keyboard is.
        H::Cut => {
            with_state(|st| st.editor().cut());
            crate::refresh_tab_chrome();
        }
        H::Copy => {
            with_state(|st| st.editor().copy());
        }
        H::Paste => menu::on_paste(),
        H::Delete => menu::on_delete(),
        H::SelectAll => menu::on_select_all(),
        H::BeginEndSelect { column } => menu::on_begin_end_select(*column),
        H::ConvertEol(ending) => menu::convert_active_eol(*ending),
        H::Find => search::show_find(),
        H::FindNext => search::find_next_repeat(),
        H::FindPrevious => search::find_prev_repeat(),
        H::Replace => search::show_replace(),
        H::FindInFiles => search::show_find_in_files(),
        H::GoToLine => search::show_goto(),
        H::StyleToken(style) => menu::style_token(*style),
        H::StyleOneToken(style) => menu::style_one_token(*style),
        H::ClearTokenStyle(style) => menu::clear_token_styles(*style),
        H::ToggleView(toggle) => {
            let toggle = *toggle;
            menu::toggle_view_setting(move |v| match toggle {
                ViewToggle::WordWrap => v.word_wrap = !v.word_wrap,
                ViewToggle::Whitespace => v.show_whitespace = !v.show_whitespace,
                ViewToggle::Eol => v.show_eol = !v.show_eol,
                ViewToggle::AllCharacters => {
                    let on = !(v.show_whitespace && v.show_eol);
                    v.show_whitespace = on;
                    v.show_eol = on;
                }
                ViewToggle::IndentGuides => v.indent_guide = !v.indent_guide,
            });
        }
        H::Fold { target, contract } => menu::fold(*target, *contract),
        H::ZoomIn => menu::on_zoom_in(),
        H::ZoomOut => menu::on_zoom_out(),
        H::ZoomReset => menu::on_zoom_reset(),
        H::ToggleDocumentMap => docmap::set_visible(!crate::dock::is_visible(DockPanel::DocMap)),
        H::ToggleWorkspace => {
            workspace::set_visible(!crate::dock::is_visible(DockPanel::Workspace));
        }
        H::ActivateTab(target) => activate_tab(*target),
        H::MoveTab { forward } => move_tab(*forward),
        H::SetEncoding(encoding) => menu::apply_encoding(encoding.clone()),
        H::SetLanguage(lang) => menu::apply_language(lang.as_npp_id()),
        H::SetUserLanguage(index) => set_user_language(*index),
        H::OpenUserLanguageFolder => with_window(menu::open_udl_folder),
        H::OpenUserLanguageCollection => {
            with_window(|w| menu::open_uri(w, menu::UDL_COLLECTION_URL));
        }
        H::Preferences => with_window(crate::preferences::show),
        H::StyleConfigurator => with_window(crate::style_config::show),
        H::PluginManager => plugin::show_plugin_manager(),
        H::OpenPluginsFolder => plugin::open_plugin_folder(),
        H::About => menu::on_about(),
        H::HomePage => with_window(|w| menu::open_uri(w, menu::HELP_HOME_URL)),
        H::ProjectPage => with_window(|w| menu::open_uri(w, menu::HELP_PROJECT_URL)),
        H::Community => with_window(|w| menu::open_uri(w, menu::HELP_COMMUNITY_URL)),
        H::Tab(command) => tab_command(*command),
        H::FocusOtherView => crate::panes::focus_other_view(),
        // Their menu items are greyed on this backend: the editor for a
        // User Defined Language is Win32's, and a package manager updates
        // Code++ here.
        H::DefineLanguage | H::Update => {
            tracing::debug!(?command, "a plugin asked for a command this platform lacks");
        }
    }
}

/// Call `f` with the main window, outside the borrow that reads it.
fn with_window(f: impl FnOnce(&gtk::Window)) {
    if let Some(window) = with_state(|st| st.window.clone()) {
        f(&window);
    }
}

/// Bring the tab `target` names to the front, and tell the plugins.
fn activate_tab(target: TabTarget) {
    let id = with_state(|st| {
        let idx = st.shell.tab_at_target(target)?;
        st.shell.tabs.get(idx).map(|t| t.id)
    })
    .flatten();
    if let Some(id) = id {
        crate::select_tab_by_id(id);
        crate::drain_shell();
    }
}

/// Move the active tab one place, and tell the plugins.
fn move_tab(forward: bool) {
    if with_state(|st| st.shell.move_active_tab(forward)) == Some(true) {
        crate::refresh_tab_chrome();
        crate::drain_shell();
    }
}

/// Put the active buffer in the `index`-th User Defined Language, in the
/// order the Language menu lists them.
fn set_user_language(index: usize) {
    let lang = with_state(|st| {
        let entry = st.shell.udl_registry.entries().get(index)?;
        Some(entry.lang_type_id)
    })
    .flatten();
    if let Some(lang) = lang {
        crate::menu::apply_language(lang);
    } else {
        tracing::debug!(index, "no User Defined Language at that row");
    }
}

/// Run `command` on the tab in front, as its context menu does.
fn tab_command(command: codepp_shell::TabCommand) {
    let front = with_state(|st| {
        let id = st.shell.active()?.id;
        Some((st.shell.front_pane(), id))
    });
    if let Some((pane, id)) = front.flatten() {
        crate::tab_menu::run(pane, id, command);
    }
}

#[cfg(test)]
mod tests {
    use crate::source_scan::{code_only, fn_body};

    /// What only a live run could see otherwise. A plugin's command is
    /// declined off the main thread, waits while the state is borrowed,
    /// and runs at once when it is not, so the plugin finds the new tab on
    /// its next line. A run is counted, does nothing once the quit has
    /// begun, and ends by delivering what it raised. A placement moved
    /// compiles all the same.
    #[test]
    fn a_plugins_command_runs_at_once_where_the_state_is_free() {
        let src = include_str!("command.rs");
        let body =
            |name: &str| -> String { code_only(&fn_body(src, name)).split_whitespace().collect() };
        let answer = body("answer");
        assert!(
            answer.starts_with("{if!crate::plugin::on_main_thread(){return0;}"),
            "{answer}"
        );
        assert!(
            answer.ends_with("if!state_is_free()||in_notification{wait(id);return1;}run(id);1}"),
            "{answer}"
        );
        let run = body("run");
        assert!(
            run.starts_with(
                "{ifcrate::quitting(){return;}letSome(_under_way)=CommandUnderWay::enter()else{"
            ),
            "{run}"
        );
        assert!(
            run.ends_with(
                "crate::plugin::flush_sci_notifications();crate::present_deferred_dialogs();}"
            ),
            "{run}"
        );
        let waiting = body("run_waiting");
        assert!(
            waiting.ends_with(
                "if!state_is_free()||document_is_notifying(){schedule();return;}foridinWAITING.take(){run(id);}}"
            ),
            "{waiting}"
        );
    }
}
