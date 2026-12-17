//! GTK 3 UI backend for Code++.
//!
//! What it covers, and what is still open, is recorded in DESIGN.md
//! §7.2 (Phase 5) and §7.4. (Plain code spans, not intra-doc links,
//! for what this file cannot resolve on every target: `ui_gtk` does
//! not depend on `ui_win32`, and these crate docs are compiled on every
//! OS while the GTK items exist only on Linux.)
//!
//! # Why GTK 3
//!
//! Scintilla ships no GTK 4 backend — see
//! `crates/scintilla-sys/build.rs::build_scintilla_gtk` for the
//! evidence and DESIGN.md §4.1 for the amended decision. GTK 3.24 is
//! the final, API-frozen GTK 3 series, so this is a stable target.
//!
//! # Why no `gtk::Application`
//!
//! `gtk::Application` wraps `GApplication`, which registers on the
//! session D-Bus at startup and performs single-instance arbitration.
//! Code++'s cold-start budget is 80 ms (DESIGN.md §8) and none of that
//! machinery is on the critical path to the first frame, so this
//! backend uses the lower-level `gtk::init` + `gtk::main` pair instead.
//! Same reasoning as `ui_win32` calling `CreateWindowExW` directly
//! rather than adopting a framework. One Code++ per configuration folder
//! is kept by `instance` instead: a lock and a socket, no D-Bus.

#![cfg(target_os = "linux")]
// Same rationale as `editor` and `ui_win32` carry: this crate's job is
// translating between Rust types and Scintilla's `wparam`/`lparam`/
// `sptr_t` shapes, so nearly every `as` is a deliberate width or sign
// change whose range is gated by the Scintilla ABI (documented in
// `Scintilla.h`), not by Rust's type system. Attributing each of the
// ~18 sites individually would add more noise than defence.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

mod command;
mod dock;
mod docmap;
mod fif;
mod input_gate;
mod instance;
mod menu;
mod panes;
mod platform;
mod plugin;
mod preferences;
mod print;
mod scheme;
mod search;
mod state;
mod status;
mod style_config;
mod tab_menu;
mod tabs;
mod toolbar;
mod udl;
mod workspace;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fmt;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gtk::glib;
use gtk::glib::translate::FromGlibPtrNone;
use gtk::prelude::*;

use codepp_core::perf::Perf;
use codepp_editor::EditorHandle;
use codepp_plugin_host::sci_relay::document_is_notifying;
use codepp_scintilla_sys::scintilla_new;
use codepp_shell::{Pane, PendingDialog, SessionRestoreEntry, Shell};

use state::with_state;
use state::GtkUiState;
use status::StatusBar;

/// Initial window size, in logical pixels. GTK scales this for `HiDPI`.
const DEFAULT_WIDTH: i32 = 1024;
/// See [`DEFAULT_WIDTH`].
const DEFAULT_HEIGHT: i32 = 768;

/// Session auto-save cadence. Matches the Win32 backend's `SetTimer`
/// interval so a crash loses at most the same amount of work on either
/// platform (DESIGN.md §7.5).
const AUTOSAVE_INTERVAL_SECS: u32 = 7;

/// Everything that can go wrong bringing the GTK backend up.
///
/// Deliberately small: each variant is a hard setup failure with no
/// recovery path, so the binary reports it and exits non-zero.
#[derive(Debug)]
pub enum GtkUiError {
    /// `gtk_init_check` failed — almost always "no display available"
    /// (running headless, or `DISPLAY`/`WAYLAND_DISPLAY` unset).
    GtkInit,
    /// `scintilla_new()` returned null. Means the vendored engine
    /// failed to construct its widget; not a user-recoverable state.
    ScintillaCreate,
    /// The widget was created but would not surrender its direct-call
    /// `(fn_ptr, instance_ptr)` pair. Continuing would mean routing
    /// every keystroke through a slower fallback path that DESIGN.md
    /// §4.2 forbids, so this is fatal rather than degraded.
    DirectCallCapture,
    /// `Shell::new` failed — most plausibly the file watcher could not
    /// be created (inotify instance limit reached).
    Shell(String),
    /// A Code++ already running on this configuration folder did not
    /// take the start (`instance`).
    AlreadyRunning(String),
}

impl fmt::Display for GtkUiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::GtkInit => write!(
                f,
                "failed to initialise GTK — is a display available? \
                 (DISPLAY / WAYLAND_DISPLAY unset when running headless)"
            ),
            Self::ScintillaCreate => write!(f, "scintilla_new() returned null"),
            Self::DirectCallCapture => write!(
                f,
                "Scintilla did not return a direct-call function/instance pair"
            ),
            Self::Shell(e) => write!(f, "failed to start the shell: {e}"),
            Self::AlreadyRunning(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for GtkUiError {}

/// Start GTK, with the input gate in place (`input_gate`).
fn init_gtk() -> Result<(), GtkUiError> {
    // Log the underlying `BoolError` before collapsing it: the
    // `Display` impl on `GtkUiError::GtkInit` names the overwhelmingly
    // likely cause (no display), which would misreport any other
    // failure mode if the real message were discarded entirely.
    gtk::init().map_err(|err| {
        tracing::error!(?err, "gtk::init failed");
        GtkUiError::GtkInit
    })?;
    input_gate::install();
    Ok(())
}

/// Build the window, wire `Shell`, and run the GTK main loop until the
/// user closes the window.
///
/// `perf` carries the clock `main` started; it is inert unless
/// `--perf` was passed. See `codepp_core::perf` for what is measured
/// and why the clock is not started here.
///
/// # Errors
///
/// Returns [`GtkUiError`] if GTK will not initialise, if Scintilla will
/// not construct its widget, if the direct-call pair cannot be
/// captured, or if `Shell` will not start. All four are fatal setup
/// failures.
pub fn run(mut initial_path: Option<PathBuf>, perf: Perf) -> Result<(), GtkUiError> {
    // Before GTK and anything else that costs: a second start ends here.
    let Some(_claim) = instance::handed_over(&mut initial_path)? else {
        return Ok(());
    };
    init_gtk()?;

    stage_plugins();

    // --- Shell, and the §5.4 cross-thread wake --------------------
    //
    // Worker threads (the file loader, the watcher, find-in-files)
    // never touch widgets or Scintilla. They push a typed message onto
    // a channel and call this closure, which hops to the main thread;
    // the main thread then drains the channel and applies the results.
    //
    // `MainContext::invoke` takes `FnOnce() + Send`, so the closure
    // must carry no widget references — exactly like Win32's
    // `PostMessage(WM_APP_WAKE, 0, 0)`, which carries no payload
    // either. It finds the state through a main-thread thread-local
    // once it arrives, the way the Win32 wnd_proc recovers its state
    // from `GWLP_USERDATA`.
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {
        glib::MainContext::default().invoke(|| {
            crate::at_callback_boundary("lib:wake", (), drain_shell);
        });
    });
    let mut shell = Shell::new(wake).map_err(|e| GtkUiError::Shell(e.to_string()))?;
    // What signs a plugin panel's startup command, so that with
    // Preferences → Security's guard on (the default) a panel this host
    // recorded comes back by running its command, and one from an edited
    // or copied session does not. Before discovery and the startup
    // restore, which both consult it; the key itself is not touched until
    // something is signed or checked. See `codepp_platform::panel_key`.
    let panel_signer =
        codepp_platform::panel_key::PanelSigner::new(codepp_platform::panel_key_path());
    shell.set_panel_signer(Box::new(move |message| panel_signer.sign(message)));

    // --- Widgets ---------------------------------------------------
    // The icon every window of the process shows in its title bar, the
    // taskbar and the window switcher, by its name in the icon theme.
    // The .deb installs it under that name (`package-unix.sh`), which is
    // also the `Icon` of its applications-menu entry. Run from the
    // tarball or a build tree, where no icon of that name is installed,
    // the windows keep the desktop's default one.
    gtk::Window::set_default_icon_name("codepp");
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title("Code++");
    window.set_default_size(DEFAULT_WIDTH, DEFAULT_HEIGHT);

    let layout = gtk::Box::new(gtk::Orientation::Vertical, 0);
    window.add(&layout);

    let menu_parts = menu::build();
    layout.pack_start(&menu_parts.row, false, false, 0);

    // The toolbar sits between the menu bar and the tab strip, the same
    // slot Win32 uses. Handlers are wired at build time (they reach the
    // state through `with_state` when clicked, like the menu items).
    let toolbar = toolbar::build_toolbar(window.scale_factor());
    layout.pack_start(&toolbar, false, false, 0);

    // The main view's tab strip: a sibling above the editor, not a parent;
    // its empty pages collapse to zero height. See `tabs`. In the editor
    // cell below rather than in `layout` directly, so a panel docked to the
    // Top side sits above the strip — the cell the dock area carves
    // around is the views with their strips + FIF dock, as on Win32.
    let tab_strip = tabs::TabStrip::new();

    // SAFETY: `gtk::init` succeeded above, which is `scintilla_new`'s
    // only precondition.
    let sci_ptr = unsafe { scintilla_new() };
    if sci_ptr.is_null() {
        return Err(GtkUiError::ScintillaCreate);
    }
    // Adopt the raw `GtkWidget*` into gtk-rs. `from_glib_none` is the
    // correct transfer mode for a `*_new()` constructor: the pointer
    // carries a floating reference, and `from_glib_none` sinks it —
    // the same call every gtk-rs widget constructor makes when
    // wrapping its own C `gtk_*_new()`.
    //
    // SAFETY: `sci_ptr` is a non-null widget that `scintilla_new` just
    // returned and nothing has unreffed since.
    let sci_widget = unsafe { gtk::Widget::from_glib_none(sci_ptr.cast::<gtk::ffi::GtkWidget>()) };

    // A SECOND Scintilla widget: the Document Map's miniature. Created
    // once here and, like the main view, never destroyed or reassigned —
    // it shares each tab's document through `SCI_SETDOCPOINTER` rather
    // than owning its own, so the single-view lifetime discipline (and
    // the `single_view_source_invariant` guard) holds for two permanent
    // views. See `crate::docmap`. `docmap_widget` is named without a
    // `sci_widget` substring so that guard's scanner treats it as a
    // distinct binding from the main view.
    let (docmap_widget, docmap_editor) = build_docmap_miniature()?;

    // The editor sits in the upper pane of a vertical splitter; the
    // Find-in-Files results dock is the lower pane, hidden until a search
    // runs. `pack1(resize=true)` lets the editor absorb window resizing
    // while the dock keeps its dragged height — the GTK analogue of
    // Win32's dock splitter.
    let editor_dock_paned = gtk::Paned::new(gtk::Orientation::Vertical);
    let columns = panes::Columns::new(&tab_strip, &sci_widget);
    editor_dock_paned.pack1(&columns.paned, true, false);
    let fif_dock = fif::build_dock(&editor_dock_paned);

    // The editor cell: the two views' columns over the FIF dock. This is
    // the one widget the dock area carves the side bands around, placed at
    // `DockFrame::editor` on every layout pass and never reparented.
    let editor_cell = gtk::Box::new(gtk::Orientation::Vertical, 0);
    editor_cell.pack_start(&editor_dock_paned, true, true, 0);

    // The two dockable panels' content — built once here, hosted by the
    // dock from now on (docked, tabbed, floating, or parked hidden).
    let workspace = workspace::WorkspacePanel::build();
    let docmap = docmap::DocMapPanel::build(&docmap_widget);

    // The dock area between the toolbar and the status bar. A
    // `GtkLayout` so the dock can place its children at exact rects
    // without their sizes becoming the window's minimum — see
    // `crate::dock`'s module docs for why not a `GtkFixed` or a `Paned`
    // tree.
    let dock_area = gtk::Layout::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    dock_area.put(&editor_cell, 0, 0);
    dock::install(
        &window,
        &dock_area,
        editor_cell.upcast_ref::<gtk::Widget>(),
        workspace.content(),
        docmap.content(),
    );
    layout.pack_start(&dock_area, true, true, 0);

    let status = StatusBar::new();
    layout.pack_start(&status.container, false, false, 0);

    // Capture the direct-call pair once, here, per DESIGN.md §4.2 —
    // every hot-path operation from now on bypasses GTK entirely.
    //
    // SAFETY: `sci_ptr` is the live widget just packed into `layout`,
    // which holds a reference to it for the rest of the process.
    let editor =
        unsafe { EditorHandle::from_gtk_widget(sci_ptr) }.ok_or(GtkUiError::DirectCallCapture)?;

    // Horizontal scroll: Scintilla seeds scrollWidth at 2000 px and never
    // shrinks it, so with word wrap off the user can scroll far past the
    // end of any visible line into empty space. Width tracking makes
    // Scintilla recompute scrollWidth as the longest *visible* line, and
    // `SCI_SETSCROLLWIDTH(1)` seeds the starting value at 1 px so the first
    // paint doesn't carry the 2000 default forward. Together the
    // horizontal scrollbar only appears when content actually overflows.
    // Mirrors `ui_win32`; the per-edit high-water-mark reset lives in the
    // SCN_MODIFIED branch of `connect_sci_notify`.
    seed_horizontal_scroll(&editor);

    // Before any other handler of the editor's notifications, so that it
    // runs first.
    connect_sci_relay(&sci_widget);

    let perf = connect_perf_probes(&sci_widget, perf);

    let st = Rc::new(RefCell::new(GtkUiState {
        window: window.clone(),
        sci_widget: sci_widget.clone(),
        sci_ptr,
        main_editor: editor,
        second_view: None,
        columns,
        docmap_sci: docmap_widget.clone(),
        docmap_editor,
        status,
        menu_bar: menu_parts.bar,
        menu_row: menu_parts.row,
        tabs: tab_strip.clone(),
        shell,
        find_replace: None,
        fif_dock,
        toolbar: toolbar.clone(),
        workspace,
        docmap,
        select_mark: crate::menu::SelectMarkMode::None,
    }));
    state::install(&st);

    connect_view(&sci_widget, editor, &tab_strip, Pane::Main);
    connect_window_drop(&window);

    // --- Startup work ---------------------------------------------
    // The scheme first: the startup styling below is in its colours.
    scheme::init(&window);
    apply_startup_styles();
    menu::connect();
    restore_session(initial_path);
    // Apply the persisted View toggles + sync every indicator, now that
    // session.xml is loaded. MUST be post-load — see the function.
    menu::apply_saved_view_settings();
    // Restore the last session's window size + maximized state. MUST run
    // *after* `restore_session` — that is what loads session.xml into the
    // shell, and `restore_window_geometry` reads `saved_window_geometry()`
    // from it. Called earlier (before the load) it read an empty session
    // and silently did nothing, which is why the window never remembered
    // its size. Still before `window.show_all()` below, so `set_default_size`
    // takes effect. Mirrors how the dock applies saved state after the
    // load.
    restore_window_geometry(&window);
    // Restore the dock arrangement — which panels are open and where
    // (docked, tabbed, floating), band sizes — reopening the workspace
    // folder the last session left open if it still exists. Runs after
    // `restore_session` so the Document Map's miniature binds to the
    // restored active buffer, and after `restore_window_geometry` so
    // floating groups clamp against the window's saved rect.
    dock::apply_saved();
    // Enumerate installed plugins (records paths only; loading is
    // deferred to the first Plugins-menu open — DESIGN.md §6.4). The app
    // has already staged the bundled plugins into this directory.
    plugin::discover();
    // Register cached plugin shortcuts (shortcuts.xml) on a dedicated
    // accel group now that discovery has run, so a plugin hotkey can
    // fire — and trigger that plugin's first load — before any menu
    // open. MUST run after `discover()`: the chord set is filtered to
    // discovered plugins.
    plugin::register_startup_shortcuts();

    // Geometry tracking, save-on-close and the periodic auto-save. MUST
    // run after `restore_window_geometry` — see the function.
    connect_session_persistence(&window);

    window.show_all();
    // Load the plugins whose dock panels the restored session had open
    // and bring those panels back by running their own commands, the way
    // Notepad++ restores a plugin panel. After the window is shown, as
    // Win32 does, and before the main loop, so the first frame already
    // carries the panels. Parks what no loaded plugin can supply.
    plugin::restore_panel_plugins();
    // Focus the editor so the first keystroke lands in the buffer rather
    // than on the menu bar — after the restore, since a plugin's command
    // may have focused its own panel.
    sci_widget.grab_focus();

    run_main_loop();
    // The session is saved: the next start may take over (`instance`).
    instance::release_and_restart();

    // Drop the state explicitly so `Shell` — and the worker threads its
    // channels keep alive — tear down here rather than at process exit.
    state::uninstall();
    // After the loop, so the distribution covers the whole session.
    perf.report();
    Ok(())
}

/// Stage the bundled plugin `.so`s into the user's plugins dir so they
/// are discoverable without a manual install. Copies only on first run
/// (or after a rebuild); a no-op cost otherwise, so it does not weigh on
/// the warm-cache cold-start budget. `run` calls it before discovery,
/// which reads that directory.
fn stage_plugins() {
    let staged = codepp_platform::stage_bundled_plugins();
    if staged > 0 {
        tracing::info!(count = staged, "staged bundled plugins");
    }
}

/// Run Code++'s main loop until the quit ends it — or, if the window was
/// closed during the startup restore, quit without starting one. Split
/// out of [`run`] for length; `run` calls it once the restore is over.
///
/// Before `gtk::main` an event reaches the window only through a main loop
/// some plugin ran during that restore, so a close made there waited
/// ([`request_quit`]) and the restore stopped at its next step. The quit
/// runs here, with nothing of any plugin's left on the stack, and no loop
/// is started after it: nothing would end one.
fn run_main_loop() {
    if quit_requested() {
        quit();
    }
    if !quitting() {
        // From here on a quit asked for is handed to a source this loop
        // dispatches once whatever asked for it has returned; see
        // `request_quit`.
        MAIN_LOOP_RUNNING.with(|running| running.set(true));
        gtk::main();
    }
}

/// Wire everything that keeps `session.xml` current. Split out of `run`
/// for length.
///
/// All four callbacks exist to persist session state, which is why they
/// are grouped:
///
///   * `configure-event` (resizes/moves) and `window-state-event` (the
///     maximize toggle) track window geometry continuously, so the size
///     the user leaves the window at — and the maximized state — is
///     always current in the shell for the next save. This is the Win32
///     parity for its `WM_SIZE` / maximize handler: without it, capturing
///     only at save time would lose a resize that happened immediately
///     before maximizing (the maximized branch keeps the *previous*
///     restored size). Both only refresh the shell's cached geometry
///     (cheap); the persist to disk still happens at save time.
///   * `delete-event` asks to quit ([`request_quit`]). The quit saves
///     before anything is torn down — `Shell::save_session` needs the
///     editor alive to read the caret position back out — and then ends
///     the main loop. It runs once the handler has returned, from a
///     source Code++'s own loop dispatches, so a close made inside a
///     plugin's own loop waits for that loop.
///   * The periodic auto-save. Win32 uses `SetTimer` + `WM_TIMER`;
///     `timeout_add_seconds_local` is the direct GTK analogue and stays on
///     the main thread, so it can touch the editor safely.
///
/// **Call this after [`restore_window_geometry`]**, so the restore's own
/// `maximize()` does not capture a transient size.
fn connect_session_persistence(window: &gtk::Window) {
    window.connect_configure_event(|_, _| {
        crate::at_callback_boundary("lib:window:configure_event", false, || {
            sync_window_geometry_to_shell();
            false // observe only — GTK must still process the resize
        })
    });
    window.connect_window_state_event(|_, _| {
        crate::at_callback_boundary(
            "lib:window:window_state_event",
            glib::Propagation::Proceed,
            || {
                sync_window_geometry_to_shell();
                glib::Propagation::Proceed
            },
        )
    });

    // `Stop`, so GTK never destroys the window: the quit ends the main loop
    // and the process with it, as File → Exit does. With `Proceed`, a
    // plugin's shutdown handler that runs a nested main loop let a second
    // close in, which returned from `quit` at once and destroyed the window,
    // and so the Scintilla views, while the first quit still had its save
    // to do. The fallback is `Stop` too, so a panic cannot reopen that. A
    // close made inside a plugin's own loop waits for it; see
    // `request_quit`.
    window.connect_delete_event(|_, _| {
        crate::at_callback_boundary("lib:window:delete_event", glib::Propagation::Stop, || {
            request_quit();
            glib::Propagation::Stop
        })
    });

    glib::timeout_add_seconds_local(AUTOSAVE_INTERVAL_SECS, || {
        crate::at_callback_boundary("lib:autosave:timeout", glib::ControlFlow::Continue, || {
            save_session_now();
            glib::ControlFlow::Continue
        })
    });
}

/// Pass the editor's notifications on to the loaded plugins
/// (`plugin::relay_sci_notification`).
///
/// GTK runs a signal's handlers in the order they were connected, so
/// [`run`] calls this before it connects any other `sci-notify` handler:
/// plugins are told of a notification before the host acts on it, as in
/// Notepad++, and before the `--perf` probe closes a keystroke's
/// interval at `SCN_PAINTED`, so that the interval takes in the
/// plugins' handlers, as it does on the other two backends.
fn connect_sci_relay(sci_widget: &gtk::Widget) {
    sci_widget.connect_local("sci-notify", false, |values| {
        crate::at_callback_boundary("lib:sci_notify:plugins", None, || {
            plugin::relay_sci_notification(values);
            None
        })
    });
}

/// Wire an editor view and its tab strip: everything but the relay to the
/// plugins ([`connect_sci_relay`]), which has to come first.
pub(crate) fn connect_view(
    sci_widget: &gtk::Widget,
    editor: EditorHandle,
    strip: &tabs::TabStrip,
    pane: Pane,
) {
    connect_sci_notify(sci_widget, editor, pane);
    connect_file_drop(sci_widget);
    connect_tab_strip_signals(strip, pane);
}

/// Wire the `sci-notify` handlers of `pane`'s editor. Split out of `run`
/// for length.
///
/// Scintilla reports caret moves, edits and save-point transitions through
/// its own `sci-notify` `GObject` signal (declared in `ScintillaWidget.h`
/// as `SCINTILLA_NOTIFY`), the GTK analogue of Win32's `WM_NOTIFY`.
///
/// Four handlers, deliberately separate:
///   1. Chrome resync — ignores the payload; refreshing unconditionally is
///      cheaper than unpacking `SCNotification`, and the work (a few
///      direct-calls + label writes GTK elides when unchanged, plus a
///      docmap repaint that no-ops when hidden) stays inside the §8 budget.
///      Also re-seeds the horizontal scroll width on text inserts/deletes
///      (the one case it *does* peek at the payload) so tracking-mode
///      `scrollWidth` shrinks back after a long line is removed. The status
///      bar and the Document Map follow the view in front only.
///   2. UDL container styling — unpacks the payload and, only on
///      `SCN_STYLENEEDED`, drives the host-side tokeniser (`crate::udl`).
///      Kept apart so the hot styling path unpacks the payload only when it
///      must and its borrow-drop discipline (see `udl::on_style_needed`)
///      stays isolated.
///   3. A tab's top partway into a wrapped line, settled on `SCN_PAINTED`
///      once the paint has wrapped that line
///      (`EditorHandle::settle_wrapped_top`). It holds the handle rather
///      than reaching it through `with_state`, which would decline a paint
///      made inside a borrow and leave the top unsettled. The same handler
///      fits the line-number margin to the numbers on screen
///      (`EditorHandle::fit_line_number_width`).
///   4. The keyboard coming to the view, which brings it to the front
///      (`panes::view_focused`).
fn connect_sci_notify(sci_widget: &gtk::Widget, editor: EditorHandle, pane: Pane) {
    sci_widget.connect_local("sci-notify", false, move |values| {
        crate::at_callback_boundary("lib:sci_notify:chrome", None, || {
            // A UDL container-lexer paint fires an `SCN_MODIFIED(ChangeStyle)`
            // per `SCI_SETSTYLING`; skip those so one capped paint doesn't
            // re-run this whole resync once per token. See
            // `is_style_only_modification`.
            if is_style_only_modification(values) {
                return None;
            }
            // The mouse-wheel / trackpad horizontal-scroll path
            // (`Editor::HorizontalScrollTo`) has no upper clamp, so a
            // horizontal gesture glides `xOffset` far past the content into
            // empty space — independent of `scrollWidth`, which only bounds
            // the scrollbar thumb. Re-clamp it here on every `SCN_UPDATEUI`.
            if notification_code(values) == Some(codepp_scintilla_sys::SCN_UPDATEUI) {
                with_state(|st| {
                    if let Some(widget) = st.view_widget(pane) {
                        clamp_horizontal_overscroll_of(editor, widget);
                    }
                });
            }
            let text_modified = is_text_modification(values);
            let in_front = with_state(|st| {
                if text_modified {
                    // Tracking-mode scrollWidth is a high-water mark — it grows
                    // for a wider line but never shrinks when long lines are
                    // deleted, so the scrollbar would linger after the long
                    // line is gone. Reset to 1 px on every text insert/delete;
                    // the next paint recomputes from visible content. Mirrors
                    // Win32's SCN_MODIFIED handler.
                    editor.send(codepp_scintilla_sys::SCI_SETSCROLLWIDTH, 1, 0);
                }
                let in_front = pane == st.shell.front_pane();
                if in_front {
                    let (_, ui) = st.split();
                    ui.refresh_dynamic_status();
                }
                in_front
            });
            // Resync the strip only when the dirty marker actually flips —
            // twice per edit session (first keystroke after a save, and the
            // save itself), not on every caret move. `sync` rebuilds each tab's
            // label widget, far too much to do per notification.
            if refresh_shown_dirty() == DirtyPoll::Changed {
                sync_tab_strip();
            }
            // Track the viewport in front in the Document Map. A no-op when
            // the map is hidden; when shown it re-centres the miniature and
            // repaints the orange box for the current visible range.
            if in_front == Some(true) {
                docmap::refresh();
            }
            None
        })
    });

    sci_widget.connect_local("sci-notify", false, move |values| {
        crate::at_callback_boundary("lib:sci_notify:udl", None, || {
            if let Some(position) = style_needed_position(values) {
                udl::on_style_needed(pane, position);
            }
            None
        })
    });

    sci_widget.connect_local("sci-notify", false, move |values| {
        crate::at_callback_boundary("lib:sci_notify:wrapped_top", None, || {
            if notification_code(values) == Some(codepp_scintilla_sys::SCN_PAINTED) {
                editor.settle_wrapped_top();
                // The line-number margin is as wide as the numbers on
                // screen: a scroll, an edit, a fold, a resize or a zoom
                // can change them, and each ends in a paint. Five direct
                // calls when nothing changed.
                editor.fit_line_number_width(platform::LINE_NUMBER_MARGIN);
            }
            None
        })
    });

    sci_widget.connect_local("sci-notify", false, move |values| {
        crate::at_callback_boundary("lib:sci_notify:focus", None, || {
            if notification_code(values) == Some(codepp_scintilla_sys::SCN_FOCUSIN) {
                panes::view_focused(pane);
            }
            None
        })
    });
}

/// Pull the editor's horizontal scroll offset back inside the real
/// content extent, defeating the wheel/trackpad over-scroll into empty
/// space.
///
/// Scintilla's `Editor::HorizontalScrollTo` clamps only the lower bound
/// (`xPos < 0`), so a horizontal wheel / trackpad gesture (or
/// `Shift`+wheel) drives `xOffset` arbitrarily far right — `scrollWidth`
/// bounds the scrollbar *thumb* but not this path. We re-derive the
/// legitimate maximum, `max(0, scrollWidth - pageWidth)`, and snap
/// `xOffset` back to it.
///
/// The interplay with the `scrollWidth` machinery (see `crate::run` and
/// the `SCN_MODIFIED` reset) is exact:
///
/// - Every line fits → tracking keeps `scrollWidth` at the seeded 1 px,
///   so `max_x` is 0 and the wheel does nothing (the reported symptom).
/// - A line genuinely overflows → the scrollbar becomes visible →
///   tracking grows `scrollWidth` to that line's width → `max_x` opens
///   up exactly far enough to bring the line's end to the right edge.
///
/// Runs on every `SCN_UPDATEUI`, but does real work only while
/// `xOffset > 0`; once snapped to a fitting view it early-returns on the
/// `xOffset <= 0` guard, so the steady-state cost is one direct call.
///
/// For any Scintilla widget the host made: `editor` is its direct-call
/// handle and `widget` the widget, whose allocation is the page. Also what a Scintilla widget made for a plugin
/// gets on each of its `SCN_UPDATEUI` (`crate::plugin`), since the wheel
/// path is Scintilla's own and runs past its content in any view.
///
/// Stateless, so one view's clamp cannot disturb another's. With
/// `scrollWidth` tracking off — a plugin's view, unless the plugin turns it
/// on — `scrollWidth` is a fixed width rather than the content's, and the
/// clamp then holds the wheel to the range the scrollbar itself offers.
pub(crate) fn clamp_horizontal_overscroll_of(editor: EditorHandle, widget: &gtk::Widget) {
    use codepp_scintilla_sys::{
        sptr_t, uptr_t, SCI_GETMARGINWIDTHN, SCI_GETSCROLLWIDTH, SCI_GETWRAPMODE, SCI_GETXOFFSET,
        SCI_SETXOFFSET,
    };
    // Word wrap pins xOffset at 0 (HorizontalScrollTo early-returns while
    // wrapping), so there is nothing to clamp.
    if editor.send(SCI_GETWRAPMODE, 0, 0) != 0 {
        return;
    }
    let xoffset = editor.send(SCI_GETXOFFSET, 0, 0);
    if xoffset <= 0 {
        return;
    }
    let scroll_width = editor.send(SCI_GETSCROLLWIDTH, 0, 0);
    // Visible text-area width = widget allocation minus every left margin
    // (line numbers, symbols, fold) and a small slop for the vertical
    // scrollbar. Scintilla supports at most 5 margins by default.
    let margins: sptr_t = (0..5)
        .map(|m| editor.send(SCI_GETMARGINWIDTHN, m as uptr_t, 0))
        .sum();
    let page_width = (widget.allocated_width() as sptr_t - margins - 16).max(1);
    let max_x = (scroll_width - page_width).max(0);
    if xoffset > max_x {
        editor.send(SCI_SETXOFFSET, max_x as uptr_t, 0);
    }
}

/// `pixbuf` as an image whose logical size is its pixel size over
/// `scale`: the way to size an image in GTK 3, where one made from a
/// pixbuf ignores `set_pixel_size` and shows one pixel per logical pixel.
/// `None` if cairo cannot make the surface, which costs only the icon.
pub(crate) fn image_at_scale(pixbuf: &gtk::gdk_pixbuf::Pixbuf, scale: i32) -> Option<gtk::Image> {
    let surface = pixbuf.create_surface(scale.max(1), None::<&gtk::gdk::Window>)?;
    Some(gtk::Image::from_surface(Some(&surface)))
}

/// Create the Document Map's miniature Scintilla widget, adopt it into
/// gtk-rs, capture its direct-call handle, and apply the once-only
/// read-only-miniature view settings. Returns the widget (a `GObject`
/// reference the caller must keep alive for the process) and the handle.
///
/// Split out of `run` for length. This is the second of the backend's two
/// permanent Scintilla views (see the `single_view_source_invariant`
/// guard); it is created here and never destroyed or reassigned.
fn build_docmap_miniature() -> Result<(gtk::Widget, EditorHandle), GtkUiError> {
    // SAFETY: `gtk::init` has already succeeded by the time `run` calls
    // this — `scintilla_new`'s only precondition.
    let ptr = unsafe { scintilla_new() };
    if ptr.is_null() {
        return Err(GtkUiError::ScintillaCreate);
    }
    // SAFETY: a non-null widget `scintilla_new` just returned, unreffed by
    // nothing — `from_glib_none` sinks its floating reference.
    let widget = unsafe { gtk::Widget::from_glib_none(ptr.cast::<gtk::ffi::GtkWidget>()) };
    // SAFETY: `ptr` is that same live widget; the returned handle stays
    // valid as long as the widget the caller holds is not destroyed.
    let handle =
        unsafe { EditorHandle::from_gtk_widget(ptr) }.ok_or(GtkUiError::DirectCallCapture)?;
    docmap::configure_miniature(handle);
    Ok((widget, handle))
}

/// Seed the horizontal-scroll width + tracking at startup so the scrollbar
/// only appears once content overflows. Split out of `run` so the two
/// direct-call sends read as one intent. See the call site for the full
/// rationale; `SCI_SETSCROLLWIDTH(1)` is re-issued per doc swap in
/// [`rebind_active_view`].
pub(crate) fn seed_horizontal_scroll(editor: &codepp_editor::EditorHandle) {
    editor.send(codepp_scintilla_sys::SCI_SETSCROLLWIDTH, 1, 0);
    editor.send(codepp_scintilla_sys::SCI_SETSCROLLWIDTHTRACKING, 1, 0);
}

/// Wire the two signals of `pane`'s tab strip to `Shell`.
///
/// Split out of `run` for length, but they belong together anyway:
/// both are guarded by `tabs::is_suppressed`, and the reason is the
/// same for both — see the `tabs` module docs for the GTK 3.24
/// measurements behind that guard.
fn connect_tab_strip_signals(tab_strip: &tabs::TabStrip, pane: Pane) {
    // Both handlers bail on `is_suppressed`, because `TabStrip::sync`
    // provokes both of these signals itself while rewriting the
    // notebook — see the `tabs` module docs for the measurements.
    tab_strip.notebook.connect_switch_page(move |_, _, num| {
        crate::at_callback_boundary("lib:notebook:switch_page", (), || {
            if tabs::is_suppressed() {
                return;
            }
            // The page's place in this strip, as an index of the one list
            // the shell keeps for both.
            let idx = with_state(|st| st.tab_at(pane, num as usize)).flatten();
            let Some(idx) = idx else {
                // The control and the model disagree. Defensive only —
                // `sync` keeps them in lockstep — but silently doing
                // nothing beats binding the view to a tab that is not
                // there.
                tracing::warn!(num, "switch-page for a page Shell does not have");
                return;
            };
            // A switch like any other, announced by the shell's rule —
            // but delivered once GTK has finished switching the page,
            // not from inside this emission. See `deliver_after_signal`.
            if switch_to(Some(pane), idx) {
                deliver_after_signal();
            }
        });
    });

    let strip_for_reorder = tab_strip.clone();
    tab_strip
        .notebook
        .connect_page_reordered(move |_, child, num| {
            crate::at_callback_boundary("lib:notebook:page_reordered", (), || {
                if tabs::is_suppressed() {
                    return;
                }
                let Some(from) = strip_for_reorder.index_before_reorder(child) else {
                    tracing::warn!("page-reordered for a page the strip does not know");
                    return;
                };
                // `move_in_strip` enforces the pinned-prefix invariant and returns
                // false for a drag that would break it. Either way the strip
                // is resynced below: on success it reflects the new order, and
                // on rejection the relabel-by-index puts the visible order
                // back where the model says it should be.
                let moved =
                    with_state(|st| st.shell.move_in_strip(pane, from, num as usize)) == Some(true);
                refresh_tab_chrome();
                // The reorder's `NPPN_DOCORDERCHANGED`, delivered once GTK's
                // own drag handling is done — see `deliver_after_signal`.
                if moved {
                    deliver_after_signal();
                }
            });
        });
}

thread_local! {
    /// Set while a delivery [`deliver_after_signal`] scheduled is waiting.
    static DELIVERY_AFTER_SIGNAL_QUEUED: Cell<bool> = const { Cell::new(false) };
}

/// Deliver what a handler queued once GTK has finished the signal the
/// handler runs in: from a high-priority idle, not inline.
///
/// For handlers of the tab strip's `GtkNotebook`, where plugin code must
/// not run. A `switch-page` handler runs before the notebook's `RUN_LAST`
/// class handler, which then switches to the page it was emitted for, so
/// a plugin that switched tabs from its `NPPN_BUFFERACTIVATED` handler
/// would have the strip put back on the tab the user clicked while the
/// model moved on. And GTK 3.24's `gtk_notebook_button_press` goes on
/// using the page after the emission returns, so a plugin that closed it
/// would leave GTK reading freed memory. `page-reordered` comes from the
/// same notebook's drag handling.
///
/// `Priority::HIGH` runs ahead of pending input and of GTK's redraw, so a
/// plugin hears of the change before the user can act again — as on
/// Win32, where it hears from inside the command. Coalesced: one delivery
/// covers whatever the switches before it queued.
///
/// It delivers and does nothing else ([`deliver_queued`]), not a full
/// [`drain_shell`]: the handler has rebound the view and refreshed the
/// chrome already, and a drain would refresh it all again. That doubled
/// what a click on the strip costs, and the cost grows with the number of
/// tabs: the security audit measured 85 ms of CPU per switch with 150 tabs
/// open against 51 ms before, and this way it is back to 48.
pub(crate) fn deliver_after_signal() {
    if DELIVERY_AFTER_SIGNAL_QUEUED.with(|queued| queued.replace(true)) {
        return;
    }
    glib::idle_add_local_full(glib::Priority::HIGH, || {
        crate::at_callback_boundary("lib:deliver_after_signal", glib::ControlFlow::Break, || {
            // Cleared first, so a switch made while plugins are being
            // told schedules a delivery of its own, and a panic below
            // cannot leave the flag up for the rest of the session.
            DELIVERY_AFTER_SIGNAL_QUEUED.with(|queued| queued.set(false));
            deliver_queued();
            glib::ControlFlow::Break
        })
    });
}

/// Deliver the notifications the shell has queued, and nothing else: no
/// worker results applied, no chrome refreshed. The part of
/// [`drain_shell`] a tab-strip signal needs ([`deliver_after_signal`]).
///
/// It holds off where `drain_shell` does. While a nested loop holds the
/// [`DrainFreeze`] the notifications stay queued, and the freeze's holder
/// drains when it lets go. Once the quit has begun nothing more is
/// delivered at all.
pub(crate) fn deliver_queued() {
    if DrainFreeze::active() {
        return;
    }
    if QUITTING.with(Cell::get) {
        return;
    }
    plugin::deliver_notifications();
}

/// Attach the DESIGN.md §8 probes to the Scintilla widget.
///
/// All three are no-ops unless `--perf` was passed.
///
/// The interval is opened by a key press and closed by Scintilla's own
/// `SCN_PAINTED`, with `SCN_MODIFIED` in between deciding whether the
/// press counted at all. That middle step is what makes the
/// measurement honest: plenty of keys repaint nothing — Escape,
/// arrows, a Backspace at position 0 — and a press committed without
/// it would wait until some unrelated later paint closed it with a
/// fabricated latency. It is also what lets Tab, Enter and Backspace
/// be measured, which an earlier character-class filter had to exclude
/// wholesale because it could not tell an editing key from an inert
/// one.
///
/// Ctrl chords are skipped: paste, undo, redo and cut all modify the
/// document, but §8 budgets a *typed character*, and a paste's redraw
/// cost is a different quantity that would dominate the tail. `Alt`
/// held alongside `Ctrl` is `AltGr` on many layouts — the way `@`,
/// `{`, `}` and `~` are typed — so those must not be skipped.
///
/// `Propagation::Proceed` on the key handler: it observes, it must
/// never swallow an event.
///
/// Returns the clock, shared with the handlers, for `run` to report from.
fn connect_perf_probes(sci_widget: &gtk::Widget, perf: Perf) -> Rc<Perf> {
    let perf = Rc::new(perf);
    let perf_key = Rc::clone(&perf);
    sci_widget.connect_key_press_event(move |_, ev| {
        crate::at_callback_boundary(
            "lib:sci_widget:key_press_event",
            glib::Propagation::Proceed,
            || {
                let state = ev.state();
                // Ctrl held without Alt is an editing chord. With Alt it is
                // `AltGr` on many layouts, which types real characters.
                let is_chord = state.contains(gtk::gdk::ModifierType::CONTROL_MASK)
                    && !state.contains(gtk::gdk::ModifierType::MOD1_MASK);
                if !is_chord {
                    perf_key.key_pressed();
                }
                glib::Propagation::Proceed
            },
        )
    });

    // Scintilla reports both remaining edges through `sci-notify`.
    // Using its notifications rather than GTK's `draw` signal matters
    // for the closing edge: `connect_draw` runs *before* Scintilla's
    // own draw handler, so it closed the interval a frame's cairo work
    // early. `SCN_PAINTED` fires when painting is actually done, and
    // is the same notification `ui_win32` uses — so the two platforms
    // now measure the same span rather than approximately the same one.
    let perf_notify = Rc::clone(&perf);
    sci_widget.connect_local("sci-notify", false, move |values| {
        crate::at_callback_boundary("lib:sci_notify:perf", None, || {
            match notification_code(values) {
                // `SC_MOD_INSERTTEXT | SC_MOD_DELETETEXT` would be the
                // tighter filter, but reading `modificationType` means
                // depending on the layout of the whole `SCNotification`
                // rather than just its header. Every `SCN_MODIFIED` this
                // backend can receive is a text change today — it sets no
                // margin, annotation or fold-level state — so the code
                // alone is sufficient and the ABI surface stays minimal.
                Some(codepp_scintilla_sys::SCN_MODIFIED) => perf_notify.text_modified(),
                Some(codepp_scintilla_sys::SCN_PAINTED) => {
                    perf_notify.mark_first_draw();
                    perf_notify.painted();
                }
                _ => {}
            }
            None
        })
    });
    perf
}

/// Pull the notification code out of a `sci-notify` emission.
///
/// The signal carries `(ScintillaObject, gint, SCNotification)`, and
/// the payload is a **boxed** type — `g_value_get_pointer` fails on it
/// with a `GLib` critical, which is how the first attempt at this went.
/// `g_value_get_boxed` yields the `SCNotification*`, whose first
/// member is the header this reads.
///
/// Returns `None` rather than guessing if the emission does not have
/// the expected shape.
fn notification_code(values: &[glib::Value]) -> Option<u32> {
    let payload = values.last()?;
    // SAFETY: the value belongs to a `sci-notify` emission, whose
    // payload Scintilla declares as `SCINTILLA_TYPE_NOTIFICATION` —
    // a boxed `SCNotification*`. `g_value_get_boxed` returns that
    // pointer or null; the null case is handled below. Scintilla owns
    // the allocation and it outlives this synchronous handler.
    let header = unsafe {
        glib::gobject_ffi::g_value_get_boxed(payload.as_ptr())
            .cast::<codepp_scintilla_sys::Sci_NotifyHeader>()
    };
    if header.is_null() {
        return None;
    }
    // SAFETY: non-null, and points at a live `SCNotification` for the
    // duration of this handler.
    Some(unsafe { (*header).code })
}

/// The `position` field of an `SCN_STYLENEEDED` emission — the byte offset
/// up to which Scintilla wants container-lexer styling — or `None` for any
/// other notification. Companion to [`notification_code`], but views the
/// payload through its `Sci_NotificationText` prefix so `position` is
/// reachable (the same trick [`dropped_uri_list`] uses for `text`).
fn style_needed_position(values: &[glib::Value]) -> Option<usize> {
    let payload = values.last()?;
    // SAFETY: same as `notification_code` — the boxed payload is an
    // `SCNotification*`; its `#[repr(C)]` prefix `Sci_NotificationText`
    // exposes `nmhdr` then `position`. Read only for the duration of this
    // synchronous handler; Scintilla owns the allocation.
    let notif = unsafe {
        glib::gobject_ffi::g_value_get_boxed(payload.as_ptr())
            .cast::<codepp_scintilla_sys::Sci_NotificationText>()
    };
    if notif.is_null() {
        return None;
    }
    // SAFETY: non-null, live for this handler.
    let notif = unsafe { &*notif };
    if notif.nmhdr.code != codepp_scintilla_sys::SCN_STYLENEEDED {
        return None;
    }
    // `position` is a `Sci_Position` (isize); a negative value would be a
    // Scintilla contract violation — treat it as "nothing to style".
    usize::try_from(notif.position).ok()
}

/// True iff the emission is an `SCN_MODIFIED` carrying *only* a style /
/// marker change (no text insert or delete). The UDL container lexer fires
/// one such notification per `SCI_SETSTYLING` during a paint, so the
/// generic chrome-resync handler skips these — otherwise a single capped
/// 64 KiB paint would re-run the status-bar / dirty / docmap refresh
/// reentrantly once per token. A style change moves no caret, flips no
/// dirty bit (Scintilla does not mark the document modified for styling),
/// and scrolls nothing, so nothing there needs to react. Mirrors Win32's
/// `modtype & (SC_MOD_INSERTTEXT | SC_MOD_DELETETEXT)` gate.
fn is_style_only_modification(values: &[glib::Value]) -> bool {
    let Some(payload) = values.last() else {
        return false;
    };
    // SAFETY: same boxed-`SCNotification` contract as `notification_code`.
    let notif = unsafe {
        glib::gobject_ffi::g_value_get_boxed(payload.as_ptr())
            .cast::<codepp_scintilla_sys::Sci_NotificationText>()
    };
    if notif.is_null() {
        return false;
    }
    // SAFETY: non-null, live for this handler.
    let notif = unsafe { &*notif };
    if notif.nmhdr.code != codepp_scintilla_sys::SCN_MODIFIED {
        return false;
    }
    let text_change =
        codepp_scintilla_sys::SC_MOD_INSERTTEXT | codepp_scintilla_sys::SC_MOD_DELETETEXT;
    notif.modification_type & text_change == 0
}

/// True iff the emission is an `SCN_MODIFIED` carrying a text insert or
/// delete (the inverse selector to [`is_style_only_modification`], but
/// still requiring `SCN_MODIFIED` — a non-modification notification is
/// neither). Used to re-seed the horizontal scroll width so it tracks the
/// current content rather than a stale high-water mark. Mirrors Win32's
/// `modtype & (SC_MOD_INSERTTEXT | SC_MOD_DELETETEXT)` gate.
fn is_text_modification(values: &[glib::Value]) -> bool {
    let Some(payload) = values.last() else {
        return false;
    };
    // SAFETY: same boxed-`SCNotification` contract as `is_style_only_modification`.
    let notif = unsafe {
        glib::gobject_ffi::g_value_get_boxed(payload.as_ptr())
            .cast::<codepp_scintilla_sys::Sci_NotificationText>()
    };
    if notif.is_null() {
        return false;
    }
    // SAFETY: non-null, live for this handler.
    let notif = unsafe { &*notif };
    if notif.nmhdr.code != codepp_scintilla_sys::SCN_MODIFIED {
        return false;
    }
    let text_change =
        codepp_scintilla_sys::SC_MOD_INSERTTEXT | codepp_scintilla_sys::SC_MOD_DELETETEXT;
    notif.modification_type & text_change != 0
}

/// Read the dropped `text/uri-list` out of an `SCN_URIDROPPED` emission;
/// `None` for any other notification. Companion to [`notification_code`],
/// but views the payload through its `Sci_NotificationText` prefix so the
/// `text` pointer is reachable.
fn dropped_uri_list(values: &[glib::Value]) -> Option<String> {
    let payload = values.last()?;
    // SAFETY: same contract as `notification_code` — the payload is the
    // boxed `SCNotification*`. `Sci_NotificationText` is a `#[repr(C)]`
    // prefix of that struct, so reading it over the real (longer)
    // allocation is a sound prefix read. Scintilla owns the allocation and
    // it outlives this synchronous handler.
    let notif = unsafe {
        glib::gobject_ffi::g_value_get_boxed(payload.as_ptr())
            .cast::<codepp_scintilla_sys::Sci_NotificationText>()
    };
    if notif.is_null() {
        return None;
    }
    // SAFETY: non-null; the prefix fields are valid for this handler.
    let notif = unsafe { &*notif };
    if notif.nmhdr.code != codepp_scintilla_sys::SCN_URIDROPPED || notif.text.is_null() {
        return None;
    }
    // SAFETY: for `SCN_URIDROPPED`, `text` is a NUL-terminated C string
    // Scintilla keeps alive for the duration of this notification.
    let cstr = unsafe { std::ffi::CStr::from_ptr(notif.text.cast::<std::os::raw::c_char>()) };
    Some(cstr.to_string_lossy().into_owned())
}

/// Wire drag-and-drop file open across the whole window.
///
/// Two disjoint drop regions, together covering everything Win32's
/// frame-wide `DragAcceptFiles` does:
///
/// * **The editor.** Scintilla's GTK backend already registers itself as a
///   `text/uri-list` drop target and reports a drop through
///   `SCN_URIDROPPED` (rather than inserting the URIs as text), so a file
///   dropped on the editing surface opens instead of pasting its path.
/// * **The chrome.** A toplevel `text/uri-list` target catches drops onto
///   the menu bar, tab strip and status bar — the areas outside the
///   editor's own drop window.
///
/// Both funnel into the shared [`menu::open_paths`]; the two regions never
/// overlap, so a drop is handled exactly once.
fn connect_file_drop(sci_widget: &gtk::Widget) {
    sci_widget.connect_local("sci-notify", false, |values| {
        crate::at_callback_boundary("lib:sci_notify:drop", None, || {
            if let Some(list) = dropped_uri_list(values) {
                let paths = parse_uri_list(&list);
                tracing::debug!(?paths, "SCN_URIDROPPED on the editor");
                if !paths.is_empty() {
                    menu::open_paths(paths);
                }
            }
            None
        })
    });
}

/// The chrome's half of [`connect_file_drop`].
fn connect_window_drop(window: &gtk::Window) {
    let uri_targets = [gtk::TargetEntry::new(
        "text/uri-list",
        gtk::TargetFlags::empty(),
        0,
    )];
    // `DestDefaults::ALL` includes `GTK_DEST_DEFAULT_DROP`, so GTK calls
    // `gtk_drag_finish` for us — that is why the handler never touches the
    // `DragContext` or timestamp and issues no explicit finish.
    window.drag_dest_set(
        gtk::DestDefaults::ALL,
        &uri_targets,
        gtk::gdk::DragAction::COPY,
    );
    window.connect_drag_data_received(|_, _, _, _, data, _, _| {
        crate::at_callback_boundary("lib:window:drag_data_received", (), || {
            let paths: Vec<PathBuf> = data
                .uris()
                .iter()
                .filter_map(|uri| uri_to_local_path(uri))
                .collect();
            tracing::debug!(?paths, "text/uri-list dropped on the window chrome");
            if !paths.is_empty() {
                menu::open_paths(paths);
            }
        });
    });
}

/// Convert one `text/uri-list` entry to a **local** file path, or `None`
/// if it is not a local `file://` URI.
///
/// `filename_from_uri` rejects non-`file:` schemes and does the
/// percent-decoding; the host must be the local machine — `None`, or an
/// explicit `localhost` (RFC 8089, which some drag sources emit) — so a
/// remote-looking `file://otherhost/…` can never be turned into a local
/// path. The single filter behind both drop regions, so they cannot drift.
fn uri_to_local_path(uri: &str) -> Option<PathBuf> {
    let (path, host) = glib::filename_from_uri(uri).ok()?;
    match host.as_deref() {
        None | Some("localhost") => Some(path),
        Some(_) => None,
    }
}

/// Parse a `text/uri-list` payload into local file paths: skip blank lines
/// and `#` comments (RFC 2483), tolerate CRLF or LF, and keep only the
/// local `file://` URIs (via [`uri_to_local_path`]).
fn parse_uri_list(list: &str) -> Vec<PathBuf> {
    list.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(uri_to_local_path)
        .collect()
}

#[cfg(test)]
mod uri_list_tests {
    use super::parse_uri_list;
    use std::path::PathBuf;

    #[test]
    fn parses_file_uris_skipping_comments_and_blanks() {
        // RFC 2483 uri-list: CRLF-separated, `#` comments, and
        // percent-encoding (`%20` → space) that must be decoded.
        let list = "# a comment\r\nfile:///tmp/a.txt\r\n\r\nfile:///home/u/b%20c.txt\r\n";
        assert_eq!(
            parse_uri_list(list),
            vec![
                PathBuf::from("/tmp/a.txt"),
                PathBuf::from("/home/u/b c.txt"),
            ]
        );
    }

    #[test]
    fn rejects_non_file_schemes_and_remote_hosts() {
        // Only the local `file://` URI survives: a web URL has the wrong
        // scheme, and `file://otherhost/…` names a non-local host.
        let list = "https://example.com/x\r\nfile://otherhost/tmp/x\r\nfile:///tmp/ok.txt";
        assert_eq!(parse_uri_list(list), vec![PathBuf::from("/tmp/ok.txt")]);
    }

    #[test]
    fn accepts_explicit_localhost_host() {
        // RFC 8089 lets a local file URI name `localhost` explicitly;
        // treat it as local rather than dropping a legitimate file.
        assert_eq!(
            parse_uri_list("file://localhost/tmp/ok.txt"),
            vec![PathBuf::from("/tmp/ok.txt")]
        );
    }
}

/// Sets a thread-local re-entrancy flag for the lifetime of the guard
/// and clears it on drop.
///
/// Every "set true, do a few GTK calls, set false" flag in this crate
/// (`PRESENTING`, `menu::REFRESHING_MARKS`, the two `SYNCING`s, …) goes
/// through this rather than a bare pair of `set` calls, for the reason
/// `tabs::SuppressGuard` and [`DrainFreeze`] already give: an early
/// return or a panic inside the block must not leave the flag stuck.
/// Before [`at_callback_boundary`] a panic there aborted the process;
/// now it is caught and execution continues, so a hand-cleared flag
/// would stay `true` for the rest of the session and silently disable
/// whatever it guards — dialogs, menu marks, the panel toggles.
///
/// Not re-entrant: a nested guard on the same flag would clear it on the
/// inner exit. Every flag using this is checked-and-returned-early by
/// its handlers before the guard is taken, so nesting cannot occur.
pub(crate) struct FlagGuard(&'static std::thread::LocalKey<Cell<bool>>);

impl FlagGuard {
    /// Set `flag` and return the guard that clears it.
    pub(crate) fn set(flag: &'static std::thread::LocalKey<Cell<bool>>) -> Self {
        flag.with(|f| f.set(true));
        Self(flag)
    }
}

impl Drop for FlagGuard {
    fn drop(&mut self) {
        self.0.with(|f| f.set(false));
    }
}

/// Run `f` at a boundary that GTK (or `GLib`) calls into.
///
/// **Why every signal handler, timer and main-context hop needs this.**
/// gtk-rs delivers a signal to a Rust closure through an `extern "C"`
/// trampoline, and a timer or `MainContext::invoke` closure is reached
/// the same way from `GLib`'s C main loop. A Rust panic unwinding out of
/// such a closure therefore hits a frame that cannot unwind. On the
/// pinned toolchain that is a defined abort (`panic in a function that
/// cannot unwind`), not undefined behaviour — and the release profile is
/// `panic = "abort"` regardless (DESIGN.md §9.1) — so what this buys is
/// *swallow-and-continue* over *abort-with-message* in dev and test
/// builds, which is exactly where a developer is most likely to trip a
/// panic and least likely to want the whole editor gone as the
/// diagnostic. The two closures that run plugin code before reaching
/// `plugin_dispatch`'s own boundary (the Plugins-menu `activate` and the
/// plugin accel-group closure) are the sharpest case: a malformed
/// `shortcuts.xml` edge or a plugin returning malformed `FuncItem`s
/// during a load would otherwise take the process down.
///
/// The rest of the workspace already treats this as non-negotiable —
/// `ui_win32`'s window and dialog procs, `ui_cocoa`'s AppKit overrides
/// (its `at_callback_boundary` is the model for this one) and
/// `plugin-host`'s dispatcher all wrap their native-invoked boundaries
/// the same way; DESIGN.md §6.5 states the convention for the plugin
/// case. `ui_gtk` had not, crate-wide, until Phase 5 closed the §7.4
/// entry. It is applied at **every** GTK-invoked entry point rather than
/// only the plugin pair, so the two non-Windows backends express the rule
/// identically; the `callback_boundary_source_invariant` source scan
/// pins that every `connect_*`, `timeout_add_*`, `idle_add_*` and
/// `invoke` closure in this crate begins with this call.
///
/// A caught panic is logged and swallowed, and the caller gets
/// `fallback` — `Propagation::Proceed` for an event handler so the key
/// or click still reaches the widget, except a window's close handler,
/// whose fallback is `Stop` so a panic cannot let GTK destroy a window
/// the state still holds; `ControlFlow::Continue` for the auto-save
/// timer so one bad save does not silence it for the session.
/// It is not a licence to panic: nothing here is expected to, and the
/// log line is deliberately at `error` so one that does is not mistaken
/// for normal operation.
pub(crate) fn at_callback_boundary<R>(
    entry: &'static str,
    fallback: R,
    f: impl FnOnce() -> R,
) -> R {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|_| {
        tracing::error!(entry, "panic caught at a GTK callback boundary");
        fallback
    })
}

/// Call [`drain_shell`] once the document's notification it ran into may
/// be over. From a timeout: an idle would be handed straight back to the
/// loop that runs inside it.
fn drain_later() {
    thread_local! {
        static SCHEDULED: Cell<bool> = const { Cell::new(false) };
    }
    if SCHEDULED.with(|scheduled| scheduled.replace(true)) {
        return;
    }
    glib::timeout_add_local(std::time::Duration::from_millis(50), || {
        crate::at_callback_boundary("lib:drain_later", glib::ControlFlow::Break, || {
            SCHEDULED.with(|scheduled| scheduled.set(false));
            drain_shell();
            glib::ControlFlow::Break
        })
    });
}

/// Whether [`drain_shell`] would do nothing now.
pub(crate) fn drains_are_held() -> bool {
    DrainFreeze::active() || document_is_notifying() || QUITTING.with(Cell::get)
}

/// Drain everything `Shell` has queued and present any dialogs it
/// returned. Runs on the main thread, from the wake handler.
pub(crate) fn drain_shell() {
    // Frozen for the duration of a tab close (see `close_active_tab`).
    // The close-confirm modal spins a nested main loop that still
    // dispatches the §5.4 wake, and a drain from inside it can remove a
    // tab and shift `active_tab` — `apply_load_result`'s failed-fresh-open
    // branch and `apply_file_change` both do — moving the buffer out from
    // under the user's Save / Don't Save / Cancel decision. It could also
    // stack a second modal via `pump_dialogs`. `close_active_tab` clears
    // the freeze and flushes once, so nothing a worker finished meanwhile
    // is lost; it just lands after the close rather than during it.
    if DrainFreeze::active() {
        return;
    }
    // And put off while a plugin runs a main loop of its own inside a
    // notification of Scintilla's document: a load that lands can take
    // that document off the view (`document_is_notifying`).
    if document_is_notifying() {
        drain_later();
        return;
    }
    // And stopped for good once the quit has begun. A plugin's shutdown
    // handler may run a nested main loop, and a worker's wake or a
    // Language-menu pick landing there must not start a drain: it would
    // deliver queued notifications after `NPPN_SHUTDOWN`, and could put up
    // a dialog on a window that is going. A delivery already under way
    // when the quit begins finishes its batch; this is an entry check, as
    // Cocoa's is. See [`quit`].
    if QUITTING.with(Cell::get) {
        return;
    }
    let dialogs = with_state(|st| {
        let (shell, mut ui) = st.split();
        let pending = shell.drain(&mut ui);
        ui.refresh_dynamic_status();
        pending
    });
    // Dialogs are queued rather than presented inline, for two reasons.
    // First, `with_state` has already returned by here: a modal dialog
    // spins its own main loop, and presenting one while the borrow was
    // still live would make every wake behind it a silent no-op.
    // Second, that nested loop still dispatches idle sources, so a
    // worker's wake *during* a dialog re-enters `drain_shell` — without
    // a queue that would open a second dialog on top of the first, and
    // a burst of external changes across many open tabs (a `git
    // checkout`, say) would stack them arbitrarily deep.
    DIALOG_QUEUE.with(|q| q.borrow_mut().extend(dialogs.unwrap_or_default()));
    pump_dialogs();
    refresh_tab_chrome();
    // A drain can change the active document — an async file load
    // completing, a session/recent-files restore landing, or a file-watcher
    // reload all bind a new (or freshly-populated) document to the main view
    // via `Shell::drain`, but none of them route through `rebind_active_view`
    // the way a tab switch does. Repoint the Document Map's miniature so it
    // follows the loaded buffer instead of showing the previous one until
    // the next tab switch. Idempotent and a no-op when the map is hidden or
    // the active document is unchanged, so calling it on every wake is cheap.
    // (On the tab-close path this also runs a second time — `rebind_active_view`
    // already synced it inside the freeze, and the unfrozen flush lands here —
    // but the repeat is a harmless no-op, not a bug to "optimize" away.)
    docmap::sync_to_active_tab();
    // Find-in-Files results arrive on the same wake as everything else;
    // render them into the dock after the main drain (its own `with_state`
    // so the borrow isn't held across the `TreeView` update). Staged during
    // `Shell::drain`, taken via `take_fif_events`.
    fif::drain_into_dock();
    // Deliver any `NPPN_*` notifications shell operations queued (file
    // opened/saved/closed, buffer activated) to the loaded plugins — after
    // the borrow above is dropped, so a plugin's `beNotified` can call back.
    plugin::deliver_notifications();
}

/// Two properties of [`drain_shell`] that no runtime test here can see,
/// pinned in the source as Cocoa pins its own drain. Every queued
/// notification reaches the plugins through it. If it delivered from
/// inside the `with_state` closure, each `NPPM_*` a plugin sends back
/// would be declined. Without the quit check, a nested main loop in a
/// plugin's shutdown handler could start a drain that delivers more after
/// `NPPN_SHUTDOWN`.
#[cfg(test)]
mod drain_guard {
    use crate::source_scan::{
        block_after, code_only, fn_body, occurs_at_depth_one, strip_test_modules,
    };

    #[test]
    fn the_drain_delivers_outside_its_borrow_and_stops_at_the_quit() {
        let lib = strip_test_modules(&code_only(include_str!("lib.rs")));
        let body = fn_body(&lib, "drain_shell");
        assert!(
            occurs_at_depth_one(&body, "plugin::deliver_notifications();"),
            "`drain_shell` no longer delivers plugin notifications as a statement of its \
             own; inside the `with_state` closure every `NPPM_*` callback would be declined"
        );
        assert_eq!(
            body.matches("deliver_notifications").count(),
            1,
            "`drain_shell` must deliver once, as a statement of its own"
        );
        let gate = "if QUITTING.with(Cell::get) {";
        assert!(
            occurs_at_depth_one(&body, gate),
            "the quit check must be a statement of the drain itself, spelled `{gate}`"
        );
        assert!(
            occurs_at_depth_one(&block_after(&body, gate), "return;"),
            "`drain_shell` no longer stops once the quit has begun"
        );
        let freeze = "if DrainFreeze::active() {";
        assert!(
            occurs_at_depth_one(&body, freeze)
                && occurs_at_depth_one(&block_after(&body, freeze), "return;"),
            "`drain_shell` must return while a nested loop holds the freeze, from a \
             statement of its own spelled `{freeze}`"
        );
        let borrow = body.find("with_state(").expect("the drain takes the state");
        let deliver = body
            .find("plugin::deliver_notifications();")
            .expect("checked above");
        for check in [freeze, gate] {
            let at = body.find(check).expect("checked above");
            assert!(
                at < borrow && at < deliver,
                "`{check}` must come before the drain takes or delivers anything"
            );
        }
    }
}

/// What a user's gesture queues for the plugins is delivered before the
/// gesture returns — Win32's behaviour, where every command ends by
/// delivering — and what a tab-strip signal queues once GTK has finished
/// the signal. A headless test has no plugin to hear any of it and no
/// notebook emitting, so the shape is pinned in the source. Measured on
/// the build before this: a File → New was heard ten seconds later,
/// naming a buffer no longer in front, and a click on the strip never.
#[cfg(test)]
mod gesture_delivery_guard {
    use crate::source_scan::{
        block_after, code_only, depth_one_position, fn_body, occurs_at_depth_one,
        strip_test_modules,
    };

    fn source(text: &str) -> String {
        strip_test_modules(&code_only(text))
    }

    /// Where `needle` sits as a statement of `body` itself, or a panic
    /// saying `what` went missing.
    fn statement_at(body: &str, needle: &str, what: &str) -> usize {
        depth_one_position(body, needle).unwrap_or_else(|| panic!("{what}"))
    }

    /// The plugins are told that a file is to be deleted once that is
    /// confirmed, and can move the front, so it is looked at again after
    /// them and before the file goes; and each way out from there tells
    /// them how it went.
    #[test]
    fn a_file_deletion_is_announced_then_looked_at_again() {
        let body: String = fn_body(&source(include_str!("menu.rs")), "on_move_to_recycle_bin")
            .split_whitespace()
            .collect();
        let at = |needle: &str| {
            body.find(needle)
                .unwrap_or_else(|| panic!("`{needle}` is gone"))
        };
        let gate =
            at("if!with_state(|st|st.shell.front_is_still(id,&path)).unwrap_or(false){return;}");
        let told = at("crate::plugin::deliver_sync(&announced);");
        let again = at(
            "if!with_state(|st|st.shell.front_is_still(id,&path)).unwrap_or(false){tracing::warn!",
        );
        let gone = at(".trash(gio::Cancellable::NONE)");
        assert!(gate < told && told < again && again < gone);
        assert_eq!(
            body[told..]
                .matches("deletion_done(id,false);return;")
                .count(),
            2
        );
        assert_eq!(body[told..].matches("return;").count(), 2);
        assert!(body.ends_with("deletion_done(id,true);}"));
    }

    #[test]
    fn a_switch_captures_the_outgoing_tab_then_goes_through_the_shells_rule() {
        let lib = source(include_str!("lib.rs"));
        let body = fn_body(&lib, "switch_to");
        let capture = body
            .find("capture_active_dirty();")
            .expect("`switch_to` no longer captures the outgoing tab's dirty state");
        let switch = body
            .find("switch_to_tab_in(pane, idx)")
            .expect("`switch_to` no longer switches through the shell's rule");
        assert!(
            capture < switch,
            "the capture must come first: after the switch it attributes the outgoing \
             buffer's modify bit to the incoming tab"
        );
        assert!(body.contains("None => st.shell.switch_to_tab(idx),"));
        for (name, switch) in [
            ("select_tab_by_id", "switch_to(None, idx)"),
            ("select_tab_in", "switch_to(Some(pane), idx)"),
            ("close_tab_in", "switch_to(Some(pane), idx)"),
            ("connect_tab_strip_signals", "switch_to(Some(pane), idx)"),
        ] {
            let body = fn_body(&lib, name);
            assert!(
                body.contains(switch),
                "`{name}` no longer switches through `switch_to`"
            );
            assert!(
                !body.contains("active_tab = Some"),
                "`{name}` moves `active_tab` itself, which announces nothing"
            );
        }
        // Close Multiple closes each tab the way a click on its ✕ does.
        // A close of the active tab after a bare `active_tab` write would
        // compile and announce nothing; a loop that ignored the answer
        // would close on past a Cancel.
        let many = fn_body(&lib, "close_multiple_documents");
        assert!(
            occurs_at_depth_one(
                &block_after(&many, "if !close_tab_in(close_in, target_id) {"),
                "break;"
            ),
            "Close Multiple no longer closes through `close_tab_in`, or no longer \
             stops when a close does not happen"
        );
        assert!(
            !many.contains("close_active_tab"),
            "Close Multiple closes the active tab directly, past the switch"
        );
        // The tab strip's ✕ and middle click, likewise.
        let strip = source(include_str!("tabs.rs"));
        assert_eq!(
            strip.matches("crate::close_tab_in(pane, id);").count(),
            2,
            "the tab's ✕ and its middle click must each close through `close_tab_in`"
        );
        assert!(
            !strip.contains("close_active_tab"),
            "the tab strip closes the active tab directly, past the switch"
        );
    }

    #[test]
    fn the_tab_strip_signals_deliver_after_the_emission() {
        let lib = source(include_str!("lib.rs"));
        let signals = fn_body(&lib, "connect_tab_strip_signals");
        assert_eq!(
            signals.matches("deliver_after_signal();").count(),
            2,
            "`switch-page` and `page-reordered` must each deliver after the emission"
        );
        for inline in ["drain_shell", "deliver_notifications", "deliver_queued"] {
            assert!(
                !signals.contains(inline),
                "a tab-strip handler calls `{inline}` inside GtkNotebook's emission, where \
                 a plugin's switch is undone by the class handler and a close leaves GTK \
                 using a freed page"
            );
        }
        let idle = fn_body(&lib, "deliver_after_signal");
        // One idle at a time: a request made while one is queued is
        // already covered by it. Without the early return, each switch in
        // a burst would queue a high-priority idle of its own.
        let check = "if DELIVERY_AFTER_SIGNAL_QUEUED.with(|queued| queued.replace(true)) {";
        let coalesced = statement_at(
            &idle,
            check,
            "the idle no longer coalesces a request made while one is queued",
        );
        assert!(
            occurs_at_depth_one(&block_after(&idle, check), "return;"),
            "a request made while an idle is queued must not queue another"
        );
        let added = statement_at(
            &idle,
            "glib::idle_add_local_full(glib::Priority::HIGH,",
            "the delivery must run from a high-priority idle, ahead of input and redraw",
        );
        assert!(coalesced < added, "the coalescing check must come first");
        assert!(
            idle.contains("glib::ControlFlow::Break, ||"),
            "the boundary's fallback must be `Break`: `Continue` would spin at high \
             priority for good after a panic"
        );
        let cleared = idle
            .find("queued.set(false)")
            .expect("the idle no longer clears its flag");
        let delivered = idle
            .find("deliver_queued();")
            .expect("the idle no longer delivers");
        assert!(
            cleared < delivered,
            "the flag must come down before the delivery, so a panic cannot leave it up"
        );
        // Deliver, not drain: the handler has refreshed the chrome already,
        // and a drain would refresh it again on every click, at a cost that
        // grows with the number of tabs.
        assert!(
            !idle.contains("drain_shell"),
            "the tab-strip idle drains, refreshing the chrome a second time per click"
        );
        // Nor anything else: whatever the idle does runs on every click,
        // so its body is pinned whole, and so is `deliver_queued`'s.
        let squash = |s: &str| s.split_whitespace().collect::<String>();
        assert_eq!(
            squash(&block_after(&idle, "glib::ControlFlow::Break, || {")),
            "{DELIVERY_AFTER_SIGNAL_QUEUED.with(|queued|queued.set(false));\
             deliver_queued();glib::ControlFlow::Break}",
            "the tab-strip idle does more than clear its flag and deliver, on every \
             click on the strip"
        );
        // And it holds off where `drain_shell` does: under a freeze, whose
        // holder drains when it lets go, and once the quit has begun.
        let deliver = fn_body(&lib, "deliver_queued");
        let handed_on = statement_at(
            &deliver,
            "plugin::deliver_notifications();",
            "`deliver_queued` no longer delivers",
        );
        for gate in [
            "if DrainFreeze::active() {",
            "if QUITTING.with(Cell::get) {",
        ] {
            let at = statement_at(
                &deliver,
                gate,
                &format!("`deliver_queued` no longer checks `{gate}` as a statement of its own"),
            );
            assert!(
                occurs_at_depth_one(&block_after(&deliver, gate), "return;"),
                "`deliver_queued` no longer returns when `{gate}`"
            );
            assert!(at < handed_on, "`{gate}` must come before the delivery");
        }
        assert_eq!(
            squash(&deliver),
            "{ifDrainFreeze::active(){return;}ifQUITTING.with(Cell::get){return;}\
             plugin::deliver_notifications();}",
            "`deliver_queued` does more than deliver, on every click on the strip"
        );
    }

    /// Every gesture does its work and then delivers what the work
    /// queued, as a statement of its own. Both orders compile and both
    /// read naturally, and a drain ahead of the work, or inside the
    /// borrow that does it, delivers nothing.
    #[test]
    fn user_gestures_deliver_what_they_queue() {
        let menu = source(include_str!("menu.rs"));
        // A save command's drain is counted with the save's own
        // deliveries: a plugin can run the command from its
        // `NPPN_FILESAVED` handler, and an uncounted drain there nests
        // saves until the stack runs out.
        let counted = "codepp_shell::deliver_after_save(drain_shell);";
        for (name, work, drain) in [
            ("on_new", "new_untitled(", "drain_shell();"),
            ("on_save", "save_active();", counted),
            ("on_save_as", "save_active_as();", counted),
            ("on_save_all", "save_all_announced();", counted),
        ] {
            let body = fn_body(&menu, name);
            let worked = body
                .find(work)
                .unwrap_or_else(|| panic!("`{name}` no longer calls `{work}`"));
            let drained = statement_at(
                &body,
                drain,
                &format!("`{name}` no longer delivers what it queued before returning"),
            );
            assert!(
                drain == "drain_shell();" || !body.contains("drain_shell();"),
                "`{name}` drains outside the count of its save's deliveries"
            );
            assert!(worked < drained, "`{name}` drains before it works");
            assert!(
                !body.contains("DrainFreeze"),
                "`{name}` holds a freeze across its own drain, which makes the drain a no-op"
            );
        }
        // Save All delivers what did save before it reports what did not:
        // the report is a modal, and plugins should not wait on it.
        let all = fn_body(&menu, "on_save_all");
        let drained = statement_at(&all, counted, "Save All no longer delivers");
        let gated = all
            .find("if errors.is_empty() {")
            .expect("Save All no longer skips the report when nothing failed");
        let reported = all
            .find("message_dialog(")
            .expect("Save All no longer reports its failures");
        assert!(
            drained < gated && gated < reported,
            "Save All must deliver before it reports"
        );
        let dedupe = block_after(
            &fn_body(&menu, "open_paths"),
            "Some(OpenFileOutcome::SwitchedToExisting(_)) => {",
        );
        let rebound = statement_at(
            &dedupe,
            "rebind_active_view();",
            "an open of a file that is already open no longer rebinds the view",
        );
        let drained = statement_at(
            &dedupe,
            "drain_shell();",
            "an open of a file that is already open no longer delivers its switch",
        );
        assert!(
            rebound < drained,
            "an open of an open file delivers before the view is rebound, so a plugin \
             reading the view is told about one buffer and finds another"
        );
        let rows = fn_body(&menu, "populate_open_files_menu");
        let picked = rows
            .find("crate::select_tab_by_id(id);")
            .expect("the open-files switcher no longer selects through `select_tab_by_id`");
        let drained = rows
            .find("crate::drain_shell();")
            .expect("the open-files switcher no longer delivers the switch it made");
        assert!(picked < drained, "the switcher drains before it switches");
        let lib = source(include_str!("lib.rs"));
        let pin = fn_body(&lib, "toggle_pin_by_id");
        let pinned = pin
            .find("set_pinned(")
            .expect("a pin no longer goes through `Shell::set_pinned`");
        let drained = statement_at(
            &pin,
            "drain_shell();",
            "a pin no longer delivers its NPPN_DOCORDERCHANGED",
        );
        assert!(pinned < drained, "a pin drains before it pins");
        let fif = source(include_str!("fif.rs"));
        let jump = block_after(&fif, "Some(OpenFileOutcome::SwitchedToExisting(_)) => {");
        let rebound = statement_at(
            &jump,
            "crate::rebind_active_view();",
            "a Find-in-Files jump onto an open file no longer rebinds the view",
        );
        let drained = statement_at(
            &jump,
            "crate::drain_shell();",
            "a Find-in-Files jump onto an open file no longer delivers its switch",
        );
        assert!(
            rebound < drained,
            "a Find-in-Files jump delivers before the view is rebound"
        );
    }

    /// A close prompt's Save goes through the core, which delivers nothing
    /// that is queued: a drain between the prompt and the close it gates
    /// would run more plugin code there, and the close's own flush
    /// delivers it. The core does tell the plugins `NPPN_FILEBEFORESAVE`,
    /// so the close still looks at the tab in front again afterwards.
    #[test]
    fn the_close_prompt_saves_through_the_core() {
        let lib = source(include_str!("lib.rs"));
        let prompt = fn_body(&lib, "confirm_discard_active");
        assert!(
            prompt.contains("crate::menu::save_active();"),
            "the close prompt no longer saves through `save_active`"
        );
        assert!(
            !prompt.contains("on_save"),
            "the close prompt saves through a menu item, which drains mid-close"
        );
        let menu = source(include_str!("menu.rs"));
        let core = fn_body(&menu, "save_active");
        assert!(
            core.contains("save_active_as();") && !core.contains("on_save_as"),
            "the save core no longer routes an untitled buffer through the Save As core"
        );
        for body in [core, fn_body(&menu, "save_active_as")] {
            assert!(
                !body.contains("drain_shell"),
                "a save core drains, and the close prompt calls it"
            );
        }
    }

    /// Save As reads the active tab once its chooser returns, so nothing
    /// may move it while the chooser is up: a worker's drain is held off
    /// by the freeze, and a plugin's own handler is caught by checking
    /// the tab before writing. Without both, one buffer's text lands at
    /// the path the user chose for another. A second look that cannot
    /// read the state counts as "moved", so it fails closed.
    #[test]
    fn save_as_holds_the_freeze_and_looks_again_before_writing() {
        let menu = source(include_str!("menu.rs"));
        let body = fn_body(&menu, "save_active_as");
        let freeze = body
            .find("let _freeze = crate::DrainFreeze::new();")
            .expect("Save As no longer holds a freeze for as long as it runs");
        let noted = body
            .find("let Some((for_tab, name)) =")
            .expect("Save As no longer notes the tab it was opened for");
        let chooser = body
            .find("choose_save_path(")
            .expect("Save As no longer runs its chooser");
        let recheck = "if !crate::active_tab_is(for_tab) {";
        let checked = body
            .find(recheck)
            .expect("Save As no longer looks the tab up again after its chooser");
        let write = body
            .find("save_announced(&codepp_shell::SaveRequest::ActiveAs(path))")
            .expect("Save As no longer writes through the announced save");
        assert!(
            freeze < chooser && noted < chooser && chooser < checked && checked < write,
            "freeze and note the tab, run the chooser, look again, then write"
        );
        assert!(
            occurs_at_depth_one(&block_after(&body, recheck), "return;"),
            "Save As writes even though another tab came to the front"
        );
        a_second_look_fails_closed(&source(include_str!("lib.rs")));
    }

    /// The two-phase save on this backend: the save is checked under one
    /// borrow, the plugins are told `NPPN_FILEBEFORESAVE` with none held,
    /// and the buffer is read under another. Told under a borrow, a
    /// handler's `NPPM_*` would be declined; told after the write, its
    /// edit misses the file. Both wrong orders compile and read naturally,
    /// so the shape is pinned.
    #[test]
    fn an_announced_save_tells_the_plugins_between_its_two_borrows() {
        let squash = |s: &str| s.split_whitespace().collect::<String>();
        let menu = source(include_str!("menu.rs"));
        let body = squash(&fn_body(&menu, "save_announced"));
        let begin = body
            .find(
                "letannounced=matchwith_state(|st|st.shell.begin_save(request))?{\
                 Ok(announced)=>announced,Err(err)=>returnSome(Err(err)),};",
            )
            .expect("the save no longer begins under a borrow of its own");
        let deliver = body
            .find("crate::plugin::deliver_save(&announced);")
            .expect("the save is no longer announced to the plugins");
        let finish = body
            .find(
                "with_state(|st|{let(shell,mutui)=st.split();\
                 shell.finish_save(&mutui,&announced)})",
            )
            .expect("the save no longer finishes what it announced, under a fresh borrow");
        assert!(
            begin < deliver && deliver < finish,
            "begin, deliver, finish: in that order"
        );
        assert_eq!(
            body.matches("with_state(").count(),
            2,
            "a third borrow in the announced save could be held across the delivery"
        );
        let plugin = source(include_str!("plugin.rs"));
        assert_eq!(
            squash(&fn_body(&plugin, "deliver_save")),
            "{ifcrate::quitting(){return;}announced.deliver(npp_sentinel());}",
            "the delivery must hold no borrow and stop once the quit has begun"
        );
    }

    /// Save All goes buffer by buffer: the list under a borrow of its
    /// own, each buffer through `save_announced`, and what that save
    /// queued delivered before the next buffer's begins. Delivered once
    /// after the loop instead, every `NPPN_FILESAVED` would follow every
    /// `NPPN_FILEBEFORESAVE`, where Notepad++ pairs them buffer by buffer.
    /// The whole loop runs as the one Save All under way, and each
    /// delivery is counted (`deliver_after_save`): without the first a
    /// handler's own Save All runs a loop inside every step of this one,
    /// and without the second a plugin that saves from `NPPN_FILESAVED`
    /// recurses until the stack runs out.
    /// The body is pinned whole: a check for one call is met by that call
    /// beside a direct `save_all`.
    #[test]
    fn save_all_announces_buffer_by_buffer() {
        let menu = source(include_str!("menu.rs"));
        let body: String = fn_body(&menu, "save_all_announced")
            .split_whitespace()
            .collect();
        assert_eq!(
            body,
            "{letSome(_under_way)=codepp_shell::SaveAllUnderWay::enter()else{returnVec::new();};\
             lettargets=with_state(|st|st.shell.save_all_targets()).unwrap_or_default();\
             letmutfailures=Vec::new();\
             foridintargets{\
             matchsave_announced(&codepp_shell::SaveRequest::Tab(id)){\
             None=>break,Some(Ok(()))=>{}\
             Some(Err(e))ifcodepp_shell::Shell::save_all_passes_over(&e)=>{}\
             Some(Err(e))=>failures.push((id,e)),}\
             codepp_shell::deliver_after_save(crate::deliver_queued);}failures}",
            "`save_all_announced` no longer saves buffer by buffer, delivering after each"
        );
    }

    /// A plugin's `NPPM_SAVE*` message is answered before the dispatch
    /// takes the state, by `answer_plugin_save`: the save tells the plugins
    /// before it reads the buffer, and their handlers send messages that
    /// need the state. Handed to the dispatcher, the save is made inside
    /// its borrow and both notifications wait on the queue until after the
    /// write.
    ///
    /// `answer_plugin_save` is pinned whole: it declines where the state
    /// cannot be had, makes the save through `save_announced` or the Save
    /// All loop, and delivers what the save queued, counted, before it
    /// answers. And the queue's delivery marks itself as one delivery for
    /// the whole batch, which is what counts the handlers' saves together.
    #[test]
    fn a_plugins_save_is_made_before_the_dispatch_and_announced() {
        let squash = |s: &str| s.split_whitespace().collect::<String>();
        let plugin = source(include_str!("plugin.rs"));
        assert!(
            squash(&fn_body(&plugin, "dispatch_nppm")).starts_with(
                "{ifletSome(message)=unsafe{codepp_plugin_host::plugin_save(msg,wparam,lparam)}{\
                  returncrate::menu::answer_plugin_save(message.save());}\
                  ifletSome(message)=codepp_plugin_host::plugin_command(msg,wparam,lparam){\
                  returncrate::command::answer(message.id());}letrouted=with_state(|st|{"
            ),
            "`dispatch_nppm` no longer asks for a plugin's save, then its menu command, before it takes the state"
        );
        // And the opens it asked for are finished before it is answered,
        // with no borrow held, where a drain would do anything.
        assert_eq!(
            squash(&fn_body(&plugin, "answer_nppm")),
            "{letbefore=with_state(|st|st.shell.last_load());\
             letanswer=dispatch_nppm(msg,wparam,lparam);\
             ifcrate::drains_are_held(){returnanswer;}\
             iflet(Some(before),Some(_finishing))=\
             (before,codepp_shell::PluginLoadUnderWay::enter()){\
             ifwith_state(|st|st.shell.await_loads_since(before)).unwrap_or(false){\
             crate::drain_shell();}}answer}"
        );
        assert_eq!(
            squash(&plugin)
                .matches("dispatch_nppm(msg,wparam,lparam)")
                .count(),
            1
        );
        let menu = source(include_str!("menu.rs"));
        assert_eq!(
            squash(&fn_body(&menu, "answer_plugin_save")),
            "{letSome(request)=with_state(|st|st.shell.plugin_save_request(save))else{return0;};\
             letsaved=match(save,request){\
             (codepp_plugin_host::PluginSave::All,_)=>{\
             for(buffer_id,error)insave_all_announced(){\
             tracing::warn!(buffer_id,?error,);}true}\
             (_,Some(request))=>matchsave_announced(&request){\
             Some(Ok(()))=>true,\
             Some(Err(error))=>{tracing::warn!(?error,);false}\
             None=>false,},\
             (_,None)=>false,};\
             refresh_tab_chrome();\
             codepp_shell::deliver_after_save(crate::deliver_queued);\
             crate::present_deferred_dialogs();\
             isize::from(saved)}",
            "`answer_plugin_save` no longer makes the announced save and delivers what it queued"
        );
        assert!(
            squash(&fn_body(&plugin, "deliver_notifications")).ends_with(
                "{let_delivery=codepp_shell::QueueDeliveryUnderWay::enter();\
                  fornotein&notes{targets.deliver(note,npp_sentinel());}}\
                  crate::present_deferred_dialogs();}"
            ),
            "the queue is no longer delivered as one delivery for the whole batch"
        );
    }

    /// Every save a command makes goes through the announced save. A
    /// direct `save_current_to_disk`, `save_buffer_as` or `save_all` would
    /// be the save that tells the plugins after its write.
    #[test]
    fn no_command_saves_without_announcing() {
        // Every source file of the crate, so that a file added later is
        // read too.
        let src: String = crate::source_scan::production_code()
            .split_whitespace()
            .collect();
        assert!(
            src.contains("shell.finish_save(&mutui,&announced)"),
            "the crate's production code was not read"
        );
        for direct in [".save_current_to_disk(", ".save_buffer_as(", ".save_all("] {
            assert!(
                !src.contains(direct),
                "`{direct}` in production code is a save announced after its write"
            );
        }
    }

    /// A refused Save As says so before it returns: the user picked a
    /// path, and a refusal that is only logged leaves them to find nothing
    /// there. The warning is a display sink, so its text is
    /// `save_as_refused_text`'s, which sanitizes the name and the path
    /// (its unit tests pin that), and the name it is given is
    /// `tab_display_name`'s, noted with the id before the chooser runs.
    /// The refusal does nothing else, since anything more would act for a
    /// tab no longer in front, and it is reported from one place, so a
    /// Save from the close prompt shows it once. Both bodies are pinned
    /// whole: a check for one call is met by that call beside a wrong one.
    #[test]
    fn a_refused_save_as_says_so_in_sanitized_words() {
        let squash = |s: &str| s.split_whitespace().collect::<String>();
        let menu = source(include_str!("menu.rs"));
        let body = fn_body(&menu, "save_active_as");
        let noted = body
            .find("let Some((for_tab, name)) =")
            .expect("Save As no longer notes the tab and its name");
        let chooser = body
            .find("choose_save_path(")
            .expect("Save As no longer runs its chooser");
        assert!(
            noted < chooser,
            "Save As notes the tab only after its chooser has run"
        );
        assert!(
            squash(&body[noted..chooser]).contains("(t.id,codepp_shell::tab_display_name(t))"),
            "Save As notes a name other than `tab_display_name`'s, the sanitized one"
        );
        assert_eq!(
            squash(&block_after(&body, "if !crate::active_tab_is(for_tab) {")),
            "{tracing::warn!(for_tab,);report_save_as_refused(for_tab,&name,&path);return;}",
            "a refused Save As must log, say so and return, and do nothing else for a tab \
             no longer in front"
        );
        assert_eq!(
            menu.matches("report_save_as_refused(").count(),
            2,
            "the refusal must be reported from exactly one place"
        );
        assert_eq!(
            squash(&fn_body(&menu, "report_save_as_refused")),
            "{letstill_open=with_state(|st|st.shell.tabs.iter().any(|t|t.id==for_tab))\
             .unwrap_or(true);crate::message_dialog(gtk::MessageType::Warning,\
             gtk::ButtonsType::Ok,codepp_shell::SAVE_AS_REFUSED_TITLE,\
             &codepp_shell::save_as_refused_text(name,path,still_open),);}",
            "the refusal's warning must take its text from `save_as_refused_text` and choose \
             its wording by whether the tab is still open, reading \"still open\" when the \
             state cannot be read"
        );
    }

    /// Every second look goes through `active_tab_is`, which compares the
    /// tab in front with the id it is given and answers "moved" when it
    /// cannot read the state, so a look that fails acts on nothing rather
    /// than on whichever tab is in front.
    fn a_second_look_fails_closed(lib: &str) {
        let helper = fn_body(lib, "active_tab_is");
        let squashed: String = helper.split_whitespace().collect();
        assert!(
            squashed.contains("is_some_and(|t|t.id==id)"),
            "`active_tab_is` must compare the tab in front with the id it is given"
        );
        assert!(
            helper.contains(".unwrap_or(false)") && !helper.contains("unwrap_or(true)"),
            "`active_tab_is` must answer false when it cannot read the state"
        );
    }

    /// The close prompt's answer is about the tab it named. Plugin code
    /// runs in the dialog's loop and can move the front, so the answer is
    /// acted on only if that tab is still in front — after the question,
    /// and again after a save, whose chooser runs a loop of its own. A
    /// moved front refuses the close: Don't Save would otherwise discard
    /// the edits of a buffer nobody asked about.
    #[test]
    fn the_close_prompt_looks_again_before_it_acts() {
        let lib = source(include_str!("lib.rs"));
        let body = fn_body(&lib, "confirm_discard_active");
        let recheck = "if !active_tab_is(prompted) {";
        let asked = statement_at(
            &body,
            "let response = save_confirm_dialog(&name);",
            "the close prompt no longer takes its answer before acting on it",
        );
        let looked = statement_at(
            &body,
            recheck,
            "the close prompt no longer looks again after its question",
        );
        let acted = statement_at(
            &body,
            "match response {",
            "the close prompt no longer acts on its answer",
        );
        assert!(
            asked < looked && looked < acted,
            "ask, look again, then act on the answer"
        );
        assert!(
            occurs_at_depth_one(&block_after(&body, recheck), "return false;"),
            "the close prompt acts although another tab came to the front"
        );
        // And a prompt that cannot read the state at all — a re-entrant
        // call, the borrow already taken — refuses rather than take the
        // buffer for clean and let the close discard it.
        assert!(
            occurs_at_depth_one(
                &block_after(&body, "let Some(active) = sample else {"),
                "return false;"
            ),
            "the close prompt goes ahead when it cannot read the state"
        );
        let save = block_after(&body, "gtk::ResponseType::Yes => {");
        let saved = statement_at(
            &save,
            "crate::menu::save_active();",
            "the close prompt's Save no longer saves through the core",
        );
        let looked = statement_at(
            &save,
            recheck,
            "the close prompt no longer looks again after its save",
        );
        let read = save
            .find("SCI_GETMODIFY")
            .expect("the close prompt no longer re-reads the modify bit after its save");
        assert!(
            saved < looked && looked < read,
            "save, look again, then trust the modify bit"
        );
        assert!(
            occurs_at_depth_one(&block_after(&save, recheck), "return false;"),
            "the close prompt's Save trusts a modify bit read from another tab"
        );
        a_second_look_fails_closed(&lib);
    }

    /// After its Save, the close prompt goes on only if the buffer holds
    /// no unsaved work: neither the modify bit set nor the restore marker.
    /// A buffer restored from its recovery backup sits at its save point
    /// with its unsaved state in that marker, so read by the bit alone it
    /// was taken for saved after a cancelled chooser, and closed with its
    /// text lost. The arm's value is pinned whole: both reads, joined by
    /// "or", about the prompted tab. Every other way out of the arm
    /// refuses: its only `return` is `return false`, it has no `break`,
    /// `continue` or `?` to leave by, and there is one Save arm, so none
    /// placed ahead of it can let the close go on first.
    #[test]
    fn the_close_prompt_takes_a_recovered_buffer_for_unsaved_after_its_save() {
        let squash = |s: &str| s.split_whitespace().collect::<String>();
        let lib = source(include_str!("lib.rs"));
        let body = fn_body(&lib, "confirm_discard_active");
        let save = squash(&block_after(&body, "gtk::ResponseType::Yes => {"));
        assert!(
            save.ends_with(
                "matches!(with_state(|st|{st.editor().send(codepp_scintilla_sys::SCI_GETMODIFY,\
                 0,0)!=0||st.shell.is_unsaved_restore(prompted)}),Some(false))}"
            ),
            "the close prompt's Save goes on without asking whether the buffer still holds \
             unsaved work, by the modify bit and the restore marker both"
        );
        assert_eq!(
            save.matches("return").count(),
            save.matches("returnfalse;").count(),
            "the close prompt's Save has a way out other than refusing and the reading"
        );
        for exit in ["break", "continue", "?", "'"] {
            assert!(
                !save.contains(exit),
                "the close prompt's Save can leave by `{exit}` without the reading"
            );
        }
        assert_eq!(
            body.matches("ResponseType::Yes").count(),
            1,
            "a second Save arm could let the close go on before this one reads the buffer"
        );
    }

    /// A close that did not happen says so. `close_announced_tab` refuses
    /// when a plugin moved the front from inside the announcement, and a
    /// close reporting success then would have Close All and Close
    /// Multiple go on, picking the same tab and prompting about it again.
    #[test]
    fn a_close_reports_whether_a_tab_closed() {
        let lib = source(include_str!("lib.rs"));
        let body = fn_body(&lib, "close_active_tab");
        assert!(
            occurs_at_depth_one(
                &block_after(&body, "if let Some(Some(doc)) = closed_doc {"),
                "closed = true;"
            ),
            "the close no longer records that the announced tab closed"
        );
        assert_eq!(
            body.matches("closed = true;").count(),
            1,
            "the close reports a tab closed outside the one outcome in which it did"
        );
        assert!(
            body.trim_end().ends_with("closed\n}"),
            "the close no longer answers whether a tab closed"
        );
        // Close All stops at a close that did not happen. A `continue`
        // compiles as well and skips the no-progress check after it, so a
        // Cancel would ask about the same tab again, and again.
        let menu = source(include_str!("menu.rs"));
        assert!(
            occurs_at_depth_one(
                &block_after(&fn_body(&menu, "on_close_all"), "if !close_active_tab() {"),
                "break;"
            ),
            "Close All no longer stops when a close does not happen"
        );
    }

    /// Both reloads go to what the question named: the watcher's prompt to
    /// the file, File → Reload to the tab, by its id. The watcher's prompt
    /// asks about any open file, and File → Reload's question runs a loop
    /// in which plugin code can move the front; a Yes is consent to
    /// discard that tab's edits, and nobody else's.
    #[test]
    fn a_reload_goes_to_what_it_asked_about() {
        let lib = source(include_str!("lib.rs"));
        let prompt = block_after(
            &fn_body(&lib, "present_dialog"),
            "PendingDialog::ConfirmReload(path) => {",
        );
        // Inside the Yes branch and nowhere else in the arm: hoisted out
        // of it, a No reloads too.
        let yes = block_after(&prompt, "if response == gtk::ResponseType::Yes {");
        assert!(
            yes.contains("confirm_reload(&mut ui, path.clone())")
                && prompt.matches("confirm_reload(").count() == 1
                && !prompt.contains("request_reload")
                && !prompt.contains(".active()"),
            "the reload prompt no longer reloads, on a Yes only, the file it named"
        );
        let menu = source(include_str!("menu.rs"));
        let body = fn_body(&menu, "on_reload");
        let sampled = body
            .find("let sample =")
            .expect("File → Reload no longer reads the tab before asking");
        let frozen = body
            .find("let _freeze = crate::DrainFreeze::new();")
            .expect("File → Reload no longer holds a freeze while it asks");
        let asked = body
            .find("crate::message_dialog(")
            .expect("File → Reload no longer asks before discarding edits");
        let reloaded = body
            .find("request_reload_tab(tab, consent)")
            .expect("File → Reload no longer reloads the tab it read");
        let drained = statement_at(
            &body,
            "drain_shell();",
            "File → Reload no longer replays what its freeze held back",
        );
        assert!(
            sampled < frozen && frozen < asked && asked < reloaded && reloaded < drained,
            "read the tab, ask under the freeze, reload that tab, then drain"
        );
        assert_eq!(
            body.matches(".active()").count(),
            1,
            "File → Reload reads the active tab again after its question"
        );
        // The answer gates the reload, and only a Yes is consent to
        // discard: asked whenever there is unsaved work, reloading only on
        // Yes, and with nothing unsaved reloading unconfirmed, so an edit
        // typed while the load is under way survives it. Asking and then
        // reloading anyway, or confirming a reload nobody was asked about,
        // passes every check above.
        let squashed: String = body.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(
            squashed.contains(
                "letconsent=ifunsaved{let_freeze=crate::DrainFreeze::new();\
                 (crate::message_dialog("
            ) && squashed.contains(
                ")==gtk::ResponseType::Yes).then_some(codepp_shell::ReloadConsent::Confirmed)}\
                 else{Some(codepp_shell::ReloadConsent::Unconfirmed)};"
            ) && squashed.contains(
                "ifletSome(consent)=consent{with_state(|st|st.shell.request_reload_tab(tab,consent));}"
            ) && !body.contains("confirm_reload("),
            "File → Reload no longer reloads only on the answer to its question, or confirms \
             a reload nobody was asked about"
        );
        assert_eq!(
            body.matches("request_reload").count(),
            1,
            "File → Reload requests a reload outside its answer, or by path"
        );
        assert!(
            squashed.contains("t.path.is_some().then_some((t.id,unsaved))"),
            "File → Reload no longer reads the id of a tab with a file to reload"
        );
        // Unsaved work is the live modify bit, the cached one, or a
        // crash-recovered buffer, which sits at its save point: a reload
        // over any of them asks first. The rule is `active_holds_unsaved`,
        // which the tab menu shares.
        let rule: String = fn_body(&lib, "active_holds_unsaved")
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        assert!(
            squashed.contains("letunsaved=crate::active_holds_unsaved(st);")
                && rule.contains(
                    "letlive=st.editor().send(codepp_scintilla_sys::SCI_GETMODIFY,0,0)!=0;"
                )
                && rule.contains("live||t.dirty||st.shell.is_unsaved_restore(t.id)"),
            "File → Reload no longer counts every kind of unsaved work as unsaved"
        );
    }

    /// Save on a file still loading goes to the save, which refuses it as
    /// still loading, and not to a chooser: the tab has no path yet only
    /// because its load has not landed.
    #[test]
    fn a_save_of_a_file_still_loading_does_not_open_save_as() {
        let menu = source(include_str!("menu.rs"));
        let body = fn_body(&menu, "save_active");
        assert!(
            body.contains("t.path.is_none() && t.pending_load.is_none()"),
            "Save treats a file still loading as untitled and opens Save As"
        );
    }

    /// Closing a tab that is not in front switches to it, delivers that
    /// switch before the close begins, and closes only if the tab is still
    /// in front afterwards: the delivery runs plugin code and applies
    /// worker results, either of which can move the focus. A second look
    /// that cannot read the state counts as "moved".
    #[test]
    fn a_close_by_id_delivers_its_switch_and_looks_again() {
        let lib = source(include_str!("lib.rs"));
        let body = fn_body(&lib, "close_tab_in");
        let switch = block_after(&body, "if !is_in_front(pane, id) {");
        let switched = statement_at(
            &switch,
            "switch_to(Some(pane), idx);",
            "the close no longer switches",
        );
        let drained = statement_at(
            &switch,
            "drain_shell();",
            "the close no longer delivers its switch before closing",
        );
        let recheck = "if !is_in_front(pane, id) {";
        let looked = statement_at(
            &switch,
            recheck,
            "the close no longer looks the tab up again",
        );
        assert!(
            switched < drained && drained < looked,
            "switch, deliver, then look again — in that order"
        );
        assert!(
            occurs_at_depth_one(&block_after(&switch, recheck), "return false;"),
            "a tab no longer in front must not be closed"
        );
        a_second_look_fails_closed(&lib);
        assert!(
            occurs_at_depth_one(&body, "close_active_tab()"),
            "the close no longer closes through `close_active_tab`"
        );
    }
}

thread_local! {
    /// Dialogs awaiting presentation. See [`drain_shell`].
    static DIALOG_QUEUE: RefCell<VecDeque<PendingDialog>> =
        const { RefCell::new(VecDeque::new()) };
    /// True while [`pump_dialogs`] owns the queue.
    static PRESENTING: Cell<bool> = const { Cell::new(false) };
    /// Nesting depth of active [`DrainFreeze`] guards. Non-zero while a
    /// close operation is deferring [`drain_shell`]. See [`DrainFreeze`].
    static CLOSE_CONFIRM_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// RAII freeze of [`drain_shell`] for the span of a tab close.
///
/// A close runs a confirm modal that spins a nested main loop; a drain
/// dispatched there could move `active_tab` off the buffer the user is
/// deciding about, or stack a second dialog (see [`drain_shell`]). This
/// guard blocks that for as long as it is held.
///
/// Two properties the bare flag it replaced did not have:
///
///   * **Panic-safe.** The freeze lifts in `Drop`, so a panic inside the
///     confirm handler cannot leave `drain_shell` frozen for the rest of
///     the session (which would silently kill reload prompts and
///     load-completion rebinds). Matters in unwinding debug/test builds;
///     release is `panic = "abort"`.
///   * **Reentrancy-safe.** It is a depth count, not a boolean, so a
///     future Close All that loops `close_active_tab` stays frozen until
///     the *outermost* close finishes rather than the first inner one
///     lifting the freeze early.
struct DrainFreeze;

impl DrainFreeze {
    fn new() -> Self {
        CLOSE_CONFIRM_DEPTH.with(|d| d.set(d.get() + 1));
        Self
    }

    /// Whether any close is currently holding the freeze.
    fn active() -> bool {
        CLOSE_CONFIRM_DEPTH.with(Cell::get) > 0
    }
}

impl Drop for DrainFreeze {
    fn drop(&mut self) {
        CLOSE_CONFIRM_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

/// Present every dialog a plugin call queued on `Shell::deferred_dialogs`
/// — the export Save-As, the `NPPM_RELOADBUFFERID` reload prompt — now,
/// rather than at the next worker wake. A plugin call posts no wake, so
/// without this a prompt queued from a plugin command, a `beNotified`
/// handler or a plugin's own thread-hopped call would sit unpresented
/// until some unrelated load or file change drained the shell. Goes
/// through the same queue and pump as the drain's own dialogs, so it
/// inherits their never-nest guarantee. Main thread only; a call with
/// the state borrowed takes nothing and presents nothing.
pub(crate) fn present_deferred_dialogs() {
    let dialogs = with_state(|st| st.shell.take_deferred_dialogs()).unwrap_or_default();
    if dialogs.is_empty() {
        return;
    }
    if QUITTING.with(Cell::get) {
        // Queued once the quit began — by a plugin's shutdown handler,
        // say: the window is going, and a modal now would hold the quit
        // hostage. Win32 drops these at `WM_DESTROY` for the same reason.
        // Not while a quit merely waits (`request_quit`): the app is live
        // then, and a dropped prompt — a file changed on disk, say —
        // would leave the user's next save to overwrite that change
        // unasked.
        tracing::debug!(
            count = dialogs.len(),
            "dropping dialogs queued during shutdown"
        );
        return;
    }
    DIALOG_QUEUE.with(|q| q.borrow_mut().extend(dialogs));
    pump_dialogs();
}

/// Present queued dialogs one at a time, never nesting.
///
/// Re-entrant calls return immediately: the outer pump still owns the
/// queue and will pick up anything added while it was blocked in
/// `dialog.run()`. That bounds dialog nesting at one regardless of how
/// many wakes arrive during a modal loop.
fn pump_dialogs() {
    if PRESENTING.with(Cell::get) {
        return;
    }
    let _presenting = FlagGuard::set(&PRESENTING);
    while let Some(dialog) = DIALOG_QUEUE.with(|q| q.borrow_mut().pop_front()) {
        present_dialog(&dialog);
    }
}

/// Map a [`PendingDialog`] onto a native GTK dialog.
fn present_dialog(dialog: &PendingDialog) {
    match dialog {
        PendingDialog::ConfirmReload(path) => {
            let response = message_dialog(
                gtk::MessageType::Question,
                gtk::ButtonsType::YesNo,
                "File changed on disk",
                // Sanitized: this prompt gates discarding unsaved
                // edits, and `set_secondary_text` renders `\n` as a
                // real line break, so a filename carrying one could
                // forge extra lines that read as part of the official
                // wording. The Win32 sibling (`show_reload_dialog`)
                // does the same; DESIGN.md §7.5 requires them to agree.
                //
                // The question names what a Yes costs, as the Win32 and
                // macOS prompts do: over unsaved edits it discards them.
                &format!(
                    "{} was modified outside Code++.\n\n\
                     Reload it from disk and discard any unsaved edits?",
                    codepp_shell::sanitize_path_for_display(path)
                ),
            );
            if response == gtk::ResponseType::Yes {
                // The file the prompt named, not whichever tab is in
                // front: the watcher asks about any open file, not only
                // the active one, and a Yes is consent to discard the
                // unsaved edits of that file. It reloaded the active tab
                // until Phase 5, so a Yes about b.txt threw away a.txt's
                // edits and left b.txt stale. Cocoa and Win32 always
                // reloaded the path.
                //
                // The shell decides what the Yes consents to, from what
                // the buffer holds now: over nothing unsaved it consents
                // to nothing, so text typed during the load survives it.
                //
                // No drain needed here: the reload queues a load through
                // the same worker every other open uses, and its wake
                // drains and rebinds the view. Draining inline would just
                // recurse for nothing.
                with_state(|st| {
                    let (shell, mut ui) = st.split();
                    shell.confirm_reload(&mut ui, path.clone());
                });
            }
        }
        PendingDialog::Error { title, message } => {
            message_dialog(
                gtk::MessageType::Error,
                gtk::ButtonsType::Ok,
                title,
                message,
            );
        }
        PendingDialog::SaveExport {
            data,
            suggested_name,
            kind,
        } => {
            present_save_export(data, suggested_name, *kind);
        }
    }
}

/// Deferred handler for a plugin's `CODEPPM_EXPORTSAVEDIALOG`: pop a
/// native Save-As dialog seeded from `suggested_name` + `kind`'s filter,
/// write `data` to the chosen path, and report the outcome on the status
/// bar. A cancelled dialog is silent (matches the plugin's own N++-style
/// "silent cancel"). Runs from `pump_dialogs`, i.e. with no `with_state`
/// borrow held, so it may spin the chooser's nested loop and re-acquire
/// state for the status update.
fn present_save_export(data: &[u8], suggested_name: &str, kind: codepp_shell::ExportFileKind) {
    let (filter_desc, glob, default_ext) = kind.dialog_filter();
    let parent = with_state(|st| st.window.clone());
    let chooser = gtk::FileChooserNative::new(
        Some("Export"),
        parent.as_ref(),
        gtk::FileChooserAction::Save,
        Some("_Save"),
        Some("_Cancel"),
    );
    chooser.set_do_overwrite_confirmation(true);
    let name = if suggested_name.is_empty() {
        if default_ext.is_empty() {
            "export".to_owned()
        } else {
            format!("export.{default_ext}")
        }
    } else {
        suggested_name.to_owned()
    };
    chooser.set_current_name(&name);
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(filter_desc));
    filter.add_pattern(glob);
    chooser.add_filter(filter);
    let all = gtk::FileFilter::new();
    all.set_name(Some("All Files"));
    all.add_pattern("*");
    chooser.add_filter(all);

    let response = chooser.run();
    let chosen = (response == gtk::ResponseType::Accept)
        .then(|| chooser.filename())
        .flatten();
    chooser.destroy();
    let Some(mut path) = chosen else {
        return; // cancelled — leave the previous status line intact
    };
    // Match Win32's `lpstrDefExt`: append the kind's extension when the
    // user typed none, so "report" becomes "report.html".
    if !default_ext.is_empty() && path.extension().is_none() {
        path.set_extension(default_ext);
    }
    let msg = match std::fs::write(&path, data) {
        Ok(()) => format!(
            "Export: wrote {}",
            codepp_shell::sanitize_path_for_display(&path)
        ),
        Err(e) => format!(
            "Export failed: {}",
            codepp_shell::sanitize_str_for_display(&e.to_string())
        ),
    };
    with_state(|st| {
        use codepp_shell::UiPlatform;
        let (_shell, mut ui) = st.split();
        ui.set_plugin_status(0, &msg);
    });
}

/// Run a modal message dialog and return the user's response.
pub(crate) fn message_dialog(
    kind: gtk::MessageType,
    buttons: gtk::ButtonsType,
    title: &str,
    body: &str,
) -> gtk::ResponseType {
    // Parent to the main window when it is reachable so the dialog is
    // centred on it and stays above it. `with_state` returns `None` if
    // a borrow is already live, in which case an unparented dialog is
    // better than no dialog at all.
    let parent = with_state(|st| st.window.clone());
    let dialog = gtk::MessageDialog::new(
        parent.as_ref(),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        kind,
        buttons,
        title,
    );
    dialog.set_secondary_text(Some(body));
    let response = dialog.run();
    // SAFETY: `destroy` is `unsafe` in gtk-rs only because destroying a
    // widget other code still holds invalidates it. This dialog was
    // created three lines up and never handed out.
    unsafe {
        dialog.destroy();
    }
    response
}

/// Apply `styles.xml` to the fresh editor, matching what the Win32
/// backend does right after `Shell::new`.
fn apply_startup_styles() {
    with_state(|st| {
        let styles = st.shell.styles.clone();
        let (shell, mut ui) = st.split();
        codepp_shell::UiPlatform::apply_default_style(&mut ui, &styles);
        shell.apply_vertical_edge(&mut ui);
    });
}

/// Restore the window size, position, and maximized state the last
/// session ended with.
fn restore_window_geometry(window: &gtk::Window) {
    let Some(Some(g)) = with_state(|st| st.shell.saved_window_geometry()) else {
        return;
    };
    if let (Some(w), Some(h)) = (g.width, g.height) {
        if w > 0 && h > 0 {
            window.set_default_size(w, h);
        }
    }
    // Position: apply only if the saved top-left still lands on a
    // connected monitor — the guard against a window stranded off-screen
    // after a monitor is unplugged or the resolution changes. `x`/`y` are
    // used verbatim (they may be negative for a monitor left of the
    // primary — never positive-filtered). On Wayland `move_` is a silent
    // no-op (clients can't self-position); harmless. Runs even when
    // restoring maximized, seeding the un-maximize location.
    //
    // Coordinate space: the saved `x`/`y` and the monitor rectangles are
    // both GDK root-window pixels (`gtk_window_get_position` on save,
    // `GdkMonitor::geometry` here), the same space `move_` consumes — so
    // the containment check is apples-to-apples. On a fractional-scale
    // display GDK still reports this space consistently; on Wayland
    // `move_` is a no-op regardless, so a mismatch there can't misplace
    // anything.
    if let (Some(x), Some(y)) = (g.x, g.y) {
        if point_in_any_monitor(x, y, &monitor_rects()) {
            window.move_(x, y);
        } else {
            tracing::debug!(
                x,
                y,
                maximized = g.maximized,
                "saved window position is off all monitors; not restoring it"
            );
        }
    }
    if g.maximized {
        window.maximize();
    }
}

/// Whether the point `(x, y)` lies inside any monitor rectangle
/// `(x, y, width, height)`. Pure — the display query lives in
/// [`monitor_rects`] — so the geometry math is unit-testable without a
/// display.
fn point_in_any_monitor(x: i32, y: i32, monitors: &[(i32, i32, i32, i32)]) -> bool {
    monitors
        .iter()
        .any(|&(mx, my, w, h)| x >= mx && x < mx + w && y >= my && y < my + h)
}

/// Rectangles of every connected monitor on the default display, as
/// `(x, y, width, height)`. Empty when no display is available.
fn monitor_rects() -> Vec<(i32, i32, i32, i32)> {
    let Some(display) = gtk::gdk::Display::default() else {
        return Vec::new();
    };
    (0..display.n_monitors())
        .filter_map(|i| display.monitor(i))
        .map(|m| {
            let r = m.geometry();
            (r.x(), r.y(), r.width(), r.height())
        })
        .collect()
}

thread_local! {
    /// True while a "Restore Default Window Size" reset is settling — see
    /// [`restore_default_window_size`] / [`sync_window_geometry_to_shell`].
    /// GTK is single-threaded, so one cell suffices.
    static WINDOW_RESET_SETTLING: Cell<bool> = const { Cell::new(false) };
}

/// View → Restore Default Window Size. Un-maximize, resize to the
/// built-in default dimensions, and re-centre on the primary monitor — a
/// recovery escape hatch for a window that has ended up in an awkward
/// state (dragged mostly off-screen, sized oddly). The reset is persisted
/// so the next launch also opens at the default. On Wayland the re-centre
/// `move_` is a no-op (the compositor owns placement), but the
/// un-maximize + resize still take effect.
pub(crate) fn restore_default_window_size() {
    let centred = centered_on_primary(DEFAULT_WIDTH, DEFAULT_HEIGHT);
    // Freeze geometry capture *before* issuing the requests, so the
    // `configure-event`/`window-state-event` they trigger (which fire
    // asynchronously as the WM settles them) can't capture a transitional
    // size/position and overwrite the default we persist below. The WM
    // settles this well within the window; capture resumes when the
    // one-shot timer clears the flag.
    WINDOW_RESET_SETTLING.with(|c| c.set(true));
    // The thaw is scheduled *before* the requests below, not after: this
    // flag is cleared by a timer rather than a `FlagGuard`, so if the
    // block between set and schedule ever panicked (now caught at the
    // boundary rather than aborting) the timer would never be armed and
    // geometry capture would stay frozen for the session.
    schedule_window_reset_thaw();
    with_state(|st| {
        let win = &st.window;
        win.unmaximize();
        win.resize(DEFAULT_WIDTH, DEFAULT_HEIGHT);
        if let Some((cx, cy)) = centred {
            win.move_(cx, cy);
        }
        // Persist the reset with the *known* values rather than reading
        // them back — `resize`/`move_` are async, so an immediate
        // `window.size()` would race them.
        st.shell.set_window_geometry(codepp_core::WindowGeometry {
            width: Some(DEFAULT_WIDTH),
            height: Some(DEFAULT_HEIGHT),
            x: centred.map(|(x, _)| x),
            y: centred.map(|(_, y)| y),
            maximized: false,
        });
    });
}

/// Thaw geometry capture once [`restore_default_window_size`]'s requests
/// have settled. 500 ms is generously beyond any WM's resize/move
/// latency (typically <100 ms); a save that lands before the thaw sees
/// the frozen default, and after it the window has reached the default
/// so normal capture is a no-op change anyway.
///
/// The freeze is blanket, so it also drops a *legitimate* user resize
/// that happens to land in this same 500 ms window (reset, then drag,
/// then close, all within half a second). Accepted: the worst outcome
/// is the default persists instead of that just-made manual change —
/// strictly better than the reset itself failing to stick.
fn schedule_window_reset_thaw() {
    glib::timeout_add_local_once(std::time::Duration::from_millis(500), || {
        crate::at_callback_boundary("lib:restore_default_window_size:timeout", (), || {
            WINDOW_RESET_SETTLING.with(|c| c.set(false));
        });
    });
}

/// Top-left that centres a `w`×`h` window on the primary monitor (or the
/// first monitor if none is designated primary). `None` when no display
/// is available.
fn centered_on_primary(w: i32, h: i32) -> Option<(i32, i32)> {
    let display = gtk::gdk::Display::default()?;
    let mon = display.primary_monitor().or_else(|| display.monitor(0))?;
    let r = mon.geometry();
    Some(centered_in((r.x(), r.y(), r.width(), r.height()), w, h))
}

/// Top-left that centres a `w`×`h` window inside monitor rect
/// `(mx, my, mw, mh)`. Pure (no GDK) so the centring math is unit-
/// testable. Clamps the offset to the monitor origin when the window is
/// larger than the monitor, so the title bar never lands above/left of
/// the monitor.
fn centered_in(mon: (i32, i32, i32, i32), w: i32, h: i32) -> (i32, i32) {
    let (mx, my, mw, mh) = mon;
    (mx + (mw - w).max(0) / 2, my + (mh - h).max(0) / 2)
}

/// Restore one entry of the saved session: open a file from disk, or
/// re-create a buffer from its recovery backup, with its color.
fn restore_entry(entry: SessionRestoreEntry) {
    match entry {
        SessionRestoreEntry::OpenFile(path) => {
            // Fresh opens: each queues an async load whose completion
            // rebinds the view. A duplicate path in session.xml would
            // dedupe to `SwitchedToExisting`, with no load to wake, so
            // rebind now — same as `on_open`.
            if let Some(codepp_shell::OpenFileOutcome::SwitchedToExisting(_)) =
                with_state(|st| st.shell.open_file(path))
            {
                rebind_active_view();
            }
        }
        // Re-create an untitled buffer from its backup text, seeded
        // synchronously into a fresh Scintilla document. Mirrors the
        // Win32 restore loop; `Shell::restore_untitled_with_text`
        // does the work and both backends share it.
        SessionRestoreEntry::UntitledFromBackup {
            untitled_seq,
            text,
            view,
            folds,
            encoding,
            eol,
            backup_modified_externally,
            custom_name,
            lang,
            pinned,
            color,
        } => {
            with_state(|st| {
                let (shell, mut ui) = st.split();
                let idx = shell.restore_untitled_with_text(
                    &mut ui,
                    untitled_seq,
                    text,
                    view,
                    folds,
                    encoding,
                    eol,
                    backup_modified_externally,
                    custom_name,
                    lang,
                    pinned,
                );
                shell.set_tab_color(idx, color);
            });
        }
        // Re-create a path-bound tab whose backup holds the user's
        // last unsaved edits: the tab opens associated with `path`
        // but seeded with the backup text and left dirty, so Save
        // flushes the recovered edits. The two "changed externally"
        // flags route their warnings through `deferred_dialogs`,
        // surfaced by the `drain_shell` at the end of this function.
        SessionRestoreEntry::DirtyFromBackup {
            path,
            text,
            view,
            folds,
            encoding,
            eol,
            disk_changed_externally,
            backup_modified_externally,
            lang,
            pinned,
            color,
        } => {
            with_state(|st| {
                let (shell, mut ui) = st.split();
                let idx = shell.restore_dirty_with_text(
                    &mut ui,
                    path,
                    text,
                    view,
                    folds,
                    encoding,
                    eol,
                    disk_changed_externally,
                    backup_modified_externally,
                    lang,
                    pinned,
                );
                shell.set_tab_color(idx, color);
            });
        }
    }
}

/// Reopen last session's files, then the command-line path if given.
///
/// A path on the command line is opened *after* the session so it ends
/// up active — the same precedence Win32 uses, and what a user typing
/// `codepp file.txt` expects.
fn restore_session(initial_path: Option<PathBuf>) {
    let entries = with_state(|st| st.shell.load_session_entries()).unwrap_or_default();
    for entry in entries {
        restore_entry(entry);
    }
    // Restore which tab was in front. Every entry now pushes exactly one
    // tab in session order — `OpenFile` synchronously (its load lands
    // later), the backup variants synchronously with their text — so the
    // persisted active index maps straight across, the same resolution
    // Win32 uses. (This backend previously matched by path because it
    // skipped the backup variants and the resulting index shift was
    // silent; with nothing skipped that workaround is gone, and it also
    // never handled an untitled active tab, which has no path to match.)
    // A rare unreadable-backup drop in `load_session_entries` can still
    // shift it, so bounds-check and fall back to the last-restored tab,
    // exactly as Win32 does.
    if let Some(idx) = with_state(|st| st.shell.session_active_index()).flatten() {
        with_state(|st| {
            if idx < st.shell.tabs.len() {
                st.shell.active_tab = Some(idx);
            } else {
                tracing::warn!(
                    session_active = idx,
                    restored = st.shell.tabs.len(),
                    "session.xml active index out of range; using last-restored tab"
                );
            }
        });
    }

    // `codepp file.txt`. Plain `open_file`, not the scratch-replacing
    // variant `menu::open_paths` uses — and that is not the inconsistency
    // it looks like. **There is no scratch buffer here yet:** the `new 1`
    // is seeded by the `!has_tabs` branch *below* this one, so an empty
    // session at this point means zero tabs, not one untitled tab. The
    // replacing variant would find nothing to replace and behave
    // identically, and against a *restored* session the lone-tab gate
    // declines anyway. Kept explicit so a future reader does not "fix"
    // it, and so the invariant it rests on — this open runs before the
    // seed — is written down next to the ordering it depends on.
    if let Some(path) = initial_path {
        if let Some(codepp_shell::OpenFileOutcome::SwitchedToExisting(_)) =
            with_state(|st| st.shell.open_file(path))
        {
            rebind_active_view();
        }
    }
    // Nothing restored and nothing named on the command line: start with
    // a fresh untitled buffer, the "new 1" Win32's `ensure_one_tab`
    // creates. Without this the placeholder document bound at startup has
    // no backing `Tab`, so anything typed into it cannot be saved, backed
    // up, or restored — which is exactly the recovery path this milestone
    // is about.
    let has_tabs = with_state(|st| !st.shell.tabs.is_empty()).unwrap_or(false);
    if !has_tabs {
        with_state(|st| {
            let (shell, mut ui) = st.split();
            shell.new_untitled(&mut ui);
        });
    }
    // Loads are asynchronous: the worker threads wake us when the bytes
    // arrive. Drain once now so anything already queued lands before
    // the first paint.
    drain_shell();
    // And bind the view to whichever tab ended up active. `drain_shell`
    // only rebinds for a load that completes *onto the active tab*, so
    // a restore where the active tab's bytes arrived before the index
    // above was applied would otherwise leave the view showing a
    // different buffer than the strip highlights — the exact
    // active-vs-bound split `Shell::bind_active_view` documents as the
    // most damaging state this crate can produce. Idempotent, so
    // running it when the drain already bound correctly costs nothing.
    // When it does swap documents, the shell puts the view back at the
    // position it kept for the tab (`Tab::view`), the caret the session
    // recorded for a tab restored from a backup; until Phase 5 this
    // backend re-seeded that caret here by hand, for the tab in front only.
    rebind_active_view();
}

/// The editor half of `Shell::open_file_replacing_scratch`'s decision:
/// is the bound Scintilla document *pristine* — empty **and** free of
/// undo history?
///
/// `Shell` owns every model-side term of that decision (a lone untitled
/// tab, not dirty, not renamed, not a crash-recovery restore). This is
/// the one fact it cannot see for itself, and emptiness alone does not
/// answer it: type one character into the startup buffer and undo it,
/// and Scintilla reports `SCI_GETLENGTH == 0` **and** `SCI_CANUNDO == 0`
/// while `SCI_CANREDO == 1` (measured on this backend, not assumed).
///
/// **The redo term is therefore load-bearing rather than defensive.**
/// Written against length and undo alone, this would answer "untouched"
/// for a buffer the user had been working in, and the next File → Open
/// would discard it with no prompt and no undo path. `Tab.text` is not a
/// substitute either — it is refreshed only on load and on save, so for
/// a typed-into buffer it still holds the empty string the tab was
/// created with.
///
/// The twin of `ui_cocoa`'s `editor_is_pristine`; DESIGN.md §7.4.
pub(crate) fn editor_is_pristine(editor: &codepp_editor::EditorHandle) -> bool {
    editor.send(codepp_scintilla_sys::SCI_GETLENGTH, 0, 0) == 0
        && editor.send(codepp_scintilla_sys::SCI_CANUNDO, 0, 0) == 0
        && editor.send(codepp_scintilla_sys::SCI_CANREDO, 0, 0) == 0
}

/// Bind the view to `Shell`'s active tab and retitle the window.
///
/// The binding itself lives in `Shell::bind_active_view` so both
/// backends share one implementation — see its docs for why the two
/// must never disagree. This wrapper exists only to supply the
/// `(shell, ui)` split and refresh the title afterwards.
///
/// **Every `Shell` call that can move `active_tab` without queuing a
/// load must be followed by this.** `Shell::drain` only rebinds when a
/// load *completes*, so the synchronous outcomes — `close_active_tab`,
/// and `open_file` returning `SwitchedToExisting` — leave the view on
/// the previous tab's document unless the UI rebinds itself.
pub(crate) fn rebind_active_view() {
    with_state(|st| {
        let (shell, mut ui) = st.split();
        shell.bind_active_view(&mut ui);
    });
    // The view now holds a different document. Reset the
    // tracking-mode horizontal scroll high-water mark
    // (`view.lineWidthMaxSeen`, shared across every tab bound to this one
    // view and never self-shrinking) so the newly-active tab recomputes
    // its own width on the next paint instead of inheriting the widest
    // line ever seen in a previously-active tab — otherwise switching from
    // a long-line file to a short one leaves a phantom horizontal scroll.
    // See `menu::apply_view_settings` / the setup in `run`.
    with_state(|st| {
        st.editor()
            .send(codepp_scintilla_sys::SCI_SETSCROLLWIDTH, 1, 0);
    });
    after_front_moved();
}

/// What follows the tab in front beside its text, once another is: after a
/// switch of tabs, and after the front goes from one view to the other,
/// which binds nothing.
pub(crate) fn after_front_moved() {
    // Begin/End Select is anchored to a byte position inside the buffer
    // that was active when "Begin" fired; another buffer's bytes are a
    // different sequence entirely, so switching tabs invalidates the
    // arm. Reset before the menu refresh below so both entries paint
    // idle on the new tab.
    with_state(|st| {
        st.select_mark = crate::menu::SelectMarkMode::None;
    });
    crate::menu::refresh_edit_menu();
    refresh_tab_chrome();
    // Point the Document Map's miniature at whatever buffer ended up
    // active. A no-op when the map is hidden; a fresh `with_state` borrow,
    // so it must run after the one above is dropped.
    docmap::sync_to_active_tab();
}

/// Show the "Save file 'NAME' ?" Save / Don't Save / Cancel prompt when
/// the active buffer has unsaved changes, and act on the choice. Returns
/// `true` if the close may proceed (buffer clean, user chose Don't Save,
/// or a requested save succeeded) and `false` if it must be aborted (user
/// chose Cancel, or the save failed / its Save-As chooser was cancelled).
///
/// This mirrors Win32's `handle_close_active_tab_inner` gate. Both GTK
/// close paths funnel through [`close_active_tab`] with the target tab
/// already active (see [`close_tab_in`]), so sampling the *active*
/// buffer is correct for a tab-strip close as much as a menu close.
fn confirm_discard_active() -> bool {
    // Sample under a brief borrow, dropped before the modal runs: the
    // dialog spins its own main loop that re-enters our handlers, and a
    // live borrow at that point would make `with_state` decline.
    //
    // The "dirty" test ORs the live `SCI_GETMODIFY` bit against the
    // cached `Tab.dirty` for the same reason Win32 does — an externally
    // removed file flips `Tab.dirty` without the Scintilla doc being
    // touched, and closing then must still guard the only surviving copy.
    let sample = with_state(|st| {
        st.shell.active().map(|tab| {
            let name = codepp_shell::tab_display_name(tab);
            let has_path = tab.path.is_some();
            let has_pending_load = tab.pending_load.is_some();
            let editor = st.editor();
            let dirty = editor.send(codepp_scintilla_sys::SCI_GETMODIFY, 0, 0) != 0 || tab.dirty;
            // A tab that stays open in the other view loses nothing with its
            // place here, so nothing is asked, as in Notepad++.
            let dirty = dirty && !st.shell.close_keeps_buffer();
            let length = editor.send(codepp_scintilla_sys::SCI_GETLENGTH, 0, 0);
            (tab.id, name, has_path, has_pending_load, dirty, length)
        })
    });
    let Some(active) = sample else {
        // Borrow unavailable — a re-entrant call we do not expect here.
        // Abort rather than guess at a buffer's dirty state and risk
        // discarding it.
        return false;
    };
    let Some((prompted, name, has_path, has_pending_load, dirty, length)) = active else {
        // No active tab: nothing to guard, and the close is a no-op.
        return true;
    };
    // Data-loss safeguard, verbatim from Win32: a tab whose async load is
    // still in flight shows an empty buffer the user has not seen, so its
    // "dirty" bit is a lazy-populate artefact, not an edit — never prompt
    // to write it over the real file. And an untitled buffer the user
    // typed-then-erased reports modified but has nothing to save.
    if !(dirty && !has_pending_load && (has_path || length > 0)) {
        return true;
    }
    let response = save_confirm_dialog(&name);
    // The answer is about the tab the prompt named. The dialog's loop runs
    // plugin code — a plugin's timer, say — and a switch made there moves
    // the tab in front, so acting on the answer then would save or close a
    // buffer nobody asked about: Don't Save would discard its edits. The
    // close's freeze holds off a worker's drain, not that. Win32 looks
    // again at the same two places (`active_tab_is`). Refused rather than
    // asked again: the tab the user answered for is not the one in front,
    // and a second prompt on top of a plugin's switch would ask about a
    // close nobody requested.
    if !active_tab_is(prompted) {
        tracing::warn!(
            prompted,
            "close: the prompted tab is no longer in front after the save prompt; refusing"
        );
        return false;
    }
    match response {
        // Discard the edits and proceed; the doc is freed on close.
        gtk::ResponseType::No => true,
        gtk::ResponseType::Yes => {
            // Save via the core of the Save / Save As menu items: it saves
            // a titled buffer in place, routes an untitled one through the
            // Save As chooser, and shows its own sanitized error dialog on
            // failure. The core, not the menu item, because the item then
            // delivers what the save queued, which would run more plugin
            // code between this prompt and the close it gates; the close
            // delivers it instead. Then look at the buffer again: unsaved
            // work still there means the save failed or its chooser was
            // cancelled, and the close must abort so nothing is lost.
            crate::menu::save_active();
            // The save tells the plugins `NPPN_FILEBEFORESAVE` and can run
            // a chooser, whose loop runs plugin code too: look again before
            // the reading below is taken to describe the prompted tab.
            if !active_tab_is(prompted) {
                tracing::warn!(
                    prompted,
                    "close: the prompted tab is no longer in front after the save; refusing"
                );
                return false;
            }
            // The modify bit alone is not enough. A buffer restored from
            // its recovery backup sits at its save point, its unsaved state
            // held in the shell's restore marker, which only a save that
            // wrote it releases: read by the bit alone, it was taken for
            // saved after a cancelled chooser or a failed write, and closed
            // with its text lost. Cocoa's close prompt reads both
            // (`active_dirty`).
            matches!(
                with_state(|st| {
                    st.editor().send(codepp_scintilla_sys::SCI_GETMODIFY, 0, 0) != 0
                        || st.shell.is_unsaved_restore(prompted)
                }),
                Some(false)
            )
        }
        // Cancel, the window's close button, or any unexpected response:
        // abort the close and leave the buffer open.
        _ => false,
    }
}

/// The "Save file 'NAME' ?" three-way prompt. Title `Save`, question icon
/// (matching Win32's `MB_ICONQUESTION`), buttons Save / Don't Save /
/// Cancel — the GTK sibling of Win32's `show_save_confirm_dialog`,
/// wording matched verbatim so muscle memory carries across platforms
/// (DESIGN.md §7.5).
fn save_confirm_dialog(name: &str) -> gtk::ResponseType {
    let parent = with_state(|st| st.window.clone());
    let dialog = gtk::MessageDialog::new(
        parent.as_ref(),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        gtk::MessageType::Question,
        gtk::ButtonsType::None,
        // `name` is `tab_display_name` output, already sanitized — the
        // control chars that could forge extra dialog lines are gone.
        &format!("Save file '{name}' ?"),
    );
    // Titlebar caption "Save", matching Win32's `MessageBoxW` title.
    dialog.set_title("Save");
    dialog.add_button("_Cancel", gtk::ResponseType::Cancel);
    dialog.add_button("_Don't Save", gtk::ResponseType::No);
    dialog.add_button("_Save", gtk::ResponseType::Yes);
    dialog.set_default_response(gtk::ResponseType::Yes);
    let response = dialog.run();
    // SAFETY: created here and never handed out — see `message_dialog`.
    unsafe {
        dialog.destroy();
    }
    response
}

/// Close the active tab, releasing its Scintilla document and rebinding
/// the view. Returns `true` if a tab was closed, and `false` when none
/// was: the user aborted at the save prompt (Cancel, or a failed or
/// cancelled save), the tab the prompt was about left the front while it
/// was up, or a plugin moved the front from inside
/// `NPPN_FILEBEFORECLOSE`, so the announced tab was not closed. Close All
/// and Close Multiple rely on the return value to stop, rather than go on
/// prompting.
///
/// The release is not optional: documents are reference-counted, and
/// `SCI_CREATEDOCUMENT` hands back a reference Code++ owns. Dropping the
/// tab without `SCI_RELEASEDOCUMENT` leaks the whole buffer for the rest
/// of the process. Order matters — release *before* rebinding, while the
/// view still holds its own implicit reference, so the document cannot
/// be freed out from under the view mid-call.
///
/// Closing the *last* tab restores the "always at least one tab"
/// invariant by opening a fresh "new 1" via `new_untitled` (Win32's
/// `ensure_one_tab`), not a tab-less placeholder — see the inline comment
/// at that branch for why, and for the refcount hand-off between the
/// just-released doc and the new tab's document.
pub(crate) fn close_active_tab() -> bool {
    let mut closed = false;
    {
        // Freeze shell drains for the whole close. The data-loss gate
        // below runs a modal that spins a nested main loop; without this a
        // worker wake dispatched there could move `active_tab` off the
        // buffer the user is deciding about (see `drain_shell`). The guard
        // lifts on scope exit — including a panic in the confirm handler —
        // so the flush below always runs unfrozen.
        let _freeze = DrainFreeze::new();

        // Data-loss gate: prompt before discarding unsaved edits. Cancel
        // (or a failed save) aborts the close entirely.
        if confirm_discard_active() {
            // Announce the close to plugins first. `NPPN_FILEBEFORECLOSE`
            // is delivered here, with no `with_state` borrow held and the
            // tab still in `shell.tabs`, so a plugin's `beNotified` can
            // resolve `NPPM_GETFULLPATHFROMBUFFERID(id)` — the contract
            // Notepad++ plugins are written against, and one the deferred
            // queue cannot honour because by the time it drains the tab
            // is gone. After the save prompt, where N++ fires it: a Cancel
            // above means nothing closes and nothing is announced. The
            // close below then closes exactly the announced tab — its id
            // travels in the value, not in shell state, because a plugin
            // can run a complete nested close from inside its handler —
            // or nothing if that tab is no longer the active one.
            let closed_doc = with_state(|st| st.shell.begin_close_active_tab())
                .flatten()
                .and_then(|announced| {
                    plugin::deliver_sync(&announced);
                    with_state(|st| {
                        st.shell
                            .close_announced_tab(&announced)
                            .map(|c| c.scintilla_doc)
                    })
                });
            // `Some(Some(_))` is the one outcome in which a tab closed:
            // `close_announced_tab` refuses when a plugin moved the front
            // from inside the announcement.
            if let Some(Some(doc)) = closed_doc {
                closed = true;
                if doc != 0 {
                    with_state(|st| {
                        st.editor()
                            .send(codepp_scintilla_sys::SCI_RELEASEDOCUMENT, 0, doc);
                    });
                }
            }
            // Closing the *last* tab must leave a fresh "new 1" untitled
            // buffer, not a tab-less placeholder document. A placeholder
            // with no backing `Tab` is the "null" state: the tab strip
            // (which paints from `shell.tabs`) collapses to nothing, and
            // because nothing tracks the buffer, typing into it and hitting
            // Ctrl+W discards the edits with no Save prompt. `new_untitled`
            // creates a real, tracked, saveable tab — the GTK equivalent of
            // Win32's `ensure_one_tab`. (No document leak: the new doc is
            // owned by the new `Tab` and released when that tab is itself
            // closed through the release path above.)
            let has_active = with_state(|st| st.shell.active_tab.is_some()).unwrap_or(false);
            if !has_active {
                with_state(|st| {
                    let (shell, mut ui) = st.split();
                    shell.new_untitled(&mut ui);
                });
            }
            // Bind the view to whatever tab is now active — the surviving
            // tab, or the "new 1" just created. `rebind_active_view` also
            // repoints the Document Map's miniature, so it stops showing the
            // just-closed file and follows the now-active (empty) buffer.
            rebind_active_view();
        }
    }

    // Unfrozen now: flush anything a worker completed while the modal held
    // the main loop, applied against the post-close state. If this close
    // was itself nested inside another (a future Close All), an outer
    // freeze is still held and this drain defers to the outer flush.
    drain_shell();
    closed
}

/// Whether the tab in front is still the one with buffer id `id`, read
/// under a fresh borrow: what a caller uses to look again at a tab it
/// sampled before a nested main loop ran plugin code. `false` when
/// another tab is in front, when none is, or when the state cannot be
/// read — every case in which acting on the sample would act on the wrong
/// buffer. Win32's `active_tab_is`.
pub(crate) fn active_tab_is(id: i32) -> bool {
    with_state(|st| st.shell.active().is_some_and(|t| t.id == id)).unwrap_or(false)
}

/// [`active_tab_is`], in `pane`.
pub(crate) fn is_in_front(pane: Pane, id: i32) -> bool {
    with_state(|st| st.shell.front_pane() == pane).unwrap_or(false) && active_tab_is(id)
}

/// Snapshot the window's current size + maximized state into the shell's
/// cached geometry, which [`save_session`](codepp_shell::Shell::save_session)
/// then persists. Called continuously as the window changes (from the
/// `configure-event` / `window-state-event` handlers — the GTK analogue of
/// Win32's `WM_SIZE` / maximize handler) *and* once more right before each
/// save, alongside [`dock::sync_to_shell`] / [`workspace::sync_to_shell`]
/// / [`docmap::sync_to_shell`].
///
/// When maximized, `window.size()` reports the *maximized* extent, which
/// must not be stored as the restored size. Keep the last non-maximized
/// width/height already in the shell (kept current by the resize handler)
/// so un-maximizing after a maximized restart returns to a sensible
/// window — the same split Win32's `GetWindowPlacement` makes, and exactly
/// what `WindowGeometry`'s doc prescribes ("show maximized while still
/// using width/height as the un-maximize fallback").
fn sync_window_geometry_to_shell() {
    // A "Restore Default Window Size" reset is settling: its
    // `unmaximize`/`resize`/`move_` requests fire `configure-event` /
    // `window-state-event` asynchronously, and one captured mid-settle
    // would overwrite the known-good default the reset just persisted with
    // a transitional value — silently defeating the recovery if a save
    // lands in that window. Freeze capture until the WM settles (see
    // [`restore_default_window_size`]).
    if WINDOW_RESET_SETTLING.with(Cell::get) {
        return;
    }
    with_state(|st| {
        let prev = st.shell.saved_window_geometry().unwrap_or_default();
        let geom = window_geometry_to_persist(
            st.window.is_maximized(),
            st.window.size(),
            st.window.position(),
            prev,
        );
        st.shell.set_window_geometry(geom);
    });
}

/// Decide the [`WindowGeometry`](codepp_core::WindowGeometry) to persist
/// from the window's current state. Pure (no GTK) so the
/// maximized-preserves-restored rule is unit-testable without a display.
///
/// - Not maximized (realized): store the current `size` + `position`.
///   `position` is stored verbatim — it may be negative (a monitor left
///   of the primary), so unlike size it is *not* positive-filtered.
/// - Not maximized but an unrealized / bogus `(0, 0)` size: keep `prev`
///   rather than overwriting good geometry with garbage.
/// - Maximized: keep `prev`'s restored size + position (the live
///   size/position report the maximized extent, not the un-maximize
///   fallback) and flag it.
fn window_geometry_to_persist(
    maximized: bool,
    size: (i32, i32),
    position: (i32, i32),
    prev: codepp_core::WindowGeometry,
) -> codepp_core::WindowGeometry {
    if maximized {
        // Carry the previous restored size + position forward as the
        // un-maximize fallback. Width/height are positive-filtered as
        // defence against a corrupt session.xml; x/y may legitimately be
        // negative, so they pass through unfiltered (the on-restore
        // monitor check validates them).
        codepp_core::WindowGeometry {
            width: prev.width.filter(|&w| w > 0),
            height: prev.height.filter(|&h| h > 0),
            x: prev.x,
            y: prev.y,
            maximized: true,
        }
    } else if size.0 > 0 && size.1 > 0 {
        codepp_core::WindowGeometry {
            width: Some(size.0),
            height: Some(size.1),
            x: Some(position.0),
            y: Some(position.1),
            maximized: false,
        }
    } else {
        // Not-yet-realized window reports (0, 0); don't clobber the good
        // geometry we already hold.
        codepp_core::WindowGeometry {
            maximized: false,
            ..prev
        }
    }
}

/// Persist the session. Safe to call repeatedly. The autosave timer
/// calls it, and so does a quit request that has to wait
/// ([`request_quit`]), so that a process killed while it waits loses
/// nothing.
///
/// A no-op once [`quit`] has begun, as Cocoa's is. The quit captures the
/// state it saves first and pins the dock layout, so an autosave tick
/// landing in a plugin's shutdown handler's nested main loop must not
/// re-capture what the handler has changed since.
///
/// Nothing either while a plugin runs inside a notification of
/// Scintilla's document, which the save would take off the view for a
/// moment for each other modified tab. The next tick saves.
pub(crate) fn save_session_now() {
    if QUITTING.with(Cell::get) || document_is_notifying() {
        return;
    }
    capture_ui_state_to_shell();
    persist_session();
}

/// The autosave's quit check, pinned in the source because what it
/// prevents needs a plugin's shutdown handler running a nested main loop,
/// or a stalled main loop, to reproduce.
#[cfg(test)]
mod autosave_guard {
    use crate::source_scan::{
        block_after, code_only, fn_body, occurs_at_depth_one, strip_test_modules,
    };

    #[test]
    fn the_autosave_stops_once_the_quit_has_begun() {
        let lib = strip_test_modules(&code_only(include_str!("lib.rs")));
        let body = fn_body(&lib, "save_session_now");
        let gate = "if QUITTING.with(Cell::get) || document_is_notifying() {";
        assert!(
            occurs_at_depth_one(&body, gate)
                && occurs_at_depth_one(&block_after(&body, gate), "return;"),
            "the autosave no longer stops once the quit has begun"
        );
        let check = body.find(gate).expect("checked above");
        let capture = body
            .find("capture_ui_state_to_shell(")
            .expect("the autosave captures the UI state");
        assert!(
            check < capture,
            "the quit check must come before the autosave touches anything"
        );
    }
}

/// Snapshot the live dock layout, workspace-panel and window state into
/// the shell, so `save_session` carries the current arrangement / root /
/// visibility / width / window geometry — the same "sync right before
/// every save" discipline `ui_win32` follows.
fn capture_ui_state_to_shell() {
    dock::sync_to_shell();
    workspace::sync_to_shell();
    docmap::sync_to_shell();
    sync_window_geometry_to_shell();
}

/// Write the session the shell holds to disk, as it stands.
fn persist_session() {
    with_state(|st| {
        let (shell, mut ui) = st.split();
        if let Err(err) = shell.save_session(&mut ui) {
            tracing::warn!(?err, "session save failed");
        }
    });
}

thread_local! {
    /// Set once [`quit`] has begun. See there.
    static QUITTING: Cell<bool> = const { Cell::new(false) };
    /// Set by [`request_quit`] when a quit is asked for, and withdrawn
    /// only if the source that runs it cannot be attached. See there.
    static QUIT_REQUESTED: Cell<bool> = const { Cell::new(false) };
    /// Set directly before `run` enters `gtk::main`. Before then an event
    /// reaches the window only through a main loop some plugin runs
    /// during the startup restore.
    static MAIN_LOOP_RUNNING: Cell<bool> = const { Cell::new(false) };
}

/// Whether [`quit`] has begun — for the paths outside this module that
/// must tell plugins nothing more once it has, such as the dock's
/// `DMN_*` notifications.
pub(crate) fn quitting() -> bool {
    QUITTING.with(Cell::get)
}

/// Whether the host has been asked to quit: the request is waiting to
/// run ([`request_quit`]), or the quit has begun.
///
/// A load pass stops at its next step once this holds: no further
/// plugin is loaded, no further load-time notification is sent and no
/// restored panel's command runs. The rest of the app stays live while
/// a quit waits: the drain, the autosave, dialogs and plugin commands
/// carry on until [`quitting`], except the commands of plugins a stopped
/// pass loaded, which `plugin::on_plugin_command` refuses once that pass
/// has returned.
pub(crate) fn quit_requested() -> bool {
    QUIT_REQUESTED.with(Cell::get) || QUITTING.with(Cell::get)
}

/// Whether a quit has been asked for and is waiting to run — asked for,
/// not yet begun. See [`request_quit`].
fn quit_waiting() -> bool {
    QUIT_REQUESTED.with(Cell::get) && !QUITTING.with(Cell::get)
}

/// What the window title ends with while a quit waits for the code
/// below it ([`refresh_tab_chrome`]). The title rather than the status
/// bar: the status bar's free part is a few characters wide at the
/// default window size, and a plugin can write over any of its parts.
const QUIT_WAITING_TITLE: &str = " — closing once the task in progress finishes";

/// Ask to quit — what the window's close and File → Exit do.
///
/// The quit never runs here. Once the main loop runs, it is handed to a
/// source that only Code++'s own loop can dispatch
/// ([`attach_at_top_level`]), so it runs after whatever called this has
/// returned, with nothing of anyone else's left below it. A plain close,
/// made from Code++'s own loop, quits one loop iteration later. The
/// cases this exists for are the others:
///
///   * Inside a main loop of someone else's — a plugin command that shows
///     a window and runs `gtk_main` until it closes, say — the quit's
///     `gtk::main_quit` would end *that* loop rather than Code++'s, which
///     would then run on with the quit latched: nothing could close it
///     again. And `NPPN_SHUTDOWN` would reach a plugin whose call is
///     still running.
///   * Inside a plugin's own code — a host call into it (`setInfo`, a
///     command, a notification), or a GTK handler of its own that
///     synthesises a close — the plugin still has its call to finish, and
///     one still loading is not yet among the plugins the quit tells.
///   * Before `run` has started the main loop, an event can only arrive
///     through a loop a plugin runs during the startup restore. There is
///     no source to attach then: the restore stops at its next step, and
///     `run` quits once it has returned.
///
/// When the host can see that the quit will wait ([`quit_will_wait`]), the
/// request also saves the session at once — so a process killed while it
/// waits loses no more than the autosave interval, the autosave running
/// on meanwhile — and the window title says why the window is still
/// there. A second request, while one waits or once the quit has begun,
/// does nothing.
///
/// The order is load-bearing. The source is attached before anything that
/// could panic, and the two best-effort steps run at boundaries of their
/// own, so no failure can leave a request recorded with nothing to run it
/// — every later close would return at the first line.
pub(crate) fn request_quit() {
    if quit_requested() {
        return;
    }
    QUIT_REQUESTED.with(|requested| requested.set(true));
    let running = MAIN_LOOP_RUNNING.with(Cell::get);
    if running && !attach_at_top_level(None, quit) {
        // Not reachable — see `attach_at_top_level` — but a request with
        // no source to run it would make every later close return at
        // once, so it is withdrawn and the next close tries again.
        QUIT_REQUESTED.with(|requested| requested.set(false));
        return;
    }
    let depth = glib::main_depth();
    let plugin_on_stack = codepp_plugin_host::calling_plugin().is_some();
    if quit_will_wait(running, depth, plugin_on_stack) {
        tracing::info!(
            running,
            depth,
            plugin_on_stack,
            "quit asked for inside code that has not returned; it runs once that code has"
        );
        crate::at_callback_boundary("lib:request_quit:save", (), save_session_now);
        crate::at_callback_boundary("lib:request_quit:title", (), refresh_tab_chrome);
    }
}

/// Whether a quit asked for now will wait for code below the request
/// that the host can see: a nested main loop (dispatch depth above 1), a
/// host call into a plugin, or — before `run` starts the main loop — the
/// startup restore. A plain close from Code++'s own loop does not: the
/// top-level source runs it as soon as the handler returns. A plugin's
/// own GTK handler is the one case the host cannot see; the source makes
/// its quit wait all the same. See [`request_quit`].
fn quit_will_wait(main_loop_running: bool, depth: i32, plugin_on_stack: bool) -> bool {
    !main_loop_running || depth > 1 || plugin_on_stack
}

/// [`TopLevelSource`]'s priority: above every priority `GLib` names, so in
/// the round where it becomes ready no other source is dispatched ahead
/// of it. One that was could start a nested loop and keep it waiting —
/// `dispatch` declines at that depth — round after round.
const TOP_LEVEL_PRIORITY: std::ffi::c_int = glib::ffi::G_PRIORITY_HIGH * 10;

/// A `GSource` that runs `action` the next time Code++'s outermost main
/// loop iterates — never from inside a nested one — and then goes away.
#[repr(C)]
struct TopLevelSource {
    /// `GLib`'s own part. It must come first: the `*mut GSource` `GLib` hands
    /// the callbacks is then a `*mut TopLevelSource`.
    base: glib::ffi::GSource,
    /// What to run. `Option` because `g_source_new` zero-fills, and a
    /// zeroed `fn()` would be an invalid value until written.
    action: Option<fn()>,
}

// The layout `attach_at_top_level` and `top_level_dispatch` rely on,
// checked by the compiler rather than by the comment above: `GLib`'s
// header first, and room after it for `action`.
const _: () = assert!(std::mem::offset_of!(TopLevelSource, base) == 0);
const _: () =
    assert!(std::mem::size_of::<TopLevelSource>() > std::mem::size_of::<glib::ffi::GSource>());

/// The [`TopLevelSource`] callbacks. `GLib` never writes through the
/// pointer `g_source_new` takes, so a `static` will do — glib-rs makes
/// its own sources the same way.
static TOP_LEVEL_FUNCS: glib::ffi::GSourceFuncs = glib::ffi::GSourceFuncs {
    prepare: Some(top_level_prepare),
    check: None,
    dispatch: Some(top_level_dispatch),
    finalize: None,
    closure_callback: None,
    closure_marshal: None,
};

/// Attach a [`TopLevelSource`] that runs `action` to `context` — `None`
/// for the global default context, the one Code++'s main loop runs
/// ([`context_ptr`]). Returns whether it is attached.
pub(crate) fn attach_at_top_level(context: Option<&glib::MainContext>, action: fn()) -> bool {
    let context = context_ptr(context);
    // SAFETY: `g_source_new` allocates and zero-fills a block of the size
    // asked for, with GLib's header at its start — the `#[repr(C)]` layout
    // above, checked at compile time — so writing `action` stays inside
    // it. The funcs are a `static`, alive for as long as any source made
    // from them, and the name a `'static` C string. `g_source_attach`
    // takes its own reference, so the one `g_source_new` gave us is
    // dropped at once, as glib-rs's own sources do.
    let id = unsafe {
        let source = glib::ffi::g_source_new(
            std::ptr::addr_of!(TOP_LEVEL_FUNCS).cast_mut(),
            std::mem::size_of::<TopLevelSource>() as std::ffi::c_uint,
        );
        std::ptr::addr_of_mut!((*source.cast::<TopLevelSource>()).action).write(Some(action));
        glib::ffi::g_source_set_priority(source, TOP_LEVEL_PRIORITY);
        glib::ffi::g_source_set_name(source, c"Code++ quit at the top level".as_ptr());
        let id = glib::ffi::g_source_attach(source, context);
        glib::ffi::g_source_unref(source);
        id
    };
    if id == 0 {
        // `GLib` refuses only a source already attached or destroyed,
        // which a source made a line above cannot be.
        tracing::error!("could not attach the source that runs the quit");
    }
    id != 0
}

/// The context `g_source_attach` is given: null for `None`, which `GLib`
/// takes as the global default context — the one `gtk_main` iterates on
/// the main thread — whatever thread-default context a plugin may have
/// pushed.
fn context_ptr(context: Option<&glib::MainContext>) -> *mut glib::ffi::GMainContext {
    use glib::translate::ToGlibPtr;
    context.map_or(std::ptr::null_mut(), |context| context.to_glib_none().0)
}

/// [`TopLevelSource`]'s readiness: ready only while the outermost loop
/// prepares.
///
/// `g_main_depth` counts the dispatches on this thread's stack. A loop
/// that is itself outside any dispatch — once `run` has started it,
/// Code++'s own `gtk_main` — prepares at 0; a loop run from inside a
/// callback prepares at 1 or more. Not ready means no timeout either, so
/// a nested loop neither polls nor spins on it. It reads one integer and
/// writes one: nothing here can panic across the FFI.
unsafe extern "C" fn top_level_prepare(
    _source: *mut glib::ffi::GSource,
    timeout: *mut std::ffi::c_int,
) -> glib::ffi::gboolean {
    // SAFETY: GLib passes a valid out-pointer for the source's timeout.
    unsafe { timeout.write(-1) };
    glib::ffi::gboolean::from(glib::main_depth() == 0)
}

/// [`TopLevelSource`]'s dispatch: run the action if, and only if, the
/// outermost loop is the one dispatching.
///
/// `prepare` alone is not enough. `GLib` marks a source ready in `prepare`
/// and clears the mark only when it dispatches it; if a source ahead of
/// this one in the same round runs a nested loop, that loop finds this
/// one still marked, skips its `prepare`, and dispatches it from inside.
/// So the depth is checked again: anything but 1 — directly under the
/// outermost loop — keeps the source, and with the mark now cleared the
/// nested loop's next `prepare` answers for itself rather than spinning.
unsafe extern "C" fn top_level_dispatch(
    source: *mut glib::ffi::GSource,
    _callback: glib::ffi::GSourceFunc,
    _user_data: glib::ffi::gpointer,
) -> glib::ffi::gboolean {
    if glib::main_depth() != 1 {
        return glib::ffi::G_SOURCE_CONTINUE;
    }
    // SAFETY: the source GLib is dispatching is one `attach_at_top_level`
    // made, so it is a `TopLevelSource`, and it is alive while dispatched.
    let action = unsafe { (*source.cast::<TopLevelSource>()).action };
    if let Some(action) = action {
        crate::at_callback_boundary("lib:top_level_source", (), action);
    }
    glib::ffi::G_SOURCE_REMOVE
}

/// Behave as though [`quit`] had begun until the returned guard drops —
/// for the display scenarios, which cannot run the real one: it ends the
/// main loop.
#[cfg(test)]
pub(crate) fn pretend_quitting() -> PretendQuitting {
    QUITTING.with(|quitting| quitting.set(true));
    PretendQuitting
}

/// See [`pretend_quitting`].
#[cfg(test)]
pub(crate) struct PretendQuitting;

#[cfg(test)]
impl Drop for PretendQuitting {
    fn drop(&mut self) {
        QUITTING.with(|quitting| quitting.set(false));
    }
}

/// Leave the application: tell the plugins, save the session, end the
/// main loop. The one way out, and it runs once. The window's close and
/// File → Exit reach it through [`request_quit`], which leaves it to run
/// with nothing but Code++'s own main loop below: from the source it
/// attaches, when that loop next iterates, or from `run` after the
/// startup restore — never from inside a handler, a nested loop or a
/// plugin call.
///
/// The order is Win32's `notify_plugins_of_shutdown` followed by its
/// `WM_DESTROY` save, and each step matters:
///
///   1. The UI's state is captured into the shell *first*, and the dock
///      layout then pinned (`dock::freeze_session`), so the saved
///      arrangement is the one the user left — not whatever a plugin
///      hides or shows from its shutdown handler. A plugin panel open at
///      quit comes back open.
///   2. `NPPN_BEFORESHUTDOWN` then `NPPN_SHUTDOWN`, while the plugins'
///      panels still exist, with no borrow held — so a plugin saving its
///      settings can ask the host where to put them
///      (`NPPM_GETPLUGINSCONFIGDIR`) and is answered. Win32 declines those
///      questions, because its teardown cannot drop its borrow first; this
///      one can. A dialog a handler queues is dropped rather than shown.
///   3. The session is saved as captured, and the main loop told to end.
///
/// Each step runs at its own boundary, so a panic in one cannot skip the
/// save or leave the loop running with nothing left to quit it from.
pub(crate) fn quit() {
    if QUITTING.with(|q| q.replace(true)) {
        return;
    }
    crate::at_callback_boundary("lib:quit:capture", (), capture_ui_state_to_shell);
    // Outside the capture's boundary, so it holds even if the capture
    // panicked: either way a plugin's shutdown handler must not get to
    // change what is saved. Setting a flag cannot panic itself.
    dock::freeze_session();
    crate::at_callback_boundary("lib:quit:notify", (), plugin::notify_shutdown);
    crate::at_callback_boundary("lib:quit:save", (), persist_session);
    // Only from inside a loop. A quit begun before `run` starts one would
    // make gtk-rs panic in a debug build and do nothing in a release one;
    // `run` checks `quitting()` and starts no loop instead. `main_quit`
    // ends only the innermost `gtk_main`, which is Code++'s own here:
    // `request_quit` never runs this from inside another.
    if gtk::main_level() > 0 {
        gtk::main_quit();
    }
}

/// What the quit relies on, pinned in the source because each property
/// goes wrong only while a plugin runs a nested main loop: in its shutdown
/// handler, or in a command the startup restore runs. Every quit check in
/// this crate reads `QUITTING`, so [`quit`] raises it before anything
/// else, and before any plugin hears of the quit. A close must never let
/// GTK destroy the window under a running quit, and must be wired before
/// the startup restore can run a plugin's loop. The main loop must not
/// start once a quit has begun, since nothing would end it. Cocoa pins
/// its own quit's order the same way.
#[cfg(test)]
mod quit_guard {
    use crate::source_scan::{
        block_after, code_only, depth_one_position, fn_body, occurs_at_depth_one, production_code,
        strip_test_modules,
    };

    fn lib() -> String {
        strip_test_modules(&code_only(include_str!("lib.rs")))
    }

    /// `quit`'s body with its layout taken out: runs of whitespace become
    /// one space, and a trailing comma before `)` goes. A longer boundary
    /// label makes rustfmt wrap a step's call with a trailing comma, which
    /// must not read as the step being gone.
    fn quit_body(lib: &str) -> String {
        fn_body(lib, "quit")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .replace(", )", ")")
    }

    #[test]
    fn the_quit_raises_its_flag_before_anything_else() {
        let lib = lib();
        let body = quit_body(&lib);
        let raise = "if QUITTING.with(|q| q.replace(true)) {";
        assert!(
            body.trim_start_matches('{').trim_start().starts_with(raise),
            "`quit` must raise `QUITTING` as its first statement, spelled `{raise}`: \
             every quit check reads it"
        );
        assert!(
            occurs_at_depth_one(&block_after(&body, raise), "return;"),
            "a quit already under way must make a second one return at once"
        );
        assert_eq!(
            body.matches("return").count(),
            1,
            "the quit must run every step once begun: its only return is a second quit's"
        );
        let end_loop = "if gtk::main_level() > 0 {";
        let steps = [
            "capture_ui_state_to_shell);",
            "dock::freeze_session();",
            "plugin::notify_shutdown);",
            "persist_session);",
            end_loop,
        ];
        let at: Vec<usize> = steps
            .iter()
            .map(|step| {
                assert!(
                    occurs_at_depth_one(&body, step),
                    "the quit no longer runs `{step}` as a statement of its own"
                );
                body.find(step).expect("checked above")
            })
            .collect();
        assert!(
            at.windows(2).all(|pair| pair[0] < pair[1]),
            "the quit's steps are out of order: {steps:?} at {at:?}"
        );
        assert!(
            occurs_at_depth_one(&block_after(&body, end_loop), "gtk::main_quit();"),
            "the quit no longer ends the main loop it runs in"
        );
        assert_eq!(
            production_code().matches("main_quit").count(),
            1,
            "only the quit may end the main loop: anything else ending it skips the save \
             and the plugins' shutdown notice, or calls it outside a loop"
        );
    }

    #[test]
    fn deferred_dialogs_are_dropped_once_the_quit_has_begun() {
        let lib = lib();
        let body = fn_body(&lib, "present_deferred_dialogs");
        let gate = "if QUITTING.with(Cell::get) {";
        assert!(
            occurs_at_depth_one(&body, gate)
                && occurs_at_depth_one(&block_after(&body, gate), "return;"),
            "dialogs queued during the quit must be dropped, not shown"
        );
        let check = body.find(gate).expect("checked above");
        let pump = body.find("pump_dialogs()").expect("the dialogs are pumped");
        assert!(check < pump, "the quit check must come before the pump");
        assert!(
            !body.contains("quit_requested"),
            "dialogs must still be shown while a quit merely waits: the app is live, and a \
             dropped prompt can let the user's next save overwrite a change on disk unasked"
        );
    }

    /// Every whole-word `quit` in production code, as byte offsets. A
    /// whole word, so `request_quit`, `quit_requested`, `main_quit` and
    /// `QUITTING` are other identifiers rather than calls of this one —
    /// and `crate::quit` passed as a value counts, where `"quit();"` would
    /// miss it, and would match inside `request_quit();` besides.
    fn whole_word_quit(src: &str) -> Vec<usize> {
        let ident = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
        src.match_indices("quit")
            .map(|(at, _)| at)
            .filter(|&at| {
                !ident(src[..at].chars().next_back()) && !ident(src[at + 4..].chars().next())
            })
            .collect()
    }

    /// The quit runs from exactly two places, each with nothing of any
    /// plugin's below it: the source `request_quit` attaches, and `run`'s
    /// loop after a close made during the startup restore. A close or an
    /// Exit calling `quit` itself would run it inside a plugin's loop
    /// again — the gap this rule exists to close.
    #[test]
    fn the_quit_runs_only_from_where_nothing_else_is_below_it() {
        let lib = lib();
        let production = production_code();
        let found = whole_word_quit(&production).len();
        let request = fn_body(&lib, "request_quit");
        let main_loop = fn_body(&lib, "run_main_loop");
        assert_eq!(
            production.matches("fn quit(").count(),
            1,
            "one definition of `quit`"
        );
        assert_eq!(
            (
                whole_word_quit(&request).len(),
                whole_word_quit(&main_loop).len()
            ),
            (1, 1),
            "`request_quit` names `quit` only as the source's action, `run_main_loop` \
             only after the startup restore"
        );
        assert_eq!(
            found, 3,
            "`quit` is named somewhere other than its definition, `request_quit` and \
             `run_main_loop`: everything else asks through `request_quit`"
        );
        let close = block_after(&lib, "window.connect_delete_event(|_, _| {");
        assert!(
            occurs_at_depth_one(&block_after(&close, "|| {"), "request_quit();"),
            "the window's close must ask to quit, as a statement of its handler: with \
             `Stop`, a close that skipped it would leave a window nothing can close"
        );
        let menu = strip_test_modules(&code_only(include_str!("menu.rs")));
        assert!(
            menu.contains("(), crate::request_quit);"),
            "File → Exit must ask to quit at its callback boundary"
        );
        // Ctrl+Q has no handler of its own: it is an accelerator of the
        // Exit item, so it asks the way the item does.
        let exit = menu
            .split_once("let exit = hinted_menu_item(")
            .and_then(|(_, rest)| rest.split_once("menu.append(&exit);"))
            .map(|(item, _)| item)
            .expect("the Exit item is built, then appended");
        assert_eq!(
            (
                menu.matches("key::q").count(),
                exit.matches("(key::q, ctrl)").count(),
                exit.matches("exit.add_accelerator(").count(),
            ),
            (1, 1, 1),
            "Ctrl+Q must be bound once, as an accelerator of the Exit item"
        );
        // The item's hint names both keys as text, so both are bound, and
        // neither draws a hint of its own.
        assert!(
            exit.contains("key::F4") && exit.contains("gtk::AccelFlags::empty()"),
            "the Exit item must bind Alt+F4 too, both keys without a visible hint"
        );
    }

    /// `request_quit`'s order: a second request does nothing; then the
    /// request is recorded and, while the main loop runs, handed to the
    /// top-level source — before anything that could panic, so no failure
    /// strands a recorded request with nothing to run it; then, when the
    /// quit will wait, the session is saved and the title updated, each at
    /// a boundary of its own. The quit itself never runs here.
    #[test]
    fn a_quit_request_is_handed_to_the_top_level_source() {
        let lib = lib();
        let body = fn_body(&lib, "request_quit");
        let again = "if quit_requested() {";
        assert!(
            body.trim_start_matches('{').trim_start().starts_with(again)
                && occurs_at_depth_one(&block_after(&body, again), "return;"),
            "a request must first return when one is waiting or the quit has begun"
        );
        for input in [
            "let running = MAIN_LOOP_RUNNING.with(Cell::get);",
            "let depth = glib::main_depth();",
            "let plugin_on_stack = codepp_plugin_host::calling_plugin().is_some();",
        ] {
            assert!(
                occurs_at_depth_one(&body, input),
                "the rule's input `{input}` is gone"
            );
        }
        let waits = "if quit_will_wait(running, depth, plugin_on_stack) {";
        let attach_or_withdraw = "if running && !attach_at_top_level(None, quit) {";
        let steps = [
            "QUIT_REQUESTED.with(|requested| requested.set(true));",
            attach_or_withdraw,
            waits,
        ];
        let at: Vec<usize> = steps
            .iter()
            .map(|step| {
                depth_one_position(&body, step)
                    .unwrap_or_else(|| panic!("`request_quit` no longer runs `{step}`"))
            })
            .collect();
        assert!(
            at.windows(2).all(|pair| pair[0] < pair[1]),
            "`request_quit`'s steps are out of order: {steps:?} at {at:?}"
        );
        let withdraw = block_after(&body, attach_or_withdraw);
        assert!(
            withdraw.split_whitespace().collect::<String>()
                == "{QUIT_REQUESTED.with(|requested|requested.set(false));return;}",
            "while the main loop runs, the request is handed to the top-level source, on \
             the default context, before anything else — and withdrawn if it cannot be"
        );
        let waiting: String = block_after(&body, waits).split_whitespace().collect();
        for step in [
            "crate::at_callback_boundary(,(),save_session_now);",
            "crate::at_callback_boundary(,(),refresh_tab_chrome);",
        ] {
            assert!(
                waiting.contains(step),
                "a waiting quit must run `{step}` at a boundary of its own"
            );
        }
        assert!(
            !waiting.contains("save_session_now();") && !waiting.contains("refresh_tab_chrome();"),
            "the save and the title must not run outside their boundaries"
        );
        // And the title says why the window is still there.
        let chrome = fn_body(&lib, "refresh_tab_chrome");
        assert!(
            occurs_at_depth_one(
                &block_after(&chrome, "if quit_waiting() {"),
                "title.push_str(QUIT_WAITING_TITLE);"
            ),
            "the title must say a quit is waiting"
        );
    }

    #[test]
    fn a_close_never_destroys_the_window_and_no_loop_starts_after_a_quit() {
        let lib = lib();
        let close = block_after(&lib, "window.connect_delete_event(|_, _| {");
        assert!(
            !close.contains("Proceed") && close.matches("glib::Propagation::Stop").count() == 2,
            "the close and its panic fallback must both stop GTK destroying the window"
        );
        let run = fn_body(&lib, "run");
        let wired = run
            .find("connect_session_persistence(")
            .expect("`run` no longer wires the window's close");
        let restore = depth_one_position(&run, "plugin::restore_panel_plugins();")
            .expect("`run` no longer restores plugin panels");
        assert!(
            wired < restore,
            "the close must be wired before the startup restore can run a plugin's loop, \
             or a close there gets GTK's default and destroys the window"
        );
        let enter = depth_one_position(&run, "run_main_loop();")
            .expect("`run` no longer runs the main loop");
        assert!(
            restore < enter,
            "the main loop must start after the startup restore, which a close made inside \
             it waits for"
        );
        assert_eq!(
            production_code().matches("gtk::main();").count(),
            1,
            "Code++ must enter its main loop in one place"
        );
        let main_loop = fn_body(&lib, "run_main_loop");
        let waited = "if quit_requested() {";
        let gate = "if !quitting() {";
        assert!(
            occurs_at_depth_one(&block_after(&main_loop, waited), "quit();"),
            "a close made during the startup restore must quit once the restore returns"
        );
        let quits = depth_one_position(&main_loop, waited).expect("checked above");
        let gate_at = depth_one_position(&main_loop, gate)
            .expect("`run_main_loop` no longer gates the loop on the quit");
        assert!(
            quits < gate_at,
            "that quit must come before the loop's gate, or the loop starts anyway"
        );
        let gated = block_after(&main_loop, gate);
        let running = "MAIN_LOOP_RUNNING.with(|running| running.set(true));";
        assert!(
            gated.split_whitespace().collect::<String>()
                == format!("{{{running}gtk::main();}}").replace(' ', ""),
            "the gate must hold exactly the flag `request_quit` reads and the loop, in that \
             order: the main loop must not start once a quit has begun, nothing would end \
             it, and the flag must say the loop runs from the moment it does"
        );
    }

    /// The top-level source's two callbacks are entries `GLib` calls into
    /// that the callback-boundary scan does not see: it reads closures
    /// handed to `connect_*` and timers. So they are pinned here.
    /// `prepare` must stay free of anything that can panic, and
    /// `dispatch` must check the depth again before the action and run
    /// the action only at a boundary — see their docs for why each.
    #[test]
    fn the_top_level_source_is_shaped_as_documented() {
        let lib = lib();
        let squash = |s: &str| s.split_whitespace().collect::<String>();
        assert_eq!(
            squash(&fn_body(&lib, "top_level_prepare")),
            squash(
                "{ unsafe { timeout.write(-1) }; \
                 glib::ffi::gboolean::from(glib::main_depth() == 0) }"
            ),
            "`prepare` must only report whether the outermost loop is preparing"
        );
        let dispatch = fn_body(&lib, "top_level_dispatch");
        let recheck = "if glib::main_depth() != 1 {";
        assert!(
            dispatch
                .trim_start_matches('{')
                .trim_start()
                .starts_with(recheck)
                && occurs_at_depth_one(
                    &block_after(&dispatch, recheck),
                    "return glib::ffi::G_SOURCE_CONTINUE;"
                ),
            "`dispatch` must first keep the source when a nested loop dispatches it"
        );
        let run = squash(&dispatch);
        assert!(
            run.contains("ifletSome(action)=action{crate::at_callback_boundary(,(),action);}")
                && !run.contains("action()"),
            "`dispatch` must run the action only at a callback boundary"
        );
        assert!(
            squash(&dispatch).ends_with("glib::ffi::G_SOURCE_REMOVE}"),
            "`dispatch` must remove the source once it has run"
        );
        let funcs = squash(&block_after(
            &lib,
            "static TOP_LEVEL_FUNCS: glib::ffi::GSourceFuncs = glib::ffi::GSourceFuncs {",
        ));
        for field in [
            "prepare:Some(top_level_prepare),",
            "check:None,",
            "dispatch:Some(top_level_dispatch),",
        ] {
            assert!(funcs.contains(field), "the source's funcs lost `{field}`");
        }
        let attach = squash(&fn_body(&lib, "attach_at_top_level"));
        for call in [
            "std::mem::size_of::<TopLevelSource>()asstd::ffi::c_uint,",
            "glib::ffi::g_source_set_priority(source,TOP_LEVEL_PRIORITY);",
            "letid=glib::ffi::g_source_attach(source,context);",
            "glib::ffi::g_source_unref(source);",
        ] {
            assert!(attach.contains(call), "`attach_at_top_level` lost `{call}`");
        }
        assert!(
            attach.ends_with("id!=0}"),
            "`attach_at_top_level` must report a source attached as attached: `request_quit` \
             withdraws the request when it reports otherwise, and every close would then do \
             nothing"
        );
        assert!(
            squash(&lib)
                .contains("constTOP_LEVEL_PRIORITY:std::ffi::c_int=glib::ffi::G_PRIORITY_HIGH*10;"),
            "the source must sit above every priority `GLib` names"
        );
    }
}

/// The quit request at run time, without a display: the flags and the
/// rule `request_quit` reads, and [`TopLevelSource`] against `GLib`
/// itself — on a private main context, so in CI too, and through the
/// production funcs, `prepare` and `dispatch`, with only the action the
/// test's own.
#[cfg(test)]
mod quit_request_tests {
    use super::{
        attach_at_top_level, context_ptr, quit_requested, quit_waiting, quit_will_wait, quitting,
        MAIN_LOOP_RUNNING, QUITTING, QUIT_REQUESTED, TOP_LEVEL_PRIORITY,
    };
    use gtk::glib;
    use std::cell::{Cell, RefCell};
    use std::time::Duration;

    thread_local! {
        /// What happened, in order.
        static EVENTS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        /// The outer loop, then the nested one, for the callbacks that
        /// end them.
        static LOOPS: RefCell<Vec<glib::MainLoop>> = const { RefCell::new(Vec::new()) };
    }

    fn log(event: impl Into<String>) {
        EVENTS.with(|events| events.borrow_mut().push(event.into()));
    }

    /// The action under test: note the depth it runs at, and end the
    /// outer loop.
    fn action() {
        log(format!("action at depth {}", glib::main_depth()));
        LOOPS.with(|loops| {
            if let Some(outer) = loops.borrow().first() {
                outer.quit();
            }
        });
    }

    /// A priority as `GLib` numbers it.
    fn priority(value: std::ffi::c_int) -> glib::Priority {
        // SAFETY: a `Priority` is a plain integer, any value of which
        // `GLib` accepts.
        unsafe { glib::translate::from_glib(value) }
    }

    /// Each test runs on a thread of its own, so its thread-locals start as
    /// `run` finds them: nothing requested, nothing begun, no loop yet.
    #[test]
    fn the_quit_flags_start_clear_and_read_as_documented() {
        assert!(
            !MAIN_LOOP_RUNNING.with(Cell::get),
            "no main loop before `run` starts one"
        );
        assert!(
            !quit_requested() && !quit_waiting() && !quitting(),
            "nothing asked for yet"
        );
        QUIT_REQUESTED.with(|requested| requested.set(true));
        assert!(
            quit_requested() && quit_waiting() && !quitting(),
            "a request that waits is requested and waiting, not begun"
        );
        QUITTING.with(|quitting| quitting.set(true));
        assert!(
            quit_requested() && !quit_waiting() && quitting(),
            "a quit under way is requested, and no longer waiting"
        );
        QUIT_REQUESTED.with(|requested| requested.set(false));
        assert!(
            quit_requested() && !quit_waiting(),
            "a quit begun counts as requested on its own: a load pass must stop for it too"
        );
        // Left as found, so the test does not depend on running alone on
        // its thread.
        QUITTING.with(|quitting| quitting.set(false));
    }

    #[test]
    fn a_quit_waits_inside_a_nested_loop_a_plugin_call_or_before_the_loop_starts() {
        // (main loop running, dispatch depth, plugin call on the stack)
        for (running, depth, plugin, waits) in [
            (true, 1, false, false),
            (true, 0, false, false),
            (true, 2, false, true),
            (true, 1, true, true),
            (false, 1, false, true),
            (false, 0, false, true),
        ] {
            assert_eq!(
                quit_will_wait(running, depth, plugin),
                waits,
                "running {running}, depth {depth}, plugin on the stack {plugin}"
            );
        }
    }

    /// `None` reaches `g_source_attach` as null, which `GLib` takes as the
    /// global default context — the one `gtk_main` runs.
    #[test]
    fn the_source_goes_to_the_global_default_context_unless_told_otherwise() {
        use glib::translate::ToGlibPtr;
        assert!(context_ptr(None).is_null());
        let context = glib::MainContext::new();
        let given: *mut glib::ffi::GMainContext = context.to_glib_none().0;
        assert_eq!(context_ptr(Some(&context)), given);
    }

    /// The source runs its action once, at depth 1, and only after a
    /// nested loop has returned — including when that loop started in the
    /// very round the outer loop first found the source ready, which
    /// leaves `GLib`'s ready mark on it inside the nested loop.
    #[test]
    fn the_source_runs_only_once_a_nested_loop_has_returned() {
        let context = glib::MainContext::new();
        let outer = glib::MainLoop::new(Some(&context), false);
        LOOPS.with(|loops| loops.borrow_mut().push(outer.clone()));
        // Above the source's priority, so a source that never stops being
        // ready cannot starve it: a broken source fails the test rather
        // than hanging it.
        let watchdog = glib::timeout_source_new(
            Duration::from_secs(5),
            None,
            priority(TOP_LEVEL_PRIORITY * 2),
            || {
                log("watchdog");
                LOOPS.with(|loops| loops.borrow().iter().for_each(glib::MainLoop::quit));
                glib::ControlFlow::Break
            },
        );
        watchdog.attach(Some(&context));
        // Ahead of the source at the same priority: in the round where the
        // outer loop first finds the source ready, this runs first, and the
        // nested loop it starts finds the source still marked ready.
        let nested_context = context.clone();
        glib::idle_source_new(None, priority(TOP_LEVEL_PRIORITY), move || {
            log("nested loop starts");
            let nested = glib::MainLoop::new(Some(&nested_context), false);
            LOOPS.with(|loops| loops.borrow_mut().push(nested.clone()));
            // Below the source, and attached after it, so every round of
            // the nested loop asks the source first.
            let ending = nested.clone();
            glib::idle_source_new(None, glib::Priority::DEFAULT_IDLE, move || {
                ending.quit();
                glib::ControlFlow::Break
            })
            .attach(Some(&nested_context));
            nested.run();
            log("nested loop returned");
            glib::ControlFlow::Break
        })
        .attach(Some(&context));
        assert!(
            attach_at_top_level(Some(&context), action),
            "a fresh source must report itself attached"
        );
        outer.run();
        // Removed once it has run: further rounds do not run it again.
        for _ in 0..5 {
            context.iteration(false);
        }
        assert_eq!(
            EVENTS.with(|events| events.borrow().clone()),
            [
                "nested loop starts",
                "nested loop returned",
                "action at depth 1"
            ],
        );
    }
}

/// Re-read the active buffer's modify bit into `Tab.dirty`, returning
/// `true` if it changed.
///
/// `Tab.dirty` is a cache the UI maintains — its own doc comment says
/// it "mirrors Scintilla's `SCI_GETMODIFY`" — because the tab strip has
/// to paint a dirty marker for *inactive* tabs too, and reading the
/// live bit for those would need the expensive doc-pointer swap on
/// every repaint.
///
/// Polling `SCI_GETMODIFY` here rather than unpacking the notification
/// is deliberate. Win32 keys off `SCN_SAVEPOINTREACHED` /
/// `SCN_SAVEPOINTLEFT`, but GTK delivers notifications as a boxed
/// `SCNotification` through the `sci-notify` `GObject` signal, so reading
/// the code means declaring the struct's layout and unpacking a
/// `glib::Value` — for an answer `SCI_GETMODIFY` gives authoritatively
/// in one direct call. The savepoint notifications are exactly the ones
/// that flip this bit, so polling on every `sci-notify` is equivalent,
/// and one extra direct call sits inside a handler that already makes
/// several.
///
/// Only the tab each view shows is updated: those are the ones whose
/// documents are bound. Every other tab keeps the value captured when
/// it was last shown, which is what `capture_active_dirty` on the way
/// out of a tab switch is for.
///
/// Returns `Unavailable` rather than `Unchanged` when it could not
/// look, and the distinction is load-bearing. Scintilla's GTK backend
/// emits `sci-notify` *synchronously* from inside the message that
/// caused it — `ScintillaGTK::NotifyParent` calls `g_signal_emit`
/// directly — so `SCI_SETSAVEPOINT` issued from inside a `with_state`
/// closure re-enters this function while that closure still holds the
/// `RefCell`, and `with_state` correctly declines. Collapsing that into
/// `Unchanged` told the caller the dirty bit had not moved when in fact
/// it had just been cleared by the very save in progress, leaving the
/// tab showing an unsaved-changes marker for a file that was on disk.
fn refresh_shown_dirty() -> DirtyPoll {
    with_state(|st| {
        let mut poll = DirtyPoll::Unchanged;
        for pane in Pane::BOTH {
            let (Some(view), Some(idx)) = (st.view(pane), st.shell.front_of(pane)) else {
                continue;
            };
            let modified = view.send(codepp_scintilla_sys::SCI_GETMODIFY, 0, 0) != 0;
            // A buffer restored from a recovery backup is unsaved even though
            // its document reads clean, so it stays dirty until saved to a
            // real path — otherwise this poll would clear the marker to blue.
            let dirty = modified || st.shell.is_unsaved_restore(st.shell.tabs[idx].id);
            let tab = &mut st.shell.tabs[idx];
            if tab.dirty != dirty {
                tab.dirty = dirty;
                poll = DirtyPoll::Changed;
            }
        }
        poll
    })
    .unwrap_or(DirtyPoll::Unavailable)
}

/// Whether the active tab holds unsaved work: the live modify bit of the
/// bound document, the cached `Tab.dirty`, and the shell's record of a
/// restored buffer that is not on disk. The rule File → Reload asks by,
/// and the tab context menu greys Save and the New Instance entries by.
/// [`refresh_shown_dirty`] computes the cached flag itself, so it reads
/// the live bit and the record but not the flag; the close prompt reads
/// the live bit and the flag, and the record after its save.
pub(crate) fn active_holds_unsaved(st: &state::GtkUiState) -> bool {
    let live = st.editor().send(codepp_scintilla_sys::SCI_GETMODIFY, 0, 0) != 0;
    st.shell
        .active()
        .is_some_and(|t| live || t.dirty || st.shell.is_unsaved_restore(t.id))
}

/// Outcome of [`refresh_shown_dirty`]. See its docs for why
/// "could not look" must not be conflated with "nothing moved".
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DirtyPoll {
    /// The cached flag was updated; the strip needs a repaint.
    Changed,
    /// The flag already matched Scintilla. Nothing to do.
    Unchanged,
    /// A re-entrant call could not take the borrow, so the flag was not
    /// examined at all and may now be stale.
    Unavailable,
}

/// Record the outgoing tab's dirty state before a tab switch moves the
/// view off its document.
///
/// Must run *before* `active_tab` changes: it reads the modify bit of
/// whatever document is currently bound, and attributes it to whatever
/// tab is currently active. Reversing the order records the outgoing
/// buffer's dirtiness against the incoming tab.
pub(crate) fn capture_active_dirty() {
    let _ = refresh_shown_dirty();
}

/// Make tab `idx` the active one on the user's behalf and bind the view
/// to it, returning whether the front moved. `pane` is the view to go to it
/// in, whose strip was used; without one, a tab that is in both comes to the
/// front in the view the user is in.
///
/// The outgoing tab's dirty state is captured first, while the view is
/// still bound to its document — see [`capture_active_dirty`]. The switch
/// itself is [`codepp_shell::Shell::switch_to_tab`]'s, which announces
/// `NPPN_BUFFERACTIVATED` when the front moves: the one rule
/// every backend shares. Delivers nothing — the gesture that called it
/// delivers once it is done, which is what lets a close switch to its tab
/// and announce that switch before the close begins.
fn switch_to(pane: Option<Pane>, idx: usize) -> bool {
    capture_active_dirty();
    let changed = with_state(|st| match pane {
        Some(pane) => st.shell.switch_to_tab_in(pane, idx),
        None => st.shell.switch_to_tab(idx),
    })
    .unwrap_or(false);
    rebind_active_view();
    changed
}

/// Close the tab with buffer id `id` in `pane`, wherever it currently sits
/// there. One that is in the other view too stays open in that one. Returns
/// `false` when nothing closed: the tab has gone, the focus moved
/// off it before its close could begin, or [`close_active_tab`] closed
/// nothing.
///
/// Keyed on the id rather than on a captured index because the tab
/// strip's close buttons outlive any particular ordering — see the
/// `tabs` module docs. A tab that is not in front is switched to first,
/// matching Win32, so the save prompt names the buffer being closed.
/// That switch is announced like any other, and delivered before the
/// close begins — Win32's order too, where the selection handler
/// delivers the activation before the close command runs — so plugins
/// hear `NPPN_BUFFERACTIVATED` before `NPPN_FILEBEFORECLOSE`, and know
/// which buffer is in front if the user cancels.
///
/// Delivering runs plugin code, and the drain applies whatever workers
/// have finished, either of which can move the focus. So the tab is
/// looked up again before the close; one no longer in front is not
/// closed, rather than closing a tab the user did not click.
pub(crate) fn close_tab_in(pane: Pane, id: i32) -> bool {
    let Some(Some(idx)) = with_state(|st| {
        let mut tabs = st.shell.tabs.iter();
        tabs.position(|t| t.id == id && t.is_in(pane))
    }) else {
        // The tab went away between the label being built and the
        // click landing. Nothing to close, and nothing wrong.
        return false;
    };
    if !is_in_front(pane, id) {
        switch_to(Some(pane), idx);
        drain_shell();
        if !is_in_front(pane, id) {
            tracing::debug!(
                id,
                "the tab to close left the front while its switch was delivered"
            );
            return false;
        }
    }
    close_active_tab()
}

/// Switch the active buffer to the tab with `id`, if it still exists —
/// the open-files switcher's row.
///
/// Id-keyed for the same reason as [`close_tab_in`]: the switcher's
/// rows outlive any particular ordering, so an index captured when the
/// menu was built could address a different buffer by the time the row
/// is clicked. A no-op if the target is already active or has since
/// closed. `rebind_active_view` refreshes the tab strip and title.
/// Delivers nothing, like [`switch_to`]: the caller drains.
pub(crate) fn select_tab_by_id(id: i32) {
    let Some(Some(idx)) = with_state(|st| st.shell.tabs.iter().position(|t| t.id == id)) else {
        return;
    };
    if with_state(|st| st.shell.active_tab == Some(idx)).unwrap_or(false) {
        return;
    }
    switch_to(None, idx);
}

/// [`select_tab_by_id`] in `pane`, for a tab pressed on that view's strip.
pub(crate) fn select_tab_in(pane: Pane, id: i32) {
    if is_in_front(pane, id) {
        return;
    }
    let idx = with_state(|st| {
        let mut tabs = st.shell.tabs.iter();
        tabs.position(|t| t.id == id && t.is_in(pane))
    });
    if let Some(Some(idx)) = idx {
        switch_to(Some(pane), idx);
    }
}

/// Close the subset of tabs named by `kind` — the "Close Multiple Documents"
/// submenu actions. Mirrors Win32's `close_multiple_documents`: each target is
/// closed through the ordinary single-tab path so every dirty buffer still
/// gets its Save / Don't Save / Cancel prompt, and Cancel aborts the whole
/// run (the tabs already closed stay closed — the user committed to those).
///
/// The keeper (the active tab id, for the All-but-Active / To-the-Left /
/// To-the-Right variants) and the initial tab count are snapshotted before the
/// loop: the count bounds the iterations so a misbehaving close can't spin,
/// and a fixed keeper means mid-loop activations don't shift the reference
/// point. Target selection (`codepp_shell::pick_next_close_target`) skips
/// still-loading tabs, the shared data-loss safeguard. The ≥1-tab invariant is
/// restored for free — `close_active_tab` recreates a "new 1" when it drains
/// the last tab, and the count bound stops the loop re-closing that.
pub(crate) fn close_multiple_documents(kind: codepp_shell::CloseMultiKind) {
    // The view it starts in too, which closing a tab of the other one would
    // change.
    let Some((keeper_id, pane, initial_count)) = with_state(|st| {
        st.shell
            .active()
            .map(|t| (t.id, st.shell.front_pane(), st.shell.places()))
    })
    .flatten() else {
        return;
    };
    for _ in 0..initial_count {
        // Resolve the next target's stable id under a fresh borrow.
        let target = with_state(|st| {
            let tabs = &st.shell.tabs;
            codepp_shell::pick_next_close_target(tabs, kind, keeper_id, pane)
                .and_then(|(pane, idx)| Some((pane, tabs.get(idx)?.id)))
        })
        .flatten();
        let Some((close_in, target_id)) = target else {
            break; // No more targets.
        };
        // The same path as a click on the target's own close button:
        // switch to it and announce that, then close it. Cancel, a failed
        // save or a focus moved away by a plugin aborts the run.
        if !close_tab_in(close_in, target_id) {
            break;
        }
    }
}

/// Toggle the pin state of the tab with `id` — the tab-strip pin glyph.
/// `Shell::set_pinned` flips the flag and relocates the tab into or out of
/// the pinned cluster (adjusting `active_tab` so the active buffer follows its
/// tab), then the strip re-renders in the new order. Id-keyed like the
/// close/select handlers so a tab sliding under the click can't pin the wrong
/// buffer. A no-op if the tab has since closed.
pub(crate) fn toggle_pin_by_id(id: i32) {
    // The id→index lookup and the `set_pinned(idx, …)` mutation MUST stay in
    // one `with_state` closure: splitting them across two borrows would let a
    // tab move between them and pin the wrong buffer (the same index-staleness
    // the id-keying guards against). `set_pinned` also range-checks `idx`.
    with_state(|st| {
        if let Some(idx) = st.shell.tabs.iter().position(|t| t.id == id) {
            let want = !st.shell.tabs[idx].pinned;
            st.shell.set_pinned(idx, want);
        }
    });
    refresh_tab_chrome();
    // A pin moves the tab into or out of the pinned cluster: deliver its
    // `NPPN_DOCORDERCHANGED` before returning.
    drain_shell();
}

/// Make each view's tab strip match `Shell`, and the window show the views
/// that have tabs. Safe and cheap to call often.
pub(crate) fn sync_tab_strip() {
    with_state(|st| {
        let front = st.shell.front_pane();
        for pane in Pane::BOTH {
            let Some(strip) = st.strip(pane).cloned() else {
                continue;
            };
            let shown = st.shell.front_of(pane);
            strip.sync(
                pane,
                &st.shell.strip_tabs(pane),
                shown.and_then(|idx| st.shell.place_in(pane, idx)),
                pane == front,
            );
        }
    });
    panes::sync_views();
}

/// Resync the window title and the tab strip from `Shell`.
///
/// One entry point for both, deliberately: every operation that can
/// change which buffers exist or which one is active has to update
/// both, and having two functions to remember is how a call site ends
/// up updating one and not the other. Named to match `ui_win32`'s
/// `refresh_tab_chrome`, which plays the same role there.
///
/// While a quit waits for a plugin's code to return ([`request_quit`]),
/// the title also says so, which is why the window is still there.
///
/// The title's name comes from `codepp_shell::tab_display_name` rather
/// than from `tab.path` directly, which matters for three separate
/// reasons:
///
///   * **Correctness.** It honours `custom_name` (File → Rename…) and
///     the real `untitled_seq`; the hand-rolled version this replaced
///     ignored the first and hard-coded `"new 1"` for the second, so a
///     renamed buffer and every untitled buffer past the first were
///     both titled wrongly.
///   * **Safety.** It sanitizes. `gtk_window_set_title` takes a C
///     string, so an embedded NUL in a plugin-supplied path — one
///     `NPPM_DOOPEN` away — truncates the title at the NUL in a
///     release build (the window then names a file that is not the one
///     open) and panics inside glib's interior-NUL check in a debug
///     build. Verified against the pinned glib 0.18.5.
///   * **Parity.** DESIGN.md §7.5 requires the backends to agree;
///     `ui_win32`'s `refresh_window_title` resolves the same way.
pub(crate) fn refresh_tab_chrome() {
    with_state(|st| {
        let mut title = st.shell.active().map_or_else(
            || "Code++".to_string(),
            |tab| format!("{} - Code++", codepp_shell::tab_display_name(tab)),
        );
        if quit_waiting() {
            title.push_str(QUIT_WAITING_TITLE);
        }
        st.window.set_title(&title);
    });
    // Re-poll the dirty bit before rendering. Every caller reaches
    // this *after* its own `with_state` block has returned, so unlike
    // the `sci-notify` handler this call is never re-entrant and the
    // borrow is always available. That is what makes the marker
    // correct after a save: the synchronous notification fired from
    // inside the save's own borrow (`finish_save`) was skipped, so without
    // this the strip would repaint from a `Tab.dirty` that still said
    // "modified".
    let _ = refresh_shown_dirty();
    sync_tab_strip();
}

/// Shared helpers for this crate's source-level guards — the
/// single-view invariant and the callback-boundary invariant below.
/// Both pin properties that a runtime test cannot observe (a
/// destroyed view faults inside vendored C++; an unguarded closure
/// only matters once something panics inside it), so they read the
/// source instead.
#[cfg(test)]
mod source_scan {
    /// Strip line comments and the contents of string literals, so a
    /// scanner matches code rather than prose. Crude — it does not
    /// handle raw strings or block comments — but the first version of
    /// the single-view guard counted its own assertion text and a doc
    /// comment as real calls, so "crude" needs to at least exclude those.
    pub(crate) fn code_only(text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        for line in text.lines() {
            let line = line.split("//").next().unwrap_or("");
            let mut in_str = false;
            let mut prev_backslash = false;
            for c in line.chars() {
                match c {
                    '"' if !prev_backslash => in_str = !in_str,
                    _ if in_str => {}
                    _ => out.push(c),
                }
                prev_backslash = c == '\\' && !prev_backslash;
            }
            out.push('\n');
        }
        out
    }

    /// Advance past a char literal starting at `i` (`'{'`, `'\n'`), or
    /// return `i` unchanged for a lifetime. Only needed because a
    /// bracket inside a char literal would unbalance a brace walk.
    /// Like [`code_only`] it is deliberately crude: a `'\u{7B}'` escape,
    /// a raw string or a block comment would desync the walk. None
    /// occurs in this crate; if one is ever needed, extend this first.
    pub(crate) fn skip_char_literal(text: &[u8], i: usize) -> usize {
        match (text.get(i + 1), text.get(i + 2), text.get(i + 3)) {
            (Some(b'\\'), _, Some(b'\'')) => i + 4,
            (_, Some(b'\''), _) => i + 3,
            _ => i,
        }
    }

    /// Remove every `#[cfg(test)] mod … { … }` block from already
    /// comment-stripped source. Test modules sit *mid-file* in several
    /// of this crate's sources with production code after them, so the
    /// earlier "cut at the first `#[cfg(test)]`" silently dropped that
    /// code from every scan — `menu.rs` lost half of itself.
    pub(crate) fn strip_test_modules(text: &str) -> String {
        const ATTR: &str = "#[cfg(test)]";
        let mut out = String::with_capacity(text.len());
        let mut pos = 0;
        while let Some(rel) = text[pos..].find(ATTR) {
            let attr_at = pos + rel;
            let after = attr_at + ATTR.len();
            // Only a module: an attribute on some other item is kept.
            let rest = text[after..].trim_start();
            let rest = rest.strip_prefix("pub(crate) ").unwrap_or(rest);
            let rest = rest.strip_prefix("pub ").unwrap_or(rest);
            let Some(module) = rest.strip_prefix("mod ") else {
                out.push_str(&text[pos..after]);
                pos = after;
                continue;
            };
            let Some(brace_rel) = module.find('{') else {
                out.push_str(&text[pos..after]);
                pos = after;
                continue;
            };
            let open = text.len() - module.len() + brace_rel;
            // An unterminated module runs to the end of the text.
            let end = block_from(text, open).map_or(text.len(), |block| open + block.len());
            out.push_str(&text[pos..attr_at]);
            pos = end;
        }
        out.push_str(&text[pos..]);
        out
    }

    /// The `{ … }` block opening at `open`, braces included, by brace
    /// matching on already-stripped source ([`code_only`]); char literals
    /// are skipped so a `'{'` cannot unbalance it. `None` if unterminated.
    fn block_from(src: &str, open: usize) -> Option<String> {
        let bytes = src.as_bytes();
        let mut depth = 0usize;
        let mut i = open;
        while i < bytes.len() {
            match bytes[i] {
                b'\'' => {
                    i = skip_char_literal(bytes, i).max(i + 1);
                    continue;
                }
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(src[open..=i].to_string());
                    }
                }
                _ => {}
            }
            i += 1;
        }
        None
    }

    /// The body of the first `fn name(` in `src`, braces included.
    pub(crate) fn fn_body(src: &str, name: &str) -> String {
        let sig = format!("fn {name}(");
        let start = src.find(&sig).unwrap_or_else(|| panic!("no fn {name}"));
        let open = src[start..].find('{').expect("no body") + start;
        block_from(src, open).unwrap_or_else(|| panic!("unterminated body for {name}"))
    }

    /// The `{ … }` block that `marker` introduces, braces included.
    /// `marker` must end in the `{` that opens the block. For asking what
    /// a block does *unconditionally* — pair it with
    /// [`occurs_at_depth_one`] — where a bare `contains` is satisfied by a
    /// `return` that sits under `if false` or in a closure.
    pub(crate) fn block_after(src: &str, marker: &str) -> String {
        assert!(
            marker.ends_with('{'),
            "`{marker}` must end at the block's opening brace"
        );
        let start = src.find(marker).unwrap_or_else(|| panic!("no `{marker}`"));
        block_from(src, start + marker.len() - 1)
            .unwrap_or_else(|| panic!("unterminated block after `{marker}`"))
    }

    /// Whether `needle` occurs in `block` at brace depth 1 — as a
    /// statement of the block itself rather than inside a nested block or
    /// a braced closure. Both placements compile and both look right in a
    /// diff, which is why the depth is measured rather than the text
    /// searched. Only braces count, so a closure without them (`|| f()`)
    /// reads as the block's own depth.
    pub(crate) fn occurs_at_depth_one(block: &str, needle: &str) -> bool {
        depth_one_position(block, needle).is_some()
    }

    /// Where `needle` first occurs at brace depth 1 in `block`, measured
    /// as [`occurs_at_depth_one`] measures it. For asking that one
    /// statement of a block comes before another, which a plain `find`
    /// cannot: it would also accept the later statement moved into a
    /// nested block or a closure.
    pub(crate) fn depth_one_position(block: &str, needle: &str) -> Option<usize> {
        depth_one_position_from(block, needle, 0)
    }

    /// [`depth_one_position`], for the first occurrence at or after byte
    /// `from` — "the first check after this statement". The depth is still
    /// measured from the start of `block`; slicing `block` at `from`
    /// instead would restart it at 0 and miss every statement of the
    /// block.
    pub(crate) fn depth_one_position_from(block: &str, needle: &str, from: usize) -> Option<usize> {
        let bytes = block.as_bytes();
        let mut depth = 0usize;
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'\'' => {
                    i = skip_char_literal(bytes, i).max(i + 1);
                    continue;
                }
                b'{' => depth += 1,
                b'}' => depth = depth.saturating_sub(1),
                _ => {}
            }
            if i >= from && depth == 1 && bytes[i..].starts_with(needle.as_bytes()) {
                return Some(i);
            }
            i += 1;
        }
        None
    }

    #[test]
    fn the_block_helpers_measure_structure() {
        let src = code_only(
            "fn f(a: u8) { let c = '{'; if a > 0 { return 1; } g(|| { h(); }); x(); }\n\
             fn g() {}",
        );
        let body = fn_body(&src, "f");
        assert!(body.starts_with('{') && body.ends_with('}'));
        assert!(!body.contains("fn g"), "the body ran past its end: {body}");
        assert!(occurs_at_depth_one(&body, "x();"));
        assert!(
            !occurs_at_depth_one(&body, "return 1;"),
            "a nested return counted"
        );
        assert!(
            !occurs_at_depth_one(&body, "h();"),
            "a closure's call counted"
        );
        let then = block_after(&body, "if a > 0 {");
        assert!(occurs_at_depth_one(&then, "return 1;"));
        let x = depth_one_position(&body, "x();").expect("a statement of the block");
        assert!(body[x..].starts_with("x();"));
        assert_eq!(depth_one_position_from(&body, "x();", x), Some(x));
        assert_eq!(
            depth_one_position_from(&body, "x();", x + 1),
            None,
            "an occurrence before `from` was placed"
        );
        let after_if = body.find("if a").expect("the `if` is there");
        assert_eq!(
            depth_one_position_from(&body, "x();", after_if),
            Some(x),
            "the depth restarted at `from`"
        );
        assert_eq!(
            depth_one_position(&body, "h();"),
            None,
            "a closure's call was placed"
        );
    }

    /// This backend's own source, comments and string literals
    /// removed, every test module excised. A standalone `#[cfg(test)]
    /// fn` item is *kept* (only modules are excised), so a test-only
    /// fixture at file scope is scanned as production code — a false
    /// positive rather than a false negative, i.e. it fails safe.
    pub(crate) fn production_code() -> String {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut out = String::new();
        for entry in std::fs::read_dir(&dir)
            .expect("ui_gtk/src is readable")
            .flatten()
        {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                out.push_str(&strip_test_modules(&code_only(&text)));
            }
        }
        out
    }

    #[test]
    fn test_modules_are_excised_wherever_they_sit() {
        let sample = "\
fn keep_a() {}
#[cfg(test)]
mod early_tests {
    fn fixture() { let c = '{'; let _ = c; }
    #[test] fn t() { assert!(true); }
}
fn keep_b() {}
#[cfg(test)]
pub(crate) mod late_tests { fn t() {} }
fn keep_c() {}
#[cfg(test)]
fn test_only_helper() {}
";
        let stripped = strip_test_modules(&code_only(sample));
        for kept in ["fn keep_a", "fn keep_b", "fn keep_c", "fn test_only_helper"] {
            assert!(stripped.contains(kept), "dropped production item `{kept}`");
        }
        for gone in ["early_tests", "fixture", "late_tests"] {
            assert!(!stripped.contains(gone), "kept test-module text `{gone}`");
        }
    }
}

#[cfg(test)]
mod line_number_margin_guard {
    use super::source_scan::{block_after, code_only, fn_body};

    /// Every paint of the editor fits the line-number margin to the
    /// numbers on screen. Nothing else does on a scroll, a zoom or a
    /// resize, so without the call the margin keeps the width it had when
    /// the font was last applied, and clips larger numbers.
    #[test]
    fn every_paint_fits_the_line_number_margin() {
        let notify: String = code_only(&fn_body(include_str!("lib.rs"), "connect_sci_notify"))
            .split_whitespace()
            .collect();
        let paint = block_after(
            &notify,
            "ifnotification_code(values)==Some(codepp_scintilla_sys::SCN_PAINTED){",
        );
        assert!(
            paint.contains("editor.fit_line_number_width(platform::LINE_NUMBER_MARGIN);"),
            "the `SCN_PAINTED` handler no longer fits the line-number margin"
        );
    }
}

/// Guards the permanent-view model at the source level.
///
/// `EditorHandle` is `Copy` with no lifetime, so a copy outliving its
/// Scintilla widget is not a compile error (see the safety note on
/// `EditorHandle::from_gtk_widget`). What prevents it here is
/// structural: this backend builds a **fixed set of Scintilla widgets**,
/// each created once and never destroyed, and gives tabs their own
/// buffers through `SCI_SETDOCPOINTER` instead of their own views.
///
/// There are exactly **three** such permanent views, and the safety
/// argument is the same for each: the main editor (`sci_widget`), the
/// Document Map's miniature (`docmap_widget`) and the second view
/// (`second_widget`). Another *permanent* view does not reintroduce the
/// hazard — that hazard is a view created *per tab* and destroyed when
/// the tab closes, which would dangle every `EditorHandle` copy. None
/// of these is per-tab; all live for the whole process, so every
/// copy stays valid. The fourth place Scintilla widgets are made is
/// `crate::plugin::create_plugin_scintilla`, and its widgets are never
/// finalized either, for the same reason from the other side: a plugin
/// that captured a widget's direct-call pair holds pointers the host
/// cannot invalidate.
///
/// That invariant is a property of the source, so a source check is
/// what can hold it. A runtime test cannot: destroying a view would
/// fault inside vendored C++ on the next direct call rather than fail
/// an assertion, so the failure mode this exists to prevent is exactly
/// the one a runtime test cannot observe.
///
/// **Reparenting is permitted; destroying is not.** The docking
/// subsystem (`crate::dock`) moves the Document Map's *panel content*
/// — the container the miniature lives in — between dock groups,
/// floating toplevels and a hidden parking box. That unrealizes and
/// re-realizes the miniature, which Scintilla's GTK backend is written
/// to survive; `gtk_widget_destroy` on it, or on any container holding
/// it, is the hazard, because `ScintillaGTK::Dispose` unparents the
/// view's scrollbars regardless of the reference `GtkUiState.docmap_sci`
/// still holds. So the checks below allow `remove(` on containers, forbid
/// `remove(` / `destroy()` on the two view bindings themselves, and
/// [`dock_reparenting_source_invariant`] pins the container side: the
/// dock module holds no `destroy()` at all, and the only widgets this
/// crate ever destroys are transient dialogs.
///
/// DESIGN.md §7.4 carried this as an open ownership question from the
/// Phase 5 m1 security audit until the tab strip landed and settled it;
/// the Document Map extended it from one permanent view to two, and the
/// docking subsystem added the reparenting carve-out.
#[cfg(test)]
mod single_view_source_invariant {
    use super::source_scan::{code_only, fn_body, production_code, strip_test_modules};

    #[test]
    fn the_scanner_ignores_comments_and_strings() {
        // The first version of this guard reported three
        // `scintilla_new()` calls where there is one, because it
        // counted a doc comment and its own failure message. Pin that.
        let sample = "\
let a = scintilla_new();
// let b = scintilla_new();
/// `scintilla_new()` returned null
let msg = \"found scintilla_new() calls\";
";
        assert_eq!(code_only(sample).matches("scintilla_new()").count(), 1);
        // And it must not swallow real code that follows a string.
        assert!(code_only("let x = \"a\"; scintilla_new();").contains("scintilla_new()"));
        // Nor code after an escaped backslash, which does not escape the
        // quote after it.
        assert!(code_only("let p = \"C:\\\\\"; scintilla_new();").contains("scintilla_new()"));
        // And an escaped quote does not end the string it sits in.
        assert_eq!(
            code_only("let e = \"a \\\"scintilla_new();\\\" b\"; let b = scintilla_new();")
                .matches("scintilla_new()")
                .count(),
            1
        );
    }

    #[test]
    fn scintilla_widgets_are_made_in_four_places_and_never_finalized() {
        let src = production_code();
        assert!(
            src.len() > 5_000,
            "scanned only {} bytes; the walk is broken, so a clean result proves nothing",
            src.len()
        );
        let calls = src.matches("scintilla_new()").count();
        assert_eq!(
            calls, 4,
            "this backend makes Scintilla widgets in exactly four places — the main \
             editor, the Document Map miniature and the second view, once each, \
             and the widgets made for plugins — found {calls}. The first two share tab \
             documents via SCI_SETDOCPOINTER; a *per-tab* view would leave every copied `EditorHandle` \
             dangling when a tab closes, which is the hazard this count guards. Adding \
             another permanent view is fine, but update this."
        );
        // The plugins' widgets: made in `create_plugin_scintilla`, where
        // the host takes its own reference by sinking the floating one, and
        // held by a raw pointer — no gtk-rs wrapper owns one, so no
        // destructor can drop that reference; and published to the routing
        // table once, there; a slot is otherwise only ever cleared, when
        // the widget is destroyed, and never reused.
        let plugin = strip_test_modules(&code_only(include_str!("plugin.rs")));
        let create = fn_body(&plugin, "create_plugin_scintilla");
        assert_eq!(
            create.matches("scintilla_new()").count(),
            1,
            "the widgets made for plugins are no longer made in `create_plugin_scintilla`"
        );
        assert!(
            create.contains("g_object_ref_sink(ptr.cast())"),
            "`create_plugin_scintilla` no longer takes the host's own reference to the \
             widget it makes, so the plugin or a container could finalize it"
        );
        assert!(
            !create.contains("from_glib_none(") && !create.contains("from_glib_full("),
            "`create_plugin_scintilla` adopts something into an owning gtk-rs wrapper, \
             which gives a reference up when dropped — and a plugin may hold the \
             widget's direct-call pair"
        );
        assert!(
            plugin.contains("    view: *mut c_void,"),
            "`PluginScintilla::view` is no longer a raw pointer; an owning field would \
             give the widget's reference up when its entry is dropped"
        );
        for (what, publish) in [
            ("a routing slot", ".store(ptr, Ordering::Relaxed)"),
            ("the routing count", "PLUGIN_SCI_COUNT.store("),
        ] {
            assert_eq!(
                plugin.matches(publish).count(),
                1,
                "{what} is written somewhere besides `create_plugin_scintilla`; the table \
                 is read from any thread on the promise that a slot is never reused"
            );
            assert!(
                create.contains(publish),
                "{what} is not published where it is made"
            );
        }
        assert!(
            !plugin.contains("PLUGIN_SCI_COUNT.fetch_sub(")
                && !plugin.contains("PLUGIN_SCI_COUNT.swap("),
            "the routing count is decreased somewhere; slots are never reused"
        );
    }

    #[test]
    fn the_views_are_never_destroyed_or_reassigned() {
        let src = production_code();
        // The permanent views, by every name they are bound under: the
        // second one (`second_widget`), the main
        // editor (`sci_widget`, also its state-field name), and the
        // docmap miniature (`docmap_widget` local, `docmap_sci` field).
        // The reassignment scan below flags any `<name> =` not preceded by
        // `let`. Note `docmap_widget` is introduced by a tuple destructure
        // (`let (docmap_widget, docmap_editor) = ...`), so the substring
        // `docmap_widget =` never appears for it — its reassignment check
        // is therefore vacuously clean rather than affirmatively verified;
        // the substantive guard for it is the `.destroy()`/`remove` scan,
        // which does hold. A future single-`let` rebind of any name still
        // trips the reassignment scan.
        for view in ["sci_widget", "docmap_widget", "docmap_sci", "second_widget"] {
            let assign = format!("{view} =");
            let reassigned = src
                .match_indices(&assign)
                .filter(|(i, _)| !src[..*i].trim_end().ends_with("let"))
                .count();
            assert_eq!(
                reassigned, 0,
                "the `{view}` Scintilla view is reassigned after creation"
            );
            for forbidden in [format!("{view}.destroy()"), format!("remove(&{view})")] {
                assert!(
                    !src.contains(&forbidden),
                    "found `{forbidden}`: destroying a view dangles every copy of \
                     `EditorHandle`, which is `Copy` and carries no lifetime to stop it"
                );
            }
        }
    }

    #[test]
    fn unfold_all_never_calls_expand_all() {
        let src = production_code();
        assert!(
            src.len() > 5_000,
            "scanned only {} bytes; the walk is broken, so a clean result proves nothing",
            src.len()
        );
        // `GtkTreeView::expand_all` walks every row and fires `row-expanded`,
        // the lazy-load hook — so it re-reads every folder the Unfold All
        // ceilings ([`UNFOLD_MAX_FOLDERS`] / [`UNFOLD_MAX_ROWS`]) deliberately
        // left unread, recursively and unbatched, defeating the ceilings
        // outright. The reveal must go through `expand_populated`, which only
        // expands folders already read. Mirrors the Cocoa ban on
        // `expandItem:expandChildren:`. DESIGN.md §7.4.
        assert_eq!(
            src.matches("expand_all(").count(),
            0,
            "found `expand_all(`: it re-enters the lazy loader for unread folders and \
             defeats the Unfold All ceilings; use `expand_populated` instead"
        );
    }
}

/// The container side of the permanent-view model, added with the
/// docking subsystem: panel content is *reparented* between hosts and
/// never destroyed, and a group container's lifetime never takes a
/// panel with it. See `crate::dock`'s module docs for the mechanism.
///
/// Two of the three checks match constructs the compiler cannot see.
/// The third — that every `DockPanel` has a hosted content widget — is
/// **not** a scan: `dock::Ui` carries one field per panel and resolves
/// them through an exhaustive `match`, so a new `DockPanel` variant is a
/// compile error in the dock module rather than a panel that builds,
/// registers and never draws (the m4d "blank panel" shape the Cocoa
/// `every_panel_is_added_to_the_content_view` guard exists for).
#[cfg(test)]
mod dock_reparenting_source_invariant {
    use super::source_scan::{code_only, strip_test_modules};

    fn dock_source() -> String {
        strip_test_modules(&code_only(include_str!("dock.rs")))
    }

    /// Every call of anything named `…destroy(` in `src`, in all three
    /// spellings — `x.destroy()`, the UFCS `WidgetExtManual::destroy(&x)`
    /// (trait aliases and `<T as Trait>::` included, since only the `::`
    /// is matched), and the raw FFI `gtk::ffi::gtk_widget_destroy(ptr)`
    /// — as `(receiver identifier, source line)`. Matching only the
    /// dotted form was a hole the review demonstrated, and the second
    /// review found the FFI one: both compile, destroy the widget, and
    /// read as clean. Detection is deliberately permissive (any
    /// identifier ending in `destroy` followed by `(`) and the allowlist
    /// strict, so a new spelling fails rather than passes. A receiver the
    /// scanner cannot name (a method-chain result) comes back empty and
    /// fails the allowlist, with the line kept so the report is usable.
    fn destroy_calls(src: &str) -> Vec<(String, String)> {
        let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
        let line_of = |at: usize| {
            let from = src[..at].rfind('\n').map_or(0, |i| i + 1);
            src[from..].lines().next().unwrap_or("").trim().to_owned()
        };
        let mut out = Vec::new();
        for (at, _) in src.match_indices("destroy(") {
            let before = &src[..at];
            // `connect_destroy(` connects a handler to a widget's
            // `destroy` signal — it destroys nothing, so watching a widget
            // for its own destruction is never mistaken for causing it.
            if before.ends_with("connect_") {
                continue;
            }
            if let Some(head) = before.strip_suffix('.') {
                let receiver: String = head
                    .chars()
                    .rev()
                    .take_while(|c| ident(*c))
                    .collect::<Vec<char>>()
                    .into_iter()
                    .rev()
                    .collect();
                out.push((receiver, line_of(at)));
            } else if before.ends_with("::") || before.chars().last().is_some_and(ident) {
                // UFCS (`Trait::destroy(&x)`) and raw FFI
                // (`gtk_widget_destroy(ptr)`) both name the widget as the
                // first argument.
                let arg = src[at + "destroy(".len()..].trim_start_matches(['&', ' ']);
                let arg = arg.strip_prefix("mut ").unwrap_or(arg);
                let receiver: String = arg.chars().take_while(|c| ident(*c)).collect();
                out.push((receiver, line_of(at)));
            }
        }
        out
    }

    #[test]
    fn the_scanner_sees_both_destroy_spellings() {
        let sample = "\
dialog.destroy();
unsafe { gtk::prelude::WidgetExtManual::destroy(&g.frame) };
WidgetExt::destroy(&mut w);
make().destroy();
unsafe { gtk::ffi::gtk_widget_destroy(raw_ptr) };
fn destroy_all() {}
widget.connect_destroy(move |_| {});
";
        let calls = destroy_calls(sample);
        let receivers: Vec<&str> = calls.iter().map(|(r, _)| r.as_str()).collect();
        // The `fn destroy_all()` declaration is not a call and is not
        // matched (`destroy_` is followed by `all(`, not `(`), and a
        // `connect_destroy(` handler connection destroys nothing.
        assert_eq!(receivers, ["dialog", "g", "w", "", "raw_ptr"]);
        assert!(calls[3].1.contains("make().destroy()"));
    }

    /// The dock module retires a group by `remove` after evacuating its
    /// panels, and pools floating toplevels instead of destroying them.
    /// A `destroy` anywhere in it would dispose whatever panel content
    /// happened to be inside — including the Document Map's Scintilla
    /// view — so the module must hold none at all, in either spelling.
    /// It must also hold no `unsafe` block: `WidgetExtManual::destroy`
    /// is the one unsafe call the module could plausibly want, and the
    /// module's whole contract is that it never does, so an `unsafe`
    /// appearing here is a construct-level signal that the contract is
    /// being renegotiated — not something to wave through.
    #[test]
    fn the_dock_module_never_destroys_a_widget() {
        let src = dock_source();
        assert!(
            src.len() > 5_000,
            "scanned only {} bytes; the walk is broken, so a clean result proves nothing",
            src.len()
        );
        let calls = destroy_calls(&src);
        assert!(
            calls.is_empty(),
            "found a destroy call in dock.rs ({calls:?}): a destroyed group container \
             disposes the panel content inside it; evacuate to parking and `remove`, or \
             hide and pool a toplevel"
        );
        assert_eq!(
            src.matches("unsafe").count(),
            0,
            "found `unsafe` in dock.rs: the module has no legitimate unsafe call, and the \
             one it could want (`WidgetExtManual::destroy`) is exactly what it must never make"
        );
    }

    /// Crate-wide, the only receivers of a `destroy` call are the
    /// transient dialogs and file choosers each handler builds and tears
    /// down in one go — none of which can ever be an ancestor of a
    /// Scintilla view.
    ///
    /// **Known limit, accepted:** the allowlist is by receiver *name*
    /// (`dialog` / `chooser`), not by the receiver's type. A permanent
    /// widget bound as `let dialog = …` and then destroyed would pass;
    /// a transient dialog bound under any other name would fail here
    /// and have to be renamed. The name is a convention every current
    /// call site follows (all ten bindings were checked to be
    /// `gtk::Dialog` / `AboutDialog` / `MessageDialog` /
    /// `FileChooserNative` locals), and the failure direction of the
    /// limit is towards a spurious failure rather than a missed hazard
    /// for every name but those two.
    ///
    /// A third name, `popup`, is the tab strip's context menu, which
    /// `tab_menu::show` builds for one popup and destroys once it is done
    /// with. It is allowed in `tab_menu.rs` alone, and only bound from
    /// `build_menu`, which makes menu items and nothing else; see
    /// [`the_tab_menu_destroys_only_the_menu_it_built`].
    #[test]
    fn only_transient_dialogs_are_ever_destroyed() {
        let src = super::source_scan::production_code();
        let offenders: Vec<(String, String)> = destroy_calls(&src)
            .into_iter()
            .filter(|(receiver, _)| !matches!(receiver.as_str(), "dialog" | "chooser" | "popup"))
            .collect();
        assert!(
            offenders.is_empty(),
            "destroy called on {offenders:?}: only a transient `dialog` / `chooser` local, or \
             the tab menu's `popup`, may be destroyed; panel content, group containers and the \
             two Scintilla views are reparented or hidden, never destroyed"
        );
    }

    /// `popup` may be destroyed only in `tab_menu.rs`, where it is the
    /// menu `build_menu` made for one popup.
    #[test]
    fn the_tab_menu_destroys_only_the_menu_it_built() {
        let all = super::source_scan::production_code();
        let menu = strip_test_modules(&code_only(include_str!("tab_menu.rs")));
        let count = |src: &str| {
            destroy_calls(src)
                .into_iter()
                .filter(|(receiver, _)| receiver == "popup")
                .count()
        };
        assert_eq!(
            count(&menu),
            1,
            "the tab menu no longer destroys its popup once"
        );
        assert_eq!(
            count(&all),
            1,
            "`popup` is destroyed outside tab_menu.rs, where the allowlist does not cover it"
        );
        assert!(
            menu.contains("let popup = build_menu(&items, pane, id);")
                && menu.contains("let popup = popup.clone();")
                && menu.matches("let popup =").count() == 2,
            "the destroyed `popup` is no longer the menu `build_menu` made"
        );
    }

    /// Panel content leaves a host only through the dock's `unparent`
    /// helper or a group's dismantle path — never through a `hide()`,
    /// which would leave a shown-but-invisible widget the reconciler
    /// cannot tell from a parked one. The panel modules therefore hold
    /// no `container.hide()` / `container.show()` of their own.
    #[test]
    fn panel_modules_do_not_toggle_their_own_visibility() {
        for (name, src) in [
            ("workspace.rs", include_str!("workspace.rs")),
            ("docmap.rs", include_str!("docmap.rs")),
        ] {
            let src = strip_test_modules(&code_only(src));
            for forbidden in ["container.hide()", "container.show()"] {
                assert!(
                    !src.contains(forbidden),
                    "{name} calls `{forbidden}`: panel visibility is the dock's to manage \
                     (parked vs hosted), not the panel's"
                );
            }
        }
    }
}

/// Every closure GTK or `GLib` can call into runs at
/// [`crate::at_callback_boundary`] — see its docs for why. Pinned
/// at the source level because the property is invisible at
/// runtime until something panics inside a handler, and a
/// signal-connect site added without the boundary compiles, runs
/// and looks identical to one with it.
///
/// The scan matches the *construct* — the closure literal passed to
/// a `connect_*` / timer / `invoke` call must begin with the
/// boundary call — rather than counting identifiers, on the lesson
/// DESIGN.md §7.2 records three times over: a guard satisfied by a
/// different call than the one it is guarding is not a guard.
#[cfg(test)]
mod callback_boundary_source_invariant {
    use super::source_scan::{code_only, production_code, skip_char_literal};

    /// The GLib/GTK entries into Rust this crate uses. A new kind of
    /// entry (a `GestureDrag`, a `spawn_local`, …) must be added here
    /// *and* wrapped, or it is simply not scanned.
    const ENTRY_POINTS: &[&str] = &[
        ".connect_",
        ".invoke(",
        "timeout_add_local(",
        "timeout_add_seconds_local(",
        "timeout_add_local_once(",
        "idle_add_local_once(",
        "idle_add_local_full(",
    ];

    const BOUNDARY: &str = "crate::at_callback_boundary(";

    /// Scan comment-stripped source. Returns the number of entry-point
    /// call sites seen and a description of each whose closure does not
    /// begin at the boundary — including sites that pass a bare function
    /// instead of a closure, which the boundary cannot wrap.
    fn unguarded_sites(src: &str) -> (usize, Vec<String>) {
        let bytes = src.as_bytes();
        let mut sites = 0;
        let mut bad = Vec::new();
        for pattern in ENTRY_POINTS {
            for (at, _) in src.match_indices(pattern) {
                let Some(open) = open_paren(src, at, pattern) else {
                    continue;
                };
                sites += 1;
                let line_start = src[..at].rfind('\n').map_or(0, |i| i + 1);
                let context = src[line_start..]
                    .lines()
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_owned();
                match closure_body_start(bytes, open) {
                    None => bad.push(format!("bare function argument: `{context}`")),
                    Some((body, _)) if !src[body..].starts_with(BOUNDARY) => {
                        bad.push(format!("closure not at the boundary: `{context}`"));
                    }
                    Some((body, is_block)) if !boundary_spans_body(bytes, body, is_block) => {
                        bad.push(format!("code after the boundary call: `{context}`"));
                    }
                    Some(_) => {}
                }
            }
        }
        (sites, bad)
    }

    /// Index of the call's `(`, or `None` when the match is not a call
    /// (`.connect_` must be followed by a signal name and a paren).
    fn open_paren(src: &str, at: usize, pattern: &str) -> Option<usize> {
        if pattern.ends_with('(') {
            return Some(at + pattern.len() - 1);
        }
        let rest = &src[at + pattern.len()..];
        let name_len = rest
            .bytes()
            .take_while(|b| b.is_ascii_lowercase() || *b == b'_')
            .count();
        (name_len > 0 && rest[name_len..].starts_with('(')).then_some(at + pattern.len() + name_len)
    }

    fn whitespace_len(bytes: &[u8]) -> usize {
        bytes.iter().take_while(|b| b.is_ascii_whitespace()).count()
    }

    /// Whether the boundary call starting at `body` is the closure's
    /// *only* statement: after its matching `)` and an optional `;`,
    /// the next byte must close the body — `}` for a block, or the
    /// enclosing call's `)` / `,` for a bare expression. A statement
    /// appended after the call would run outside the `catch_unwind`
    /// while the site still *looked* guarded; this is the check that
    /// the first version of the scanner lacked.
    fn boundary_spans_body(bytes: &[u8], body: usize, is_block: bool) -> bool {
        let open = body + BOUNDARY.len() - 1;
        let Some(close) = matching_paren(bytes, open) else {
            return false;
        };
        let mut i = close + 1 + whitespace_len(&bytes[close + 1..]);
        if bytes.get(i) == Some(&b';') {
            i += 1 + whitespace_len(&bytes[i + 1..]);
        }
        match bytes.get(i) {
            Some(b'}') => is_block,
            Some(b')' | b',') => !is_block,
            _ => false,
        }
    }

    /// Index of the `)` matching the `(` at `open`.
    fn matching_paren(bytes: &[u8], open: usize) -> Option<usize> {
        let mut depth = 0usize;
        let mut i = open;
        while i < bytes.len() {
            match bytes[i] {
                b'\'' => {
                    i = skip_char_literal(bytes, i).max(i + 1);
                    continue;
                }
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i);
                    }
                }
                _ => {}
            }
            i += 1;
        }
        None
    }

    /// Walk the call's arguments for the closure literal; return the
    /// index just past its `|…|` header (and an opening brace, if the
    /// body is a block — the flag says which), or `None` when the call
    /// ends without one.
    fn closure_body_start(bytes: &[u8], open: usize) -> Option<(usize, bool)> {
        let mut depth = 0usize;
        let mut i = open + 1;
        while i < bytes.len() {
            match bytes[i] {
                b'\'' => {
                    i = skip_char_literal(bytes, i).max(i + 1);
                    continue;
                }
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' if depth == 0 => return None,
                b')' | b']' | b'}' => depth -= 1,
                b'|' if depth == 0 => {
                    let header_end = if bytes.get(i + 1) == Some(&b'|') {
                        i + 2
                    } else {
                        let close = bytes[i + 1..].iter().position(|b| *b == b'|')?;
                        i + 1 + close + 1
                    };
                    // The body is either the boundary call itself or a
                    // `{ … }` block whose first statement is; skip the
                    // brace so both shapes (rustfmt picks per width) pass.
                    let mut body = header_end + whitespace_len(&bytes[header_end..]);
                    let is_block = bytes.get(body) == Some(&b'{');
                    if is_block {
                        body += 1 + whitespace_len(&bytes[body + 1..]);
                    }
                    return Some((body, is_block));
                }
                _ => {}
            }
            i += 1;
        }
        None
    }

    #[test]
    fn the_scanner_flags_each_way_a_site_can_be_wrong() {
        let sample = "\
a.connect_clicked(|_| crate::at_callback_boundary(\"\", (), on_click));
b.connect_draw(move |w, cr| { draw(w, cr); glib::Propagation::Proceed });
c.connect_show(populate);
glib::timeout_add_local(d, || crate::at_callback_boundary(\"\", (), tick));
ctx.invoke(move || { drain(); });
e.connect_local(\"sci-notify\", false, |v| {
    crate::at_callback_boundary(\"\", None, || handle(v))
});
f.connect_clicked(|_| {
    crate::at_callback_boundary(\"decoy\", (), || {});
    dangerous_call();
});
g.connect_clicked(|_| {
    crate::at_callback_boundary(\"\", (), on_click);
});
";
        let (sites, bad) = unguarded_sites(&code_only(sample));
        assert_eq!(sites, 8, "every site must be counted: {bad:?}");
        assert_eq!(bad.len(), 4, "{bad:#?}");
        assert!(bad[0].contains("b.connect_draw"), "{bad:#?}");
        assert!(bad[1].starts_with("bare function"), "{bad:#?}");
        assert!(
            bad[2].starts_with("code after the boundary call"),
            "{bad:#?}"
        );
        assert!(bad[2].contains("f.connect_clicked"), "{bad:#?}");
        assert!(bad[3].contains("ctx.invoke"), "{bad:#?}");
    }

    #[test]
    fn every_gtk_invoked_closure_runs_at_the_callback_boundary() {
        let src = production_code();
        let (sites, bad) = unguarded_sites(&src);
        assert!(
            sites >= 100,
            "scanned only {sites} entry points; the walk is broken, so a clean result \
             proves nothing"
        );
        assert!(
            bad.is_empty(),
            "{} GTK-invoked closure(s) do not run at `crate::at_callback_boundary` — a \
             panic inside one unwinds into a GLib C frame and aborts the process rather \
             than being logged and swallowed (see the helper's docs):\n  {}",
            bad.len(),
            bad.join("\n  ")
        );
    }
}

/// Pure tests for the window-geometry persistence rule + the
/// off-screen-position guard — no GTK / no display, so they run in the
/// default `cargo test`.
#[cfg(test)]
mod window_geometry_tests {
    use super::{point_in_any_monitor, window_geometry_to_persist};
    use codepp_core::WindowGeometry;

    #[test]
    fn non_maximized_stores_current_size_and_position() {
        let g = window_geometry_to_persist(false, (1000, 800), (60, 40), WindowGeometry::default());
        assert_eq!(
            g,
            WindowGeometry {
                width: Some(1000),
                height: Some(800),
                x: Some(60),
                y: Some(40),
                maximized: false,
            }
        );
    }

    #[test]
    fn negative_position_is_stored_verbatim() {
        // A monitor left of the primary gives a negative X; it must NOT be
        // positive-filtered the way width/height are.
        let g =
            window_geometry_to_persist(false, (900, 700), (-1280, 0), WindowGeometry::default());
        assert_eq!(g.x, Some(-1280));
        assert_eq!(g.y, Some(0));
    }

    #[test]
    fn maximized_preserves_the_restored_size_and_position() {
        // Maximized now, but a previous non-maximized save recorded
        // 1200x900 at (200, 120) — those stay as the un-maximize fallback.
        let prev = WindowGeometry {
            width: Some(1200),
            height: Some(900),
            x: Some(200),
            y: Some(120),
            maximized: false,
        };
        let g = window_geometry_to_persist(true, (3840, 2160), (0, 0), prev);
        assert_eq!(
            g,
            WindowGeometry {
                width: Some(1200),
                height: Some(900),
                x: Some(200),
                y: Some(120),
                maximized: true,
            }
        );
    }

    #[test]
    fn first_run_maximized_has_no_restored_geometry_yet() {
        let g = window_geometry_to_persist(true, (3840, 2160), (0, 0), WindowGeometry::default());
        assert_eq!(
            g,
            WindowGeometry {
                maximized: true,
                ..WindowGeometry::default()
            }
        );
    }

    #[test]
    fn non_positive_size_keeps_previous_geometry() {
        // A not-yet-realized window reports (0, 0); don't clobber good
        // geometry with garbage.
        let prev = WindowGeometry {
            width: Some(1024),
            height: Some(768),
            x: Some(10),
            y: Some(20),
            maximized: false,
        };
        let g = window_geometry_to_persist(false, (0, 0), (999, 999), prev);
        assert_eq!(g, prev); // unchanged (maximized already false)
    }

    #[test]
    fn unrealized_size_forces_maximized_false_even_when_prev_was_maximized() {
        // A spurious (0,0) report while the current call is non-maximized
        // must override a stale `prev.maximized == true` rather than carry
        // it forward — the `maximized: false, ..prev` override, not a
        // silent field carry.
        let prev = WindowGeometry {
            width: Some(800),
            height: Some(600),
            x: Some(5),
            y: Some(5),
            maximized: true,
        };
        let g = window_geometry_to_persist(false, (0, 0), (1, 1), prev);
        assert_eq!(
            g,
            WindowGeometry {
                maximized: false,
                ..prev
            }
        );
        assert!(!g.maximized);
    }

    #[test]
    fn maximized_drops_a_corrupt_non_positive_restored_size() {
        // Defence-in-depth: a hand-edited session.xml with a non-positive
        // restored width must not survive into the next save. x/y are left
        // as-is (validated on restore by the monitor check).
        let prev = WindowGeometry {
            width: Some(-1),
            height: Some(0),
            x: Some(50),
            y: Some(50),
            maximized: false,
        };
        let g = window_geometry_to_persist(true, (3840, 2160), (0, 0), prev);
        assert_eq!(
            g,
            WindowGeometry {
                width: None,
                height: None,
                x: Some(50),
                y: Some(50),
                maximized: true,
            }
        );
    }

    // --- off-screen position guard ---

    #[test]
    fn point_inside_a_monitor_is_accepted() {
        // Dual-monitor: primary 1920x1080 at (0,0), secondary to the right.
        let monitors = [(0, 0, 1920, 1080), (1920, 0, 1920, 1080)];
        assert!(point_in_any_monitor(100, 50, &monitors));
        assert!(point_in_any_monitor(2000, 500, &monitors)); // on the second
    }

    #[test]
    fn point_off_all_monitors_is_rejected() {
        // The classic "closed on an unplugged monitor" case: the saved
        // top-left is beyond every current monitor.
        let monitors = [(0, 0, 1920, 1080)];
        assert!(!point_in_any_monitor(3000, 500, &monitors)); // second monitor gone
        assert!(!point_in_any_monitor(-2000, 0, &monitors)); // monitor to the left gone
        assert!(!point_in_any_monitor(0, 2000, &monitors)); // below
    }

    #[test]
    fn negative_position_on_a_left_monitor_is_accepted() {
        // A monitor left of the primary occupies negative X — a saved
        // (-1280, 0) is legitimately on-screen and must be accepted.
        let monitors = [(-1280, 0, 1280, 1024), (0, 0, 1920, 1080)];
        assert!(point_in_any_monitor(-1000, 200, &monitors));
    }

    #[test]
    fn no_monitors_rejects_everything() {
        assert!(!point_in_any_monitor(0, 0, &[]));
    }

    // --- Restore-default-size centring ---

    #[test]
    fn centres_on_the_primary_monitor() {
        use super::centered_in;
        // 1024x768 window on a 1920x1080 monitor at origin.
        assert_eq!(centered_in((0, 0, 1920, 1080), 1024, 768), (448, 156));
    }

    #[test]
    fn centres_on_a_negative_origin_monitor() {
        use super::centered_in;
        // Monitor left of the primary: centred offset stays inside it.
        assert_eq!(centered_in((-1280, 0, 1280, 1024), 800, 600), (-1040, 212));
    }

    #[test]
    fn window_larger_than_monitor_clamps_to_the_origin() {
        use super::centered_in;
        // A window bigger than the monitor must not land above/left of it.
        assert_eq!(centered_in((0, 0, 800, 600), 1024, 768), (0, 0));
    }
}

/// The one entry point for every GTK display-gated scenario in this crate.
///
/// ```text
/// cargo test -p codepp-ui-gtk -- --ignored
/// xvfb-run cargo test -p codepp-ui-gtk -- --ignored
/// ```
///
/// # Why one test function, and why `--test-threads=1` is not enough
///
/// `gtk::init()` records the thread that called it and **panics** on a
/// call from any other thread; every scenario below also drives GDK,
/// which is single-threaded. libtest runs each `#[test]` on its own
/// spawned worker — and, measured rather than assumed, it does so *even
/// at `--test-threads=1`*, which serialises the tests without pinning
/// them to one thread. So a second display-gated `#[test]` anywhere in
/// this crate does not race: it fails outright, with
/// `Attempted to initialize GTK from two different threads`.
///
/// That is not hypothetical. These scenarios were previously three
/// separate `#[test]`s carrying a `--test-threads=1` instruction, and on
/// a clean tree the second and third of them failed on every run — so
/// the print-export path had no live coverage at all while appearing to
/// have a test. Sequencing them inside one function is what the doc
/// comments had always claimed was happening.
///
/// The alternative is `harness = false` integration tests, which is what
/// `ui_cocoa`'s `cocoa_smoke` does for the stricter *main*-thread
/// requirement AppKit imposes. GTK only needs *one* thread, not the
/// first one, so a plain test function suffices — and these scenarios
/// reach private items in their own modules, which an integration test
/// could not.
///
/// **Adding a scenario:** write it as a `pub(crate) fn` in its own
/// module's `#[cfg(test)]` block and call it from here. Do not give it
/// its own `#[test]`.
#[cfg(test)]
mod display_tests {
    #[test]
    #[ignore = "drives real GTK/Scintilla widgets; needs a display (see module docs)"]
    fn gtk_display_scenarios() {
        // Each scenario calls `gtk::init()` itself, which is idempotent
        // on the initialising thread — so they stay individually
        // readable rather than depending on a setup step here.
        crate::platform::doc_binding_tests::view_binding_follows_the_requested_document();
        crate::print::tests::build_print_operation_exports_a_pdf();
        crate::plugin::cross_thread_tests::a_plugins_worker_thread_reaches_scintilla_through_the_main_loop();
        crate::plugin::menu_load_tests::the_plugins_menu_loads_from_the_main_loop();
        crate::dock::content_tests::a_plugin_panel_asks_for_less_than_the_narrowest_band();
        crate::preferences::dialog_tests::the_category_list_shows_the_page_it_names();
        crate::preferences::dialog_tests::the_dialog_opens_with_focus_in_the_category_list();
        crate::preferences::dialog_tests::read_back_takes_every_page_as_the_user_left_it();
        crate::preferences::dialog_tests::the_auto_updater_field_follows_what_the_copy_can_do();
        crate::preferences::dialog_tests::the_edge_field_takes_numbers_and_gates_background_mode();
        crate::dock::departure_tests::a_widget_moved_elsewhere_ends_its_registration();
        crate::dock::departure_tests::a_widget_put_back_keeps_its_registration();
        crate::dock::departure_tests::a_wrapped_widget_stays_until_its_wrapper_leaves();
        crate::dock::departure_tests::a_widget_taken_out_of_its_wrapper_is_caught_at_the_next_reconcile();
        crate::dock::departure_tests::a_panel_parked_after_its_widget_left_is_closed();
        crate::dock::departure_tests::a_destroyed_widget_still_closes_its_panel();
        crate::dock::departure_tests::the_host_lets_go_only_back_in_the_main_loop();
        crate::dock::departure_tests::a_replacement_in_the_same_turn_has_the_slot_to_itself();
        crate::dock::departure_tests::a_live_drag_holds_retirement_until_it_ends();
        crate::dock::departure_tests::a_gesture_on_what_went_mid_drag_does_nothing();
        crate::dock::departure_tests::registrations_awaiting_retirement_are_bounded();
        crate::dock::notice_tests::plugin_panels_hear_how_they_are_shown();
        crate::dock::focus_tests::a_shown_panel_takes_keyboard_focus();
        crate::plugin::host_made_tests::what_plugins_ask_the_host_to_make();
        crate::toolbar::icon_display_tests::built_in_icons_keep_their_cell();
        crate::tabs::icon_display_tests::tab_icons_keep_their_square();
        crate::tab_menu::display_tests::the_menu_is_the_shells_tree();
        crate::scheme::display_tests::the_scheme_follows_the_theme();
        crate::panes::display_tests::tabs_move_between_two_views_on_screen();
        // Last: it has a stand-in plugin told of notifications from here on.
        crate::input_gate::display_tests::input_waits_out_the_documents_notification();
    }
}
