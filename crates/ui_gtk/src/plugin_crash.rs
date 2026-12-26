//! Telling the user that a plugin crashed.
//!
//! `codepp_plugin_host::guard` stops a crash in a plugin's own code and
//! hands it to [`report`]. The box is not shown there, where the host can
//! be inside a dispatch or a notification of Scintilla's document, but
//! from the main loop's top level ([`show_pending`]). One box at a time,
//! and at most [`MAX_BOXES_PER_PLUGIN`] for a plugin in a session; other
//! crashes are only logged. Win32's `plugin_crash` keeps the same rules.
//!
//! A crash the guard must leave alone ends the process, and leaves the
//! plugin's name behind. [`install`] asks about that plugin at the next
//! start, before any plugin is loaded, so that one that crashes while
//! loading cannot end every start.

use std::cell::{Cell, RefCell};

use codepp_plugin_host::PluginCrash;

use crate::state::with_state;

/// The most boxes one plugin raises in a session.
const MAX_BOXES_PER_PLUGIN: u32 = 3;

/// What the last box for a plugin adds.
const LAST_BOX: &str = "Further crashes of this plugin are written to the log only.";

thread_local! {
    /// The text of a box waiting to be shown.
    static PENDING: RefCell<Option<String>> = const { RefCell::new(None) };
    /// True while a box is up.
    static SHOWING: Cell<bool> = const { Cell::new(false) };
    /// The boxes each plugin raised, by its file name.
    static SHOWN: RefCell<Vec<(String, u32)>> = const { RefCell::new(Vec::new()) };
}

/// Ask about the plugin that ended the last Code++, if one did, then
/// install the reporter and the record of the next such crash. Once, on
/// the UI thread, after discovery and before any plugin is loaded, with
/// the main window not shown yet: nothing it paints can start a load
/// while the question is up.
pub(crate) fn install() {
    codepp_plugin_host::set_crash_reporter(report);
    let (Some(marker), Some(plugins)) = (
        codepp_platform::plugin_crash_path(),
        codepp_platform::plugins_dir(),
    ) else {
        return;
    };
    let crashed = with_state(|st| st.shell.take_crashed_plugin(&marker)).flatten();
    if let Some(plugin) = crashed {
        tracing::warn!(plugin = ?plugin.filename, "a crash in a plugin ended the last session");
        let freeze = crate::DrainFreeze::new();
        let answer = crate::message_dialog(
            gtk::MessageType::Warning,
            gtk::ButtonsType::YesNo,
            "A plugin crashed",
            &format!(
                "Code++ was ended by a crash while the plugin {} was running.\n\n\
                 Disable this plugin? It can be enabled again in Plugins → Plugin Manager.",
                codepp_shell::sanitize_str_for_display(&plugin.filename)
            ),
        );
        if answer == gtk::ResponseType::Yes {
            with_state(|st| st.shell.set_plugin_disabled(plugin.index, true));
        }
        drop(freeze);
        // The session's files that were read while the question was up,
        // once the window has its size: they are put at their scroll.
        gtk::glib::idle_add_local_once(|| {
            crate::at_callback_boundary("plugin_crash:drain", (), crate::drain_shell);
        });
    }
    codepp_plugin_host::set_crash_marker(&marker, &plugins);
}

/// Queue a box for `crash`. The guard has logged the crash already.
fn report(crash: &PluginCrash) {
    let Some(text) = box_for(crash) else {
        return;
    };
    PENDING.with(|p| *p.borrow_mut() = Some(text));
    if !crate::attach_at_top_level(None, show_pending) {
        PENDING.with(|p| p.borrow_mut().take());
    }
}

/// The text of the box `crash` raises, counted for its plugin; `None`
/// when it raises none.
fn box_for(crash: &PluginCrash) -> Option<String> {
    if crate::quitting() || SHOWING.with(Cell::get) || PENDING.with(|p| p.borrow().is_some()) {
        return None;
    }
    let count = SHOWN.with(|s| {
        let mut shown = s.borrow_mut();
        let at = shown.iter().position(|(plugin, _)| *plugin == crash.plugin);
        let at = at.unwrap_or_else(|| {
            shown.push((crash.plugin.clone(), 0));
            shown.len() - 1
        });
        shown[at].1 = shown[at].1.saturating_add(1);
        shown[at].1
    });
    if count > MAX_BOXES_PER_PLUGIN {
        return None;
    }
    let mut text = crash.message();
    if count == MAX_BOXES_PER_PLUGIN {
        text.push_str("\n\n");
        text.push_str(LAST_BOX);
    }
    Some(text)
}

/// Show the box that is waiting, from the main loop's top level.
fn show_pending() {
    let Some(text) = PENDING.with(|p| p.borrow_mut().take()) else {
        return;
    };
    if crate::quitting() {
        return;
    }
    let _showing = crate::FlagGuard::set(&SHOWING);
    crate::show_error_box("Plugin crash", text);
}

#[cfg(test)]
mod tests {
    use super::*;
    use codepp_plugin_host::PluginEntry;

    fn crash(plugin: &str) -> PluginCrash {
        PluginCrash {
            plugin: plugin.to_string(),
            entry: PluginEntry::Command,
            code: 0xC000_0005,
            address: 0,
            location: None,
            access: None,
            what: None,
        }
    }

    #[test]
    fn a_plugin_raises_three_boxes_and_the_last_says_so() {
        for count in 1..=MAX_BOXES_PER_PLUGIN {
            let text = box_for(&crash("libA.so")).expect("a box");
            assert_eq!(
                text.ends_with(LAST_BOX),
                count == MAX_BOXES_PER_PLUGIN,
                "{text}"
            );
        }
        assert_eq!(box_for(&crash("libA.so")), None);
        assert!(box_for(&crash("libB.so")).is_some(), "another plugin's");
    }

    /// What a crash that ends the process costs is what was typed since
    /// the last save, so one is made right before plugin code runs for
    /// the user. In the source, since a test has no plugin to run.
    #[test]
    fn the_session_is_saved_before_a_plugin_runs() {
        use crate::source_scan::{block_after, code_only, fn_body, strip_test_modules};
        let src = strip_test_modules(&code_only(include_str!("plugin.rs")));
        for (function, gate, runs) in [
            (
                "on_plugin_command",
                "if codepp_plugin_host::calling_plugin().is_none() {",
                "cmd.run()",
            ),
            (
                "load_pending_plugins",
                "if plugin_load_to_start() {",
                "load_plugins_where(",
            ),
        ] {
            let body = fn_body(&src, function);
            assert!(
                block_after(&body, gate).contains("crate::save_session_now();"),
                "{function} no longer saves the session"
            );
            assert!(
                body.find(gate) < body.find(runs),
                "{function} saves too late"
            );
        }
    }

    #[test]
    fn a_crash_while_a_box_waits_or_is_up_raises_none() {
        PENDING.with(|p| *p.borrow_mut() = Some("waiting".to_string()));
        assert_eq!(box_for(&crash("libC.so")), None);
        PENDING.with(|p| p.borrow_mut().take());
        SHOWING.with(|s| s.set(true));
        assert_eq!(box_for(&crash("libC.so")), None);
        SHOWING.with(|s| s.set(false));
        // Neither was counted.
        let text = box_for(&crash("libC.so")).expect("a box");
        assert!(!text.ends_with(LAST_BOX), "{text}");
    }
}
