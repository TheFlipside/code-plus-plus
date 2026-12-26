//! OS-specific utilities for Code++.
//!
//! All Win32/Linux/macOS API calls happen here, gated by
//! `#[cfg(target_os = "...")]`. Higher crates depend on this rather
//! than reaching for the raw OS bindings themselves. See
//! DESIGN.md §2.2.

pub mod config;
pub mod dynlib;
pub mod fs;
pub mod host_env;
#[cfg(target_os = "windows")]
pub mod msi_package;
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
pub mod panel_key;
pub mod plugin_stage;
#[cfg(target_os = "windows")]
pub mod update_feed;
#[cfg(target_os = "windows")]
pub mod update_install;
#[cfg(target_os = "windows")]
pub mod update_signature;
pub mod watch;
#[cfg(target_os = "windows")]
pub mod winsparkle;

pub use config::{
    backups_dir, config_dir, config_xml_path, disabled_plugins_path, find_history_xml_path,
    panel_key_path, plugin_crash_path, plugins_config_dir, plugins_dir, recent_files_xml_path,
    session_xml_path, shortcuts_xml_path, styles_xml_path, updater_xml_path, user_define_langs_dir,
};
#[cfg(target_os = "windows")]
pub use dynlib::release_mapped;
pub use dynlib::{has_plugin_extension, DynLib, PLUGIN_EXTENSION};
pub use fs::{long_path, not_a_regular_file, open_regular_file};
pub use host_env::{program_dir, program_path, windows_version_npp};
pub use plugin_stage::{stage_bundled_plugins, BUNDLED_PLUGINS};
pub use watch::{FileChange, FileWatcher};
