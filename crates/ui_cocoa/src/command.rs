//! The menu commands a plugin asks for, carried out on macOS.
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

use codepp_plugin_host::sci_relay::document_is_notifying;
use codepp_shell::{host_command, CommandUnderWay, HostCommand, TabTarget, ViewToggle};
use objc2::MainThreadMarker;
use objc2_app_kit::NSApplication;

use crate::state::{state_is_free, with_state};

/// How many commands may wait. A plugin would have to ask for this many
/// from inside one message.
const MAX_WAITING: usize = 64;

/// How long a run that found the state borrowed waits before it tries
/// again: not at once, since a main loop that runs below the borrow would
/// be handed it at every turn.
pub(crate) const RETRY: f64 = 0.05;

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

/// Schedule [`run_waiting`], from a timer in the main run loop's default
/// mode, as `plugin::schedule_sci_flush` schedules its retry and for the
/// same reason: not inside a modal, a menu's tracking or a drag.
fn schedule() {
    if SCHEDULED.with(|scheduled| scheduled.replace(true)) {
        return;
    }
    later(RETRY, run_waiting);
}

/// Ask for the quit again in a moment: the delegate put one off. However
/// many were put off, one asks.
pub(crate) fn exit_later() {
    thread_local! {
        static ASKING: Cell<bool> = const { Cell::new(false) };
    }
    if ASKING.with(|a| a.replace(true)) {
        return;
    }
    later(RETRY, || {
        ASKING.with(|a| a.set(false));
        exit();
    });
}

/// End the application. The delegate puts it off, and asks again, while a
/// plugin runs inside a notification of Scintilla's document
/// (`applicationShouldTerminate:`).
fn exit() {
    if let Some(mtm) = MainThreadMarker::new() {
        NSApplication::sharedApplication(mtm).terminate(None);
    }
}

/// Run `work` from the main run loop's default mode, `delay` seconds from
/// now.
pub(crate) fn later(delay: f64, work: fn()) {
    let block = block2::RcBlock::new(
        move |_timer: core::ptr::NonNull<objc2_foundation::NSTimer>| {
            crate::at_callback_boundary("command:later", (), work);
        },
    );
    // SAFETY: on the main thread, where every caller is; the block
    // captures a plain function. The extern static is AppKit's, initialised before
    // any code of ours runs.
    unsafe {
        let timer =
            objc2_foundation::NSTimer::timerWithTimeInterval_repeats_block(delay, false, &block);
        objc2_foundation::NSRunLoop::mainRunLoop()
            .addTimer_forMode(&timer, objc2_foundation::NSDefaultRunLoopMode);
    }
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
    use crate::{docmap, menu, plugin, search, workspace};
    use codepp_scintilla_sys as sci;
    use HostCommand as H;
    match command {
        H::New => crate::action_new_file(),
        H::Open => crate::action_open_file(),
        H::CloseAll => crate::action_close_all(),
        H::SaveAll => crate::action_save_all(),
        H::Exit => {
            // Not from here: `terminate:` tells the plugins of the shutdown
            // and ends the process, and the plugin that asked is still
            // inside its message. From the run loop, once it has returned.
            later(0.0, exit);
        }
        H::OpenFolderAsWorkspace => workspace::open_folder_flow(),
        H::RestoreRecentFile => crate::restore_recent_closed(),
        H::OpenAllRecentFiles => crate::open_all_recent(),
        H::EmptyRecentFiles => crate::empty_recent_files(),
        H::OpenRecentFile(index) => crate::open_recent_at(*index),
        H::Undo => edit(sci::SCI_UNDO),
        H::Redo => edit(sci::SCI_REDO),
        H::Cut => cut(),
        H::Copy => copy(),
        H::Paste => edit(sci::SCI_PASTE),
        H::Delete => edit(sci::SCI_CLEAR),
        H::SelectAll => edit(sci::SCI_SELECTALL),
        H::ConvertEol(ending) => crate::convert_active_eol(*ending),
        H::Find => search::show_find(),
        H::FindNext => search::find_next_repeat(),
        H::FindPrevious => search::find_prev_repeat(),
        H::Replace => search::show_replace(),
        H::FindInFiles => search::show_find_in_files(),
        H::GoToLine => search::show_goto(),
        H::StyleToken(style) => crate::style_token(*style),
        H::StyleOneToken(style) => crate::style_one_token(*style),
        H::ClearTokenStyle(style) => crate::clear_token_styles(*style),
        H::ToggleView(toggle) => toggle_view(*toggle),
        H::ZoomIn => crate::editor_cmd(sci::SCI_ZOOMIN),
        H::ZoomOut => crate::editor_cmd(sci::SCI_ZOOMOUT),
        H::ZoomReset => crate::reset_zoom(),
        H::ToggleDocumentMap => docmap::toggle_from_menu(),
        H::ToggleWorkspace => workspace::set_visible(!workspace::is_visible()),
        H::ActivateTab(target) => activate_tab(*target),
        H::MoveTab { forward } => move_tab(*forward),
        H::SetEncoding(encoding) => crate::apply_encoding(encoding.clone()),
        H::SetLanguage(lang) => crate::apply_language(lang.as_npp_id()),
        H::SetUserLanguage(index) => set_user_language(*index),
        H::OpenUserLanguageFolder => menu::open_udl_folder(),
        H::OpenUserLanguageCollection => menu::open_udl_collection(),
        H::Preferences => crate::preferences::show(),
        H::StyleConfigurator => crate::style_config::show(),
        H::PluginManager => plugin::show_plugin_manager(),
        H::OpenPluginsFolder => plugin::open_plugin_folder(),
        H::About => {
            if let Some(mtm) = MainThreadMarker::new() {
                menu::show_about(mtm);
            }
        }
        // `HELP_URLS`' order.
        H::HomePage => menu::open_help_url(0),
        H::ProjectPage => menu::open_help_url(1),
        H::Community => menu::open_help_url(2),
        // Greyed in the menu, and nothing to do, on a copy that cannot
        // update itself.
        H::Update => {
            if crate::updater::available() {
                crate::updater::check_now();
            }
        }
        H::FocusOtherView => crate::panes::focus_other_view(),
        H::Fold { target, contract } => menu::fold(*target, *contract),
        H::Tab(command) => tab_command(*command),
        // This backend has no such command, or a greyed menu item for it.
        H::LoadSession
        | H::SaveSession
        | H::PrintNow
        | H::BeginEndSelect { .. }
        | H::DefineLanguage => {
            tracing::debug!(?command, "a plugin asked for a command this platform lacks");
        }
    }
}

/// Send the editor a command that can edit, and repaint what shows it.
/// Scintilla's own notification of the edit arrives below the borrow the
/// send holds, where the host's handler is declined.
fn edit(message: u32) {
    crate::editor_cmd(message);
    crate::refresh_tab_chrome();
}

/// Cut from the view in front.
pub(crate) fn cut() {
    with_state(|st| st.editor().cut());
    crate::refresh_tab_chrome();
}

/// Copy from the view in front.
pub(crate) fn copy() {
    with_state(|st| st.editor().copy());
}

/// Flip one View setting. The tags are `toggle_view_setting_by_tag`'s.
fn toggle_view(toggle: ViewToggle) {
    match toggle {
        ViewToggle::WordWrap => crate::toggle_view_setting_by_tag(0),
        ViewToggle::Whitespace => crate::toggle_view_setting_by_tag(1),
        ViewToggle::Eol => crate::toggle_view_setting_by_tag(2),
        ViewToggle::IndentGuides => crate::toggle_view_setting_by_tag(3),
        ViewToggle::AllCharacters => {
            let shown = with_state(|st| {
                let view = st.shell.saved_view_settings();
                view.show_whitespace && view.show_eol
            });
            if let Some(shown) = shown {
                crate::set_show_all_chars(!shown);
            }
        }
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
        crate::apply_language(lang);
    } else {
        tracing::debug!(index, "no User Defined Language at that row");
    }
}

/// Run `command` on the tab in front, as its context menu does.
fn tab_command(command: codepp_shell::TabCommand) {
    if let Some(id) = with_state(|st| st.shell.active().map(|t| t.id)).flatten() {
        crate::tab_menu::run(command, id);
        // The context menu's caller delivers what a command queued; here
        // this does, before the plugin's message returns.
        crate::drain_shell();
    }
}
