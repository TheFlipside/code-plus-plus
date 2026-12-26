//! Asking about the plugin whose crash ended the last Code++.
//!
//! No crash is caught on macOS, so every one in a plugin ends the
//! process. It leaves the plugin's name behind
//! (`codepp_plugin_host::set_crash_marker`), and the next start asks
//! about it before any plugin is loaded, so that one that crashes while
//! loading cannot end every start. `ui_gtk::plugin_crash` asks the same.

use objc2::MainThreadMarker;
use objc2_app_kit::{NSAlert, NSAlertStyle};
use objc2_foundation::NSString;

use crate::state::with_state;

/// Ask about the plugin that ended the last Code++, if one did, then have
/// the next such crash recorded. Once, as the application has launched,
/// after discovery and before any plugin is loaded.
pub(crate) fn install() {
    let (Some(marker), Some(plugins)) = (
        codepp_platform::plugin_crash_path(),
        codepp_platform::plugins_dir(),
    ) else {
        return;
    };
    let crashed = with_state(|st| st.shell.take_crashed_plugin(&marker)).flatten();
    if let Some(plugin) = crashed {
        tracing::warn!(plugin = ?plugin.filename, "a crash in a plugin ended the last session");
        if asks_to_disable(&plugin.filename) {
            with_state(|st| st.shell.set_plugin_disabled(plugin.index, true));
        }
    }
    codepp_plugin_host::set_crash_marker(&marker, &plugins);
}

/// Whether the user has the plugin `filename` disabled.
fn asks_to_disable(filename: &str) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    // What this holds back, the startup restore that follows flushes.
    let _freeze = crate::DrainFreeze::new();
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(codepp_shell::PLUGIN_CRASHED_TITLE));
    alert.setInformativeText(&NSString::from_str(&codepp_shell::plugin_crashed_text(
        filename,
    )));
    alert.setAlertStyle(NSAlertStyle::Warning);
    // Keep Enabled is on Return, as the first button, and on Space: the
    // question appears unasked. See the reload prompt in `present_dialog`.
    let keep = alert.addButtonWithTitle(&NSString::from_str("Keep Enabled"));
    alert.addButtonWithTitle(&NSString::from_str("Disable"));
    alert.window().setInitialFirstResponder(Some(&keep));
    // `NSAlertSecondButtonReturn`.
    alert.runModal() == 1001
}
