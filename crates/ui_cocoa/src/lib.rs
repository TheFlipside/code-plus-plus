//! Cocoa UI backend for Code++.
//!
//! Scope so far (Phase 5 m2): macOS opens a window hosting a real
//! Scintilla view with the DESIGN.md §4.2 direct-call pair captured,
//! wired to `Shell` — so files open and save, the session restores, the
//! 7-part status bar tracks the buffer, external changes are detected,
//! and worker threads wake the UI through the §5.4 marshaling pattern.
//! The tab strip, the toolbar, the dialogs, UDL styling and the plugin
//! host are later milestones. (Plain code spans, not intra-doc links,
//! for cross-crate references in this file — `ui_cocoa` deliberately
//! does not depend on `ui_win32` or `ui_gtk`, so links to them would be
//! unresolvable and would warn on `cargo doc`.)
//!
//! # Why the menus exist this early
//!
//! They are not decoration. AppKit routes ⌘-chords through menu-item key
//! equivalents, so without a menu there is no path from a keypress to
//! `-[SCIContentView undo:]` / `selectAll:` — the methods Scintilla
//! already implements (`cocoa/ScintillaView.mm:909`, `:939`). Typing
//! works without a menu because that arrives through `keyDown:`; ⌘Z and
//! ⌘A do not.
//!
//! # Why no `NSDocument`
//!
//! Same reasoning as `ui_gtk` declining `gtk::Application` and
//! `ui_win32` calling `CreateWindowExW` directly: Code++'s cold-start
//! budget is 80 ms (DESIGN.md §8) and the document architecture's
//! machinery is not on the critical path to the first frame. `Shell`
//! already owns the buffer/session model that `NSDocument` would
//! duplicate.

// `menu::Actions` has a method for every menu command, and `define_class!`
// recurses for each.
#![recursion_limit = "256"]
#![cfg(target_os = "macos")]
// Same rationale as `editor`, `ui_win32` and `ui_gtk` carry: this
// crate's job is translating between Rust types and Scintilla's
// `wparam`/`lparam`/`sptr_t` shapes, so nearly every `as` is a
// deliberate width or sign change whose range is gated by the Scintilla
// ABI (documented in `Scintilla.h`), not by Rust's type system.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

mod caret;
mod command;
mod delegate;
mod dock;
mod docmap;
mod dropview;
mod editor_menu;
mod fif;
mod menu;
mod panes;
mod platform;
mod plugin;
mod plugin_crash;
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
mod updater;
mod window;
mod workspace;

/// Test-only surface for `tests/cocoa_smoke.rs`; see `plugin::smoke_support`
/// for why it is compiled out of release builds.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub use plugin::smoke_support;

use std::cell::{Cell, RefCell};
use std::fmt;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use codepp_core::perf::Perf;
use codepp_core::preferences::RecentFilesHistoryConfig;
use codepp_core::session::WindowGeometry;
use codepp_editor::EditorHandle;
use codepp_plugin_host::sci_relay::document_is_notifying;
use codepp_scintilla_sys::scintilla_cocoa_new;
use codepp_shell::{Pane, PendingDialog, Shell, UiPlatform};
use dispatch2::DispatchQueue;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::MainThreadOnly as _;
use objc2::Message as _;
use objc2_app_kit::{
    NSAlert, NSAlertStyle, NSApplication, NSApplicationActivationPolicy, NSAutoresizingMaskOptions,
    NSColorSpace, NSControlSize, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType,
    NSOpenPanel, NSSavePanel, NSScreen, NSScroller, NSScrollerStyle, NSView, NSWindow,
    NSWindowStyleMask, NSWindowTabbingMode,
};
use objc2_foundation::{
    MainThreadMarker, NSDictionary, NSNumber, NSPoint, NSRect, NSSize, NSString, NSUserDefaults,
    NSURL,
};

use crate::menu::Actions;
use crate::state::{install, uninstall, with_state, CocoaUiState};
use crate::status::{StatusBar, STATUS_BAR_HEIGHT};
use crate::tabs::TabStrip;
use crate::toolbar::{Toolbar, TOOLBAR_HEIGHT};

/// Initial window size, matching the other two backends' defaults.
const DEFAULT_WIDTH: f64 = 1024.0;
const DEFAULT_HEIGHT: f64 = 768.0;

/// Session auto-save cadence. Same 7 seconds as Win32's `WM_TIMER` arm
/// and GTK's `g_timeout_add_seconds`.
pub(crate) const AUTOSAVE_INTERVAL_SECS: f64 = 7.0;

thread_local! {
    /// The document each view's horizontal scroll range was last seeded
    /// for (the main view's, then the second's), so
    /// the seed fires when the view comes to rest on a different buffer
    /// and not on the bookkeeping swaps `Shell::save_all` makes. `0` is
    /// Scintilla's "no document" value and is never a live pointer, so
    /// the first real binding always seeds. See
    /// [`seed_horizontal_scroll_if_document_changed`].
    ///
    /// **This is a raw pointer used as an identity.** A freed document
    /// replaced by a new one at the same address would make the
    /// comparison read "unchanged" for a buffer that had in fact been
    /// swapped — classic ABA. What rules it out is that **an incoming
    /// document is always allocated before the call that could free the
    /// outgoing one**, so the address handed to a bind is never one that
    /// same bind is about to free. `SCI_CREATEDOCUMENT` runs in
    /// `activate_tab` ahead of the swap, and `action_close_tab`'s
    /// `SCI_RELEASEDOCUMENT` runs while the document is still bound, so
    /// it only drops the refcount 2→1 and never frees.
    ///
    /// Note this is *not* an ordering guarantee inside
    /// `Editor::SetDocPointer` — that releases the outgoing document
    /// **before** assigning the incoming one (`Editor.cxx:5557`), and
    /// `Document::Release` deletes synchronously at refcount zero. An
    /// earlier version of this comment had that backwards. The safety
    /// comes from the caller side, not from Scintilla's ordering.
    ///
    /// **Keyed on the document rather than on `Tab.id`, which is the
    /// obvious alternative and does not work.** `Shell::open_file` moves
    /// `active_tab` at request time, before the load has produced a
    /// document, so the id changes a step ahead of the binding. Measured
    /// by instrumenting both: with an id key the seed fires against the
    /// *outgoing* document while the incoming tab still reports
    /// `scintilla_doc == 0`, and is then skipped on the refresh that
    /// follows the real bind — so the buffer the user ends up looking at
    /// is never seeded at all. It happens to produce the right width
    /// when nothing repaints in between, which is what makes it a
    /// dangerous thing to adopt on inspection.
    ///
    /// A future document-pooling optimisation, or an `activate_tab` that
    /// released before allocating, would break the premise above. There
    /// is no drop-in key to switch to if that happens — a real identity
    /// would have to be threaded from the bind itself.
    static LAST_SEEDED_DOC: [Cell<isize>; 2] = const { [const { Cell::new(0) }; 2] };
    /// Nesting depth of active [`DrainFreeze`] guards. Non-zero while a
    /// modal is up and [`drain_shell`] must not run.
    static MODAL_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// The `--perf` recorder, so [`report_perf`] can reach it from the
    /// application delegate's `applicationWillTerminate:`. It cannot
    /// live on `CocoaUiState`, because the report has to survive the
    /// state being torn down in that same handler.
    static PERF: RefCell<Option<Rc<Perf>>> = const { RefCell::new(None) };
}

/// Fatal setup failures. Mirrors `GtkUiError` variant-for-variant where
/// the failure mode exists on both backends.
#[derive(Debug)]
pub enum CocoaUiError {
    /// Not running on the main thread. AppKit is main-thread-only and
    /// `MainThreadMarker::new()` is how that is proven rather than
    /// assumed; this is unreachable through `codepp-app`, whose `main`
    /// calls straight into `run`, but the type system asks for it.
    NotMainThread,
    /// `scintilla_cocoa_new()` returned null — the vendored engine could
    /// not construct its view. Not a user-recoverable state.
    ScintillaCreate,
    /// The view was created but would not surrender its direct-call
    /// `(fn_ptr, instance_ptr)` pair. Continuing would mean routing
    /// every keystroke through a slower fallback path that DESIGN.md
    /// §4.2 forbids, so this is fatal rather than degraded.
    DirectCallCapture,
    /// `Shell::new` failed — most plausibly the file watcher could not
    /// be created.
    Shell(String),
}

impl fmt::Display for CocoaUiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotMainThread => write!(
                f,
                "the Cocoa backend must run on the main thread — AppKit is main-thread-only"
            ),
            Self::ScintillaCreate => write!(f, "scintilla_cocoa_new() returned null"),
            Self::DirectCallCapture => write!(
                f,
                "Scintilla did not return a direct-call function/instance pair"
            ),
            Self::Shell(e) => write!(f, "failed to start the shell: {e}"),
        }
    }
}

impl std::error::Error for CocoaUiError {}

/// Build the window, wire `Shell`, and run the AppKit event loop until
/// the user quits.
///
/// `perf` carries the clock `main` started; it is inert unless `--perf`
/// was passed. See `codepp_core::perf` for what is measured and why the
/// clock is not started here.
///
/// # Errors
///
/// Returns [`CocoaUiError`] if not called on the main thread, if
/// Scintilla will not construct its view, if the direct-call pair
/// cannot be captured, or if `Shell` will not start. All four are fatal
/// setup failures.
// `perf` is taken by value because this signature is a cross-backend
// contract: `codepp-app` has one arm per backend and they must stay
// identical in shape. It is moved into the thread-local below, so it is
// genuinely consumed.
#[allow(clippy::needless_pass_by_value)]
pub fn run(initial_path: Option<PathBuf>, perf: Perf) -> Result<(), CocoaUiError> {
    // AppKit is main-thread-only, and `MainThreadMarker` is objc2's way
    // of proving that once rather than re-asserting it at every call.
    let mtm = MainThreadMarker::new().ok_or(CocoaUiError::NotMainThread)?;

    let app = NSApplication::sharedApplication(mtm);
    // `Regular` gives a Dock icon, a menu bar, and — the part that
    // matters — the ability to become the active application and receive
    // key events. A plain `cargo run` binary is not in an `.app` bundle,
    // so without this the process launches as an accessory and the
    // window never takes focus.
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);

    // The delegate must be installed before the run loop starts: it
    // answers "quit when the last window closes" and owns the only
    // reliable shutdown hook on this platform. See `crate::delegate`.
    let app_delegate = delegate::AppDelegate::install(&app, mtm);

    let actions = menu::Actions::new(mtm);
    let menu = menu::install(&app, &actions, mtm);

    // Stage the bundled plugin `.dylib`s into the user's plugins dir so
    // they are discoverable without a manual install step. Copies only
    // on first run (or after a rebuild); otherwise four `stat` pairs,
    // which is why it can sit on the startup path at all — see §8 for
    // the measured cost. Runs before discovery, which reads that
    // directory, and before any `dlopen`, which happens later still.
    let staged = codepp_platform::stage_bundled_plugins();
    if staged > 0 {
        tracing::info!(count = staged, "staged bundled plugins");
    }

    let shell = new_shell()?;

    // --- The Scintilla view ---------------------------------------
    //
    // Created exactly once, and never destroyed, removed or reassigned
    // for the life of the process. Tabs switch buffers underneath it
    // with `SCI_SETDOCPOINTER` rather than getting their own views. That
    // is what makes `EditorHandle`'s raw pointers sound — see
    // `EditorHandle::from_cocoa_view`'s safety documentation, and
    // DESIGN.md §7.4, which names an `NSView`-per-tab design as the
    // specific mistake this avoids.
    //
    // SAFETY: `NSApplication::sharedApplication` has run, which is
    // `scintilla_cocoa_new`'s only precondition beyond being on the main
    // thread — proven above by `mtm`.
    let sci_ptr = unsafe { scintilla_cocoa_new() };
    if sci_ptr.is_null() {
        return Err(CocoaUiError::ScintillaCreate);
    }

    // Adopt the +1 reference the shim handed out, **before** anything
    // that can fail, so every early return below releases it through the
    // normal `Drop` rather than leaking. See the shim's ARC section for
    // why it is `__bridge_retained` on the other side.
    //
    // SAFETY: `sci_ptr` is a non-null, +1-retained `ScintillaView`,
    // which is an `NSView` subclass (`cocoa/ScintillaView.h:79`).
    let sci_view: Retained<NSView> = unsafe { Retained::from_raw(sci_ptr.cast::<NSView>()) }
        .ok_or(CocoaUiError::ScintillaCreate)?;

    // Capture the direct-call pair once, here, per DESIGN.md §4.2 —
    // every hot-path operation from now on bypasses the Objective-C
    // message send entirely. Reads through `sci_ptr` while `sci_view`
    // owns the reference, which is fine: the capture takes no ownership.
    //
    // SAFETY: `sci_ptr` is the non-null view `scintilla_cocoa_new` just
    // returned, still owned by `sci_view` and not yet released.
    let editor =
        unsafe { EditorHandle::from_cocoa_view(sci_ptr) }.ok_or(CocoaUiError::DirectCallCapture)?;

    // Notifications: caret moves, edits and save-point transitions. The
    // Cocoa analogue of GTK's `sci-notify` connection and Win32's
    // `WM_NOTIFY` handling. Registered before the window is shown so no
    // early edit is missed.
    //
    // SAFETY: `sci_ptr` is the live view.
    unsafe { connect_view(sci_ptr, Pane::Main) };
    editor_menu::install(&sci_view, editor, Pane::Main, &actions, mtm);

    // The caret blinks as a layer of its own, so a blink redraws no view
    // content (DESIGN.md §8, "macOS 27.0.1"). The layer is attached once
    // the content view has its layer; see `caret`.
    caret::install(editor, &sci_view);

    // --- The window ------------------------------------------------
    let content_rect = NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(DEFAULT_WIDTH, DEFAULT_HEIGHT),
    );
    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::Resizable;

    // An `NSWindow` *subclass*, and the subclass earns its keep: it
    // refuses keyboard focus to the Document Map's miniature, which is
    // bound to the same editable document as the editor and would
    // otherwise take Tab focus and accept typing with no visible caret.
    // See `crate::window` for the measurement.
    let window: Retained<NSWindow> =
        Retained::into_super(window::MainWindow::new(content_rect, style, mtm));

    // **Required, not optional.** A programmatically constructed
    // `NSWindow` defaults to `releasedWhenClosed == true`, which makes
    // `-[NSWindow close]` — what the red traffic-light button calls —
    // send an *extra, unbalanced* `release`. That default is designed
    // for callers who hold no strong reference of their own; here
    // `window` is a `Retained<NSWindow>` that does. Leaving the default
    // would let closing the window deallocate it while a live smart
    // pointer still believed it owned a +1.
    //
    // SAFETY: objc2 marks this `unsafe` because setting it to `true` on
    // a window the caller keeps a `Retained` to is what creates the
    // hazard. Passing `false` is the safe direction: it removes the
    // extra release rather than arming it.
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&NSString::from_str("Code++"));

    // **Opt out of macOS's own window tabbing.** With the default
    // (`Automatic`), AppKit injects a "Show Tab Bar" / "Show All Tabs"
    // group into the View menu and, on request, adds a *second* tab bar
    // above the window's content showing one native tab per window. That
    // is a window-management feature, and Code++ is single-window by
    // design (§10) with its own document tab strip — so those menu items
    // offered a full-width bar that duplicated nothing useful and could
    // never contain more than one entry, while the real tab strip stayed
    // where it was. Reported as confusing, and it was: two things called
    // "tabs", one of them AppKit's and unrelated to the buffers.
    window.setTabbingMode(NSWindowTabbingMode::Disallowed);

    // **Pin the window to sRGB, which halves its compositing memory.**
    //
    // On a wide-gamut / EDR-capable display — every recent Mac —
    // CoreAnimation gives a window's backing surface a half-float RGBA
    // format (`RGhA`, 8 bytes per pixel) so it can represent colours
    // outside sRGB and beyond 1.0. Measured on this machine: three
    // 1926×1346 `RGhA` surfaces at 20.0 MB each. Pinning the colour
    // space drops them to `BGRA` at 4 bytes per pixel — 10.2 MB each,
    // and `phys_footprint` from ~77 MB to ~50 MB (49.5 / 49.5 / 50.2
    // across three release runs), a 35% saving on DESIGN.md §8's
    // most-missed budget. It scales with window area, so a larger
    // window saves proportionally more.
    //
    // **Nothing is lost, because Code++ has no wide-gamut content to
    // lose.** Every colour it draws is a plain 8-bit RGB triple: the
    // lexer themes in `codepp_editor::theme` are hex literals, Scintilla
    // takes `SCI_STYLESETFORE` as packed RGB, and the toolbar icons are
    // sRGB PNGs. Those values *are* sRGB, so rendering them through a
    // half-float EDR pipeline cannot make them more accurate — it only
    // makes the buffer wider.
    //
    // Two things that look like they would do the same and do not,
    // both measured: `setDepthLimit(NSWindowDepthTwentyfourBitRGB)`
    // changed nothing, and neither did `setOpaque(true)`. The format is
    // chosen from the colour space, not from the depth limit.
    window.setColorSpace(Some(&NSColorSpace::sRGBColorSpace()));
    // The tab strip's overflow arrows and scroll offset are only
    // recomputed by `TabStrip::sync`, which runs on tab-list events — so
    // a resize needs a hook of its own. See `Actions`'s
    // `windowDidResize:`.
    //
    // SAFETY: `Actions` implements `NSWindowDelegate`, and AppKit holds
    // the delegate weakly — the window state owns `actions` for the
    // process lifetime, so it cannot dangle.
    window.setDelegate(Some(ProtocolObject::from_ref(&*actions)));

    let (map_view, map_editor) = create_map_miniature()?;

    let views = build_content(
        &window,
        content_rect,
        &sci_view,
        map_view,
        map_editor,
        &actions,
        mtm,
    );

    // --- Install the state ----------------------------------------
    let st = Rc::new(RefCell::new(CocoaUiState {
        window: window.clone(),
        sci_view: sci_view.clone(),
        sci_ptr,
        main_editor: editor,
        second_view: None,
        columns: views.columns,
        keyboard_pane: Pane::Main,
        scroll_floor: ScrollFloor::default(),
        status: views.status,
        toolbar: views.toolbar,
        actions: actions.clone(),
        menu,
        fif_dock: views.fif_dock,
        fif_job: fif::FifJob::default(),
        docmap: views.docmap,
        workspace: views.workspace,
        dock_area: views.dock_area,
        editor_cell: views.editor_cell,
        find_replace: None,
        shell,
    }));
    install(&st);
    PERF.with(|p| *p.borrow_mut() = Some(Rc::new(perf)));

    // --- Startup work ---------------------------------------------
    // The scheme first: the startup styling below is in its colours.
    scheme::init(mtm);
    apply_startup_styles();
    apply_editor_appearance();
    seed_horizontal_scroll(&editor);
    restore_session(initial_path);
    // MUST run *after* `restore_session` — that is what loads
    // session.xml into the shell, and this reads
    // `saved_window_geometry()` from it. Called earlier it would read an
    // empty session and silently do nothing. Same ordering constraint
    // GTK documents.
    restore_window_geometry(&window, mtm);
    // Same ordering constraint, same reason: the persisted View toggles
    // only become readable once session.xml is in the shell. See the
    // function.
    apply_saved_view_settings();
    // Restore the dock arrangement — which panels are open and where
    // (docked, tabbed, floating), band sizes — reopening the workspace
    // folder the last session left open if it still exists. After
    // `restore_session` so the Document Map's miniature binds to the
    // restored active buffer, and after `restore_window_geometry` so
    // floating groups clamp against the window's saved rect. Last of
    // the startup layout work, so the one relayout it ends in is the
    // one that paints.
    dock::apply_saved();

    // Enumerate installed plugins. Records paths only — nothing is
    // `dlopen`ed here, which DESIGN.md §8 makes a hard constraint and
    // the first Plugins-menu open is what actually maps them. The
    // `stage_bundled_plugins` call earlier in this function has already
    // copied the in-tree plugins into this directory.
    plugin::discover();

    // The auto-save timer is retained by the run loop; `actions` must
    // outlive it, which the binding below guarantees.
    let autosave = actions.start_autosave(mtm);

    // The event monitors: the `--perf` latency probe, the always-on
    // plugin-shortcut firing authority (§6.4) and the input gate. All
    // must be kept alive for the session; see `install_event_monitors`.
    let (key_probe, plugin_shortcut_monitor, input_gate) =
        install_event_monitors(&sci_view, &window);

    // Ordering the window front and activating happens in the
    // application delegate's `applicationDidFinishLaunching:`, **not**
    // here. Doing it before `-[NSApplication run]` silently fails for a
    // process outside an `.app` bundle — the window never becomes key
    // and the app never becomes active, so the window server does not
    // route mouse clicks to it. See `crate::activate_main_window` and
    // the delegate for the measurements.

    with_state(|s| {
        let (_, ui) = s.split();
        ui.refresh_dynamic_status();
    });

    // **Cold start is *not* marked here.** It used to be, on the stated
    // grounds that "the window is on screen and the event loop is about
    // to take over" — a claim that was false by the time it was read.
    // Ordering the window front moved into the application delegate in
    // m3b (see `activate_main_window`), so at this point the window has
    // never been shown, the app has never been activated, and nothing
    // has painted. The mark also did not measure the same span as the
    // other two backends, which both close it on a real `SCN_PAINTED`.
    //
    // Measured, m4b: this point is reached at ~155–175 ms, the delegate
    // fires at ~180–230 ms, and the first paint lands at ~225–262 ms —
    // so the old figure under-reported the honest number by 60–95 ms.
    // The mark now lives in `on_sci_notify`'s `SCN_PAINTED` arm, which
    // is exactly where `ui_gtk` and `ui_win32` put theirs.

    // Keep the delegate, the action target and the timer alive for the
    // whole session. The reason is the *weak* references:
    // `NSApplication.delegate` and `NSMenuItem.target` are both unowned,
    // so nothing else holds `app_delegate` or `actions`. (`NSTimer` does
    // strongly retain its target, so `actions` is covered twice over —
    // the menu items are the binding constraint.) Binding to a named
    // local rather than `let _ =` is what pins them: `let _ =` drops
    // immediately.
    let _keepalive = (
        app_delegate,
        actions,
        autosave,
        key_probe,
        plugin_shortcut_monitor,
        input_gate,
    );

    // Blocks until the user quits. Everything after this is unreachable
    // on the standard Quit path — `terminate:` calls `exit()` — which is
    // exactly why session save, the perf report and state teardown live
    // in `applicationWillTerminate:` instead. See `crate::delegate`.
    app.run();

    // Reached only if something stops the run loop without terminating
    // the process — not the standard Quit path, where `terminate:` calls
    // `exit()`. Harmless to repeat: `save_session_now` is idempotent and
    // `uninstall` is a no-op once the state is gone.
    save_session_now();
    report_perf();
    uninstall();
    Ok(())
}

/// Build the `Shell`, with the §5.4 cross-thread wake and the signer for
/// plugin panels' startup commands.
///
/// Worker threads (the file loader, the watcher) never touch views or
/// Scintilla. They push a typed message onto a channel and call the wake
/// closure, which hops to the main thread; the main thread then drains
/// the channel and applies the results. `exec_async` takes
/// `FnOnce() + Send`, so the closure must carry no AppKit references —
/// exactly like Win32's `PostMessage(WM_APP_WAKE, 0, 0)`, which carries no
/// payload either, and like GTK's `MainContext::invoke`. It finds the
/// state through a main-thread thread-local once it arrives, the way the
/// Win32 `wnd_proc` recovers its state from `GWLP_USERDATA`.
///
/// The signer is what lets a plugin panel this host recorded come back
/// at the next start by running its command, with Preferences →
/// Security's guard on (the default), while one from an edited or copied
/// session does not. Installed before discovery and the startup restore,
/// which both consult it; the key itself is not touched until something
/// is signed or checked. See `codepp_platform::panel_key`.
fn new_shell() -> Result<Shell, CocoaUiError> {
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {
        DispatchQueue::main().exec_async(|| {
            drain_shell();
        });
    });
    let mut shell = Shell::new(wake).map_err(|e| CocoaUiError::Shell(e.to_string()))?;
    let panel_signer =
        codepp_platform::panel_key::PanelSigner::new(codepp_platform::panel_key_path());
    shell.set_panel_signer(Box::new(move |message| panel_signer.sign(message)));
    Ok(shell)
}

/// RAII freeze of [`drain_shell`] for the span of a modal.
///
/// **This is a correctness guard, not tidiness.** `NSAlert::runModal`
/// and the `NSOpenPanel`/`NSSavePanel` panels spin a nested run loop,
/// and GCD's main-queue source is serviced in that loop — so the §5.4
/// wake fires *during* a modal. A `drain_shell` dispatched there calls
/// `Shell::drain`, and both `apply_load_result`'s failed-fresh-open
/// branch and `apply_file_change` can move `Shell.active_tab`. Save As
/// reads the active tab only *after* its panel returns, so without this
/// freeze a worker completing mid-panel could slide a different buffer
/// under the user's decision and write the wrong file's contents to the
/// path they chose. GTK closed the identical hazard with the same shape
/// (DESIGN.md §7.4); this is the Cocoa port of it.
///
/// Two properties a bare boolean would not have:
///
///   * **Panic-safe.** The freeze lifts in `Drop`, so a panic inside a
///     modal handler cannot leave `drain_shell` frozen for the rest of
///     the session (which would silently kill reload prompts and
///     load-completion rebinds).
///   * **Reentrancy-safe.** It is a depth count, so nested modals stay
///     frozen until the outermost one finishes rather than the first
///     inner one lifting the freeze early.
///
/// Nothing is lost while frozen: the shell's channels are unbounded, so
/// work merely lands after the modal instead of during it. The caller
/// flushes once on release.
///
/// **Not only modals.** Anything that spins a nested run loop needs
/// this, because GCD's main-queue source is serviced in those loops too.
/// The tab strip's drag-reorder tracking loop
/// (`tabs::TabButton::track`) is the non-modal case: it pumps
/// `NSEventTrackingRunLoopMode` by hand, and a worker completing
/// mid-drag would otherwise reach `refresh_tab_chrome` → `TabStrip::sync`,
/// which removes every control in the strip — including the button whose
/// `mouseDown:` is still on the stack running that loop — and could pop
/// a modal alert while the mouse button is still physically held.
pub(crate) struct DrainFreeze;

impl DrainFreeze {
    pub(crate) fn new() -> Self {
        MODAL_DEPTH.with(|d| d.set(d.get() + 1));
        Self
    }

    fn active() -> bool {
        MODAL_DEPTH.with(std::cell::Cell::get) > 0
    }
}

impl Drop for DrainFreeze {
    fn drop(&mut self) {
        MODAL_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

/// RAII set-and-clear of a thread-local latch, cleared on every exit
/// path — a panic caught at a callback boundary included, which a bare
/// `set(true)` … `set(false)` pair would leave stuck for the session.
/// The same guard `ui_gtk` keeps, for the plugin bridge's re-entry
/// latches (`plugin::close_plugin_panel`, `plugin::deliver_dock_notices`).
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

/// Run `f` at a boundary that native code calls into.
///
/// **Why every AppKit and Scintilla callback needs this.** A Rust panic
/// unwinding out of one of those entry points passes through frames that
/// are not Rust's — `objc_msgSend`, `-[NSApplication sendEvent:]`,
/// Scintilla's own C++ dispatch. `on_sci_notify` is declared plain
/// `extern "C"`, where a foreign unwind is undefined behaviour outright;
/// the `#[unsafe(method(...))]` overrides go through objc2's
/// `extern "C-unwind"` trampoline, which defines the *edge* but says
/// nothing about whether the AppKit frames above it survive a foreign
/// unwind. Neither is a risk worth carrying for the sake of a backtrace.
///
/// The rest of the workspace already treats this as non-negotiable —
/// `ui_win32`'s window and dialog procs, `ui_gtk`'s signal handlers and
/// `plugin-host`'s dispatcher all wrap their native-invoked boundaries
/// the same way (DESIGN.md §6.5 states the convention for the plugin
/// case). `ui_cocoa` had simply never adopted it.
///
/// A caught panic is logged and swallowed, and the caller gets
/// `fallback`. That is the right trade at a UI callback: the alternative
/// is aborting the process over, say, a paint that could not compute a
/// rectangle. It is not a licence to panic — nothing here is expected to,
/// and the log line is deliberately at `error` so one that does is not
/// mistaken for normal operation.
///
/// Note the release profile sets `panic = "abort"` (DESIGN.md §9.1), so
/// in a shipped build the process dies before any of this runs. This
/// earns its place in dev and test builds, which unwind by default —
/// i.e. exactly where a developer is most likely to trip a panic and
/// least likely to want undefined behaviour as the diagnostic.
pub(crate) fn at_callback_boundary<R>(
    entry: &'static str,
    fallback: R,
    f: impl FnOnce() -> R,
) -> R {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|_| {
        tracing::error!(entry, "panic caught at a native callback boundary");
        fallback
    })
}

/// Have Scintilla tell [`on_sci_notify`] what happens in `view`, the host's
/// own view `pane`.
///
/// # Safety
///
/// `view` must be a live `ScintillaView`.
pub(crate) unsafe fn connect_view(view: *mut std::ffi::c_void, pane: Pane) {
    // The number the callback is handed back is the view's, as plugins
    // number the views.
    let number = pane.npp_view() as isize;
    // SAFETY: the caller's live view; `on_sci_notify` matches
    // `SciNotifyFunc` and cannot unwind out of it.
    unsafe {
        codepp_scintilla_sys::scintilla_cocoa_set_notify_callback(view, on_sci_notify, number);
    }
}

/// Scintilla's notification callback, for both of the host's own views.
///
/// The Cocoa counterpart of GTK's `sci-notify` handler and Win32's
/// `WM_NOTIFY` arm. Registered by [`connect_view`], whose number says which
/// view notified — the views made for plugins have
/// `plugin::on_plugin_sci_notify` — see
/// `scintilla_cocoa_set_notify_callback` for why the entry point it goes
/// through is the deprecated one.
///
/// **This is on the keystroke path**, so what it does per notification
/// matters against DESIGN.md §8's 5 ms p99 budget:
///
///   * `SCN_UPDATEUI` and `SCN_MODIFIED` both refresh the status bar —
///     a handful of direct-calls plus label writes AppKit elides when
///     the string is unchanged. This is what makes Ln/Col/length track
///     typing instead of updating only when some unrelated model event
///     happened to repaint them. Both are handled because the two have
///     different timing; see the comment on the arm itself.
///   * `SCN_SAVEPOINTLEFT` / `SCN_SAVEPOINTREACHED` are the dirty
///     transitions. They are *edges*, not per-keystroke, so rebuilding
///     the strip there is cheap — but the strip is also rebuilt from
///     `SCN_UPDATEUI` when the cached marker disagrees with reality
///     ([`refresh_shown_dirty`]), which the common case finds it does not.
///   * `SCN_URIDROPPED` is a file dropped on the view
///     ([`dropview::dropped_on_editor`]).
///   * `SCN_FOCUSIN` brings the view to the front, if the other is there
///     ([`panes::view_focused`]).
///
/// Deliberately does **not** call `drain_shell`: that is the worker-wake
/// path, and running it per keystroke would poll channels thousands of
/// times a second for no reason.
///
/// # The re-entrancy contract this depends on
///
/// This fires synchronously from inside Scintilla, which may be inside
/// a `with_state` borrow *we* took — `Shell::drain` reaching
/// `replace_doc_text` → `SCI_SETTEXT` → `SCN_MODIFIED` is a live example.
/// `with_state` then declines (`try_borrow_mut` fails) and this handler
/// silently does nothing, which is why it cannot panic across the FFI
/// boundary — but it also means the refresh is *skipped* for that edit.
///
/// **So any code path that changes buffer text from inside a
/// `with_state` closure must refresh the chrome itself afterwards.**
/// Every current one does (`drain_shell` calls `refresh_dynamic_status`
/// inline and `refresh_tab_chrome` after the borrow; `run`'s startup
/// path calls `refresh_tab_chrome`). Nothing enforces it, so a new
/// caller that forgets would leave the status bar and dirty marker
/// stale with no other symptom.
///
/// # Safety
///
/// Called by Scintilla on the main thread. `lparam` is an
/// `SCNotification*` when `message` is
/// [`codepp_scintilla_sys::COCOA_WM_NOTIFY`], live for the
/// duration of this synchronous call and owned by Scintilla.
unsafe extern "C" fn on_sci_notify(number: isize, message: u32, _wparam: usize, lparam: usize) {
    // Plain `extern "C"`, so an escaping panic is undefined behaviour
    // rather than merely unwise. See [`at_callback_boundary`].
    at_callback_boundary("SCN_notify", (), || {
        // SAFETY: unchanged from the enclosing signature's contract —
        // `lparam` is the live `SCNotification` Scintilla passed.
        let pane = i32::try_from(number)
            .ok()
            .and_then(Pane::from_npp_view)
            .unwrap_or(Pane::Main);
        unsafe { on_sci_notify_inner(pane, message, lparam) }
    });
}

/// The body of [`on_sci_notify`], so the panic guard wraps it whole.
///
/// # Safety
///
/// `lparam` must be a live `SCNotification*` for the duration of the
/// call, which is what Scintilla passes for `WM_NOTIFY`.
unsafe fn on_sci_notify_inner(pane: Pane, message: u32, lparam: usize) {
    if message != codepp_scintilla_sys::COCOA_WM_NOTIFY || lparam == 0 {
        return;
    }
    // SAFETY: for `WM_NOTIFY` the Cocoa backend passes `&scn` — a live
    // `SCNotification` — and `Sci_NotifyHeader` is its `#[repr(C)]`
    // prefix, so this is a prefix read rather than a reinterpretation.
    // Valid only for this synchronous call, which is all it is used for.
    let code = unsafe { (*(lparam as *const codepp_scintilla_sys::Sci_NotifyHeader)).code };

    // Plugins are told first, as in Notepad++, before anything below
    // acts on the notification.
    //
    // SAFETY: `lparam` is the live `SCNotification` of this call.
    unsafe {
        plugin::relay_sci_notification(
            lparam as *const codepp_plugin_host::SCNotification,
            plugin::view_slot(pane),
        );
    }

    // SAFETY: as above, and a whole `SCNotification`.
    let (updated, changed) = unsafe {
        let scn = lparam as *const codepp_plugin_host::SCNotification;
        ((*scn).updated, (*scn).modification_type)
    };
    // A mark set or cleared, one notification for each. Nothing below shows
    // any.
    if code == codepp_scintilla_sys::SCN_MODIFIED
        && changed & codepp_scintilla_sys::SC_MOD_CHANGEINDICATOR != 0
    {
        return;
    }

    match code {
        // Both, not just `SCN_UPDATEUI`. `SCN_MODIFIED` is emitted
        // synchronously from the edit itself, whereas `SCN_UPDATEUI`
        // arrives on Scintilla's paint/idle pass (`Editor::Paint` →
        // `NotifyUpdateUI`). Measured, not assumed: the smoke test
        // drives an edit with no run loop running and observes
        // `SCN_SAVEPOINTLEFT` but zero `SCN_UPDATEUI`. Handling only the
        // latter would tie Ln/Col/length to paint timing rather than to
        // the edit — fine while the window is visible, wrong when it is
        // occluded or a batch of programmatic edits lands between
        // frames. The refresh is idempotent, so handling both costs a
        // repeat rather than risking a stale bar.
        codepp_scintilla_sys::SCN_UPDATEUI | codepp_scintilla_sys::SCN_MODIFIED => {
            // Promotes a pending key press to a real measurement. Only
            // for `SCN_MODIFIED` — `SCN_UPDATEUI` fires for a caret move
            // with no edit, and promoting there would time keys that
            // changed no text. See `codepp_core::perf`.
            if code == codepp_scintilla_sys::SCN_MODIFIED {
                if let Some(p) = PERF.with(|p| p.borrow().clone()) {
                    p.text_modified();
                }
            }
            // The caret follows a move or a scroll. Not on `SCN_MODIFIED`,
            // which arrives inside the edit; the paint that follows it
            // syncs again.
            if code == codepp_scintilla_sys::SCN_UPDATEUI && pane == Pane::Main {
                caret::sync();
            }
            // What the selection and the caret ask for. Outside the borrow:
            // marking notifies the other view of the same document.
            if code == codepp_scintilla_sys::SCN_UPDATEUI {
                if let Some((editor, other)) =
                    with_state(|st| Some((st.view(pane)?, st.shown_beside(pane)))).flatten()
                {
                    editor.highlight(updated, other.as_ref());
                }
            }
            // The status bar and the Document Map follow the view in front
            // only.
            let in_front = with_state(|st| {
                let in_front = pane == st.shell.front_pane();
                if in_front {
                    let (_, ui) = st.split();
                    ui.refresh_dynamic_status();
                }
                in_front
            });
            // The Document Map's orange box tracks the viewport, so it
            // moves on a scroll (`SCN_UPDATEUI`) and its extent changes
            // on an edit (`SCN_MODIFIED`). A no-op — one `Cell` read —
            // while the map is closed, which is the common case.
            //
            // On a keystroke that also flips the dirty bit this
            // recomputes twice, because `refresh_tab_chrome` below ends
            // in `sync_to_active_tab`. Left alone deliberately: that
            // path runs only on a dirty *edge*, and the alternative —
            // making one of the two conditional on the other — trades a
            // handful of direct-calls for a way to miss a refresh, which
            // is the failure this backend keeps having to fix.
            if in_front == Some(true) {
                docmap::refresh();
            }
            // Cheap guard: only touch the strip when a dirty marker
            // would actually change. Without this, every caret move
            // would rebuild every tab button.
            if refresh_shown_dirty() {
                refresh_tab_chrome();
            }
        }
        // The container lexer's request for styling. Only a UDL buffer
        // can produce one — every other language is a Lexilla lexer,
        // which styles itself and never asks the host — so the handler
        // re-checks the active language and does nothing otherwise.
        //
        // `position` is read through `Sci_NotificationText`, the
        // `#[repr(C)]` prefix of the real notification, which is a prefix
        // read rather than a reinterpretation. Same trick GTK's
        // `style_needed_position` uses on its boxed payload.
        codepp_scintilla_sys::SCN_STYLENEEDED => {
            // SAFETY: as for the `code` read above — `lparam` is a live
            // `SCNotification*` for this synchronous call, and
            // `Sci_NotificationText` lays out `nmhdr` then `position` at
            // the same offsets `Scintilla.h` does.
            let position = unsafe {
                (*(lparam as *const codepp_scintilla_sys::Sci_NotificationText)).position
            };
            // A negative `position` would be a Scintilla contract
            // violation; treat it as nothing to style rather than
            // wrapping it into a huge range.
            if let Ok(target) = usize::try_from(position) {
                udl::on_style_needed(pane, target);
            }
        }
        // A file dropped on the editor, which takes it before the content
        // view could.
        codepp_scintilla_sys::SCN_URIDROPPED => dropview::dropped_on_editor(),
        codepp_scintilla_sys::SCN_FOCUSIN => {
            if pane == Pane::Main {
                caret::focus_in();
            }
            panes::view_focused(pane);
        }
        codepp_scintilla_sys::SCN_FOCUSOUT if pane == Pane::Main => caret::sync(),
        codepp_scintilla_sys::SCN_SAVEPOINTLEFT | codepp_scintilla_sys::SCN_SAVEPOINTREACHED => {
            refresh_tab_chrome();
        }
        // Width tracking recomputes `scrollWidth` during layout, so the
        // floor has to be re-asserted after Scintilla has painted —
        // otherwise it lasts only until the next relayout. Cheap: one
        // read, and a write only when the width actually fell below the
        // viewport. See `clamp_scroll_width_to_viewport`.
        codepp_scintilla_sys::SCN_PAINTED => {
            // Cold start closes here, on a **real** first paint — the
            // same span `ui_gtk` and `ui_win32` measure, so the three
            // figures in §8 are finally the same quantity. `painted()`
            // closes any keystroke intervals waiting on this paint; see
            // `install_key_probe`, which opens them.
            //
            // The main view's paints only: that is the view the key
            // probe watches. Besides the two editor views nothing can
            // reach here, since only they have this callback installed:
            // the Document Map's miniature has none, and the views made
            // for plugins have another.
            //
            // Before the layout repair below, which takes a `with_state`
            // borrow: the mark is a plain timestamp and must not be
            // hostage to a re-entrant decline.
            if let Some(p) = PERF
                .with(|p| p.borrow().clone())
                .filter(|_| pane == Pane::Main)
            {
                p.mark_first_draw();
                p.painted();
            }
            // The updater starts once a frame is on screen, and not
            // before (DESIGN.md §11.2). This only queues its start.
            updater::after_paint();
            // The plugins that supply lexers load once a frame is on
            // screen too. This only queues their pass, once.
            plugin::lexer_plugins_after_paint();
            // After a resize, a zoom or a margin change, which reach the
            // caret's place only through a paint. No borrow taken.
            if pane == Pane::Main {
                caret::sync();
            }
            with_state(|st| {
                let Some((view, editor, floor)) = st.sci_view_of(pane) else {
                    return;
                };
                // Repair first, measure second. `clamp_scroll_width_to_viewport`
                // reads the clip's width, and on a paint that follows a
                // re-tile that width is the wrong, scroller-covering one —
                // measuring first would take it for the viewport and floor
                // the width above the real one, a scroll range for nothing.
                // The views made for plugins keep the same order
                // (`plugin::forward_plugin_sci_notify`).
                if let Some(mtm) = MainThreadMarker::new() {
                    enforce_scroller_layout(view, mtm);
                }
                clamp_scroll_width_to_viewport(&editor, view, floor);
                // A tab's top partway into a wrapped line waits for the
                // paint that wraps it. A paint made inside a borrow, where
                // this is declined, leaves it to the next paint.
                editor.settle_wrapped_top();
                // The line-number margin is as wide as the numbers on
                // screen: a scroll, an edit, a fold, a resize or a zoom
                // can change them, and each ends in a paint. Five direct
                // calls when nothing changed. Declined with the rest of
                // this closure for a paint made inside a borrow, which
                // leaves the fit to the next paint.
                editor.fit_line_number_width(platform::LINE_NUMBER_MARGIN);
            });
        }
        _ => {}
    }
}

/// Create the Document Map's miniature: the **second** permanent
/// Scintilla view, and the last one.
///
/// See `docmap`'s module docs for what it is, and the source scan in
/// `source_invariants` that pins every place a Scintilla view is made.
/// Like the main view
/// it is created once and never destroyed, removed or reassigned; it
/// shares each tab's document through `SCI_SETDOCPOINTER` rather than
/// owning any text of its own, which is what keeps the `Copy`,
/// lifetime-free `EditorHandle` it returns sound.
///
/// **Deliberately no notification callback is registered for it.** That
/// keeps `on_sci_notify` the editor views' own path: its `SCN_PAINTED` arm closes
/// the cold-start mark and any pending keystroke interval, and a
/// miniature repaint must not be able to close either.
fn create_map_miniature() -> Result<(Retained<NSView>, EditorHandle), CocoaUiError> {
    // SAFETY: same preconditions as the main view in `run` —
    // `NSApplication::sharedApplication` has run and this is the main
    // thread, both established there before this is called.
    let ptr = unsafe { scintilla_cocoa_new() };
    if ptr.is_null() {
        return Err(CocoaUiError::ScintillaCreate);
    }
    // Adopt the +1 the shim handed out before anything that can fail, so
    // an early return below releases it through `Drop` rather than
    // leaking. Same discipline as the main view.
    //
    // SAFETY: a non-null, +1-retained `ScintillaView`, an `NSView` subclass.
    let view: Retained<NSView> =
        unsafe { Retained::from_raw(ptr.cast::<NSView>()) }.ok_or(CocoaUiError::ScintillaCreate)?;
    // SAFETY: the non-null view just returned, still owned by `view`.
    let editor =
        unsafe { EditorHandle::from_cocoa_view(ptr) }.ok_or(CocoaUiError::DirectCallCapture)?;
    // Scintilla's view takes drops, and text dropped here would go into the
    // document the editor shows. A file goes on to the window's content
    // view, which opens it; a floating map's window has none, and refuses.
    if let Some(content) = editor_scroll_view(&view).and_then(|scroll| scroll.documentView()) {
        content.unregisterDraggedTypes();
    }
    Ok((view, editor))
}

/// Everything [`build_content`] assembles, for `run` to move into the
/// window state.
struct ContentViews {
    status: StatusBar,
    columns: panes::Columns,
    toolbar: Toolbar,
    fif_dock: fif::FifDock,
    docmap: docmap::DocMapPanel,
    workspace: workspace::WorkspacePanel,
    dock_area: Retained<dock::DockArea>,
    editor_cell: Retained<NSView>,
}

/// Assemble the window's content view and the three chrome strips.
///
/// Split out of [`run`] purely for length; the layout reasoning lives in
/// the comments below rather than at the call site.
fn build_content(
    window: &NSWindow,
    content_rect: NSRect,
    sci_view: &Retained<NSView>,
    map_view: Retained<NSView>,
    map_editor: EditorHandle,
    actions: &Retained<Actions>,
    mtm: MainThreadMarker,
) -> ContentViews {
    shorten_tooltip_delay();
    // Content layout, bottom-up in Cocoa's unflipped coordinates: status
    // bar, then the dock area, then the toolbar at the top. The dock
    // area is the only flexible one; springs-and-struts express that
    // exactly, and `CocoaUi::relayout_chrome` re-derives every band on
    // each resize anyway.
    //
    // The content view is a subclass so the whole window accepts dropped
    // files (see `crate::dropview`); Cocoa attaches drag destinations to
    // views, not windows.
    let content = dropview::ContentView::new(content_rect, mtm);
    let status = StatusBar::new(DEFAULT_WIDTH, mtm);
    let toolbar = Toolbar::new(DEFAULT_WIDTH, actions, mtm);
    // Starts hidden and contributes no height until a search opens it.
    let fif_dock = fif::FifDock::new(DEFAULT_WIDTH, actions, mtm);
    // The two dockable panels' content — built once here, hosted by the
    // dock from now on (docked, tabbed, floating, or parked hidden).
    let docmap = docmap::DocMapPanel::new(map_view, map_editor, mtm);
    let workspace = workspace::WorkspacePanel::new(actions, mtm);

    // The dock area between the toolbar and the status bar: the view
    // `crate::dock` carves side bands out of. Flipped, so the model's
    // top-down rects place its children verbatim — see the module docs.
    let area_h = DEFAULT_HEIGHT - STATUS_BAR_HEIGHT - TOOLBAR_HEIGHT;
    let dock_area = dock::DockArea::new(
        NSRect::new(
            NSPoint::new(0.0, STATUS_BAR_HEIGHT),
            NSSize::new(DEFAULT_WIDTH, area_h),
        ),
        mtm,
    );
    dock_area.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );

    // The editor cell: the two views' columns, each a tab strip over its
    // editor, over the FIF dock. This is the one view the dock area carves
    // the side bands around, placed at `DockFrame::editor` on every layout
    // pass and never reparented — so the Scintilla views inside it are
    // never reparented either. An ordinary unflipped view: its children
    // keep their own springs-and-struts in the cell's coordinates.
    let editor_cell = NSView::initWithFrame(
        NSView::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(DEFAULT_WIDTH, area_h)),
    );
    let columns = panes::Columns::new(panes::Column::new(
        TabStrip::new(Pane::Main, DEFAULT_WIDTH, mtm),
        sci_view,
        editor_cell.bounds(),
        mtm,
    ));
    editor_cell.addSubview(&columns.main.view);
    editor_cell.addSubview(&fif_dock.container);
    dock_area.addSubview(&editor_cell);

    // The toolbar is the topmost strip, above the tabs — Notepad++'s
    // order, and `ui_gtk`'s: pinned to the top, width-sizable, flexible
    // gap below.
    toolbar.container.setFrame(NSRect::new(
        NSPoint::new(0.0, STATUS_BAR_HEIGHT + area_h),
        NSSize::new(DEFAULT_WIDTH, TOOLBAR_HEIGHT),
    ));
    toolbar.container.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMinYMargin,
    );

    content.addSubview(&dock_area);
    content.addSubview(&status.container);
    content.addSubview(&toolbar.container);
    // **Every dockable panel built above must be handed over here.** A
    // view that is never parented is not an error anyone notices: it
    // keeps its frame, reports `isHidden == false`, hands out its
    // subviews, and answers every question a probe thinks to ask — it
    // simply never draws. `workspace.container` once shipped missing
    // from the content view and the panel was a blank rectangle; the
    // source scan `every_panel_is_handed_to_the_dock` exists because of
    // it. `dock::install` parks both panels under the content view and
    // hosts them from there on.
    dock::install(
        window,
        &content,
        dock::DockHosts {
            area: dock_area.clone(),
            editor_cell: editor_cell.clone(),
            workspace: workspace.container.clone(),
            docmap: docmap.container.clone(),
        },
        actions,
        mtm,
    );
    window.setContentView(Some(&content));

    ContentViews {
        status,
        columns,
        toolbar,
        fif_dock,
        docmap,
        workspace,
        dock_area,
        editor_cell,
    }
}

/// Observe key presses so `--perf` can measure keystroke latency.
///
/// The opening edge of the DESIGN.md §8 interval. The other two edges
/// already exist — `SCN_MODIFIED` promotes a press to a real
/// measurement and `SCN_PAINTED` closes it — so this is what makes the
/// macOS latency row measurable at all; before it, `painted()` closed
/// intervals nothing ever opened.
///
/// **A local event monitor, not a subclass.** Win32 matches `WM_CHAR`
/// in its own message pump and GTK connects `key-press-event` to the
/// Scintilla widget. Neither shape exists here: the pump is
/// `-[NSApplication run]`, and the view that receives keys is
/// `SCIContentView` inside the vendored Scintilla tree, which
/// DESIGN.md §4.1 keeps unforked. A local monitor sees every key event
/// this process is about to dispatch, and returning the event unchanged
/// leaves delivery exactly as it was — the same "observe, never
/// swallow" rule `ui_gtk`'s handler documents.
///
/// Two filters, matching the other backends:
///
/// * **The editor must be the first responder.** Without it, typing in
///   the Find panel's query field would open intervals that no editor
///   paint ever closes; they would sit in `pending` until some unrelated
///   repaint closed them and report the time spent in the dialog as
///   keystroke latency. `ui_win32` documents the identical hazard for
///   its own dialogs.
/// * **⌘ and ⌃ chords are excluded**, being the macOS equivalents of the
///   Ctrl chord §8 excludes: they are commands, not typed characters,
///   and a paste's redraw is a different quantity large enough to
///   dominate the tail. ⌥ is *not* excluded — it composes real
///   characters (⌥e, ⌥u), exactly as `ui_gtk` reasons about `AltGr`.
///
/// Returns the monitor, which the caller must keep alive; dropping it
/// unregisters the observation.
/// Install the event monitors and return them for the caller to keep
/// alive: the `--perf` latency probe (only when `--perf` is set), the
/// always-on plugin-shortcut firing monitor and the input gate. Grouped so `run`
/// wires event observation in one place.
type EventMonitor = Option<Retained<objc2::runtime::AnyObject>>;
fn install_event_monitors(
    sci_view: &NSView,
    window: &NSWindow,
) -> (EventMonitor, EventMonitor, EventMonitor) {
    // `None` when the state is somehow unreachable, which only costs a
    // measurement — never a failed startup.
    let key_probe = PERF
        .with(|p| p.borrow().clone())
        .and_then(|perf| install_key_probe(sci_view, window, &perf));
    let plugin_shortcut_monitor = install_plugin_shortcut_monitor(window);
    (
        key_probe,
        plugin_shortcut_monitor,
        install_input_gate(window),
    )
}

/// Hold back the user's input to the host's own windows while a plugin
/// runs a run loop inside a notification of Scintilla's document.
///
/// Such a notification is raised with the document at work, and bringing
/// another tab to the front takes the document off the view, or frees it
/// (`document_is_notifying`). A plugin that loops in there, to wait on a
/// window of its own say, still has the host's tabs and panels on screen.
/// So presses, releases and keys for those windows go no further; the
/// plugin's window, and its panel docked in the host's, stay usable,
/// since the loop may be waiting for them. The menu bar belongs to no
/// window: `menu::validate` refuses its items, and the content view a
/// drop.
fn install_input_gate(window: &NSWindow) -> EventMonitor {
    let window = window.retain();
    let handler = block2::RcBlock::new(move |event: std::ptr::NonNull<NSEvent>| {
        // SAFETY: AppKit hands the monitor a live, autoreleased event for
        // the duration of the call.
        let event: &NSEvent = unsafe { event.as_ref() };
        let held = document_is_notifying()
            && at_callback_boundary("input_gate", false, || {
                let Some(target) = MainThreadMarker::new().and_then(|mtm| event.window(mtm)) else {
                    return false;
                };
                // A key is for the view with the focus; the menu bar's
                // equivalents find nothing enabled.
                let theirs = if event.r#type() == NSEventType::KeyDown {
                    plugin::focus_is_in_plugin_panel(&target)
                } else {
                    plugin::is_over_plugin_panel(&target, event.locationInWindow())
                };
                plugin::is_host_window(&target, &window) && !theirs
            });
        if held {
            std::ptr::null_mut()
        } else {
            std::ptr::from_ref::<NSEvent>(event).cast_mut()
        }
    });
    let mask = NSEventMask::KeyDown
        | NSEventMask::LeftMouseDown
        | NSEventMask::LeftMouseUp
        | NSEventMask::RightMouseDown
        | NSEventMask::RightMouseUp
        | NSEventMask::OtherMouseDown
        | NSEventMask::OtherMouseUp;
    // SAFETY: as for the monitors above.
    unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &handler) }
}

fn install_key_probe(
    sci_view: &NSView,
    window: &NSWindow,
    perf: &Rc<Perf>,
) -> Option<Retained<objc2::runtime::AnyObject>> {
    if !perf.enabled() {
        return None;
    }
    let perf = Rc::clone(perf);
    let sci_view = sci_view.retain();
    let window = window.retain();
    let handler = block2::RcBlock::new(move |event: std::ptr::NonNull<NSEvent>| {
        // SAFETY: AppKit hands the monitor a live, autoreleased event
        // for the duration of the call.
        let event: &NSEvent = unsafe { event.as_ref() };
        at_callback_boundary("perf:keyDown", (), || {
            if event_is_typed_into_editor(event, &window, &sci_view) {
                perf.key_pressed();
            }
        });
        // Unmodified: this observes, it must never swallow.
        std::ptr::from_ref::<NSEvent>(event).cast_mut()
    });
    // SAFETY: the block outlives the call — `RcBlock` is refcounted and
    // AppKit retains the handler for the monitor's lifetime.
    unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &handler) }
}

/// Whether a key event is a character typed into the editor, rather than
/// a command chord or a keystroke aimed at some other view.
fn event_is_typed_into_editor(event: &NSEvent, window: &NSWindow, sci_view: &NSView) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    if event.window(mtm).as_deref() != Some(window) {
        return false;
    }
    let Some(responder) = window.firstResponder() else {
        return false;
    };
    let Ok(view) = responder.downcast::<NSView>() else {
        return false;
    };
    if !view.isDescendantOf(sci_view) {
        return false;
    }
    modifiers_type_a_character(event.modifierFlags())
}

/// Whether a key event's modifiers describe a *typed character* rather
/// than a command chord.
///
/// Split out so the decision is unit-testable without a live `NSEvent`,
/// a window and a first responder — the interesting part is which flags
/// are in the set, and a future edit flipping it would otherwise change
/// what §8's latency figures mean with nothing to catch it.
///
/// ⌘ and ⌃ are the macOS equivalents of the Ctrl chord §8 excludes. **⌥
/// is deliberately not excluded**, and the reason differs from GTK's:
/// there, `Ctrl` is excluded only when `Alt` is absent, because Ctrl+Alt
/// is `AltGr` and types real characters. macOS has no Control-based
/// composition, so Control can be excluded outright — but Option alone
/// composes (⌥e, ⌥u), so it must not be.
fn modifiers_type_a_character(flags: NSEventModifierFlags) -> bool {
    !flags.intersects(NSEventModifierFlags::Command | NSEventModifierFlags::Control)
}

/// Map a macOS key-equivalent code point (from `charactersIgnoringModifiers`)
/// back to the Win32 virtual-key code the shortcut cache stores. The
/// inverse of `plugin::chord_to_key_equivalent`'s key half, over exactly
/// the set `core::shortcuts::portable_key` covers. `None` for anything
/// outside that set (punctuation, dead keys), which the cache never holds
/// a registrable entry for anyway.
fn vk_from_ns_char(ch: u32) -> Option<u8> {
    match ch {
        0x20 => Some(0x20),                                  // Space
        0x30..=0x39 | 0x41..=0x5A => Some(ch as u8),         // '0'..'9' / 'A'..'Z' == VK
        0x61..=0x7A => Some((ch - 0x20) as u8),              // 'a'..'z' -> VK upper
        0xF704..=0xF71B => Some(0x70 + (ch - 0xF704) as u8), // F1..F24
        0xF700 => Some(0x26),                                // Up
        0xF701 => Some(0x28),                                // Down
        0xF702 => Some(0x25),                                // Left
        0xF703 => Some(0x27),                                // Right
        0xF727 => Some(0x2D),                                // Insert
        0xF728 => Some(0x2E),                                // Delete
        0xF729 => Some(0x24),                                // Home
        0xF72B => Some(0x23),                                // End
        0xF72C => Some(0x21),                                // PageUp
        0xF72D => Some(0x22),                                // PageDown
        _ => None,
    }
}

/// Extract the `(ctrl, alt, shift, vk)` chord from a keyDown, or `None`
/// when it is not a candidate plugin shortcut. `is_ctrl`↔⌘ (the
/// macOS-primary modifier convention, matching the menu-display half in
/// `plugin::chord_menu_suffix`).
///
/// The final gate is `core::shortcuts::is_registrable_chord` — the same
/// policy the shell registers by — rather than an ad-hoc "must hold ⌘/⌥"
/// test. That is load-bearing: a bare or Shift-only **function** key
/// (`F5`, `Shift+F3`, `NppExec`'s classic bare `F6`) *is* a registrable
/// plugin shortcut, and a plain-modifier gate would silently make those
/// unfireable pre-load — the exact case the cache exists to serve. It
/// also keeps the common keystroke cheap: ordinary typing (a bare
/// letter/digit) fails the policy here and never reaches the O(1)
/// `match_plugin_chord`.
fn event_to_plugin_chord(event: &NSEvent) -> Option<(bool, bool, bool, u8)> {
    let flags = event.modifierFlags();
    let ctrl = flags.contains(NSEventModifierFlags::Command);
    let alt = flags.contains(NSEventModifierFlags::Option);
    let shift = flags.contains(NSEventModifierFlags::Shift);
    let chars = event.charactersIgnoringModifiers()?;
    let first = chars.to_string().chars().next()?;
    let vk = vk_from_ns_char(first as u32)?;
    codepp_core::shortcuts::is_registrable_chord(ctrl, alt, shift, vk)
        .then_some((ctrl, alt, shift, vk))
}

/// Install the always-on keyDown monitor that fires plugin shortcuts.
///
/// This is the **sole** firing authority for plugin shortcuts on this
/// backend. Plugin menu items deliberately carry no `NSMenuItem` key
/// equivalent (their shortcut is shown in the title instead), for two
/// reasons: AppKit does not populate the lazy Plugins submenu when it
/// searches for a key equivalent (m4f established this by measurement),
/// so a menu key equivalent could not be the pre-load trigger anyway;
/// and a key equivalent would keep firing a chord the plugin later
/// dropped via `NPPM_REMOVESHORTCUTBYCMDID` until the menu was next
/// rebuilt. A monitor that re-queries the live cache on every keyDown
/// has neither problem.
///
/// For a keyDown that resolves to a *live* cached plugin chord, it first
/// asks AppKit whether the main menu already handles that equivalent —
/// which now matches only **host** commands (plugin items have no key
/// equivalent), so a colliding host command wins (⌘S stays Save). If a
/// host item handled it, the event is swallowed (already dispatched);
/// otherwise the plugin is loaded-on-demand and its command dispatched
/// here, and the event is swallowed only when a command actually ran.
/// Every other key — ordinary typing, and any chord no longer in the
/// cache — passes through untouched.
///
/// Returns the monitor; the caller keeps it alive (dropping it
/// unregisters).
fn install_plugin_shortcut_monitor(
    window: &NSWindow,
) -> Option<Retained<objc2::runtime::AnyObject>> {
    let window = window.retain();
    let handler = block2::RcBlock::new(move |event: std::ptr::NonNull<NSEvent>| {
        // SAFETY: AppKit hands the monitor a live, autoreleased event for
        // the duration of the call.
        let event: &NSEvent = unsafe { event.as_ref() };
        let keep = std::ptr::from_ref::<NSEvent>(event).cast_mut();
        let swallow: *mut NSEvent = std::ptr::null_mut();
        at_callback_boundary("plugin:keyDown", keep, || {
            let Some(mtm) = MainThreadMarker::new() else {
                return keep;
            };
            // Only intervene when the editor's own window is key — a
            // plugin hotkey must not fire from inside the Find panel or
            // an alert, matching Win32 (its accelerators run only after
            // the modeless dialogs' `IsDialogMessage` checks).
            if event.window(mtm).as_deref() != Some(&*window) {
                return keep;
            }
            let Some((ctrl, alt, shift, vk)) = event_to_plugin_chord(event) else {
                return keep;
            };
            let matched =
                with_state(|st| st.shell.match_plugin_chord(ctrl, alt, shift, vk)).flatten();
            let Some((module_key, internal_id)) = matched else {
                // Not a live plugin chord (never was, or was removed
                // via NPPM). Pass it through — plugin menu items carry
                // no key equivalent, so AppKit has nothing stale to
                // fire, and a removal takes effect immediately.
                return keep;
            };
            // The chord is a live plugin shortcut. Defer to AppKit's
            // menu first, so a colliding *host* command wins (⌘S stays
            // Save) — plugin items have no key equivalent, so this only
            // ever matches host items. If nothing host-side claims it,
            // fire the plugin here; swallow only when we actually
            // dispatched, so a chord that fails to resolve (e.g. a
            // bogus hand-edited `internalID`) still reaches the editor.
            let app = NSApplication::sharedApplication(mtm);
            let handled = app
                .mainMenu()
                .is_some_and(|m| m.performKeyEquivalent(event));
            // `||` short-circuits: fire the plugin only when no host
            // command claimed the chord, and swallow only when either
            // path actually handled it.
            if handled || crate::plugin::fire_plugin_chord(&module_key, internal_id) {
                swallow
            } else {
                keep
            }
        })
    });
    // SAFETY: the block outlives the call — `RcBlock` is refcounted and
    // AppKit retains the handler for the monitor's lifetime.
    unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &handler) }
}

/// The user default `AppKit` reads for how long the pointer has to rest
/// before a tooltip shows, in milliseconds. Apple does not document it: a
/// macOS that ignored it would show tooltips after its own delay again.
const TOOLTIP_DELAY_KEY: &str = "NSInitialToolTipDelay";

/// Show tooltips after half a second, about as Windows and GTK do.
/// `AppKit` waited 1.5 s (measured on macOS 27), long enough to pass for a
/// tooltip that does not work. A registered default is the lowest one, so
/// a delay the user has set still wins. It has to come before the first
/// view with a tooltip is made: registered after that, it changed nothing.
fn shorten_tooltip_delay() {
    let delay = NSNumber::new_isize(500);
    let defaults = NSDictionary::<NSString, AnyObject>::from_slices(
        &[&*NSString::from_str(TOOLTIP_DELAY_KEY)],
        &[&**delay],
    );
    // SAFETY: the dictionary holds a property-list value, an `NSNumber`,
    // under a string key, as `registerDefaults:` requires.
    unsafe {
        NSUserDefaults::standardUserDefaults().registerDefaults(&defaults);
    }
}

/// Order the main window front, focus the editor, and activate the app.
///
/// Called from the application delegate's
/// `applicationDidFinishLaunching:` rather than from [`run`]. Doing it
/// before `-[NSApplication run]` has no effect for a non-bundled
/// process; the delegate carries the measurements that established
/// that, and the symptom it produces (mouse dead, keyboard apparently
/// fine) is misleading enough to be worth reading before moving this.
pub(crate) fn activate_main_window() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    focus_editor();
    // Outside the borrow, like the focus: ordering the window in can draw
    // it, and a plugin panel's own view draws with it.
    if let Some(window) = with_state(|st| st.window.clone()) {
        window.makeKeyAndOrderFront(None);
    }
    NSApplication::sharedApplication(mtm).activate();
}

/// Make the editor the main window's first responder, so the next
/// keystroke lands in the buffer rather than on a tab-strip button — or
/// in a plugin's panel, which is why the delegate asks again after the
/// startup restore: a plugin's command may have focused its own view.
///
/// **Through `SCI_GRABFOCUS`, never `makeFirstResponder:` on
/// `sci_view`.** That view is the outer `ScintillaView`; the keys go to
/// the content view inside it, and `makeFirstResponder:` does not ask
/// `acceptsFirstResponder`, so it hands focus to the container and every
/// keystroke goes nowhere until the user clicks. It looked right for a
/// long time because AppKit replaces an unfit first responder when a
/// window *becomes* key, and the only call used to come before
/// `makeKeyAndOrderFront`. The second call, after the startup restore,
/// comes after it and is not corrected. Found by the §8 A/B measurement:
/// no focused text client meant no `TextInputUI` window and no blinking
/// caret, so the build measured 17 MB smaller than its baseline.
///
/// The handle is copied out and Scintilla called after the borrow ends:
/// a focus change reaches the outgoing responder's
/// `resignFirstResponder`, which may be a plugin's view, and a plugin
/// asking the host something from there is answered only with no borrow
/// held. The incoming side notifies too (`SCN_FOCUSIN`), and its
/// handler needs the state.
pub(crate) fn focus_editor() {
    if let Some(editor) = with_state(|st| st.editor()) {
        editor.send(codepp_scintilla_sys::SCI_GRABFOCUS, 0, 0);
    }
}

/// Emit the `--perf` distribution. Called from the application
/// delegate's `applicationWillTerminate:`, which is the only shutdown
/// hook `terminate:` actually reaches.
pub(crate) fn report_perf() {
    if let Some(p) = PERF.with(|p| p.borrow().clone()) {
        p.report();
    }
}

/// Seed the horizontal scroll width, and enable tracking.
///
/// **Both calls, always — the second is what makes the first safe.**
/// Scintilla seeds `scrollWidth` at 2000 px and never shrinks it, so
/// with word wrap off the user can scroll far past the longest line.
/// Width *tracking* makes Scintilla recompute `scrollWidth` from the
/// longest visible line, and seeding it at 1 px stops the 2000 default
/// carrying into the first paint.
///
/// Shipping the reset without tracking is a bug with a very confusing
/// symptom on this backend, and it shipped once: on Cocoa `scrollWidth`
/// directly sizes the `NSScrollView`'s document view, so a
/// `SCI_SETSCROLLWIDTH(1)` with nothing to recompute it collapses
/// `SCIContentView` to **one point wide**. Hit-testing then lands on the
/// enclosing `NSClipView` for every click past x=1, Scintilla never sees
/// a `mouseDown:`, and the editor looks like it has stopped responding
/// to the mouse — while the keyboard, which goes to the first responder
/// rather than through hit-testing, keeps working. GTK does not show
/// this because its backend does not size a document view from
/// `scrollWidth`.
pub(crate) fn seed_horizontal_scroll(editor: &EditorHandle) {
    editor.send(codepp_scintilla_sys::SCI_SETSCROLLWIDTH, 1, 0);
    editor.send(codepp_scintilla_sys::SCI_SETSCROLLWIDTHTRACKING, 1, 0);
}

/// Widen `scrollWidth` so the document view always covers the visible
/// text area.
///
/// **Why this is needed at all.** Scintilla's Cocoa backend sizes the
/// `NSScrollView`'s document view from `scrollWidth`
/// (`cocoa/ScintillaCocoa.mm::SetScrollingSize`) and explicitly clamps
/// the *height* to the clip rect — "Ensure all of clipRect covered by
/// Scintilla drawing" — but does **not** do the same for the width:
/// `docWidth = Wrapping() ? clipRect.size.width : scrollWidth`. With width
/// tracking on, `scrollWidth` is the longest *visible* line, so the
/// document view ends exactly where the longest line ends and every
/// click to the right of it lands on the enclosing `NSClipView` instead.
///
/// The user-visible effect is that only the text itself is clickable:
/// double-clicking in the empty space right of a line to select it — an
/// ordinary editing gesture that works on Win32 and GTK — does nothing.
/// Neither of those backends shows it, because neither sizes a view from
/// `scrollWidth`; the whole editor widget is the click target there.
///
/// Fixed host-side rather than by patching the vendored tree, which
/// DESIGN.md §4.1 keeps unforked. Tracking stays on, so a genuinely long
/// line still scrolls horizontally; this raises the floor, and lowers
/// only a width it raised itself — see [`floor_step`].
///
/// **Every Scintilla view that shows text to the mouse gets it**: the
/// host's own, and each one made for a plugin
/// (`plugin::create_plugin_scintilla`). The dead strip is this backend's,
/// not the view's — a plugin written against Win32 has no reason to
/// expect it, and one that sets its view up the way Notepad++ sets up its
/// own (`SCI_SETSCROLLWIDTH(1)` with tracking on) meets it on its first
/// short line. `floor` is the view's own memory; see [`ScrollFloor`]. The
/// Document Map's miniature needs none, because the overlay above it
/// takes every click.
pub(crate) fn clamp_scroll_width_to_viewport(
    editor: &EditorHandle,
    sci_view: &NSView,
    floor: &ScrollFloor,
) {
    let Some(visible) = text_area_width(sci_view) else {
        return;
    };
    let viewport = viewport_points(visible);
    if viewport <= 0 {
        return;
    }
    let current = editor.send(codepp_scintilla_sys::SCI_GETSCROLLWIDTH, 0, 0);
    let step = floor_step(viewport, current, floor.held.get());
    // Remembered before the write, so anything the write sets off finds
    // the memory already current.
    floor.held.set(step.held);
    if let Some(width) = step.install {
        editor.send(codepp_scintilla_sys::SCI_SETSCROLLWIDTH, width as usize, 0);
    }
}

/// The text area's width in whole points, as the floor installs it.
///
/// Rounded down: a floor one point under the clip width leaves no dead
/// strip, whereas overshooting would create a scrollable range that does
/// not exist. Capped at what Scintilla keeps a scroll width in, an `int`:
/// a plugin sizes its own view, so an absurd frame is possible, and a
/// wider value would reach Scintilla truncated. `NaN` comes out 0, which
/// the floor skips.
fn viewport_points(width: f64) -> isize {
    (width.floor() as isize).min(i32::MAX as isize)
}

/// The horizontal floor's memory for one Scintilla view: the width
/// [`clamp_scroll_width_to_viewport`] last installed there, for as long
/// as that is still the view's width.
///
/// **One per view, because the width it remembers is that view's own.**
/// Two views sharing one would take each other's widths for their own:
/// a plugin's view painting between two paints of the host's would make
/// the floor forget it holds the host's width up, and that width would
/// then stay behind when the window shrinks. The host's view keeps its
/// memory on `CocoaUiState`, and each view made for a plugin keeps one
/// beside it.
#[derive(Debug, Default)]
pub(crate) struct ScrollFloor {
    /// See [`FloorStep::held`].
    held: Cell<Option<isize>>,
}

/// What the horizontal floor does to one view's scroll width after a
/// paint — see [`floor_step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FloorStep {
    /// The scroll width to install, when the view's has to change.
    install: Option<isize>,
    /// What the view's [`ScrollFloor`] remembers afterwards: the width the
    /// floor has installed and still sees in place, or `None` once the
    /// width is someone else's.
    held: Option<isize>,
}

/// The horizontal floor's rule: given the text area's width in whole
/// points (`viewport`, positive), the view's scroll width (`current`) and
/// what the view's [`ScrollFloor`] holds (`held`), what to install and
/// what to remember.
///
/// **Below the viewport, the width is raised, whoever set it** — that is
/// the dead strip the floor exists for. **At or above it, the width is
/// lowered only when the floor installed it and nothing has changed it
/// since**, and then only to follow the viewport down. The raised value
/// outlives the viewport that justified it, so without the lowering,
/// maximising and un-maximising a three-line file left the document as
/// wide as the *old* clip, and a horizontal scrollbar appeared for
/// content that was not there. Scintilla never lowers the width by
/// itself: tracking and caret scrolling only ever raise it.
///
/// **The memory is of the width installed, not of the viewport last
/// seen**, and the difference is a plugin's view. The floor once
/// remembered the last viewport and lowered any width equal to it, which
/// is the same thing only while the floor is what holds the width up. A
/// width someone else set that happened to equal the old viewport read as
/// the floor's and was cut down. On the host's view that was harmless —
/// tracking re-raises a visible line's width on the next paint — but a
/// plugin's view need not track, and there a width the plugin chose
/// would have been lowered for good. So the floor stops claiming a width
/// the moment it finds it changed, and a width it never installed is
/// never lowered.
///
/// **Re-seeding to let tracking recompute is the tempting alternative to
/// lowering, and was wrong.** `SCI_SETSCROLLWIDTH` also zeroes
/// `lineWidthMaxSeen`, and tracking only re-raises during a later
/// `Paint`, so reading the width back in the same pass and flooring it at
/// the viewport pinned it there. Measured: with a 4 000-character line on
/// screen, resizing 1500 → 900 collapsed the document from 26 525 pt to
/// 839 pt and it did not recover, making the rest of that line
/// unreachable.
///
/// Pure, and separated for that reason: this rule is where the floor has
/// been wrong before, and the cases that decide it — a resize, a long
/// line, a width someone else set — are exactly what a hands-on demo is
/// worst at covering. Same reasoning as [`scroller_clip_size`].
fn floor_step(viewport: isize, current: isize, held: Option<isize>) -> FloorStep {
    if current < viewport {
        return FloorStep {
            install: Some(viewport),
            held: Some(viewport),
        };
    }
    // At or above the viewport, and not the floor's width — tracking's
    // for a long line on screen, or a plugin's own — so it is left alone,
    // and the floor stops claiming it.
    if held != Some(current) {
        return FloorStep {
            install: None,
            held: None,
        };
    }
    // The floor's own width, held up by nothing else.
    if viewport < current {
        return FloorStep {
            install: Some(viewport),
            held: Some(viewport),
        };
    }
    FloorStep {
        install: None,
        held,
    }
}

/// Width of the scrolling text area, read from the `NSClipView` that
/// actually bounds it.
///
/// Taken from the live view rather than computed as "view width minus
/// margins minus scroller": the clip view already accounts for the
/// margin view, the vertical scroller and any inset, so reading it is
/// both exact and immune to those changing.
fn text_area_width(sci_view: &NSView) -> Option<f64> {
    editor_scroll_view(sci_view).map(|scroll| scroll.contentView().bounds().size.width)
}

/// Stop the editor's subviews painting outside its band. (Its selection
/// colours are the scheme's, set with the rest of its styling by
/// `platform::apply_predefined_styles`.)
///
/// Also forces permanently visible scrollers and repairs the layout
/// that breaks — see [`enforce_scroller_layout`].
///
/// **The clip is not cosmetic tidiness.** `SCIScrollView` is a *flipped*
/// view, and on macOS 26 it carries a scroll-edge-effect
/// `NSVisualEffectView` sized 690 pt inside a 548 pt scroll view — so in
/// flipped coordinates that child extends ~140 pt *below* the editor's
/// own frame. AppKit does not clip subviews to their parent's bounds by
/// default, so that overflow paints over the status bar. Measured, not
/// inferred: the view dump shows the 690/548 mismatch and the horizontal
/// scroller at y=531 of 548, which is only the bottom edge if the view is
/// flipped.
///
/// Clipping the Scintilla view states the invariant the layout already
/// assumes — the editor draws inside the band it was given — rather than
/// chasing whichever AppKit-internal subview currently overflows.
fn apply_editor_appearance() {
    let mtm = MainThreadMarker::new();
    with_state(|st| {
        st.sci_view.setClipsToBounds(true);
        // Permanent bars, matching Win32 and GTK. The layout this then
        // breaks is repaired below and after every paint.
        force_permanent_scrollers(&st.sci_view);
        // After the style, never before: the repair is a no-op while the
        // scrollers are still overlay.
        if let Some(mtm) = mtm {
            enforce_scroller_layout(&st.sci_view, mtm);
        }
    });
}

/// Give a Scintilla view permanently visible scrollers, overriding the
/// system's overlay default: the host's own view, and each view it makes
/// for a plugin, as Win32's are. Overlay scrollers appear only during a
/// wheel or trackpad gesture, and Scintilla scrolls its own content, so
/// keyboard navigation and a plugin's scrolls would show no scrollbar at
/// all. The layout this breaks has to be repaired after every paint by
/// [`enforce_scroller_layout`], which every caller arranges.
pub(crate) fn force_permanent_scrollers(sci_view: &NSView) {
    if let Some(scroll) = editor_scroll_view(sci_view) {
        scroll.setScrollerStyle(NSScrollerStyle::Legacy);
        scroll.setAutohidesScrollers(false);
    }
}

/// Give the editor permanently visible scrollers, and repair the
/// layout Scintilla's own `tile` gets wrong when they are.
///
/// **Why this is a host-side repair rather than a style setting.**
/// Setting `NSScrollerStyle::Legacy` alone is not enough, and shipping
/// it alone was a bug: `SCIScrollView::tile` shifts the content view
/// right by the line-number margin's width and shrinks it by the same,
/// but nothing there accounts for scrollers that take space rather than
/// float. `ScintillaCocoa::SetScrollingSize` re-assigns
/// `hasVerticalScroller`/`hasHorizontalScroller` on every call, so the
/// first long line to widen the document re-tiled the view and left the
/// content view covering the scrollers — both bars gone. Measured:
/// the clip went from 1019×531 to 1036×548 inside a 1080×548 scroll
/// view, while the scroller frames stayed where they were.
///
/// The vendored `//[scrollView setScrollerStyle:NSScrollerStyleLegacy];`
/// at `ScintillaView.mm:1460` says upstream hit this too and backed out.
/// Code++ cannot take the other exit — leaving the scrollers on their
/// overlay default means they are drawn only during a wheel or trackpad
/// gesture, and Scintilla scrolls its own content, so keyboard
/// navigation, Go To Line and plugin scrolls produce nothing at all.
/// `flashScrollers` was tried for that and is not enough either: the
/// bars appear for a moment and the user reported seeing nothing.
///
/// So the fix is to state the geometry `tile` should have produced and
/// re-assert it after every paint. That is the same shape as
/// [`clamp_scroll_width_to_viewport`] — a vendored gap corrected from
/// the host because §4.1 keeps the tree unforked — and it is idempotent,
/// so re-running it costs one rect comparison when nothing moved.
///
/// Only touches the layout when the style really is Legacy: if the
/// system is set to overlay scrollers *and* this function has not forced
/// otherwise, the vendored arithmetic is correct as written and must be
/// left alone.
pub(crate) fn enforce_scroller_layout(sci_view: &NSView, mtm: MainThreadMarker) {
    let Some(scroll) = editor_scroll_view(sci_view) else {
        return;
    };
    if scroll.scrollerStyle() != NSScrollerStyle::Legacy {
        return;
    }
    let clip = scroll.contentView();
    let bounds = scroll.bounds();
    // The clip's x is the line-number margin's thickness, which
    // `SCIScrollView::tile` writes and which is the one part of its
    // arithmetic that is right. Read it back rather than recomputing:
    // the margin width is Scintilla's to decide.
    //
    // It reads 0 before `tile` has ever run, which is indistinguishable
    // from "no gutter". Harmless: the call from `apply_editor_appearance`
    // happens before the window is on screen, and the first real
    // `SCN_PAINTED` — which necessarily follows a tile — corrects it
    // before anything is visible.
    let margin = clip.frame().origin.x;
    // The scrollers' own widths rather than
    // `scrollerWidthForControlSize:scrollerStyle:` with an assumed
    // control size: an accessibility setting can change that, and being
    // a few points out would be *stable* rather than self-correcting,
    // because the idempotency check below would settle on it happily.
    let (width, height) = scroller_clip_size(
        bounds.size.width,
        bounds.size.height,
        margin,
        if scroll.hasVerticalScroller() {
            scroller_thickness(scroll.verticalScroller().as_deref(), mtm, false)
        } else {
            0.0
        },
        if scroll.hasHorizontalScroller() {
            scroller_thickness(scroll.horizontalScroller().as_deref(), mtm, true)
        } else {
            0.0
        },
    );
    let have = clip.frame();
    // Size only: the origin is `tile`'s to set and is the part it gets
    // right, so correcting it too would fight Scintilla over the gutter.
    // Compared rather than assigned unconditionally because this runs on
    // every paint and setting a frame invalidates.
    if (have.size.width - width).abs() > 0.5 || (have.size.height - height).abs() > 0.5 {
        clip.setFrame(NSRect::new(
            NSPoint::new(margin, 0.0),
            NSSize::new(width, height),
        ));
    }
    // The line-number gutter is an `NSRulerView` (`SCIMarginView`), laid
    // out by `NSScrollView` rather than by Scintilla, and it is given the
    // scroll view's **full** height — so with a horizontal scroller on
    // screen it runs 17 pt further down than the text does, and paints a
    // line number level with the scrollbar for a line whose text is not
    // there. Measured before the fix: ruler 690 pt tall inside a clip of
    // 673, with the scroller occupying 673..690.
    //
    // Trimming it to the clip's height leaves that corner unpainted, so
    // it shows the scroll view's own background — which is what the strip
    // should look like beside a scrollbar. Same idempotent
    // compare-then-set as the clip above, for the same reason: this runs
    // on every paint.
    if let Some(ruler) = scroll.verticalRulerView() {
        let have = ruler.frame();
        if (have.size.height - height).abs() > 0.5 {
            ruler.setFrame(NSRect::new(
                have.origin,
                NSSize::new(have.size.width, height),
            ));
        }
        // **Clipped, because Scintilla paints the gutter a whole line-row
        // at a time and AppKit does not clip a view to its own bounds by
        // default.** Trimming the ruler leaves a partial row at the
        // bottom, which `PaintMargin` still fills in full — reported as
        // the gutter "spilling onto the area below", and measured from a
        // screenshot as a 16 × 3 pt patch of margin grey stranded past
        // the ruler's real bottom edge. Same one-liner, for the same
        // reason, as the `setClipsToBounds` on the Scintilla view itself.
        //
        // Read before writing: this runs on every paint, and a setter
        // that marks the view dirty each time would be a repaint per
        // frame.
        if !ruler.clipsToBounds() {
            ruler.setClipsToBounds(true);
        }
    }
}

/// How much of the content a scroller takes, measured from the scroller
/// itself where there is one.
fn scroller_thickness(
    scroller: Option<&NSScroller>,
    mtm: MainThreadMarker,
    horizontal: bool,
) -> f64 {
    scroller.map_or_else(
        || {
            NSScroller::scrollerWidthForControlSize_scrollerStyle(
                NSControlSize::Regular,
                NSScrollerStyle::Legacy,
                mtm,
            )
        },
        |s| {
            let size = s.frame().size;
            if horizontal {
                size.height
            } else {
                size.width
            }
        },
    )
}

/// The size `SCIScrollView::tile` should have given the clip view.
///
/// Pure, and separated for that reason: rect arithmetic with two axes
/// and three subtracted terms is the shape that fails by an off-by-one
/// or a transposed axis, and those are exactly the failures a hands-on
/// demo is worst at catching. Same reasoning as the tab strip's
/// drop-index and shuffle helpers.
///
/// Floors at zero, so a window dragged smaller than its own chrome
/// cannot ask for a negative size.
fn scroller_clip_size(
    view_width: f64,
    view_height: f64,
    margin: f64,
    vertical_bar: f64,
    horizontal_bar: f64,
) -> (f64, f64) {
    (
        (view_width - margin - vertical_bar).max(0.0),
        (view_height - horizontal_bar).max(0.0),
    )
}

/// The `NSScrollView` inside a `ScintillaView`.
///
/// Found by walking the subviews rather than by index: it is vendored
/// code's view hierarchy, and a position is a weaker assumption than a
/// type.
fn editor_scroll_view(sci_view: &NSView) -> Option<Retained<objc2_app_kit::NSScrollView>> {
    sci_view
        .subviews()
        .iter()
        .find_map(|sub| sub.downcast::<objc2_app_kit::NSScrollView>().ok())
}

/// Baseline editor styling, applied once before any buffer exists.
fn apply_startup_styles() {
    with_state(|st| {
        let styles = st.shell.styles.clone();
        let (shell, mut ui) = st.split();
        // Through `apply_default_style`, not `apply_predefined_styles`
        // directly, so the *saved* default style and window transparency
        // are restored — `apply_default_style` calls the predefined
        // styles itself, after its own `SCI_STYLECLEARALL`, which is why
        // calling only the latter here left them applied but the user's
        // scheme discarded. `ui_gtk` has always done it this way. Until
        // m4g there was no way to save a scheme on this backend, so the
        // omission had nothing to lose; with the Style Configurator it
        // would have meant every setting silently reverting on relaunch.
        codepp_shell::UiPlatform::apply_default_style(&mut ui, &styles);
        shell.apply_editor_preferences(&mut ui);
    });
}

/// Call [`drain_shell`] once the document's notification it ran into may
/// be over.
fn drain_later() {
    thread_local! {
        static SCHEDULED: Cell<bool> = const { Cell::new(false) };
    }
    if SCHEDULED.with(|scheduled| scheduled.replace(true)) {
        return;
    }
    command::later(command::RETRY, || {
        SCHEDULED.with(|scheduled| scheduled.set(false));
        drain_shell();
    });
}

/// Whether [`drain_shell`] would do nothing now.
pub(crate) fn drains_are_held() -> bool {
    DrainFreeze::active() || document_is_notifying() || QUITTING.with(Cell::get)
}

/// Drain everything worker threads have produced, then resync chrome.
///
/// Reached from the §5.4 wake, hopped onto the main thread by
/// `DispatchQueue::main().exec_async`.
pub(crate) fn drain_shell() {
    // Frozen for the span of any modal — see [`DrainFreeze`]. The work
    // is deferred, not dropped: the channels are unbounded and the
    // modal's caller flushes on release.
    if DrainFreeze::active() {
        return;
    }
    // And put off while a plugin runs a run loop of its own inside a
    // notification of Scintilla's document: a load that lands can take
    // that document off the view (`document_is_notifying`).
    if document_is_notifying() {
        drain_later();
        return;
    }
    // And stopped for good once the quit has begun: a plugin's shutdown
    // handler may spin a nested run loop, and a worker's wake landing
    // there must not deliver notifications after `NPPN_SHUTDOWN`. See
    // [`quit`].
    if QUITTING.with(Cell::get) {
        return;
    }
    let dialogs = with_state(|st| {
        let (shell, mut ui) = st.split();
        let pending = shell.drain(&mut ui);
        ui.refresh_dynamic_status();
        pending
    });
    // Dialogs are presented after `with_state` has returned: an
    // `NSAlert` runs a modal session that spins its own run loop, and
    // presenting one while the borrow was still live would make every
    // wake behind it a silent no-op (`with_state`'s re-entrancy guard
    // would decline it). Queued and pumped, never presented inline, so
    // this path and `present_deferred_dialogs` share one single-flight
    // rule — see `pump_dialogs`.
    DIALOG_QUEUE.with(|q| q.borrow_mut().extend(dialogs.unwrap_or_default()));
    pump_dialogs();
    // After `Shell::drain`, which is what consumes the in-open-buffer
    // replacements before the dock's own drain can see them.
    fif::drain_into_dock();
    refresh_tab_chrome();
    // Deliver everything the drain queued (file opened/saved/closed,
    // buffer activated, …) to the loaded plugins — **after** the borrow
    // above has been dropped, so a plugin's `beNotified` can call back
    // into `NPPM_*` and get a fresh borrow rather than a decline.
    plugin::deliver_notifications();
}

/// Present every dialog a plugin call queued on `Shell::deferred_dialogs`
/// — the export Save-As, the `NPPM_RELOADBUFFERID` reload prompt — now,
/// rather than at the next worker wake. A plugin call posts no wake, so
/// without this a prompt queued from a plugin command, a `beNotified`
/// handler or a plugin's own thread-hopped call would sit unpresented
/// until some unrelated load or file change drained the shell. Main
/// thread only, with no `with_state` borrow held: each dialog runs a
/// modal session. A call with the state borrowed takes nothing and
/// presents nothing.
pub(crate) fn present_deferred_dialogs() {
    let dialogs = with_state(|st| st.shell.take_deferred_dialogs()).unwrap_or_default();
    if dialogs.is_empty() {
        return;
    }
    DIALOG_QUEUE.with(|q| q.borrow_mut().extend(dialogs));
    pump_dialogs();
}

/// Queue an error dialog and present it in its turn, through the one
/// queue every dialog goes through (see [`pump_dialogs`]).
pub(crate) fn queue_error_dialog(title: &str, message: &str) {
    DIALOG_QUEUE.with(|q| {
        q.borrow_mut().push_back(PendingDialog::Error {
            title: title.to_owned(),
            message: message.to_owned(),
        });
    });
    pump_dialogs();
}

thread_local! {
    /// Dialogs awaiting presentation, from both sources — the drain's
    /// own and a plugin call's deferred ones. See [`pump_dialogs`].
    static DIALOG_QUEUE: RefCell<std::collections::VecDeque<PendingDialog>> =
        const { RefCell::new(std::collections::VecDeque::new()) };
    /// True while [`pump_dialogs`] owns the queue.
    static PRESENTING: Cell<bool> = const { Cell::new(false) };
}

/// Present queued dialogs one at a time, never nesting — the port of
/// `ui_gtk::pump_dialogs`, and for the same reason.
///
/// An alert's modal session still services GCD's main queue, so a
/// plugin's own timer can fire inside it and send another
/// `NPPM_RELOADBUFFERID`, or a worker's wake can land; either reaches a
/// presenter again. A re-entrant call returns at once: the outer pump
/// still owns the queue and picks up whatever was added while it was
/// blocked in `runModal`. That bounds native-alert nesting at one
/// whatever the source, which is why **every** dialog goes through this
/// queue — a second inline presentation path would sit outside the
/// rule and stack an alert on top of the one it interrupts.
fn pump_dialogs() {
    if PRESENTING.with(Cell::get) {
        return;
    }
    if QUITTING.with(Cell::get) {
        // Queued once the quit began — by a plugin's shutdown handler,
        // say, or a worker wake that landed after it: the window is going,
        // and a modal now would hold the quit hostage. Win32 drops these
        // at `WM_DESTROY` and GTK once its quit has begun, for the same
        // reason.
        let dropped = DIALOG_QUEUE.with(|q| std::mem::take(&mut *q.borrow_mut()));
        tracing::debug!(
            count = dropped.len(),
            "dropping dialogs queued during shutdown"
        );
        return;
    }
    let _presenting = PresentingGuard::enter();
    while let Some(dialog) = DIALOG_QUEUE.with(|q| q.borrow_mut().pop_front()) {
        present_dialog(dialog);
    }
}

/// RAII flip of [`PRESENTING`], cleared on every exit path so a panic
/// caught at a callback boundary cannot leave dialogs permanently
/// suppressed.
struct PresentingGuard;

impl PresentingGuard {
    fn enter() -> Self {
        PRESENTING.with(|p| p.set(true));
        Self
    }
}

impl Drop for PresentingGuard {
    fn drop(&mut self) {
        PRESENTING.with(|p| p.set(false));
    }
}

/// Present one deferred dialog.
///
/// m2 handles the two variants `Shell::drain` can produce without a
/// plugin host; the plugin-driven export dialog arrives with the plugin
/// host itself.
fn present_dialog(dialog: PendingDialog) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    // Held for the whole presentation: a wake dispatched into the
    // alert's nested run loop must not drain (and so must not stack a
    // second alert, or move the tab the prompt is about).
    let _freeze = DrainFreeze::new();
    match dialog {
        PendingDialog::ConfirmReload(path) => {
            let name = codepp_shell::sanitize_path_for_display(&path);
            let alert = NSAlert::new(mtm);
            alert.setMessageText(&NSString::from_str(&format!(
                "{name} has been modified by another program."
            )));
            alert.setInformativeText(&NSString::from_str(
                "Reload it from disk? Unsaved changes in this buffer will be lost.",
            ));
            alert.setAlertStyle(NSAlertStyle::Warning);
            // Keep Mine first: this prompt appears unasked while the user
            // may be typing, and NSAlert makes its first button the
            // default, on Return, so a stray keystroke must keep the edits.
            // NSAlert focuses its *last* button (measured), which Space
            // presses under Full Keyboard Access, so focus Keep Mine too.
            let keep = alert.addButtonWithTitle(&NSString::from_str("Keep Mine"));
            alert.addButtonWithTitle(&NSString::from_str("Reload"));
            alert.window().setInitialFirstResponder(Some(&keep));
            // `NSAlertSecondButtonReturn` is 1001; the second button is
            // "Reload".
            if alert.runModal() == 1001 {
                // The shell decides what the Yes consents to, from what
                // the buffer holds now: over nothing unsaved it consents
                // to nothing, so text typed during the load survives it.
                with_state(|st| {
                    let (shell, mut ui) = st.split();
                    shell.confirm_reload(&mut ui, path.clone());
                });
            }
        }
        PendingDialog::Error { title, message } => {
            error_alert(&title, &message);
        }
        PendingDialog::SaveExport {
            data,
            suggested_name,
            kind,
        } => {
            present_save_export(&data, &suggested_name, kind);
        }
    }
}

/// Deferred handler for a plugin's `CODEPPM_EXPORTSAVEDIALOG`.
///
/// Pops an `NSSavePanel` seeded from `suggested_name` and the kind's
/// extension, writes `data` to the chosen path, and reports the outcome
/// on the status bar. A cancelled panel is silent, matching the
/// plugin's own N++-style silent cancel — and matching `ui_gtk`.
///
/// Reached from [`present_dialog`], i.e. with no `with_state` borrow
/// held, which is what lets it spin the panel's nested run loop and
/// then re-acquire state for the status update.
fn present_save_export(data: &[u8], suggested_name: &str, kind: codepp_shell::ExportFileKind) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let (_filter_desc, _glob, default_ext) = kind.dialog_filter();
    let panel = NSSavePanel::savePanel(mtm);
    let name = if suggested_name.is_empty() {
        if default_ext.is_empty() {
            "export".to_owned()
        } else {
            format!("export.{default_ext}")
        }
    } else {
        suggested_name.to_owned()
    };
    // The suggested name comes from the plugin, so it is untrusted
    // chrome text in a field the user reads before committing to a
    // write. `sanitize_filename_for_display` is the same call every
    // other filename sink on this backend makes — and unlike the Find
    // panel's query field (see `search::open_panel`), substituting here
    // is safe rather than destructive: this is a *suggestion* the user
    // can overwrite, not a functional parameter, and the actual write
    // target is whatever the panel returns.
    panel.setNameFieldStringValue(&NSString::from_str(
        &codepp_shell::sanitize_filename_for_display(&name),
    ));
    if panel.runModal() != 1 {
        return; // cancelled — leave the previous status line intact
    }
    let Some(mut path) = panel.URL().as_deref().and_then(url_to_path) else {
        return;
    };
    // Match Win32's `lpstrDefExt` and GTK: append the kind's extension
    // when the user typed none, so "report" becomes "report.html".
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

/// Show a modal error alert.
fn error_alert(title: &str, message: &str) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let _freeze = DrainFreeze::new();
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(message));
    alert.setAlertStyle(NSAlertStyle::Critical);
    alert.addButtonWithTitle(&NSString::from_str("OK"));
    alert.runModal();
}

/// Retitle the window from the active tab's display name.
fn refresh_title() {
    with_state(|st| {
        // `tab_display_name` is the shared, already-sanitized display
        // name — the same helper the other backends title from, so an
        // adversarial filename cannot reach the title bar raw.
        let title = st.shell.active().map_or_else(
            || "Code++".to_string(),
            |t| format!("{} — Code++", codepp_shell::tab_display_name(t)),
        );
        st.window.setTitle(&NSString::from_str(&title));
    });
}

/// Whether the active buffer should paint as having unsaved changes.
///
/// **Two sources, not one.** `SCI_GETMODIFY` is the live editor bit and
/// covers ordinary typing, but a buffer restored from a crash-recovery
/// backup sits at its Scintilla save point while still having no copy on
/// disk. `Shell` tracks those in `unsaved_restore_ids`, and without the
/// OR below, editing one character in a restored buffer and undoing it
/// returns the document to that seeded save point and the marker flips
/// to clean — for a buffer whose contents exist nowhere but memory.
///
/// DESIGN.md §7.4 records exactly this as an open Win32 bug and notes
/// that `ui_gtk`'s `refresh_active_dirty` is the correct one because it
/// does this OR. The Cocoa port inherited the Win32 shape by omission;
/// this is where it stops. No data was ever at risk on any backend —
/// `Shell::tab_needs_backup` ORs the same id set, so the recovery backup
/// is retained regardless — but the indicator was wrong.
///
/// Returns `None` when the state is unreachable (a re-entrant call), so
/// callers can leave the cached value alone rather than treating "could
/// not look" as "clean". That distinction is the one `ui_gtk`'s
/// `DirtyPoll::Unavailable` exists to preserve.
fn active_dirty() -> Option<bool> {
    with_state(|st| {
        let modified = st.editor().send(codepp_scintilla_sys::SCI_GETMODIFY, 0, 0) != 0;
        // Read the id out before any mutable borrow: `is_unsaved_restore`
        // takes `&self`.
        let restored = st
            .shell
            .active_tab
            .and_then(|idx| st.shell.tabs.get(idx))
            .is_some_and(|t| st.shell.is_unsaved_restore(t.id));
        modified || restored
    })
}

/// Write the dirty state of the document each view shows onto the tab that
/// owns it, as [`active_dirty`] computes it. Returns whether any marker
/// changed.
///
/// Only the shown tabs are touched: theirs are the documents that are bound
/// to a view. Every other tab keeps the value captured when it was last
/// shown. An unreachable state (a re-entrant call) leaves the markers alone
/// and reads as no change: whoever holds it refreshes the chrome afterwards.
fn refresh_shown_dirty() -> bool {
    with_state(|st| {
        let mut changed = false;
        for pane in Pane::BOTH {
            let (Some(view), Some(idx)) = (st.view(pane), st.shell.front_of(pane)) else {
                continue;
            };
            let modified = view.send(codepp_scintilla_sys::SCI_GETMODIFY, 0, 0) != 0;
            let dirty = modified || st.shell.is_unsaved_restore(st.shell.tabs[idx].id);
            let tab = &mut st.shell.tabs[idx];
            changed |= tab.dirty != dirty;
            tab.dirty = dirty;
        }
        changed
    })
    .unwrap_or(false)
}

/// Record the shown buffers' dirty state before anything moves the front or
/// a tab.
///
/// **Ordering is the whole contract: this must run while the shell still
/// names the tabs whose documents are bound.** It reads the modify bit of
/// whatever document a view currently holds and attributes it to the tab
/// the shell says that view shows, so running it after a switch records the
/// *outgoing* buffer's dirtiness against the *incoming* tab. Hence
/// [`switch_to`] calls it before the shell moves `active_tab`, not after.
/// `ui_gtk` has the same function for the same reason.
pub(crate) fn capture_active_dirty() {
    let _ = refresh_shown_dirty();
}

/// Resync the tab strip and the window title from the shell.
///
/// Called after anything that can change the tab list or which tab is
/// active — a drain, a tab switch, a close, an open. Cheap enough to
/// call unconditionally (see `TabStrip::sync` on why it rebuilds
/// wholesale) and never on the keystroke path.
/// Re-lay the window's chrome bands from outside a `with_state` borrow.
///
/// `CocoaUi::relayout_chrome` is a method on the split value precisely
/// because every `UiPlatform` method already holds the borrow; this is
/// the entry point for the callers that do *not* — the window-resize
/// delegate and the dock's own open/close. Declined re-entrantly like
/// any other `with_state` call, which is correct: an outer caller is
/// mid-update and will lay out when it finishes.
pub(crate) fn relayout_chrome_bands() {
    with_state(|st| {
        let (_, ui) = st.split();
        ui.relayout_chrome();
    });
}

/// Re-seed each view's horizontal scroll range when, and only when, the view
/// has come to rest on a different document.
///
/// **`scrollWidth` belongs to the view, not to the document.** It is a
/// tracking-mode high-water mark shared by every buffer a view holds, and
/// it never shrinks on its own — so a document
/// swapped in behind a file with long lines inherits that file's width
/// and shows a horizontal scrollbar for content it does not have.
/// Re-seeding drops it to 1 and lets tracking rediscover it, with the
/// viewport floor restored in the same breath (the reset alone collapses
/// the document view to one point wide, which on this backend costs the
/// mouse — see `clamp_scroll_width_to_viewport`).
///
/// **Keyed on the bound document, and checked here rather than at the
/// swap.** Seeding inside `UiPlatform::activate_tab` — the swap itself —
/// looks like the tighter place for it and is wrong: `Shell::save_all`
/// binds each titled tab in turn purely so it can read the buffer text,
/// then rebinds the one the user was actually on. Those are bookkeeping
/// swaps, not navigation, and seeding on them resets the horizontal
/// scroll *position* of a buffer the user never left. Measured: with a
/// buffer scrolled to x=1500, File → Save All returned it to 0.
///
/// Checking once the binding has settled avoids that without having to
/// tell the two kinds of swap apart, because a transient swap restores
/// the original document before this ever runs — the pointer it sees is
/// the one it saw last, and it does nothing.
fn seed_horizontal_scroll_if_document_changed() {
    with_state(|st| {
        for (at, pane) in Pane::BOTH.into_iter().enumerate() {
            let Some((view, editor, floor)) = st.sci_view_of(pane) else {
                continue;
            };
            let doc = editor.send(codepp_scintilla_sys::SCI_GETDOCPOINTER, 0, 0);
            if LAST_SEEDED_DOC.with(|docs| docs[at].replace(doc)) == doc {
                continue;
            }
            seed_horizontal_scroll(&editor);
            clamp_scroll_width_to_viewport(&editor, view, floor);
        }
    });
}

pub(crate) fn refresh_tab_chrome() {
    // Before anything paints: this runs after every drain, open, tab
    // switch, close and File → New, which is exactly the set of moments
    // the bound document can have changed.
    seed_horizontal_scroll_if_document_changed();
    // Pull the live modified bit into each shown tab before painting, so
    // the strip's dirty marker reflects reality. `Tab.dirty` is only
    // ever written by the shell's crash-recovery restore paths, so
    // without this it would not reflect editing at all — the same gap
    // `confirm_discard_active` closes the same way. Since m3b wired
    // Scintilla's notifications, `on_sci_notify` also drives this on the
    // dirty *edges*; this call is what keeps the two in agreement when a
    // model event (a tab switch, a save) repaints outside that path.
    capture_active_dirty();
    // The views before their strips, which lay their tabs out by the width
    // they have; and the keyboard last, once the strips are as they will be.
    let keyboard = panes::sync_views();
    if let Some(mtm) = MainThreadMarker::new() {
        with_state(|st| {
            let front = st.shell.front_pane();
            for pane in Pane::BOTH {
                let Some(column) = st.columns.of(pane) else {
                    continue;
                };
                let tabs = &st.shell.strip_tabs(pane)[..];
                let tab = st.shell.front_of(pane);
                let shown = tab.and_then(|idx| st.shell.place_in(pane, idx));
                // Before the rebuild, so the strip is laid out at the offset
                // that shows its tab.
                column.strip.follow(tabs, shown);
                column
                    .strip
                    .sync(tabs, shown, pane == front, &st.actions, mtm);
            }
        });
    }
    panes::give_keyboard(keyboard);
    // After the strip, and outside the borrow above: rebinding the
    // miniature takes its own `with_state`. This runs after every drain,
    // open, tab switch, close and File → New — the same set of moments
    // the bound document can have changed, which is exactly when the map
    // needs to be re-pointed.
    docmap::sync_to_active_tab();
    refresh_title();
}

/// Bind the view in front to whatever tab is now active.
///
/// The counterpart of `ui_gtk::rebind_active_view`. Every tab switch
/// goes through here, because switching tabs on this backend means
/// pointing a view at a different document rather than showing a view of
/// the tab's own.
pub(crate) fn rebind_active_view() {
    with_state(|st| {
        let (shell, mut ui) = st.split();
        shell.bind_active_view(&mut ui);
    });
    // The horizontal scroll range is re-seeded by `refresh_tab_chrome`
    // below, which does it for every path rather than only this one —
    // see `seed_horizontal_scroll_if_document_changed`.
    refresh_tab_chrome();
}

/// Make tab `idx` the active one on the user's behalf and bind the view
/// to it, returning whether the front moved. `pane` is the view to go to it
/// in, whose strip was used; without one, a tab that is in both comes to the
/// front in the view the user is in.
///
/// The outgoing tab's dirty state is captured first — before the switch,
/// never after; see [`capture_active_dirty`]. The switch itself is
/// [`codepp_shell::Shell::switch_to_tab`]'s, which announces
/// `NPPN_BUFFERACTIVATED` when the front moves: the one rule
/// every backend shares. Delivers nothing — the gesture that called it
/// delivers once it is done. Same shape as `ui_gtk::switch_to`.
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

/// Switch the active buffer to the tab with `id`, if it still exists.
///
/// **Id-keyed, not index-keyed.** The strip's buttons outlive any
/// particular ordering, so an index captured when a button was built
/// could address a different buffer by the time it is clicked — DESIGN.md
/// §7.4 records exactly that bug on Win32. Ids are allocated
/// monotonically without reuse, so a stale one resolves to "gone".
///
/// Delivers nothing, like [`switch_to`]: its callers — the tab button's
/// gesture and the Window menu — drain once they are done.
pub(crate) fn select_tab_by_id(id: i32) {
    let Some(Some(idx)) = with_state(|st| st.shell.tabs.iter().position(|t| t.id == id)) else {
        return;
    };
    if with_state(|st| st.shell.active_tab == Some(idx)).unwrap_or(false) {
        // Already active. Still re-sync the strip rather than returning
        // outright, so the painted selection is always re-derived from
        // the model — the same "never infer selection from the control's
        // own state" rule `ui_gtk`'s strip documents. Cheap, and it keeps
        // one code path responsible for what the strip shows.
        refresh_tab_chrome();
        return;
    }
    switch_to(None, idx);
}

/// [`select_tab_by_id`] in `pane`, for a tab pressed on that view's strip.
pub(crate) fn select_tab_in(pane: Pane, id: i32) {
    let idx = with_state(|st| {
        let mut tabs = st.shell.tabs.iter();
        tabs.position(|t| t.id == id && t.is_in(pane))
    });
    let Some(Some(idx)) = idx else {
        return;
    };
    if is_in_front(pane, id) {
        // As `select_tab_by_id` does.
        refresh_tab_chrome();
        return;
    }
    switch_to(Some(pane), idx);
}

/// Close the tab with `id` in `pane`, if it still is there. One that is in
/// the other view too stays open in that one. Returns `false` when
/// nothing closed: the tab has gone, the focus moved off it before its
/// close could begin, or [`action_close_tab`] closed nothing.
///
/// A tab that is not in front is switched to first, so the close path
/// always acts on the active buffer — which is what makes the save
/// prompt name the right file. That switch is announced like any other
/// and delivered before the close begins: Win32's order, where the
/// selection handler delivers the activation before the close command
/// runs, so plugins hear `NPPN_BUFFERACTIVATED` before
/// `NPPN_FILEBEFORECLOSE` and know which buffer is in front if the user
/// cancels. Delivering runs plugin code, and the drain applies what
/// workers have finished, either of which can move the focus — so the
/// tab is looked up again, and one no longer in front is not closed.
/// Same shape as `ui_gtk::close_tab_in`.
pub(crate) fn close_tab_in(pane: Pane, id: i32) -> bool {
    let Some(Some(idx)) = with_state(|st| {
        let mut tabs = st.shell.tabs.iter();
        tabs.position(|t| t.id == id && t.is_in(pane))
    }) else {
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
    action_close_tab()
}

/// Whether the tab in front is still the one with buffer id `id`, read
/// under a fresh borrow: what a caller uses to look again at a tab it
/// sampled before a nested run loop ran plugin code. `false` when another
/// tab is in front, when none is, or when the state cannot be read —
/// every case in which acting on the sample would act on the wrong
/// buffer. Win32's `active_tab_is`, and `ui_gtk`'s.
fn active_tab_is(id: i32) -> bool {
    with_state(|st| st.shell.active().is_some_and(|t| t.id == id)).unwrap_or(false)
}

/// [`active_tab_is`], in `pane`.
pub(crate) fn is_in_front(pane: Pane, id: i32) -> bool {
    with_state(|st| st.shell.front_pane() == pane).unwrap_or(false) && active_tab_is(id)
}

/// Step the tab strip of the view plugins number `view` one tab left or
/// right — the overflow arrows.
///
/// The strip is rebuilt from the model afterwards rather than having its
/// buttons repositioned, which is the same total-resync approach every
/// other change to it takes.
pub(crate) fn scroll_tabs(forward: bool, view: isize) {
    let pane = i32::try_from(view)
        .ok()
        .and_then(Pane::from_npp_view)
        .unwrap_or(Pane::Main);
    with_state(|st| {
        if let Some(column) = st.columns.of(pane) {
            column
                .strip
                .scroll_by_one(forward, st.shell.strip(pane).len());
        }
    });
    refresh_tab_chrome();
}

/// Whether the tab with `id` is pinned. `false` if it has since closed.
///
/// Read by the tab strip before it starts drag tracking: a pinned tab is
/// fixed in place, so the drag must not begin at all. `Shell::move_tab`
/// would reject the move regardless — this is what stops the user
/// dragging a tab that can never land, which is what `ui_gtk` achieves
/// by clearing `set_tab_reorderable` on pinned pages.
pub(crate) fn tab_is_pinned(id: i32) -> bool {
    with_state(|st| st.shell.tabs.iter().any(|t| t.id == id && t.pinned)).unwrap_or(false)
}

/// Toggle the pin state of the tab with `id` — the tab-strip pin glyph.
///
/// `Shell::set_pinned` flips the flag and relocates the tab into or out
/// of the pinned cluster (adjusting `active_tab` so the active buffer
/// follows its tab), then the strip re-renders in the new order. A no-op
/// if the tab has since closed.
pub(crate) fn toggle_pin_by_id(id: i32) {
    // The id→index lookup and the `set_pinned(idx, …)` mutation MUST stay
    // in one `with_state` closure: splitting them across two borrows
    // would let a tab move between them and pin the wrong buffer — the
    // same index staleness the id-keying guards against. `set_pinned`
    // range-checks `idx` itself.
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

/// Move the tab with `id` to place `target` in `pane`'s strip — the drop
/// half of a tab-strip drag.
///
/// `Shell::move_in_strip` enforces the pinned-prefix invariant and declines a
/// move that would break it. Either outcome ends in the same
/// `refresh_tab_chrome`, which rebuilds the strip from the model: on
/// success it shows the new order, and on rejection it puts the dragged
/// button back where the model says it belongs. That is why nothing here
/// needs to undo the drag's visual displacement.
pub(crate) fn reorder_tab_in(pane: Pane, id: i32, target: usize) {
    // Same single-borrow discipline as `toggle_pin_by_id`: resolve the id
    // to a place and move in one closure, so no tab can shift between
    // the two steps.
    with_state(|st| {
        let strip = st.shell.strip_tabs(pane);
        let Some(from) = strip.iter().position(|t| t.id == id) else {
            return;
        };
        // The strip derives `target` from a pixel position, so it can
        // point past the last tab when the drag overshoots the strip's
        // right edge.
        let to = target.min(strip.len() - 1);
        if to != from {
            st.shell.move_in_strip(pane, from, to);
        }
    });
    refresh_tab_chrome();
}

/// The View menu's toggles, in tag order.
///
/// A table rather than four selectors so the menu, the tag→setting
/// mapping and the mark refresh all read from one place. `ui_win32` and
/// `ui_gtk` expose the same four. Those from [`FIRST_SYMBOL_TOGGLE`] on are
/// in the menu's Show Symbol submenu.
pub(crate) const VIEW_TOGGLES: [&str; 4] = [
    "Word Wrap",
    "Show Whitespace",
    "Show End of Line",
    "Show Indent Guide",
];

/// The first of [`VIEW_TOGGLES`] that View → Show Symbol holds.
pub(crate) const FIRST_SYMBOL_TOGGLE: usize = 1;

/// The persisted View settings, or `None` when the state is
/// unreachable. The toolbar's toggle refresh needs the whole struct
/// rather than one flag, because its Show All Characters button stands
/// for two of them.
pub(crate) fn view_settings() -> Option<codepp_core::session::ViewSettings> {
    with_state(|st| st.shell.saved_view_settings())
}

/// Read one View toggle by its tag. Used to paint the menu's check mark.
pub(crate) fn view_setting_by_tag(tag: isize) -> bool {
    with_state(|st| {
        let view = st.shell.saved_view_settings();
        match tag {
            0 => view.word_wrap,
            1 => view.show_whitespace,
            2 => view.show_eol,
            3 => view.indent_guide,
            _ => false,
        }
    })
    .unwrap_or(false)
}

/// Set one View toggle by its tag to an explicit value.
///
/// The toolbar's entry point, as distinct from the menu's
/// [`toggle_view_setting_by_tag`]. A `PushOnPushOff` button has already
/// changed its own state by the time its action fires, so the handler
/// applies that state; a toggle would invert the model against the
/// button and land on the wrong value every other click.
pub(crate) fn set_view_setting(tag: isize, on: bool) {
    with_state(|st| {
        let mut view = st.shell.saved_view_settings();
        match tag {
            0 => view.word_wrap = on,
            1 => view.show_whitespace = on,
            2 => view.show_eol = on,
            3 => view.indent_guide = on,
            _ => return,
        }
        change_view_settings(st, view);
    });
    refresh_toolbar_toggles();
}

/// Flip one View toggle by its tag, apply it to the editor and persist.
///
/// Mutating the whole `ViewSettings` and re-applying it — rather than
/// sending just the one Scintilla message — is deliberate and matches
/// `ui_gtk::toggle_view_setting`: the settings are stored together and
/// applied together, so a partial application is what lets the live
/// editor drift from what the next session save records.
pub(crate) fn toggle_view_setting_by_tag(tag: isize) {
    with_state(|st| {
        let mut view = st.shell.saved_view_settings();
        match tag {
            0 => view.word_wrap = !view.word_wrap,
            1 => view.show_whitespace = !view.show_whitespace,
            2 => view.show_eol = !view.show_eol,
            3 => view.indent_guide = !view.indent_guide,
            _ => return,
        }
        change_view_settings(st, view);
    });
    refresh_toolbar_toggles();
}

/// Set the whitespace and EOL settings together — the toolbar's combined
/// Show All Characters button, matching Win32's.
pub(crate) fn set_show_all_chars(on: bool) {
    with_state(|st| {
        let mut view = st.shell.saved_view_settings();
        view.show_whitespace = on;
        view.show_eol = on;
        change_view_settings(st, view);
    });
    refresh_toolbar_toggles();
}

/// Repaint the toolbar's toggles from the model.
///
/// The single point of agreement between the toolbar and the View menu:
/// every mutation of a View setting ends here, and the menu resolves its
/// own marks on open, so neither surface can show a stale state. `ui_gtk`
/// achieves the same thing with a registry of widget handles and one
/// `refresh_view_indicators`; here the buttons live on the window state,
/// so there is nothing to register.
pub(crate) fn refresh_toolbar_toggles() {
    let toolbar = with_state(|st| st.toolbar.clone());
    if let Some(toolbar) = toolbar {
        toolbar.refresh_toggles();
    }
}

/// Put a changed `ViewSettings` on both views, which share them as in
/// Notepad++, and keep it for the next session save.
fn change_view_settings(st: &mut state::CocoaUiState, view: codepp_core::session::ViewSettings) {
    let editor = st.editor();
    apply_view_settings(&editor, view);
    if let Some(other) = st.view(st.shell.front_pane().other()) {
        other.mirror_view_settings(&editor);
    }
    st.shell.set_view_settings(view);
}

/// Push a `ViewSettings` onto the live editor.
///
/// A straight port of `ui_gtk::apply_view_settings`, including the
/// `SCI_SETSCROLLWIDTH` reset: the tracking-mode high-water mark is
/// shared by every tab of a view and never shrinks on its own, so toggling
/// wrap back off would otherwise leave a phantom horizontal scroll into
/// empty space. Re-seeded through [`seed_horizontal_scroll`] rather than
/// sent raw, because on this backend an unpaired reset collapses the
/// document view to one point wide — see that function.
fn apply_view_settings(editor: &EditorHandle, view: codepp_core::session::ViewSettings) {
    editor.send(
        codepp_scintilla_sys::SCI_SETINDENTATIONGUIDES,
        if view.indent_guide {
            codepp_scintilla_sys::SC_IV_LOOKBOTH
        } else {
            codepp_scintilla_sys::SC_IV_NONE
        },
        0,
    );
    editor.send(
        codepp_scintilla_sys::SCI_SETWRAPMODE,
        if view.word_wrap {
            codepp_scintilla_sys::SC_WRAP_WORD
        } else {
            codepp_scintilla_sys::SC_WRAP_NONE
        },
        0,
    );
    seed_horizontal_scroll(editor);
    editor.send(
        codepp_scintilla_sys::SCI_SETVIEWWS,
        if view.show_whitespace {
            codepp_scintilla_sys::SCWS_VISIBLEALWAYS
        } else {
            codepp_scintilla_sys::SCWS_INVISIBLE
        },
        0,
    );
    editor.send(
        codepp_scintilla_sys::SCI_SETVIEWEOL,
        usize::from(view.show_eol),
        0,
    );
}

/// Push the persisted View settings onto the editor at startup.
///
/// Must run *after* `restore_session`, which is when
/// `saved_view_settings` starts returning the user's stored choices
/// rather than defaults. Without it the editor keeps Scintilla's
/// off-defaults and the first toggle resurfaces every stored setting at
/// once, because [`toggle_view_setting_by_tag`] re-applies the whole
/// struct. `ui_gtk` records the same trap.
pub(crate) fn apply_saved_view_settings() {
    with_state(|st| {
        let saved = st.shell.saved_view_settings();
        // Both, in a session that comes back with a second one.
        for pane in Pane::BOTH {
            if let Some((view, editor, floor)) = st.sci_view_of(pane) {
                apply_view_settings(&editor, saved);
                clamp_scroll_width_to_viewport(&editor, view, floor);
            }
        }
    });
    refresh_toolbar_toggles();
}

/// Send one Scintilla command to the active view.
fn editor_cmd(message: u32) {
    with_state(|st| st.editor().send(message, 0, 0));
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

/// Reset the zoom level to 100%.
pub(crate) fn reset_zoom() {
    with_state(|st| st.editor().send(codepp_scintilla_sys::SCI_SETZOOM, 0, 0));
}

/// The active buffer's language id, for the Language menu's radio mark.
pub(crate) fn active_lang_id() -> Option<i32> {
    with_state(|st| st.shell.active().map(|t| t.lang.as_npp_id())).flatten()
}

/// The active buffer's id, for the Window menu's mark.
pub(crate) fn active_tab_id() -> Option<i32> {
    with_state(|st| st.shell.active().map(|t| t.id)).flatten()
}

/// Apply a language picked from the Language menu to the active buffer.
/// The shell records it, re-lexes the editor, repaints the status bar and
/// queues `NPPN_LANGCHANGED` ([`codepp_shell::Shell::set_active_lang`]).
/// The drain this function then runs delivers it to the plugins straight
/// away, as Windows does, instead of leaving it for a later one. A no-op
/// if the buffer already has it.
pub(crate) fn apply_language(lang_id: i32) {
    let lang = codepp_core::LangType(lang_id);
    let changed = with_state(|st| {
        let (shell, mut ui) = st.split();
        shell.set_active_lang(&mut ui, lang)
    }) == Some(true);
    // After the borrow has ended, so a plugin's `beNotified` can call
    // back into `NPPM_*` rather than be declined.
    if changed {
        drain_shell();
    }
}

/// The kind the EOL Conversion row tagged `tag` converts to, or `None`
/// for a tag no row has. A row's tag is its index in
/// [`codepp_shell::EOL_CONVERSION_ROWS`].
fn eol_conversion_target(tag: isize) -> Option<codepp_core::Ending> {
    let row = codepp_shell::EOL_CONVERSION_ROWS.get(usize::try_from(tag).ok()?)?;
    Some(row.1)
}

/// Whether the EOL Conversion row tagged `tag` is enabled
/// ([`codepp_shell::Shell::eol_conversion_offered`]). `false` for a
/// declined state read, so the row is greyed until the next validation
/// rather than offering a command that could not be checked.
pub(crate) fn eol_conversion_offered_by_tag(tag: isize) -> bool {
    eol_conversion_target(tag).is_some_and(|ending| {
        with_state(|st| st.shell.eol_conversion_offered(ending)) == Some(true)
    })
}

/// Convert the active tab's line endings from the EOL Conversion row
/// tagged `tag` ([`codepp_shell::Shell::convert_active_eol`], which also
/// repaints the status bar). The tab strip and title are repainted once
/// the borrow has ended: the conversion's own `SCN_SAVEPOINTLEFT` reaches
/// `on_sci_notify` from inside the edit, while the borrow is held, where
/// `with_state` declines it.
pub(crate) fn convert_active_eol_by_tag(tag: isize) {
    if let Some(ending) = eol_conversion_target(tag) {
        convert_active_eol(ending);
    }
}

/// [`convert_active_eol_by_tag`], for the kind itself.
pub(crate) fn convert_active_eol(ending: codepp_core::Ending) {
    let converted = with_state(|st| {
        let (shell, mut ui) = st.split();
        shell.convert_active_eol(&mut ui, ending)
    }) == Some(true);
    if converted {
        refresh_tab_chrome();
    }
}

/// The Encoding menu tag matching the active buffer's encoding, or
/// `None` when it is one this menu does not list (a codepage, or a
/// BOM-less UTF-16). Those simply show no mark rather than being
/// misreported as one of the five rows.
pub(crate) fn active_encoding_tag() -> Option<isize> {
    let active = with_state(|st| st.shell.active().map(|t| t.encoding.clone())).flatten()?;
    match active {
        codepp_core::Encoding::Utf8 => Some(1),
        codepp_core::Encoding::Utf8Bom => Some(2),
        // The no-BOM UTF-16 variants mark their BOM row. They are what
        // `core::encoding`'s zero-byte heuristic produces for a real
        // un-BOM'd UTF-16 file, and both other backends deliberately
        // treat them as the same family — `ui_gtk::same_encoding_family`
        // and `ui_win32::refresh_encoding_menu` each say so in as many
        // words. Falling through to `None` instead would leave the menu
        // showing no selection at all for a perfectly ordinary file.
        codepp_core::Encoding::Utf16LeBom | codepp_core::Encoding::Utf16Le => Some(3),
        codepp_core::Encoding::Utf16BeBom | codepp_core::Encoding::Utf16Be => Some(4),
        // A codepage. Genuinely not one of the five rows, so no mark.
        // Named rather than wildcarded so a new `Encoding` variant is a
        // compile error here — the two above are exactly the case a
        // wildcard would have swallowed silently.
        codepp_core::Encoding::Other(_) => None,
    }
}

/// Apply the save encoding chosen from the Encoding menu.
pub(crate) fn apply_encoding_by_tag(tag: isize) {
    let encoding = match tag {
        1 => codepp_core::Encoding::Utf8,
        2 => codepp_core::Encoding::Utf8Bom,
        3 => codepp_core::Encoding::Utf16LeBom,
        4 => codepp_core::Encoding::Utf16BeBom,
        // Tag 0 is the disabled ANSI row, which cannot be chosen.
        _ => return,
    };
    apply_encoding(encoding);
}

/// [`apply_encoding_by_tag`], for the encoding itself.
pub(crate) fn apply_encoding(encoding: codepp_core::Encoding) {
    if with_state(|st| st.shell.set_buffer_encoding(encoding)) == Some(true) {
        // `refresh_title` as well as the status bar, unlike
        // `ui_gtk::refresh_active_status`: on this backend the window
        // title is rebuilt from the tab rather than tracked, and changing
        // the save encoding can mark the buffer dirty.
        with_state(|st| {
            let (shell, mut ui) = st.split();
            if let Some(tab) = shell.active() {
                let (l, enc, eol, len) = (tab.lang, tab.encoding.clone(), tab.eol, tab.byte_len);
                ui.update_status(l, &enc, eol, len);
            }
        });
        refresh_title();
    }
}

/// Every open buffer as `(id, display name)`, in tab order — the Window
/// menu's rows.
///
/// `None` — not an empty `Vec` — when the state is unreachable, so the
/// caller can leave the menu as it is rather than rebuilding it into
/// "no files open". The distinction is the same one `active_dirty`
/// draws, and it matters for the same reason: "could not look" is not
/// "nothing there".
pub(crate) fn open_buffer_rows() -> Option<Vec<(i32, String)>> {
    with_state(|st| {
        st.shell
            .tabs
            .iter()
            .map(|t| (t.id, codepp_shell::tab_display_name(t)))
            .collect()
    })
}

/// File → Close All.
///
/// Loops the single-tab close so each dirty buffer gets its own
/// Save / Don't Save / Cancel prompt and a Cancel stops the rest,
/// matching `ui_gtk::on_close_all` and Win32's
/// `close_multiple_documents`.
pub(crate) fn action_close_all() {
    loop {
        let before = with_state(|st| st.shell.places()).unwrap_or(0);
        if before == 0 {
            break;
        }
        if !action_close_tab() {
            break;
        }
        // **The termination condition, and it is not optional.**
        // `action_close_tab` reseeds a fresh untitled buffer when it
        // closes the last one, so the list never actually reaches zero —
        // and that reseeded buffer is clean, so the close gate waves it
        // through without a prompt and the loop would close-and-recreate
        // forever, pinning a core with no visible cause. Ending on "the
        // close made no progress" is what leaves the workspace at one
        // empty untitled buffer, which is what Notepad++ does and what
        // `ui_gtk::on_close_all` carries the same guard to achieve.
        if with_state(|st| st.shell.places()).unwrap_or(0) >= before {
            break;
        }
    }
}

/// View → Restore Default Window Size.
///
/// A recovery action for a window left in an awkward state — dragged
/// mostly off-screen, or restored onto a display that has since changed.
/// Same entry `ui_gtk` carries, for the same reason.
pub(crate) fn restore_default_window_size() {
    // The window is taken *out* of the borrow before being resized.
    // `windowDidResize:` fires synchronously from `setContentSize`, and
    // it calls `refresh_tab_chrome`, which needs `with_state` — so
    // resizing from inside a borrow makes that refresh a no-op and leaves
    // the tab strip laid out for the old width, arrows and all.
    let Some(window) = with_state(|st| st.window.clone()) else {
        return;
    };
    if window.isZoomed() {
        window.zoom(None);
    }
    window.setContentSize(NSSize::new(DEFAULT_WIDTH, DEFAULT_HEIGHT));
    window.center();
}

/// Open a path that was dropped onto the window.
///
/// Delivers what the open queued later, once the run loop is back in its
/// default mode: this runs inside `performDragOperation:`, where a modal
/// the drain could present, or plugin code, would run with the drag
/// session still open. See [`drain_in_default_mode`].
pub(crate) fn open_dropped_path(path: PathBuf) {
    open_path(path);
    drain_in_default_mode();
}

thread_local! {
    /// Set while a drain [`drain_in_default_mode`] queued is waiting.
    static DEFAULT_MODE_DRAIN_QUEUED: Cell<bool> = const { Cell::new(false) };
}

/// Run [`drain_shell`] once the main run loop is back in its default
/// mode, for a gesture that must not deliver from where it runs.
///
/// Default mode rather than the main dispatch queue: blocks on the main
/// queue run in every common mode, the event-tracking one included, so
/// they would run inside the very gesture this waits out. Coalesced: one
/// drain delivers whatever the calls before it queued. The same shape as
/// `dock::schedule_placement_check`.
fn drain_in_default_mode() {
    if DEFAULT_MODE_DRAIN_QUEUED.with(|queued| queued.replace(true)) {
        return;
    }
    let block = block2::RcBlock::new(|| {
        at_callback_boundary("lib:drain_in_default_mode", (), || {
            // Cleared first, so something queued while plugins are being
            // told gets a drain of its own, and a panic below cannot leave
            // the flag up for the rest of the session.
            DEFAULT_MODE_DRAIN_QUEUED.with(|queued| queued.set(false));
            drain_shell();
        });
    });
    // SAFETY: an extern static AppKit initialises before any code of ours
    // runs, read on the main thread.
    let default_mode: &NSString = unsafe { objc2_foundation::NSDefaultRunLoopMode };
    let modes = objc2_foundation::NSArray::from_slice(&[default_mode]);
    // SAFETY: the block is queued on the main run loop from the main
    // thread, so it runs there — the only thread it may run on — and it
    // captures nothing.
    unsafe {
        objc2_foundation::NSRunLoop::mainRunLoop().performInModes_block(&modes, &block);
    }
}

/// Whether the bound Scintilla document holds nothing the user could
/// miss: no text, and no undo or redo history.
///
/// The editor half of `Shell::open_file_replacing_scratch`'s decision —
/// see that method for why the shell cannot answer it. Emptiness alone
/// is not enough: typing a character and deleting it leaves the document
/// empty *and* unmodified, because undoing back past the save point
/// clears Scintilla's modify bit. The undo history is what still
/// remembers it happened, and a buffer the user has been working in must
/// not be silently replaced by an Open.
///
/// **Redo is checked as well as undo, and that is not belt-and-braces —
/// it is the only thing covering the case.** Measured by driving the
/// app: after typing one character into the startup buffer and undoing
/// it, Scintilla reports `SCI_GETLENGTH == 0`, `SCI_CANUNDO == 0` and
/// `SCI_CANREDO == 1`. Every clause but the redo one says "untouched",
/// so a check written against length and undo alone would discard a
/// buffer the user had been working in.
fn editor_is_pristine(editor: &codepp_editor::EditorHandle) -> bool {
    editor.send(codepp_scintilla_sys::SCI_GETLENGTH, 0, 0) == 0
        && editor.send(codepp_scintilla_sys::SCI_CANUNDO, 0, 0) == 0
        && editor.send(codepp_scintilla_sys::SCI_CANREDO, 0, 0) == 0
}

/// Open `path`, rebinding the view when the shell only switched tabs.
///
/// **The return value is load-bearing.** A fresh open queues an async
/// load, and the view is rebound when that load lands through
/// `drain_shell`. But if the path is *already open*, the shell just
/// flips `active_tab` and no load — and therefore no wake — ever fires,
/// so nothing rebinds the single Scintilla view. `OpenFileOutcome`'s own
/// documentation says exactly this: the UI must issue a synchronous
/// rebind "otherwise the tab bar shows the switch while the editor keeps
/// rendering the previous buffer".
///
/// Ignoring it is what made the editor appear to stop responding to the
/// mouse after opening a file: the strip showed the new tab, the view
/// still held the old (often empty) document, and clicks moved a caret
/// nobody could see. `ui_gtk` has always handled this; the Cocoa port
/// did not.
fn open_path(path: PathBuf) {
    let outcome = with_state(|st| {
        st.shell
            .open_file_replacing_scratch(path, editor_is_pristine(&st.editor()))
    });
    if let Some(codepp_shell::OpenFileOutcome::SwitchedToExisting(_)) = outcome {
        rebind_active_view();
    } else {
        refresh_tab_chrome();
    }
}

/// Open the recent-files entry at `index`, removing it from the list —
/// it is open now, and re-enters when it is next closed.
///
/// `index` is captured when the File menu is rebuilt on open, and an
/// index rather than an id is safe here in a way it would not be for a
/// tab (see §7.4's arm/commit race, which is why *those* key on
/// `Tab.id`). Two things make it so, and the second is the one that
/// could stop holding: menu tracking is a synchronous main-thread
/// session, and nothing in the workspace mutates `Shell.recent_files`
/// off that thread — no worker, timer or plugin path reaches it, only
/// a tab close and these four commands. `take_recent_file_at`
/// bounds-checks regardless, so a stale index is a no-op rather than a
/// wrong file; and `rebuild_recent_region` clears its rows rather than
/// leaving stale ones when it cannot read the list at all.
pub(crate) fn open_recent_at(index: usize) {
    let path = with_state(|st| st.shell.take_recent_file_at(index)).flatten();
    if let Some(path) = path {
        open_path(path);
        // What the open queued, before the command returns.
        drain_shell();
    }
}

/// ⇧⌘T / Restore Recent Closed File: reopen the most recently closed.
pub(crate) fn restore_recent_closed() {
    let path = with_state(|st| st.shell.pop_last_recent_file()).flatten();
    if let Some(path) = path {
        open_path(path);
        // What the open queued, before the command returns.
        drain_shell();
    }
}

/// Open every recent file, most-recent first, emptying the list.
pub(crate) fn open_all_recent() {
    let paths = with_state(|st| st.shell.take_all_recent_files()).unwrap_or_default();
    for path in paths {
        open_path(path);
    }
    // What the opens queued, before the command returns.
    drain_shell();
}

/// Drop every tracked recent path.
pub(crate) fn empty_recent_files() {
    with_state(|st| st.shell.clear_recent_files());
}

/// Whether anything is in the recent-files list, for the enabled state
/// of the three items that act on it.
///
/// A declined borrow answers `false` — i.e. greys the item — because the
/// alternative is offering a command that will find nothing to do.
pub(crate) fn has_recent_files() -> bool {
    with_state(|st| !st.shell.visible_recent_files().is_empty()).unwrap_or(false)
}

/// The recent-files rows for the File menu: one already-numbered,
/// already-sanitized label per entry (`"1: notes.txt"`), plus the config
/// that shapes the region. The index is the row's position, recovered by
/// the caller with `enumerate` and carried in each item's tag. `None` when the state borrow is declined — which the caller
/// must not confuse with "no recent files", for the same reason
/// [`open_buffer_rows`] draws that distinction.
pub(crate) fn recent_file_rows() -> Option<(Vec<String>, RecentFilesHistoryConfig)> {
    with_state(|st| {
        let cfg = st.shell.preferences.recent_files_history.clone();
        let rows = st
            .shell
            .visible_recent_files()
            .iter()
            .enumerate()
            // A path is attacker-influenced display text, so it goes
            // through the same sanitizer filenames take everywhere else
            // in this backend. The *functional* value is the index,
            // which is carried in the item's tag and never parsed back
            // out of this string.
            .map(|(i, p)| {
                format!(
                    "{}: {}",
                    i + 1,
                    codepp_shell::sanitize_str_for_display(&cfg.display_path(p))
                )
            })
            .collect();
        (rows, cfg)
    })
}

/// Restore the previous session's buffers, then any path from the
/// command line.
fn restore_session(initial_path: Option<PathBuf>) {
    // Every tab comes back in session order, a file's load landing later and
    // a buffer's backup put in at once, and then goes to the view and the
    // place it had.
    let entries = with_state(|st| st.shell.load_session_entries()).unwrap_or_default();
    for entry in entries {
        with_state(|st| {
            let (shell, mut ui) = st.split();
            shell.restore_entry(&mut ui, entry);
        });
    }
    let second = with_state(|st| {
        st.shell.arrange_restored();
        panes::split_as(st.shell.view_split());
        st.shell.pane_is_shown(Pane::Second)
    })
    .unwrap_or(false);
    if second && plugin::ensure_second_view().is_null() {
        with_state(|st| st.shell.leave_second_view());
    }
    if let Some(path) = initial_path {
        open_path(path);
    }
    // Nothing restored? Give the user an empty buffer to type into,
    // matching what the other backends do.
    let empty = with_state(|st| st.shell.active().is_none()).unwrap_or(true);
    with_state(|st| {
        let (shell, mut ui) = st.split();
        if empty {
            shell.new_untitled(&mut ui);
        } else {
            shell.bind_both_views(&mut ui);
        }
    });
    refresh_tab_chrome();
}

/// Apply the saved window size and position, clamped to a real screen.
///
/// **This function owns window placement outright** — every path either
/// sets an origin or centres. `run` must not call `center()` itself
/// afterwards, or a restored position would be overwritten on every
/// launch (which is exactly the bug the position restore was added to
/// fix).
fn restore_window_geometry(window: &NSWindow, mtm: MainThreadMarker) {
    let Some(Some(geometry)) = with_state(|st| st.shell.saved_window_geometry()) else {
        window.center();
        return;
    };
    let (Some(w), Some(h)) = (geometry.width, geometry.height) else {
        window.center();
        return;
    };
    if w <= 0 || h <= 0 {
        window.center();
        return;
    }
    let mut size = NSSize::new(f64::from(w), f64::from(h));
    // Never restore a window larger than the screen it lands on — a
    // session saved on an external display would otherwise open
    // off-screen on the laptop panel.
    if let Some(screen) = window.screen() {
        let visible = screen.visibleFrame();
        size.width = size.width.min(visible.size.width);
        size.height = size.height.min(visible.size.height);
    }
    window.setContentSize(size);
    // Restore the position too, not just the size. Persisting x/y and
    // then ignoring them would leave the window re-centring every launch
    // while `session.xml` claimed otherwise.
    //
    // Guarded on the origin landing inside some screen's visible frame:
    // a session saved with an external display attached would otherwise
    // place the window off-screen on the laptop panel, with no way to
    // drag it back.
    if let (Some(x), Some(y)) = (geometry.x, geometry.y) {
        let origin = NSPoint::new(f64::from(x), f64::from(y));
        let on_screen = NSScreen::screens(mtm).iter().any(|screen| {
            let f = screen.visibleFrame();
            origin.x >= f.origin.x
                && origin.y >= f.origin.y
                && origin.x < f.origin.x + f.size.width
                && origin.y < f.origin.y + f.size.height
        });
        if on_screen {
            window.setFrameOrigin(origin);
            if geometry.maximized {
                window.zoom(None);
            }
            return;
        }
    }
    window.center();
    if geometry.maximized {
        window.zoom(None);
    }
}

/// Record the window's current size into the shell, so the next save
/// persists it.
fn sync_window_geometry_to_shell() {
    with_state(|st| {
        let frame = st
            .window
            .contentView()
            .map_or_else(|| st.window.frame(), |v| v.frame());
        let maximized = st.window.isZoomed();
        let origin = st.window.frame().origin;
        st.shell.set_window_geometry(WindowGeometry {
            width: Some(frame.size.width as i32),
            height: Some(frame.size.height as i32),
            x: Some(origin.x as i32),
            y: Some(origin.y as i32),
            maximized,
        });
    });
}

/// Persist the session now. Idempotent; safe to call repeatedly.
///
/// A no-op once [`quit`] has begun: it has saved the session it pinned,
/// and an autosave tick landing in a plugin's shutdown handler's nested
/// run loop must not re-capture what the handler has changed since.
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

/// Snapshot the live window geometry, dock arrangement and panel state
/// into the shell, so `save_session` carries them.
///
/// The dock arrangement lives in the dock module's thread-local, not in
/// the shell, so it is pushed across before the save reads the session;
/// the two legacy per-panel mirrors read the same live model (visibility
/// and band width) and carry it for downgrade tolerance. Same "sync right
/// before every save" discipline `ui_gtk` and `ui_win32` follow.
fn capture_ui_state_to_shell() {
    sync_window_geometry_to_shell();
    dock::sync_to_shell();
    docmap::sync_to_shell();
    workspace::sync_to_shell();
}

/// Write the session the shell holds to disk, as it stands.
fn persist_session() {
    with_state(|st| {
        let (shell, mut ui) = st.split();
        if let Err(e) = shell.save_session(&mut ui) {
            // Debug sigil: a `ShellError`'s `Display` can embed a path,
            // which is attacker-influenced. Enforced workspace-wide by
            // `codepp_core::tracing_sigil_guard`.
            tracing::warn!(error = ?e, "session save failed");
        }
    });
}

thread_local! {
    /// Set once [`quit`] has begun. See there.
    static QUITTING: Cell<bool> = const { Cell::new(false) };
}

/// Whether [`quit`] has begun — for the paths outside this module that
/// must tell plugins nothing more once it has, such as the dock's
/// `DMN_*` notifications.
pub(crate) fn quitting() -> bool {
    QUITTING.with(Cell::get)
}

/// Behave as though [`quit`] had begun until the returned guard drops —
/// for the smoke scenarios, which cannot run the real one: it runs as
/// the application terminates.
#[cfg(debug_assertions)]
pub(crate) fn pretend_quitting() -> PretendQuitting {
    QUITTING.with(|quitting| quitting.set(true));
    PretendQuitting
}

/// See [`pretend_quitting`].
#[cfg(debug_assertions)]
pub(crate) struct PretendQuitting;

#[cfg(debug_assertions)]
impl Drop for PretendQuitting {
    fn drop(&mut self) {
        QUITTING.with(|quitting| quitting.set(false));
    }
}

/// Leave the application's working state: tell the plugins, save the
/// session. The one way out: ⌘Q, the Quit menu item and the main
/// window's close button all reach it through `terminate:` and the
/// application delegate's `applicationWillTerminate:` (see
/// [`main_window_should_close`]), and it runs once. `terminate:` then
/// calls `exit()`, so nothing after this needs undoing.
///
/// The order is Win32's `notify_plugins_of_shutdown` followed by its
/// `WM_DESTROY` save, and `ui_gtk`'s `quit`, and each step matters:
///
///   1. The UI's state is captured into the shell *first*, and the dock
///      layout then pinned (`dock::freeze_session`), so the saved
///      arrangement is the one the user left — not whatever a plugin
///      hides or shows from its shutdown handler. A plugin panel open at
///      quit comes back open.
///   2. `NPPN_BEFORESHUTDOWN` then `NPPN_SHUTDOWN`, while the plugins'
///      panels are still on screen, with no borrow held, so a plugin
///      saving its settings can ask the host where to put them
///      (`NPPM_GETPLUGINSCONFIGDIR`) and is answered. A dialog a handler
///      queues is dropped rather than shown (see [`pump_dialogs`]), and
///      nothing drains the shell or autosaves once this has begun — a
///      handler that spins a nested run loop must not get a worker's
///      notifications delivered after `NPPN_SHUTDOWN`, nor an autosave
///      that re-captures what step 1 pinned.
///   3. The session is saved as captured.
///
/// Each step runs at its own boundary, so a panic in one cannot skip the
/// save.
pub(crate) fn quit() {
    if QUITTING.with(|q| q.replace(true)) {
        return;
    }
    // It can be open, and what it shows is stored as closing it would.
    at_callback_boundary("lib:quit:preferences", false, preferences::store_open);
    at_callback_boundary("lib:quit:capture", (), capture_ui_state_to_shell);
    // A boundary of its own, so it holds even if the capture panicked:
    // either way a plugin's shutdown handler must not get to change what
    // is saved.
    at_callback_boundary("lib:quit:freeze", (), dock::freeze_session);
    at_callback_boundary("lib:quit:notify", (), plugin::notify_shutdown);
    at_callback_boundary("lib:quit:save", (), persist_session);
}

/// `windowShouldClose:` for the main window: on this single-window
/// editor its close button means the user is quitting, so the answer is
/// to quit — through `terminate:`, the one path ⌘Q takes too — and not
/// to close.
///
/// That leaves one way out rather than two, and it is the right moment:
/// `applicationWillTerminate:` runs [`quit`] while the window, and every
/// dock panel in it, is still on screen — where Win32 runs its shutdown
/// (`WM_CLOSE`) — with no run-loop turn before `exit()` for a timer or a
/// worker wake to land in. Closing first would tell the plugins they are
/// shutting down with their panels already off screen, and would rely on
/// AppKit's last-window rule to end the process at all. `terminate:`
/// does not return when it succeeds; when it is refused, answering `NO`
/// keeps the window, and nothing has been torn down.
///
/// Any other window is not this function's to veto: `Actions` is the main
/// window's delegate only today, but a floating dock group or the Find
/// panel closing must never read as the user leaving.
pub(crate) fn main_window_should_close(sender: &NSWindow) -> bool {
    // A declined read — the state already torn down, or borrowed further
    // up the stack — reads as "not the main window", which lets the close
    // go ahead. Neither happens today: AppKit asks from its own event
    // handling, with no borrow of ours held, and the state is removed
    // only in `applicationWillTerminate:`, after which nothing asks.
    let is_main =
        with_state(|st| std::ptr::eq(Retained::as_ptr(&st.window), sender)).unwrap_or(false);
    let Some(mtm) = MainThreadMarker::new().filter(|_| is_main) else {
        return true;
    };
    NSApplication::sharedApplication(mtm).terminate(None);
    false
}

// --- Menu actions --------------------------------------------------
//
// Each is called from `menu::Actions`' Objective-C methods. They take no
// arguments and reach everything through `with_state`, which is what
// keeps the ObjC side trivial.

pub(crate) fn action_new_file() {
    with_state(|st| {
        let (shell, mut ui) = st.split();
        shell.new_untitled(&mut ui);
    });
    // `refresh_tab_chrome` re-seeds the horizontal scroll range, which is
    // what stops a brand-new empty buffer inheriting the previous file's
    // — see `seed_horizontal_scroll_if_document_changed`.
    refresh_tab_chrome();
    // The new buffer's `NPPN_BUFFERACTIVATED`, delivered before the
    // command returns, as Win32 delivers it. File → New posts no worker
    // wake, so left to the next drain it could wait indefinitely.
    drain_shell();
}

pub(crate) fn action_open_file() {
    for path in choose_paths_to_open() {
        // Same rebind requirement as every other open path — see
        // `open_path`.
        open_path(path);
    }
    refresh_tab_chrome();
    // Unconditional, Cancel included, as `workspace::open_folder_flow`
    // does: the panel's freeze swallowed any wake that arrived while it
    // was up, and this flush is what replays it. It also delivers what
    // the opens queued — an already-open file's `NPPN_BUFFERACTIVATED` —
    // before the command returns.
    drain_shell();
}

/// Run the Open panel and return what the user picked; empty on Cancel.
///
/// The [`DrainFreeze`] lives exactly as long as the panel: its nested run
/// loop still services the §5.4 wake, and a drain there can move the
/// active tab. Released before the opens, so the drain the caller runs
/// afterwards is not a frozen no-op.
fn choose_paths_to_open() -> Vec<PathBuf> {
    let Some(mtm) = MainThreadMarker::new() else {
        return Vec::new();
    };
    let _freeze = DrainFreeze::new();
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(false);
    panel.setAllowsMultipleSelection(true);
    // `NSModalResponseOK` is 1.
    if panel.runModal() != 1 {
        return Vec::new();
    }
    panel
        .URLs()
        .iter()
        .filter_map(|url| url_to_path(&url))
        .collect()
}

/// File → Save: [`save_active_file`], then deliver what the save queued
/// (`NPPN_FILEBEFORESAVE`, `NPPN_FILESAVED`) before returning, as Win32
/// does from inside the command. A save posts no worker wake of its own,
/// so left to the next drain the plugins could hear of it much later,
/// about a buffer since closed.
pub(crate) fn action_save_file() {
    save_active_file();
    // Counted as part of the save (`deliver_after_save`). A plugin can
    // send this action from its `NPPN_FILESAVED` handler, and the drain
    // then reaches that handler again: uncounted, that is a save inside a
    // handler inside a save until the stack runs out. Eight saves deep
    // the drain is not made, and what is queued waits for the next one.
    codepp_shell::deliver_after_save(drain_shell);
}

/// Save through the shell's two-phase protocol
/// ([`codepp_shell::AnnouncedSave`]), so the plugins hear
/// `NPPN_FILEBEFORESAVE` before the buffer is read: check the save under
/// one borrow, deliver with none, write under another. `None` when the
/// state cannot be reached; the save's own error otherwise.
///
/// The delivery runs plugin code, which may move the tab in front or
/// close it. The shell saves the buffer it announced, by its id, wherever
/// that is by then; a caller that goes on to act on "the tab in front"
/// must look again, as the close prompt does after its Save.
///
/// Queues `NPPN_FILESAVED`, which the caller's drain delivers.
pub(crate) fn save_announced(
    request: &codepp_shell::SaveRequest,
) -> Option<Result<(), codepp_shell::ShellError>> {
    let announced = match with_state(|st| st.shell.begin_save(request))? {
        Ok(announced) => announced,
        Err(err) => return Some(Err(err)),
    };
    plugin::deliver_save(&announced);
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
/// The close prompt's Save calls this and not [`action_save_file`], and
/// that is load-bearing here: [`confirm_discard_active`] releases its
/// freeze before saving, so a drain run from inside the save would apply
/// worker results and deliver the queue between the prompt and the close
/// it gates. The close's own flush delivers what the save queued instead.
/// The `NPPN_FILEBEFORESAVE` handlers do run in that gap and can move the
/// focus, which is why the prompt looks at the tab in front again after
/// this returns: the close would otherwise announce a tab the user was
/// never asked about.
fn save_active_file() {
    // An untitled buffer has no path to save to, so Save behaves as Save
    // As — same as Notepad++. Decided *before* attempting the save, not
    // by treating any error as "must be untitled": a permission-denied
    // or disk-full failure on a titled file has to surface as an error,
    // or the user is left believing their work reached disk when a
    // Save-As panel they cancelled was the only sign anything went
    // wrong. Same shape as `ui_gtk::menu::save_active`. A file still
    // loading has no path yet either, but it is about to: the save below
    // refuses it (`ShellError::LoadInFlight`) with "the file is still
    // loading", where a panel would ask where to put a file that already
    // has a place on disk.
    let untitled = with_state(|st| {
        st.shell
            .active()
            .is_some_and(|t| t.path.is_none() && t.pending_load.is_none())
    });
    if untitled == Some(true) {
        save_active_file_as();
        return;
    }
    let result = save_announced(&codepp_shell::SaveRequest::Active);
    if let Some(Err(e)) = result {
        error_alert(
            "Save failed",
            &codepp_shell::sanitize_str_for_display(&e.to_string()),
        );
    }
    // The whole chrome, not just the title. The save clears Scintilla's
    // save point from inside the `with_state` borrow above, so the
    // resulting `SCN_SAVEPOINTREACHED` re-enters `on_sci_notify` while
    // that borrow is live and is declined — leaving the tab's dirty
    // marker showing unsaved changes for a buffer that is now on disk.
    // Same obligation, and the same fix, as `search::refresh_chrome`.
    refresh_tab_chrome();
}

/// File → Save As: [`save_active_file_as`], then a drain — see
/// [`action_save_file`]. Unconditional, Cancel included, as
/// `workspace::open_folder_flow` does: the panel's freeze swallowed any
/// wake that arrived while it was up, and this replays it.
pub(crate) fn action_save_file_as() {
    save_active_file_as();
    // Counted, as `action_save_file`'s is.
    codepp_shell::deliver_after_save(drain_shell);
}

/// Save the active buffer to a path the user picks, and report a failure.
/// Delivers nothing; see [`save_active_file`] for why the close prompt
/// needs that.
fn save_active_file_as() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    // Load-bearing here specifically: the Save As is of the tab in front
    // once the panel has returned, so a worker wake landing mid-panel
    // could otherwise write a different buffer's text to the path the
    // user just chose. See [`DrainFreeze`].
    let _freeze = DrainFreeze::new();
    // The freeze holds off a worker's drain, not a plugin's own code run
    // from the panel's modal loop (a timer, say), which can move the
    // active tab too. So the tab the panel was opened for is noted here
    // and looked up again before anything is written, as `ui_gtk`'s Save
    // As and Win32's `run_save_as_flow` do. A look that cannot read the
    // state counts as "moved". The name is noted with the id: by the
    // time a refusal is reported, the tab may have closed and taken its
    // name with it.
    let Some((for_tab, name)) = with_state(|st| {
        st.shell
            .active()
            .map(|t| (t.id, codepp_shell::tab_display_name(t)))
    })
    .flatten() else {
        return;
    };
    let panel = NSSavePanel::savePanel(mtm);
    if panel.runModal() != 1 {
        return;
    }
    let Some(path) = panel.URL().as_deref().and_then(url_to_path) else {
        return;
    };
    if !active_tab_is(for_tab) {
        tracing::warn!(
            for_tab,
            "Save As abandoned: the tab the panel was opened for is no longer in front"
        );
        report_save_as_refused(for_tab, &name, &path);
        return;
    }
    // The request is for the tab in front, which the check above has just
    // found to be the one the panel was for; the save then follows that
    // buffer by its id, whatever a plugin's handler brings to the front.
    let result = save_announced(&codepp_shell::SaveRequest::ActiveAs(path));
    if let Some(Err(e)) = result {
        // `ShellError`'s `Display` can carry a path, which is
        // attacker-influenced; an alert renders bidi controls as real
        // dialog text. Same policy the shell applies everywhere else.
        error_alert(
            "Save As failed",
            &codepp_shell::sanitize_str_for_display(&e.to_string()),
        );
    }
    // See `save_active_file` — the save point is cleared under a borrow,
    // so the dirty marker will not clear itself. Save As additionally
    // renames the tab, which the strip rebuild here picks up.
    refresh_tab_chrome();
}

/// Tell the user that [`save_active_file_as`] wrote nothing, because the
/// tab its panel was opened for is no longer the one in front. They
/// picked a path, and a refusal that is only logged leaves them to find
/// nothing there. A warning, not an error: the save was refused on
/// purpose, so that one buffer's text could not land at the path chosen
/// for another. Same words as `ui_gtk`'s, from the shell.
fn report_save_as_refused(for_tab: i32, name: &str, path: &std::path::Path) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    // Whether the tab is still open decides the advice. A read that fails
    // answers "still open", which sends the user to look for their work
    // rather than telling them it is gone.
    let still_open = with_state(|st| st.shell.tabs.iter().any(|t| t.id == for_tab)).unwrap_or(true);
    let _freeze = DrainFreeze::new();
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(codepp_shell::SAVE_AS_REFUSED_TITLE));
    alert.setInformativeText(&NSString::from_str(&codepp_shell::save_as_refused_text(
        name, path, still_open,
    )));
    alert.setAlertStyle(NSAlertStyle::Warning);
    alert.addButtonWithTitle(&NSString::from_str("OK"));
    alert.runModal();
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
    codepp_shell::deliver_after_save(deliver_queued);
    // A dialog a handler queued, where the save queued nothing for the
    // delivery to present it after: a save that failed, say.
    present_deferred_dialogs();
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
        codepp_shell::deliver_after_save(deliver_queued);
    }
    failures
}

/// Deliver the notifications the shell has queued, and nothing else: no
/// worker results applied, no chrome refreshed. It holds off where
/// [`drain_shell`] does: while a nested loop holds the [`DrainFreeze`],
/// whose holder drains when it lets go, and for good once the quit has
/// begun.
pub(crate) fn deliver_queued() {
    if DrainFreeze::active() {
        return;
    }
    if QUITTING.with(Cell::get) {
        return;
    }
    plugin::deliver_notifications();
}

pub(crate) fn action_save_all() {
    let failures = save_all_announced();
    // The shell clears the cached `Tab.dirty` of each tab saved behind
    // the front, and the one in front is polled; what is still missing is
    // the *repaint*: nothing has redrawn the strip against those cleared
    // flags. That is what this call is for.
    refresh_tab_chrome();
    // Whatever is still queued, and what the workers brought meanwhile,
    // before the command returns — see `action_save_file`. Ahead of the
    // failure alert, so a modal on screen does not hold back the news of
    // what did save. Counted, as `action_save_file`'s is.
    codepp_shell::deliver_after_save(drain_shell);
    if let Some((_, e)) = failures.first() {
        error_alert(
            "Save All failed",
            &codepp_shell::sanitize_str_for_display(&e.to_string()),
        );
    }
}

/// Show the Save / Don't Save / Cancel prompt when the active buffer has
/// unsaved changes, and act on the choice.
///
/// Returns `true` if the close may proceed (buffer clean, user chose
/// Don't Save, or a requested save succeeded) and `false` if it must be
/// aborted. Mirrors `ui_gtk::confirm_discard_active` and Win32's
/// `handle_close_active_tab_inner` gate.
fn confirm_discard_active() -> bool {
    // Sample under a brief borrow, dropped before the modal runs: the
    // alert spins its own run loop that re-enters our handlers, and a
    // live borrow at that point would make `with_state` decline.
    let Some(sample) = with_state(|st| {
        // The **live** `SCI_GETMODIFY` bit, ORed with the cached flag —
        // not the cached flag alone. Before m3b wired Scintilla's
        // notifications, nothing on this backend set `Tab.dirty` in
        // response to typing at all, which made this whole gate inert:
        // every ordinary typed edit reported clean and closed without a
        // prompt. The OR still earns its place now that they are wired,
        // because a notification can be missed when it arrives inside an
        // outer `with_state` borrow (see `on_sci_notify`). Same OR
        // `ui_gtk::confirm_discard_active` does, for the same reason.
        let live_dirty = st.editor().send(codepp_scintilla_sys::SCI_GETMODIFY, 0, 0) != 0;
        // A tab that stays open in the other view loses nothing with its
        // place here, so nothing is asked, as in Notepad++.
        let stays = st.shell.close_keeps_buffer();
        st.shell.active().map(|t| {
            // Skip the prompt while a load is still in flight (the
            // cached bit is a lazy-populate artifact then, not a real
            // edit), and for an untitled buffer that has been typed into
            // and erased back to empty. Both carried over from GTK.
            let length = st.editor().send(codepp_scintilla_sys::SCI_GETLENGTH, 0, 0);
            let worth_prompting = t.pending_load.is_none() && (t.path.is_some() || length > 0);
            (
                t.id,
                (live_dirty || t.dirty) && worth_prompting && !stays,
                codepp_shell::tab_display_name(t),
            )
        })
    }) else {
        // The state could not be read — a re-entrant call this backend
        // does not expect here. Abort rather than guess at the buffer's
        // dirty state and discard it, as `ui_gtk` does; this proceeded
        // without a prompt until Phase 5.
        return false;
    };
    let Some((prompted, dirty, name)) = sample else {
        // No active tab: nothing to guard, and the close is a no-op.
        return true;
    };
    if !dirty {
        return true;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };

    // Held across the whole prompt. A worker wake dispatched into the
    // alert's nested run loop could otherwise `drain` and move
    // `active_tab`, sliding a different buffer under the user's
    // decision — the exact race DESIGN.md §7.4 records for GTK's close
    // path. See [`DrainFreeze`]. Named without an underscore because the
    // Save arm drops it explicitly before calling `save_active_file`,
    // which may run its own modal.
    let freeze = DrainFreeze::new();

    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(&format!("Save changes to {name}?")));
    alert.setInformativeText(&NSString::from_str(
        "Your changes will be lost if you don't save them.",
    ));
    alert.setAlertStyle(NSAlertStyle::Warning);
    // Button order is macOS convention — the default action first, the
    // destructive one last — which is the reverse of the Win32 dialog's
    // reading order but the right thing on this platform.
    alert.addButtonWithTitle(&NSString::from_str("Save"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    alert.addButtonWithTitle(&NSString::from_str("Don't Save"));

    // `NSAlertFirstButtonReturn` is 1000; the rest count up.
    let response = alert.runModal();
    // The answer is about the tab the prompt named. The alert's run loop
    // runs plugin code — a plugin's timer, say — and a switch made there
    // moves the tab in front, so acting on the answer then would save or
    // close a buffer nobody asked about: Don't Save would discard its
    // edits. The freeze holds off a worker's drain, not that. Win32 and
    // `ui_gtk` look again at the same two places. Refused rather than
    // asked again: the tab the user answered for is not the one in front.
    if !active_tab_is(prompted) {
        tracing::warn!(
            prompted,
            "close: the prompted tab is no longer in front after the save prompt; refusing"
        );
        return false;
    }
    match response {
        1000 => {
            // Save, and only proceed if it actually succeeded — a
            // failed save that still closed the tab is precisely the
            // data loss this prompt exists to prevent. The freeze is
            // released first because `save_active_file` may open its own
            // Save-As panel, which takes the freeze again; holding both
            // would work (it is a depth count) but releasing here keeps
            // the nesting shallow and the intent obvious.
            drop(freeze);
            save_active_file();
            // The save can run a panel, whose loop runs plugin code too:
            // look again before the state below is taken to describe the
            // prompted tab.
            if !active_tab_is(prompted) {
                tracing::warn!(
                    prompted,
                    "close: the prompted tab is no longer in front after the save; refusing"
                );
                return false;
            }
            // Re-read the **live** state, not the cached `Tab.dirty`.
            //
            // The save clears Scintilla's save point from inside a
            // `with_state` borrow (`finish_save` calls
            // `ui.mark_saved()` while `Shell::split` holds it), so the
            // resulting `SCN_SAVEPOINTREACHED` re-enters `on_sci_notify`
            // with the borrow live and is declined — exactly the
            // obligation that function's docs state. Reading the cached
            // bit therefore saw "still dirty" for a buffer that had just
            // reached disk, and refused the close the user had already
            // confirmed: Save wrote the file and left the tab open.
            //
            // `active_dirty()` is the live modify bit ORed with
            // `is_unsaved_restore`, which is the right pair here: a
            // successful save also clears the restore id, so a recovered
            // buffer closes once it has a real copy on disk and not
            // before. `ui_gtk` reads the same pair at this point; it read
            // the modify bit alone until Phase 5, and closed a recovered
            // buffer whose Save was cancelled.
            //
            // `None` — the state was unreachable — deliberately aborts
            // the close rather than assuming clean.
            active_dirty() == Some(false)
        }
        1002 => true, // Don't Save
        _ => false,   // Cancel, or the window closed under the alert
    }
}

/// Close the active tab, gated on the Save / Don't Save / Cancel
/// prompt.
///
/// Returns `true` if a tab was closed, and `false` when none was: the
/// user cancelled or the save failed, the tab the prompt was about left
/// the front while it was up, or a plugin moved the front from inside
/// `NPPN_FILEBEFORECLOSE`, so the announced tab was not closed. A caller
/// closing several buffers in a row stops on `false` rather than go on
/// prompting — that is what File → Close All relies on, and it matches
/// `ui_gtk::close_active_tab`'s contract.
pub(crate) fn action_close_tab() -> bool {
    let mut closed = false;
    if confirm_discard_active() {
        // Announce the close to plugins first. `NPPN_FILEBEFORECLOSE` is
        // delivered here, with no `with_state` borrow held and the tab
        // still in `shell.tabs`, so a plugin's `beNotified` can resolve
        // `NPPM_GETFULLPATHFROMBUFFERID(id)` — the contract Notepad++
        // plugins are written against, and one the deferred queue cannot
        // honour because by the time it drains the tab is gone. After
        // the save prompt, where N++ fires it: a Cancel above means
        // nothing closes and nothing is announced. The close then closes
        // exactly the announced tab — its id travels in the value, not in
        // shell state, because a plugin can run a complete nested close
        // from inside its handler — or nothing if that tab is no longer
        // the active one.
        //
        // Frozen for the span of announce-and-close, as `ui_gtk`'s close
        // is for its whole body: the delivery can now reach a modal (a
        // plugin's `NPPM_RELOADBUFFERID` with the alert flag presents
        // its prompt before returning), and a wake dispatched into that
        // modal's run loop must not drain the shell and move the tab
        // out from under the close. `present_dialog` holds its own
        // freeze for the alert; this one covers the gap either side.
        //
        // `closed_doc` is the closed tab's Scintilla document, released
        // below. `ClosedTab` hands back the doc pointer precisely so the
        // UI can do this — dropping the tab without
        // `SCI_RELEASEDOCUMENT` leaks the whole buffer for the rest of
        // the process, because the view no longer references it
        // and Scintilla refcounts documents.
        let closed_doc = {
            let _freeze = DrainFreeze::new();
            with_state(|st| st.shell.begin_close_active_tab())
                .flatten()
                .and_then(|announced| {
                    plugin::deliver_sync(&announced);
                    with_state(|st| {
                        st.shell
                            .close_announced_tab(&announced)
                            .map(|c| c.scintilla_doc)
                    })
                })
        };
        // `Some(Some(_))` is the one outcome in which a tab closed:
        // `close_announced_tab` refuses when a plugin moved the front from
        // inside the announcement.
        if let Some(Some(doc)) = closed_doc {
            closed = true;
            if doc != 0 {
                with_state(|st| {
                    st.editor()
                        .send(codepp_scintilla_sys::SCI_RELEASEDOCUMENT, 0, doc);
                });
            }
        }
        // Closing the *last* tab must leave a fresh untitled buffer, not
        // a tab-less placeholder. A placeholder with no backing `Tab` is
        // the "null" state: the strip paints from `shell.tabs` and so
        // collapses to nothing, while the view still shows the closed
        // document — typing into it and pressing ⌘W again would discard
        // the edits with no prompt, because there is no `Tab` for the
        // gate above to find. `new_untitled` creates a real, tracked,
        // saveable tab. The Cocoa equivalent of Win32's `ensure_one_tab`
        // and GTK's same fallback. (No leak: the new doc belongs to the
        // new `Tab` and is released when that tab is closed.)
        let has_active = with_state(|st| st.shell.active_tab.is_some()).unwrap_or(false);
        if !has_active {
            with_state(|st| {
                let (shell, mut ui) = st.split();
                shell.new_untitled(&mut ui);
            });
        }
        rebind_active_view();
    }
    // Unfrozen now: flush whatever a worker completed while the modal
    // held the run loop, applied against the post-close state.
    // **Unconditional**, including on Cancel: a wake dispatched during
    // the prompt fired and no-op'd rather than queuing a retry, so
    // without this flush a pending dialog for an unrelated tab could sit
    // unpresented indefinitely.
    drain_shell();
    closed
}

/// File → Reload from Disk. Asks first when the buffer holds unsaved
/// work, which the reload discards — Win32's and `ui_gtk`'s question. It
/// discarded the edits without asking until Phase 5.
///
/// The tab is read with the dirty state, before the question, and the
/// reload goes to that tab rather than to whichever tab is in front once
/// it is answered: the alert's run loop runs plugin code, a switch made
/// there moves the front, and Reload is consent to discard the edits of
/// the tab the question was about. By the tab's id rather than its path,
/// so a tab closed meanwhile is not opened again, and the reload cannot
/// land on another tab holding the same file. The drain after it runs on
/// Cancel as well, to replay what the alert's freeze held back.
pub(crate) fn action_reload() {
    let sample = with_state(|st| {
        st.shell
            .active()
            .and_then(|t| t.path.is_some().then_some((t.id, t.dirty)))
    })
    .flatten();
    let Some((tab, cached_dirty)) = sample else {
        // Untitled, or no tab: nothing on disk to reload from.
        return;
    };
    // `active_dirty` is the live modify bit ORed with the restore marker,
    // the one reading of it this backend keeps. The cached bit adds what
    // only it records, as Win32's question does: a file the watcher saw
    // deleted, whose buffer is the only copy left. A state that cannot be
    // read counts as unsaved, since asking costs one click.
    let unsaved = cached_dirty || active_dirty() != Some(false);
    // Only a yes to the question is consent to discard unsaved work. With
    // nothing unsaved nothing is asked, and the reload goes unconfirmed,
    // so an edit typed while the load is under way survives it.
    let consent = if !unsaved {
        Some(codepp_shell::ReloadConsent::Unconfirmed)
    } else if confirm_reload_discarding_edits() {
        Some(codepp_shell::ReloadConsent::Confirmed)
    } else {
        None
    };
    if let Some(consent) = consent {
        with_state(|st| st.shell.request_reload_tab(tab, consent));
    }
    drain_shell();
}

/// Ask whether to discard the active buffer's unsaved changes and reload
/// it from disk; `true` for Reload. Holds a [`DrainFreeze`] while the
/// alert is up, as every alert on this backend does: a worker's wake
/// dispatched into its run loop must not drain, stack a second alert, or
/// move the tab the question is about.
fn confirm_reload_discarding_edits() -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let _freeze = DrainFreeze::new();
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Reload from Disk"));
    alert.setInformativeText(&NSString::from_str(
        "Discard unsaved changes and reload from disk?",
    ));
    alert.setAlertStyle(NSAlertStyle::Warning);
    alert.addButtonWithTitle(&NSString::from_str("Reload"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    // `NSAlertFirstButtonReturn` is 1000; the first button is "Reload".
    alert.runModal() == 1000
}

/// Convert an `NSURL` from a panel into a filesystem path.
///
/// **Gated on the URL actually being a file URL**, for the reason
/// `dropview::dragged_paths` documents at the drag-and-drop boundary:
/// `-[NSURL path]` returns the *path component* of any hierarchical URL
/// rather than nil, so `http://evil/etc/passwd` yields `/etc/passwd` and
/// would reach `Shell::open_file` as though the user had picked a local
/// file. `ui_gtk` rejects non-`file:` schemes at the same boundary in its
/// `uri_to_local_path`.
///
/// An `NSOpenPanel`/`NSSavePanel` browsing the local filesystem is far
/// less steerable than a pasteboard, so this is defence in depth rather
/// than a live hole — but the guard existed on one of the two Cocoa
/// entry points and not the other, which is exactly how the three
/// incidents DESIGN.md §7.4 records got in.
pub(crate) fn url_to_path(url: &NSURL) -> Option<PathBuf> {
    if !url.isFileURL() {
        return None;
    }
    url.path().map(|p| PathBuf::from(p.to_string()))
}

#[cfg(test)]
mod scroller_layout_tests {
    use super::scroller_clip_size;

    #[test]
    fn each_scroller_and_the_margin_take_their_own_space() {
        // The measured real case: a 1080x548 scroll view with a 44pt
        // line-number gutter and both 17pt bars showing.
        assert_eq!(
            scroller_clip_size(1080.0, 548.0, 44.0, 17.0, 17.0),
            (1019.0, 531.0)
        );
    }

    #[test]
    fn an_absent_scroller_gives_its_space_back() {
        assert_eq!(
            scroller_clip_size(1080.0, 548.0, 44.0, 0.0, 17.0),
            (1036.0, 531.0)
        );
        assert_eq!(
            scroller_clip_size(1080.0, 548.0, 44.0, 17.0, 0.0),
            (1019.0, 548.0)
        );
    }

    #[test]
    fn a_buffer_with_no_gutter_uses_the_full_width() {
        assert_eq!(
            scroller_clip_size(1080.0, 548.0, 0.0, 17.0, 17.0),
            (1063.0, 531.0)
        );
    }

    #[test]
    fn the_axes_are_not_swapped() {
        // A deliberately asymmetric case: were the two subtractions
        // transposed, this would come back (983, 611).
        assert_eq!(
            scroller_clip_size(1000.0, 600.0, 10.0, 7.0, 11.0),
            (983.0, 589.0)
        );
    }

    #[test]
    fn a_window_smaller_than_its_own_chrome_floors_at_zero() {
        assert_eq!(scroller_clip_size(20.0, 10.0, 44.0, 17.0, 17.0), (0.0, 0.0));
    }
}

#[cfg(test)]
mod scroll_floor_tests {
    use super::{floor_step, viewport_points, FloorStep};

    /// `(install, held)` for one step of the floor.
    fn step(
        viewport: isize,
        current: isize,
        held: Option<isize>,
    ) -> (Option<isize>, Option<isize>) {
        let FloorStep { install, held } = floor_step(viewport, current, held);
        (install, held)
    }

    /// Feed `viewports` through the floor one paint at a time, the width
    /// starting at `width`, and return the width after each paint. Nothing
    /// but the floor changes the width here.
    fn resize(mut width: isize, viewports: &[isize]) -> Vec<isize> {
        let mut held = None;
        viewports
            .iter()
            .map(|&viewport| {
                let s = floor_step(viewport, width, held);
                width = s.install.unwrap_or(width);
                held = s.held;
                width
            })
            .collect()
    }

    #[test]
    fn a_width_below_the_viewport_is_raised_to_it() {
        // Just after a seed, the reset tracking recomputes from.
        assert_eq!(step(956, 1, None), (Some(956), Some(956)));
        // Whoever set it: a plugin's own narrow width leaves the same dead
        // strip.
        assert_eq!(step(956, 300, None), (Some(956), Some(956)));
        // And the floor's own, once the viewport has grown past it.
        assert_eq!(step(1200, 900, Some(900)), (Some(1200), Some(1200)));
        // A width Scintilla holds as negative, which a plugin gets by
        // passing `SCI_SETSCROLLWIDTH` a wParam past `INT_MAX`: Scintilla
        // keeps the width in an `int`. Only compared, never used.
        assert_eq!(step(956, -2_147_483_648, None), (Some(956), Some(956)));
    }

    #[test]
    fn the_viewport_is_in_whole_points_scintilla_can_hold() {
        assert_eq!(viewport_points(956.9), 956);
        assert_eq!(viewport_points(956.0), 956);
        // A plugin sizes its own view: an absurd width is capped at
        // Scintilla's `int` rather than truncated inside it.
        assert_eq!(viewport_points(3.0e9), i32::MAX as isize);
        assert_eq!(viewport_points(f64::INFINITY), i32::MAX as isize);
        // Nothing for the floor to do; its caller skips both.
        assert_eq!(viewport_points(f64::NAN), 0);
        assert!(viewport_points(-4.5) <= 0);
    }

    #[test]
    fn the_floors_own_width_follows_the_viewport_down() {
        // Maximising and un-maximising a three-line file: the reported case.
        assert_eq!(step(900, 1500, Some(1500)), (Some(900), Some(900)));
    }

    #[test]
    fn a_steady_viewport_changes_nothing() {
        assert_eq!(step(1500, 1500, Some(1500)), (None, Some(1500)));
    }

    #[test]
    fn a_long_lines_scroll_range_is_kept() {
        // Tracking raised the width past the floor for a line on screen:
        // not the floor's to lower, and no longer the floor's at all.
        assert_eq!(step(900, 26_525, Some(1500)), (None, None));
        assert_eq!(step(900, 26_525, None), (None, None));
        // After a lowering, tracking re-raises for a visible line wider
        // than the new viewport; that width is tracking's, and a further
        // shrink leaves it be.
        assert_eq!(step(900, 1200, Some(900)), (None, None));
        assert_eq!(step(800, 1200, None), (None, None));
    }

    /// The case the memory is of the installed width for: a width the floor
    /// never installed is never lowered, even when it equals the viewport
    /// the floor last saw. Remembering the last viewport instead — as the
    /// floor once did — lowered both of these to 900.
    #[test]
    fn a_width_someone_else_set_is_never_lowered() {
        // A plugin's view, tracking off, its width set to exactly the old
        // viewport.
        assert_eq!(step(900, 1500, None), (None, None));
        // Or the floor installed another width, since changed under it.
        assert_eq!(step(900, 1500, Some(1400)), (None, None));
    }

    /// Once anything else changes the width, the floor lets go of it, so
    /// the width coming back to the floor's old value is not the floor's
    /// either.
    #[test]
    fn the_floor_lets_go_once_the_width_is_changed_under_it() {
        let raised = floor_step(1500, 1600, Some(1500));
        assert_eq!(
            raised,
            FloorStep {
                install: None,
                held: None
            }
        );
        assert_eq!(step(900, 1500, raised.held), (None, None));
    }

    /// A short file through a run of resizes: the document covers the
    /// viewport exactly at every size, so there is neither a dead strip
    /// nor a scroll range for content that is not there.
    #[test]
    fn a_short_file_follows_every_resize() {
        let viewports = [1500, 900, 1200, 1200, 600, 2000, 2000, 1];
        assert_eq!(resize(1, &viewports), viewports);
    }

    /// A long line through the same resizes: its range is never cut down.
    #[test]
    fn a_long_file_keeps_its_width_through_every_resize() {
        assert_eq!(
            resize(26_525, &[1500, 900, 1200, 600]),
            [26_525, 26_525, 26_525, 26_525]
        );
    }
}

#[cfg(test)]
mod eol_conversion_tests {
    use super::eol_conversion_target;
    use codepp_core::Ending;

    /// An Edit → EOL Conversion row's tag is its index in the shell's
    /// table, and a tag no row has converts nothing.
    #[test]
    fn a_rows_tag_names_the_kind_it_converts_to() {
        assert_eq!(eol_conversion_target(0), Some(Ending::CrLf));
        assert_eq!(eol_conversion_target(1), Some(Ending::Lf));
        assert_eq!(eol_conversion_target(2), Some(Ending::Cr));
        assert_eq!(eol_conversion_target(3), None);
        assert_eq!(eol_conversion_target(-1), None);
    }
}

#[cfg(test)]
mod modifier_tests {
    use super::modifiers_type_a_character as types;
    use objc2_app_kit::NSEventModifierFlags as F;

    #[test]
    fn a_plain_key_is_a_typed_character() {
        assert!(types(F::empty()));
        assert!(types(F::Shift));
        assert!(types(F::CapsLock));
    }

    /// ⌥ composes real characters (⌥e, ⌥u), so it counts — the macOS
    /// analogue of the `AltGr` case `ui_gtk` reasons about.
    #[test]
    fn option_still_types_a_character() {
        assert!(types(F::Option));
        assert!(types(F::Option | F::Shift));
    }

    /// ⌘ and ⌃ are commands. §8 budgets a *typed character*, and a
    /// paste's redraw is a different quantity large enough to dominate
    /// the tail.
    #[test]
    fn command_and_control_are_chords() {
        assert!(!types(F::Command));
        assert!(!types(F::Control));
        assert!(!types(F::Command | F::Shift));
        // ⌥ does not rescue a chord, unlike GTK's Ctrl+Alt.
        assert!(!types(F::Control | F::Option));
    }

    /// `vk_from_ns_char` maps the code points `charactersIgnoringModifiers`
    /// produces back to the Win32 VK the shortcut cache stores — the
    /// monitor's key-derivation half. Covers exactly the set
    /// `core::shortcuts::portable_key` accepts (letters both cases, digits,
    /// F1..F24, and the named keys), plus the decline cases.
    #[test]
    fn vk_from_ns_char_covers_the_registrable_set() {
        use super::vk_from_ns_char;
        // Uppercase and lowercase letters both resolve to the VK.
        assert_eq!(vk_from_ns_char(u32::from('A')), Some(0x41));
        assert_eq!(vk_from_ns_char(u32::from('a')), Some(0x41));
        assert_eq!(vk_from_ns_char(u32::from('Z')), Some(0x5A));
        assert_eq!(vk_from_ns_char(u32::from('z')), Some(0x5A));
        // Digits.
        assert_eq!(vk_from_ns_char(u32::from('0')), Some(0x30));
        assert_eq!(vk_from_ns_char(u32::from('9')), Some(0x39));
        // Function keys (NSF1FunctionKey = 0xF704).
        assert_eq!(vk_from_ns_char(0xF704), Some(0x70)); // F1
        assert_eq!(vk_from_ns_char(0xF71B), Some(0x87)); // F24
                                                         // Named keys.
        assert_eq!(vk_from_ns_char(0x20), Some(0x20)); // Space
        assert_eq!(vk_from_ns_char(0xF728), Some(0x2E)); // Delete
        assert_eq!(vk_from_ns_char(0xF702), Some(0x25)); // Left
                                                         // Declines: punctuation (e.g. a shifted digit's '#') and control.
        assert_eq!(vk_from_ns_char(u32::from('#')), None);
        assert_eq!(vk_from_ns_char(0), None);
    }
}

#[cfg(test)]
mod source_invariants {
    //! Source-level guards for invariants a runtime test cannot see.
    //!
    //! Each of these encodes a bug that actually shipped and was found
    //! by a user rather than by the suite. They are source scans because
    //! every one of them fails by *absence* — a call that is not made, a
    //! pairing that is broken — and needs a real window server, a real
    //! run loop, or a human looking at pixels to observe directly.
    //!
    //! ## Window activation
    //!
    //! Ordering the window front and activating the application must
    //! run from the application delegate's
    //! `applicationDidFinishLaunching:`, never from [`run`] before
    //! `-[NSApplication run]`. Doing it early silently fails for a
    //! process outside an `.app` bundle: the window never becomes key,
    //! the app never becomes active, and the window server stops routing
    //! mouse clicks to it — while keyboard input still appears to work,
    //! so the symptom reads as "the mouse is broken".
    //!
    //! **Why a source scan and not a runtime test.** The failure only
    //! manifests with a real run loop and a real window server, and it
    //! manifests as *absence* — no click arrives. A headless test cannot
    //! observe it, and the display-gated `cocoa_smoke` test has no run
    //! loop either (it is `harness = false` precisely so it owns the
    //! main thread, not so it pumps events). This shipped once and was
    //! found by a user, not by the suite; a scan is the cheapest thing
    //! that would have caught it. Same tool `ui_gtk` uses for its
    //! single-view invariant, and for the same reason.

    /// The crate source with its own test module removed.
    ///
    /// `include_str!` embeds this whole file, tests included — so a
    /// pattern quoted inside an assertion message would count as a real
    /// call site and the scan would flag itself. Cutting at the first
    /// `#[cfg(test)]` is the same trick `ui_gtk`'s source scanner uses.
    fn production_src() -> &'static str {
        let src = include_str!("lib.rs");
        match src.find("#[cfg(test)]") {
            Some(i) => &src[..i],
            None => src,
        }
    }

    /// The body of `fn name`, by brace matching from its signature.
    fn fn_body(src: &str, name: &str) -> String {
        let sig = format!("fn {name}(");
        let start = src.find(&sig).unwrap_or_else(|| panic!("no fn {name}"));
        let open = src[start..].find('{').expect("no body") + start;
        let mut depth = 0usize;
        for (i, c) in src[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return src[open..=open + i].to_string();
                    }
                }
                _ => {}
            }
        }
        panic!("unterminated body for {name}");
    }

    #[test]
    fn activation_lives_in_the_delegate_not_in_run() {
        let src = production_src();
        // Sanity: a broken read must not let this pass vacuously.
        assert!(src.len() > 5_000, "source scan read too little to be real");

        let run_body = fn_body(src, "run");
        for forbidden in ["makeKeyAndOrderFront", "makeFirstResponder", ".activate("] {
            assert!(
                !run_body.contains(forbidden),
                "`{forbidden}` is back inside `run()`. Activation there is \
                 silently ignored for a non-bundled process, which kills \
                 mouse input while leaving the keyboard working. Move it \
                 to `activate_main_window`, called from the delegate's \
                 `applicationDidFinishLaunching:`."
            );
        }

        let activate_body = fn_body(src, "activate_main_window");
        for required in ["makeKeyAndOrderFront", "focus_editor()", ".activate("] {
            assert!(
                activate_body.contains(required),
                "`activate_main_window` no longer calls `{required}` — the \
                 window would never become key."
            );
        }
        let focus_body = fn_body(src, "focus_editor");
        assert!(
            focus_body.contains("SCI_GRABFOCUS") && !focus_body.contains("makeFirstResponder"),
            "`focus_editor` must focus the editor with `SCI_GRABFOCUS` — \
             `makeFirstResponder:` on `sci_view` focuses the outer \
             `ScintillaView`, which does not take keys"
        );
    }

    /// No code hands `makeFirstResponder:` the outer Scintilla view.
    ///
    /// The view a host holds is `ScintillaView`, a container; the keys go
    /// to the content view inside it. `makeFirstResponder:` does not ask
    /// `acceptsFirstResponder`, so passing it the container focuses a
    /// view that ignores every keystroke. AppKit repairs that when the
    /// window *becomes* key, which is how it hid for so long, and does
    /// not repair it on an already-key window. `SCI_GRABFOCUS` is the
    /// way to focus an editor.
    ///
    /// **An allowlist of targets, not a ban on a name.** A ban on
    /// `sci_view` passes `let v = st.sci_view.clone(); …(Some(&v))` —
    /// the regression this test exists for was spelled exactly that way.
    /// So every call's argument must be one listed here, and a new call
    /// site has to be added deliberately, after checking it is not a
    /// Scintilla view.
    #[test]
    fn nothing_focuses_the_outer_scintilla_view() {
        const ALLOWED: [&str; 4] = [
            // The Find/Replace panel's own fields (`search.rs`).
            "Some(&dialog.fif_directory)",
            "Some(&dialog.find_field)",
            // A plugin panel's first view that accepts first responder
            // (`dock::apply_requested_panel_focus`), never the outer
            // `ScintillaView`, which does not accept.
            "Some(responder)",
            // The first responder a load pass found, given back by
            // `dock::return_focus` once checked to be still in its
            // window: what AppKit already had there, not a view this
            // code chose.
            "Some(&**responder)",
        ];
        let code = all_production_code();
        let mut calls = 0;
        let mut rest = code.as_str();
        while let Some(at) = rest.find("makeFirstResponder(") {
            let after = &rest[at + "makeFirstResponder(".len()..];
            let mut depth = 1;
            let end = after
                .char_indices()
                .find(|&(_, c)| {
                    match c {
                        '(' => depth += 1,
                        ')' => depth -= 1,
                        _ => {}
                    }
                    depth == 0
                })
                .map_or(after.len(), |(i, _)| i);
            let args = after[..end].trim();
            assert!(
                ALLOWED.contains(&args),
                "`makeFirstResponder({args})` is not a known focus target. \
                 If it is a Scintilla view, send `SCI_GRABFOCUS` to its \
                 handle instead: the view is a container that does not \
                 take keys. Otherwise add it to `ALLOWED`."
            );
            calls += 1;
            rest = &after[end..];
        }
        assert_eq!(
            calls,
            ALLOWED.len(),
            "the scan should find each allowed call once; a count that \
             does not match means it is not reading the calls it guards"
        );
    }

    /// Cold start must close on a real paint, and nowhere else.
    ///
    /// This one is a regression guard for a bug that shipped and stood
    /// for five milestones: `mark_first_draw` used to be called from
    /// `run()`, before `-[NSApplication run]` — so before the window was
    /// ordered front (which moved into the delegate in m3b), before the
    /// app was activated, and before anything painted. Every macOS
    /// cold-start figure §8 recorded up to m4b was therefore measuring a
    /// different endpoint than `ui_gtk` and `ui_win32`, both of which
    /// close on `SCN_PAINTED`, and under-reporting by 60–95 ms.
    ///
    /// A runtime test cannot catch this: the wrong mark produces a
    /// perfectly plausible number, just of the wrong quantity. Nothing
    /// fails, nothing looks odd — which is precisely why it survived so
    /// long. Same tool, and same reasoning, as the activation guard
    /// above.
    #[test]
    fn cold_start_is_marked_at_the_paint_and_not_in_run() {
        let src = production_src();
        assert!(src.len() > 5_000, "source scan read too little to be real");

        assert!(
            !fn_body(src, "run").contains("mark_first_draw"),
            "`mark_first_draw` is back inside `run()`, which returns \
             before `-[NSApplication run]` — so it would fire before the \
             window is shown and before anything paints, measuring a \
             different span than `ui_gtk` and `ui_win32`. It belongs in \
             the `SCN_PAINTED` arm of `on_sci_notify_inner`."
        );

        // And in the paint arm it must precede the arm's `with_state`:
        // that borrow is declined re-entrantly, and a mark behind it
        // would be skipped on exactly the paints that re-enter.
        let arm = fn_body(src, "on_sci_notify_inner");
        let paint = arm
            .find("SCN_PAINTED =>")
            .expect("no SCN_PAINTED arm in on_sci_notify_inner");
        let tail = &arm[paint..];
        let mark = tail
            .find("mark_first_draw()")
            .expect("the SCN_PAINTED arm no longer marks cold start");
        let borrow = tail.find("with_state(").unwrap_or(usize::MAX);
        assert!(
            mark < borrow,
            "`mark_first_draw` must run before the paint arm's \
             `with_state`, which is declined on a re-entrant call and \
             would silently drop the timestamp."
        );
    }

    /// Every paint of the editor fits the line-number margin to the
    /// numbers on screen. Nothing else does on a scroll, a zoom or a
    /// resize, so without the call the margin keeps the width it had when
    /// the font was last applied, and clips larger numbers.
    #[test]
    fn every_paint_fits_the_line_number_margin() {
        let notify: String = code_only(&fn_body(production_src(), "on_sci_notify_inner"))
            .split_whitespace()
            .collect();
        let paint = block_after(&notify, "codepp_scintilla_sys::SCN_PAINTED=>{");
        assert!(
            paint.contains("editor.fit_line_number_width(platform::LINE_NUMBER_MARGIN);"),
            "the `SCN_PAINTED` arm no longer fits the line-number margin"
        );
    }

    /// The main window must be pinned to sRGB, before it is shown.
    ///
    /// The pin is what keeps the window's compositing surfaces at 4
    /// bytes per pixel instead of the half-float 8 `CoreAnimation`
    /// otherwise picks on a wide-gamut display — worth ~27 MB, a third
    /// of this backend's footprint (§8). Dropping the call costs that
    /// silently: nothing fails, nothing renders differently, and the
    /// only symptom is a number in a document nobody re-measures every
    /// commit. That is precisely the shape of bug the cold-start mark
    /// turned out to be, so it gets the same guard.
    ///
    /// Placement matters as much as presence — it has to precede
    /// `build_content`, which is what installs the content view, since
    /// the point is to be set before any backing store is allocated.
    #[test]
    fn the_window_is_pinned_to_srgb_before_it_is_shown() {
        let src = production_src();
        let body = fn_body(src, "run");
        let pin = body.find("setColorSpace(").expect(
            "the main window is no longer pinned to sRGB — its \
             compositing surfaces double in size (see the call site)",
        );
        let content = body
            .find("build_content(")
            .expect("`run` no longer builds the content view");
        assert!(
            pin < content,
            "`setColorSpace` must run before `build_content`, which \
             installs the content view — the pin has to be in place \
             before any backing store is allocated."
        );
    }

    /// Every open must go through `open_path`, which handles
    /// `OpenFileOutcome::SwitchedToExisting`.
    ///
    /// A fresh open queues an async load and the view is rebound when it
    /// lands. Re-opening an *already open* path only flips `active_tab`
    /// — no load, no wake, no rebind — so a caller that ignores the
    /// return value leaves the strip showing the new tab while the view
    /// keeps rendering the previous document. `OpenFileOutcome`'s own
    /// documentation states this requirement; ignoring it shipped as
    /// "the mouse stops working after opening a file", because clicks
    /// were landing in a stale (often empty) buffer.
    ///
    /// Guarded by a source scan for the same reason as the activation
    /// invariant above: it needs a real window and a real document swap
    /// to observe, and it fails by *absence* of a rebind.
    #[test]
    fn opens_go_through_the_rebinding_helper() {
        let src = production_src();
        assert!(src.len() > 5_000, "source scan read too little to be real");
        // Both entry points, so a future caller reaching for the plain
        // `open_file` is caught as readily as one reaching for the
        // scratch-replacing form.
        let calls = src.matches(".open_file(").count()
            + src.matches(".open_file_replacing_scratch(").count();
        assert_eq!(
            calls, 1,
            "a `Shell` open call should appear exactly once, inside \
             `open_path` — every other caller must go through it so \
             `SwitchedToExisting` still rebinds the view. Found {calls}."
        );
        let open_path_body = fn_body(src, "open_path");
        assert!(
            open_path_body.contains("SwitchedToExisting"),
            "`open_path` no longer handles `SwitchedToExisting`; \
             re-opening an already-open file would leave the editor on \
             the previous document."
        );
        assert!(
            open_path_body.contains("rebind_active_view"),
            "`open_path` no longer rebinds the view."
        );
        // And it must actually *measure* the editor rather than passing
        // a literal. Hard-coding `false` here would silently restore the
        // old behaviour — the startup `new 1` left stranded beside the
        // file the user opened — with nothing failing to say so.
        assert!(
            open_path_body.contains("editor_is_pristine("),
            "`open_path` no longer measures the editor, so the untouched \
             `new 1` will not be replaced by an opened file."
        );
    }

    /// `SCI_SETSCROLLWIDTH` must never be sent without
    /// `SCI_SETSCROLLWIDTHTRACKING` beside it.
    ///
    /// On Cocoa `scrollWidth` directly sizes the `NSScrollView`'s
    /// document view. Resetting it to 1 with nothing to recompute it
    /// collapses `SCIContentView` to one point wide, hit-testing falls
    /// through to the enclosing `NSClipView`, and Scintilla stops
    /// receiving `mouseDown:` entirely — the editor appears to ignore
    /// the mouse while the keyboard still works, because keyboard input
    /// goes to the first responder rather than through hit-testing.
    /// That shipped once, reported as "the mouse stops working after
    /// switching tabs".
    ///
    /// There are exactly two legitimate senders, and both are named
    /// here: `seed_horizontal_scroll` (which pairs the reset with
    /// tracking) and `clamp_scroll_width_to_viewport` (which raises the
    /// floor so the whole visible area stays clickable, and lowers it
    /// again once the viewport shrinks). A third call site is almost
    /// certainly one of the two bugs above coming back. The views made
    /// for plugins reach the floor through the same function — see
    /// `every_view_the_floor_runs_on_keeps_its_own_memory`.
    #[test]
    fn scroll_width_is_only_set_together_with_tracking() {
        let src = production_src();
        assert!(src.len() > 5_000, "source scan read too little to be real");
        let sets = src.matches("SCI_SETSCROLLWIDTH,").count();
        assert_eq!(
            sets, 2,
            "`SCI_SETSCROLLWIDTH` should be sent from exactly two places \
             — `seed_horizontal_scroll`, which also enables tracking, and \
             `clamp_scroll_width_to_viewport`, which installs the floor \
             `floor_step` decides on: the viewport, raised to or lowered \
             to. Found {sets}. An unpaired reset collapses the document \
             view to one point wide and kills mouse input entirely; a \
             missing floor makes only the text clickable."
        );
        // The count is a proxy; this is the property that actually
        // matters. Only the seed may reset the width to 1, because that
        // is the value that collapses the document view — and it is the
        // one place that re-enables tracking alongside.
        let seed_body = fn_body(src, "seed_horizontal_scroll");
        let resets = src.matches("SCI_SETSCROLLWIDTH, 1,").count();
        assert_eq!(
            resets,
            seed_body.matches("SCI_SETSCROLLWIDTH, 1,").count(),
            "something outside `seed_horizontal_scroll` resets the scroll \
             width to 1; only the seed may, because only it re-enables \
             tracking in the same breath"
        );
        // The *callers* matter as much as the senders, and this is the
        // one that bites. Seeding at the document swap — inside
        // `UiPlatform::activate_tab` in `platform.rs` — reads like the
        // tighter place for it and resets the horizontal scroll position
        // of a buffer the user never left, because `Shell::save_all`
        // binds every titled tab in turn as bookkeeping. Measured before
        // this guard existed: a buffer scrolled to x=1500 came back to 0
        // after File → Save All. Both helpers must therefore be reached
        // only from `seed_horizontal_scroll_if_document_changed`, which
        // runs once the binding has settled.
        let platform_src = include_str!("platform.rs");
        for helper in ["seed_horizontal_scroll(", "clamp_scroll_width_to_viewport("] {
            assert!(
                !platform_src.contains(helper),
                "`platform.rs` calls `{helper}` — almost certainly from \
                 `activate_tab`, which fires on `save_all`'s bookkeeping \
                 swaps too and would reset the scroll position of the \
                 buffer the user is looking at. Seed from \
                 `seed_horizontal_scroll_if_document_changed` instead."
            );
        }
        let settled = fn_body(src, "seed_horizontal_scroll_if_document_changed");
        assert!(
            settled.contains("seed_horizontal_scroll(")
                && settled.contains("clamp_scroll_width_to_viewport(")
                && settled.contains("SCI_GETDOCPOINTER"),
            "the settled-binding seed no longer keys on the bound \
             document, so it either seeds on every chrome refresh or not \
             at all"
        );

        let clamp = fn_body(src, "clamp_scroll_width_to_viewport");
        assert!(
            clamp.contains("SCI_SETSCROLLWIDTH,") && clamp.contains("SCI_GETSCROLLWIDTH"),
            "`clamp_scroll_width_to_viewport` no longer raises the floor \
             — clicks to the right of a line's text would stop reaching \
             the editor."
        );
        let body = fn_body(src, "seed_horizontal_scroll");
        assert!(
            body.contains("SCI_SETSCROLLWIDTH,"),
            "`seed_horizontal_scroll` no longer seeds the width"
        );
        assert!(
            body.contains("SCI_SETSCROLLWIDTHTRACKING"),
            "`seed_horizontal_scroll` no longer enables width tracking — \
             the reset alone pins the document view to one point wide."
        );
    }

    /// The shared editor-styling helpers must all be applied.
    ///
    /// `apply_predefined_styles` is this backend's copy of a list every
    /// backend runs, and omissions there are invisible in logic tests:
    /// the feature still works, it just renders with Scintilla's
    /// defaults instead of Code++'s palette. Missing
    /// `configure_change_history_margin` shipped exactly that way — the
    /// change-history strip drew as an outlined bar with a lighter fill
    /// on macOS while Win32 and GTK drew a solid orange one, and only a
    /// user comparing the two platforms could tell.
    #[test]
    fn apply_predefined_styles_runs_the_shared_helpers() {
        let src = include_str!("platform.rs");
        assert!(src.len() > 5_000, "source scan read too little to be real");
        let body = fn_body(src, "apply_predefined_styles");
        // `enable_line_number_margin` is deliberately absent from this
        // list: the shared `apply_line_number_margin` configures the
        // built-in `SC_MARGIN_NUMBER` itself (asserted by
        // `codepp-editor`'s own tests), so a per-backend re-assert here
        // would be the redundancy its removal cleaned up.
        for required in [
            "apply_line_number_margin",
            "configure_change_history_margin",
            "folding::configure",
            "apply_brace_styles",
            "apply_indent_guide_style",
        ] {
            assert!(
                body.contains(required),
                "`apply_predefined_styles` no longer calls `{required}`. \
                 The other backends do; dropping it does not break the \
                 feature, it just renders it differently on macOS."
            );
        }
    }

    /// Every tab switch must record the outgoing buffer's dirty state
    /// **before** it moves `active_tab`.
    ///
    /// Reversed, the read still succeeds — it just attributes the
    /// outgoing document's modify bit to the incoming tab, so the wrong
    /// tab wears the unsaved-changes marker. Nothing crashes and nothing
    /// logs, which is why this is a scan: the failure is a wrong pixel
    /// in a strip that is rebuilt constantly, and no assertion in a
    /// headless test can see it.
    #[test]
    fn dirty_is_captured_before_the_active_tab_moves() {
        let src = production_src();
        let body = code_only(&fn_body(src, "switch_to"));
        let capture = body
            .find("capture_active_dirty()")
            .expect("switch_to never captures the outgoing dirty state");
        let switch = body
            .find("switch_to_tab_in(pane, idx)")
            .expect("switch_to no longer switches through the shell's rule");
        assert!(
            capture < switch,
            "switch_to moves active_tab before capturing the outgoing dirty state, \
             so the incoming tab inherits the outgoing buffer's marker"
        );
        assert!(body.contains("None => st.shell.switch_to_tab(idx),"));
        for (name, switch) in [
            ("select_tab_by_id", "switch_to(None, idx)"),
            ("select_tab_in", "switch_to(Some(pane), idx)"),
            ("close_tab_in", "switch_to(Some(pane), idx)"),
        ] {
            let body = code_only(&fn_body(src, name));
            assert!(
                body.contains(switch),
                "{name} no longer switches through `switch_to`"
            );
            assert!(
                !body.contains("active_tab = Some"),
                "{name} moves active_tab itself, outside `switch_to`'s capture \
                 and without announcing the switch"
            );
        }
    }

    /// What a user's gesture queues for the plugins is delivered before
    /// the gesture returns, as Win32 delivers it from inside the command:
    /// each gesture does its work, then drains as a statement of its own,
    /// outside any freeze, which would make the drain a no-op. Both orders
    /// compile and both read naturally, and a drain ahead of the work, or
    /// inside the borrow that does it, delivers nothing. Left to the next
    /// drain, a File → New was heard ten seconds later on GTK, naming a
    /// buffer no longer in front; this backend has the same shape and has
    /// not been run on AppKit.
    #[test]
    fn user_gestures_deliver_what_they_queue() {
        let lib = production_src();
        // A save command's drain is counted with the save's own
        // deliveries: a plugin can send the action from its
        // `NPPN_FILESAVED` handler, and an uncounted drain there nests
        // saves until the stack runs out.
        let counted = "codepp_shell::deliver_after_save(drain_shell);";
        let plain = "drain_shell();";
        for (name, work, drain) in [
            ("action_new_file", "new_untitled(", plain),
            ("action_save_file", "save_active_file();", counted),
            ("action_save_file_as", "save_active_file_as();", counted),
            ("action_save_all", "save_all_announced();", counted),
            ("action_open_file", "open_path(path);", plain),
            ("open_all_recent", "open_path(path);", plain),
            ("toggle_pin_by_id", "set_pinned(", plain),
        ] {
            let body = code_only(&fn_body(lib, name));
            let worked = body
                .find(work)
                .unwrap_or_else(|| panic!("`{name}` no longer calls `{work}`"));
            let drained = statement_at(
                &body,
                drain,
                &format!("`{name}` no longer delivers what it queued before returning"),
            );
            assert!(
                drain == plain || !body.contains(plain),
                "`{name}` drains outside the count of its save's deliveries"
            );
            assert!(worked < drained, "`{name}` drains before it works");
            assert!(
                !body.contains("DrainFreeze"),
                "`{name}` holds a freeze across its own drain, which makes the drain a no-op"
            );
        }
        // A Cancel drains too: the panel's freeze swallowed any wake that
        // arrived while it was up, and the drain is what replays it.
        for name in ["action_open_file", "action_save_file_as"] {
            assert!(
                !code_only(&fn_body(lib, name)).contains("return"),
                "`{name}` returns early, past the drain that replays what its panel held off"
            );
        }
        // Save All delivers what did save before it reports what did not:
        // the alert is a modal, and plugins should not wait on it.
        let all = code_only(&fn_body(lib, "action_save_all"));
        let drained = statement_at(&all, counted, "Save All no longer delivers");
        let reported = all
            .find("error_alert(")
            .expect("Save All no longer reports its failures");
        assert!(
            drained < reported,
            "Save All must deliver before it reports"
        );
        for name in ["open_recent_at", "restore_recent_closed"] {
            let body = code_only(&fn_body(lib, name));
            let opened = block_after(&body, "if let Some(path) = path {");
            let worked = statement_at(
                &opened,
                "open_path(path);",
                &format!("`{name}` no longer opens through `open_path`"),
            );
            let drained = statement_at(
                &opened,
                "drain_shell();",
                &format!("`{name}` no longer delivers what its open queued before returning"),
            );
            assert!(worked < drained, "`{name}` drains before it opens");
        }
    }

    /// The same rule for the gestures that live outside `lib.rs`: the
    /// Window menu, the Find-in-Files jump, and the workspace tree's
    /// double-click and context menu.
    #[test]
    fn gestures_elsewhere_deliver_what_they_queue() {
        let all = all_production_code();
        let select = fn_body(&all, "select_tab_menu");
        let picked = select
            .find("crate::select_tab_by_id(")
            .expect("the Window menu no longer selects through `select_tab_by_id`");
        let drained = select
            .find("crate::drain_shell();")
            .expect("the Window menu no longer delivers the switch it made");
        assert!(
            picked < drained,
            "the Window menu drains before it switches"
        );
        let jump = block_after(
            &fn_body(&all, "row_activated"),
            "Some(OpenFileOutcome::SwitchedToExisting(_)) => {",
        );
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
            "a Find-in-Files jump delivers before the view is rebound, so a plugin reading \
             the view is told about one buffer and finds another"
        );
        let row = fn_body(&all, "activate_selected_row");
        let opened = row
            .rfind("crate::open_path(path);")
            .expect("a workspace double-click no longer opens through `open_path`");
        let drained = row
            .rfind("crate::drain_shell();")
            .expect("a workspace double-click no longer delivers what its open queued");
        assert!(opened < drained, "the double-click drains before it opens");
        let menu = fn_body(&all, "right_mouse_down");
        let popped = menu
            .find("NSMenu::popUpContextMenu_withEvent_forView(")
            .expect("the workspace context menu is no longer popped up");
        let thawed = menu
            .find("drop(freeze);")
            .expect("the workspace context menu no longer releases its freeze before flushing");
        let flushed = menu
            .find("crate::drain_shell();")
            .expect("the workspace context menu no longer flushes once its freeze is down");
        assert!(
            popped < thawed && thawed < flushed,
            "the context menu must pop up, release its freeze, then flush — a flush \
             under the freeze is a no-op"
        );
    }

    /// A close prompt's Save goes through the core, which delivers
    /// nothing. `confirm_discard_active` releases its freeze before
    /// saving, so a drain from inside the save would apply worker results
    /// and run plugin code between the prompt and the close it gates —
    /// either can move the focus, and the close would then announce a tab
    /// the user was never asked about.
    #[test]
    fn the_close_prompt_saves_through_the_core() {
        let src = production_src();
        let prompt = code_only(&fn_body(src, "confirm_discard_active"));
        assert!(
            prompt.contains("save_active_file();"),
            "the close prompt no longer saves through `save_active_file`"
        );
        assert!(
            !prompt.contains("action_save_file"),
            "the close prompt saves through a menu action, which drains mid-close"
        );
        let core = code_only(&fn_body(src, "save_active_file"));
        assert!(
            core.contains("save_active_file_as();"),
            "the save core no longer routes an untitled buffer through the Save As core"
        );
        for body in [core, code_only(&fn_body(src, "save_active_file_as"))] {
            assert!(
                !body.contains("drain_shell") && !body.contains("action_save_file"),
                "a save core drains, or goes through a menu action that does"
            );
        }
    }

    /// Closing a tab that is not in front switches to it through the
    /// shared rule, delivers that switch before the close begins, and
    /// closes only if the tab is still in front afterwards: the delivery
    /// runs plugin code and applies worker results, either of which can
    /// move the focus, and closing whatever is in front then would close
    /// a tab the user did not click. A second look that cannot read the
    /// state counts as "moved". The tab's ✕ and its middle click both
    /// close this way.
    #[test]
    fn a_close_by_id_delivers_its_switch_and_looks_again() {
        let body = code_only(&fn_body(production_src(), "close_tab_in"));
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
        a_second_look_fails_closed();
        assert!(
            occurs_at_depth_one(&body, "action_close_tab()"),
            "the close no longer closes through `action_close_tab`"
        );
        let all = all_production_code();
        assert!(
            fn_body(&all, "close_tab").contains("crate::close_tab_in(pane, id);"),
            "the tab's ✕ no longer closes through `close_tab_in`"
        );
        assert!(
            fn_body(&all, "other_mouse_down").contains("crate::close_tab_in("),
            "the tab's middle click no longer closes through `close_tab_in`"
        );
    }

    /// A file dropped on an editor is opened, and only after Scintilla is
    /// done with the drop, whose document an open can take off the view.
    #[test]
    fn a_file_dropped_on_an_editor_is_opened_after_the_drop() {
        let squash = |text: &str| text.split_whitespace().collect::<String>();
        let notify = squash(&code_only(&fn_body(
            production_src(),
            "on_sci_notify_inner",
        )));
        assert!(notify.contains("SCN_URIDROPPED=>dropview::dropped_on_editor(),"));
        let view = include_str!("dropview.rs");
        let noted = squash(&code_only(&fn_body(view, "dropped_on_editor")));
        assert!(noted.contains("==count{return;}"));
        assert!(noted.contains("letfiles=file_paths(&drag);"));
        assert!(noted.contains("if!waiting{crate::command::later(0.0,open_dropped_on_editor);}"));
        assert!(!noted.contains("open_dropped_path") && !noted.contains("open_path"));
        // Not while quitting, and not where the open could be lost or take
        // a document off the view.
        let open = squash(&code_only(&fn_body(view, "open_dropped_on_editor")));
        let at = |what: &str| open.find(what).unwrap_or_else(|| panic!("no {what}"));
        let quit = at("ifcrate::quitting(){DROPPED_ON_EDITOR.with(|dropped|dropped.borrow_mut().clear());return;}");
        let waits = at(
            "ifcodepp_plugin_host::sci_relay::document_is_notifying()||!crate::state::state_is_free(){\
             crate::command::later(RETRY_SECS,open_dropped_on_editor);return;}",
        );
        assert!(quit < waits && waits < at("crate::open_dropped_path(path);"));
        let map = squash(&code_only(&fn_body(
            production_src(),
            "create_map_miniature",
        )));
        assert!(map.contains(".unregisterDraggedTypes();"));
    }

    /// A drop delivers once the run loop is back in its default mode, not
    /// from inside `performDragOperation:`, where a modal the drain could
    /// present, or plugin code, would run with the drag session still
    /// open. Default mode rather than the main dispatch queue, whose
    /// blocks run inside event tracking too.
    #[test]
    fn a_drop_delivers_in_the_default_run_loop_mode() {
        let src = production_src();
        let drop = code_only(&fn_body(src, "open_dropped_path"));
        assert!(
            drop.contains("drain_in_default_mode();"),
            "a drop no longer schedules its delivery"
        );
        assert!(
            !drop.contains("drain_shell"),
            "a drop drains inline, inside the drag session"
        );
        let queue = code_only(&fn_body(src, "drain_in_default_mode"));
        assert!(
            queue.contains("NSDefaultRunLoopMode") && queue.contains("performInModes_block("),
            "the drop's drain no longer waits for the default run-loop mode"
        );
        assert!(
            !queue.contains("exec_async") && !queue.contains("DispatchQueue"),
            "the drop's drain goes through the main dispatch queue, which runs in event tracking"
        );
        // One block at a time: a drop made while one is queued is already
        // covered by it.
        let check = "if DEFAULT_MODE_DRAIN_QUEUED.with(|queued| queued.replace(true)) {";
        let coalesced = statement_at(
            &queue,
            check,
            "the drain no longer coalesces a request made while one is queued",
        );
        assert!(
            occurs_at_depth_one(&block_after(&queue, check), "return;"),
            "a request made while a drain is queued must not queue another"
        );
        let queued = statement_at(
            &queue,
            "let block =",
            "the drain no longer builds its block",
        );
        assert!(coalesced < queued, "the coalescing check must come first");
        let cleared = queue
            .find("queued.set(false)")
            .expect("the drain no longer clears its flag");
        let drained = queue
            .find("drain_shell();")
            .expect("the drain no longer drains");
        assert!(
            cleared < drained,
            "the flag must come down before the drain, so a panic cannot leave it up"
        );
    }

    /// Save As reads the active tab once its panel returns, so nothing may
    /// move it while the panel is up: a worker's drain is held off by the
    /// freeze, and a plugin's own code run from the panel's modal loop is
    /// caught by looking the tab up again before writing. Without both,
    /// one buffer's text lands at the path the user chose for another. A
    /// second look that cannot read the state counts as "moved".
    #[test]
    fn save_as_holds_the_freeze_and_looks_again_before_writing() {
        let body = code_only(&fn_body(production_src(), "save_active_file_as"));
        let freeze = body
            .find("let _freeze = DrainFreeze::new();")
            .expect("Save As no longer holds a freeze for as long as it runs");
        let noted = body
            .find("let Some((for_tab, name)) =")
            .expect("Save As no longer notes the tab its panel is for, and its name");
        let panel = body
            .find("runModal()")
            .expect("Save As no longer runs its panel");
        let recheck = "if !active_tab_is(for_tab) {";
        let checked = body
            .find(recheck)
            .expect("Save As no longer looks the tab up again after its panel");
        let write = body
            .find("save_announced(&codepp_shell::SaveRequest::ActiveAs(path))")
            .expect("Save As no longer writes through the announced save");
        assert!(
            freeze < panel && noted < panel && panel < checked && checked < write,
            "freeze and note the tab, run the panel, look again, then write"
        );
        assert!(
            occurs_at_depth_one(&block_after(&body, recheck), "return;"),
            "Save As writes even though another tab came to the front"
        );
        a_second_look_fails_closed();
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
        let body = squash(&code_only(&fn_body(production_src(), "save_announced")));
        let begin = body
            .find(
                "letannounced=matchwith_state(|st|st.shell.begin_save(request))?{\
                 Ok(announced)=>announced,Err(err)=>returnSome(Err(err)),};",
            )
            .expect("the save no longer begins under a borrow of its own");
        let deliver = body
            .find("plugin::deliver_save(&announced);")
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
        let plugin = include_str!("plugin.rs");
        let plugin = plugin.split("#[cfg(test)]").next().unwrap_or(plugin);
        assert_eq!(
            squash(&code_only(&fn_body(plugin, "deliver_save"))),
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
    /// Bodies are pinned whole: a check for one call is met by that call
    /// beside a direct `save_all`, and `deliver_queued` must do nothing
    /// but deliver, behind the freeze and the quit.
    #[test]
    fn save_all_announces_buffer_by_buffer() {
        let squash = |s: &str| s.split_whitespace().collect::<String>();
        let lib = production_src();
        assert_eq!(
            squash(&code_only(&fn_body(lib, "save_all_announced"))),
            "{letSome(_under_way)=codepp_shell::SaveAllUnderWay::enter()else{returnVec::new();};\
             lettargets=with_state(|st|st.shell.save_all_targets()).unwrap_or_default();\
             letmutfailures=Vec::new();\
             foridintargets{\
             matchsave_announced(&codepp_shell::SaveRequest::Tab(id)){\
             None=>break,Some(Ok(()))=>{}\
             Some(Err(e))ifcodepp_shell::Shell::save_all_passes_over(&e)=>{}\
             Some(Err(e))=>failures.push((id,e)),}\
             codepp_shell::deliver_after_save(deliver_queued);}failures}",
            "`save_all_announced` no longer saves buffer by buffer, delivering after each"
        );
        assert_eq!(
            squash(&code_only(&fn_body(lib, "deliver_queued"))),
            "{ifDrainFreeze::active(){return;}ifQUITTING.with(Cell::get){return;}\
             plugin::deliver_notifications();}",
            "`deliver_queued` does more than deliver, or delivers under a freeze or after \
             the quit has begun"
        );
    }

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

    /// What a run loop inside a notification of Scintilla's document could
    /// hand the application, and the document it would take off the view:
    /// the user's input to the host's windows, a menu item, a drop, what
    /// the workers bring, the autosave and the quit. Each is held back
    /// there. (Commands wait: the guard above.)
    #[test]
    fn nothing_can_switch_the_document_inside_its_notification() {
        let squash = |s: &str| -> String { code_only(s).split_whitespace().collect::<String>() };
        let lib = production_src();
        let gate = squash(&fn_body(lib, "install_input_gate"));
        assert!(
            gate.contains("letheld=document_is_notifying()&&at_callback_boundary("),
            "{gate}"
        );
        assert!(
            gate.contains("ifheld{std::ptr::null_mut()}else{"),
            "what is held is handed on: {gate}"
        );
        assert!(
            squash(&fn_body(lib, "install_event_monitors")).contains("install_input_gate(window),")
        );
        let drain = squash(&fn_body(lib, "drain_shell"));
        assert!(
            drain.starts_with(
                "{ifDrainFreeze::active(){return;}\
                 ifdocument_is_notifying(){drain_later();return;}"
            ),
            "{drain}"
        );
        assert!(squash(&fn_body(lib, "save_session_now"))
            .starts_with("{ifQUITTING.with(Cell::get)||document_is_notifying(){return;}"));
        assert!(
            squash(&fn_body(include_str!("menu.rs"), "validate")).starts_with(
                "{ifcodepp_plugin_host::sci_relay::document_is_notifying(){returnfalse;}"
            )
        );
        assert!(squash(&fn_body(
            include_str!("dropview.rs"),
            "perform_drag_operation"
        ))
        .contains("ifpaths.is_empty()||codepp_plugin_host::sci_relay::document_is_notifying(){"));
        let command = include_str!("command.rs");
        assert!(
            squash(&fn_body(include_str!("delegate.rs"), "should_terminate")).starts_with(
                "{ifcodepp_plugin_host::sci_relay::document_is_notifying(){\
                 crate::command::exit_later();\
                 returnNSApplicationTerminateReply::TerminateCancel;}"
            )
        );
        assert!(squash(&fn_body(command, "carry_out")).contains("later(0.0,exit);"));
        let again = squash(&fn_body(command, "exit_later"));
        assert!(
            again.contains(
                "ifASKING.with(|a|a.replace(true)){return;}\
                 later(RETRY,||{ASKING.with(|a|a.set(false));exit();});"
            ),
            "each quit that was put off asks again by itself: {again}"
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
        let plugin = include_str!("plugin.rs");
        let plugin = plugin.split("#[cfg(test)]").next().unwrap_or(plugin);
        assert!(
            squash(&code_only(&fn_body(plugin, "dispatch_nppm"))).starts_with(
                "{ifletSome(message)=unsafe{codepp_plugin_host::plugin_save(msg,wparam,lparam)}{\
                  returncrate::answer_plugin_save(message.save());}\
                  ifletSome(message)=codepp_plugin_host::plugin_command(msg,wparam,lparam){\
                  returncrate::command::answer(message.id());}\
                  ifletSome(message)=unsafe{codepp_plugin_host::plugin_relay(msg,wparam,lparam)}{\
                  lettarget=message.target_module().and_then(|module|{\
                  with_state(|st|st.shell.plugin_message_target_by_module(module)).flatten()});\
                  returnunsafe{message.deliver(target)};}letrouted=with_state(|st|{"
            ),
            "`dispatch_nppm` no longer asks for a plugin's save, then its menu command, then its \
             inter-plugin message, before it takes the state"
        );
        // And the opens it asked for are finished before it is answered,
        // with no borrow held, where a drain would do anything.
        assert_eq!(
            squash(&code_only(&fn_body(plugin, "answer_nppm"))),
            "{letbefore=with_state(|st|st.shell.last_load());\
             letanswer=dispatch_nppm(msg,wparam,lparam);\
             ifcrate::drains_are_held(){returnanswer;}\
             iflet(Some(before),Some(_finishing))=\
             (before,codepp_shell::PluginLoadUnderWay::enter()){\
             ifwith_state(|st|st.shell.await_loads_since(before)).unwrap_or(false){\
             crate::drain_shell();}}answer}"
        );
        assert_eq!(
            squash(plugin)
                .matches("dispatch_nppm(msg,wparam,lparam)")
                .count(),
            1
        );
        assert_eq!(
            squash(&code_only(&fn_body(production_src(), "answer_plugin_save"))),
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
             codepp_shell::deliver_after_save(deliver_queued);\
             present_deferred_dialogs();\
             isize::from(saved)}",
            "`answer_plugin_save` no longer makes the announced save and delivers what it queued"
        );
        assert!(
            squash(&code_only(&fn_body(plugin, "deliver_notifications"))).ends_with(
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
        let src: String = all_production_code().split_whitespace().collect();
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

    /// A refused Save As says so before it returns, in the shell's
    /// sanitized words, and does nothing else for a tab no longer in
    /// front; the name it is given is `tab_display_name`'s. Bodies are
    /// pinned whole: a check for one call is met by that call beside a
    /// wrong one.
    #[test]
    fn a_refused_save_as_says_so_in_sanitized_words() {
        let squash = |s: &str| s.split_whitespace().collect::<String>();
        let src = production_src();
        let body = code_only(&fn_body(src, "save_active_file_as"));
        let noted = body.find("let Some((for_tab, name)) =").expect("no note");
        let panel = body.find("runModal()").expect("no panel");
        assert!(
            squash(&body[noted..panel]).contains("(t.id,codepp_shell::tab_display_name(t))"),
            "Save As notes a name other than `tab_display_name`'s, the sanitized one"
        );
        assert_eq!(
            squash(&block_after(&body, "if !active_tab_is(for_tab) {")),
            "{tracing::warn!(for_tab,);report_save_as_refused(for_tab,&name,&path);return;}",
            "a refused Save As must log, say so and return, and do nothing else"
        );
        assert_eq!(
            code_only(src).matches("report_save_as_refused(").count(),
            2,
            "the refusal must be reported from exactly one place"
        );
        assert_eq!(
            squash(&code_only(&fn_body(src, "report_save_as_refused"))),
            "{letSome(mtm)=MainThreadMarker::new()else{return;};\
             letstill_open=with_state(|st|st.shell.tabs.iter().any(|t|t.id==for_tab))\
             .unwrap_or(true);let_freeze=DrainFreeze::new();letalert=NSAlert::new(mtm);\
             alert.setMessageText(&NSString::from_str(codepp_shell::SAVE_AS_REFUSED_TITLE));\
             alert.setInformativeText(&NSString::from_str(\
             &codepp_shell::save_as_refused_text(name,path,still_open,)));\
             alert.setAlertStyle(NSAlertStyle::Warning);\
             alert.addButtonWithTitle(&NSString::from_str());alert.runModal();}",
            "the refusal's alert must take its words from the shell, read \"still open\" when \
             the state cannot be read, hold the freeze and run modally"
        );
    }

    /// Every second look goes through `active_tab_is`, and it answers
    /// "moved" when it cannot read the state, so a look that fails acts on
    /// nothing rather than on whichever tab is in front.
    fn a_second_look_fails_closed() {
        let helper = code_only(&fn_body(production_src(), "active_tab_is"));
        assert!(
            helper.contains(".unwrap_or(false)") && !helper.contains("unwrap_or(true)"),
            "`active_tab_is` must answer false when it cannot read the state"
        );
    }

    /// The close prompt's answer is about the tab it named. Plugin code
    /// runs in the alert's run loop and can move the front, so the answer
    /// is acted on only if that tab is still in front — after the
    /// question, and again after a save, whose panel runs a loop of its
    /// own. A moved front refuses the close: Don't Save would otherwise
    /// discard the edits of a buffer nobody asked about.
    #[test]
    fn the_close_prompt_looks_again_before_it_acts() {
        let body = code_only(&fn_body(production_src(), "confirm_discard_active"));
        let recheck = "if !active_tab_is(prompted) {";
        let asked = statement_at(
            &body,
            "let response = alert.runModal();",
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
        let read = body
            .find("let Some(sample) = with_state(")
            .expect("the close prompt no longer reads the tab it asks about");
        assert!(
            occurs_at_depth_one(&block_after(&body[read..], "}) else {"), "return false;"),
            "the close prompt goes ahead when it cannot read the state"
        );
        let save = block_after(&body, "1000 => {");
        let saved = statement_at(
            &save,
            "save_active_file();",
            "the close prompt's Save no longer saves through the core",
        );
        let looked = statement_at(
            &save,
            recheck,
            "the close prompt no longer looks again after its save",
        );
        let read = save
            .find("active_dirty()")
            .expect("the close prompt no longer re-reads the dirty state after its save");
        assert!(
            saved < looked && looked < read,
            "save, look again, then trust the dirty state"
        );
        assert!(
            occurs_at_depth_one(&block_after(&save, recheck), "return false;"),
            "the close prompt's Save trusts a dirty state read from another tab"
        );
        a_second_look_fails_closed();
    }

    /// A close that did not happen says so. `close_announced_tab` refuses
    /// when a plugin moved the front from inside the announcement, and a
    /// close reporting success then would have Close All go on, picking
    /// the same tab and prompting about it again.
    #[test]
    fn a_close_reports_whether_a_tab_closed() {
        let body = code_only(&fn_body(production_src(), "action_close_tab"));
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
        let all = code_only(&fn_body(production_src(), "action_close_all"));
        assert!(
            occurs_at_depth_one(&block_after(&all, "if !action_close_tab() {"), "break;"),
            "Close All no longer stops when a close does not happen"
        );
    }

    /// `with_doc` swaps the view to another document and back, and holds
    /// a reference of its own on the one it returns to across the swap.
    /// The swap away drops the view's reference, and a document only the
    /// view still held — one a tab has released — would be freed there
    /// and then bound again, dangling: the crash the third code review
    /// of the tab-switch change reproduced on GTK, whose `with_doc` this
    /// one mirrors.
    #[test]
    fn with_doc_holds_the_document_it_returns_to() {
        let platform = include_str!("platform.rs");
        let src = &platform[..platform.find("#[cfg(test)]").unwrap_or(platform.len())];
        let body = code_only(&fn_body(src, "with_doc<R>"));
        let at = |needle: &str| {
            body.find(needle)
                .unwrap_or_else(|| panic!("`with_doc` no longer has `{needle}`"))
        };
        let held = at("SCI_ADDREFDOCUMENT, 0, prior)");
        let away = at("SCI_SETDOCPOINTER, 0, doc)");
        let back = at("SCI_SETDOCPOINTER, 0, prior)");
        let let_go = at("SCI_RELEASEDOCUMENT, 0, prior)");
        assert!(
            held < away && away < back && back < let_go,
            "hold the document before swapping away, let go after swapping back"
        );
        let edited = at("editor.edit_unseen(|| f(self))");
        assert!(
            away < edited && edited < back,
            "an edit made behind the front keeps the start of the text as its selection"
        );
    }

    /// File → Reload reads the tab before its question, asks under a
    /// freeze when there are unsaved edits, and reloads that tab, by its
    /// id: the alert's run loop runs plugin code, which can move the
    /// front, and Reload is consent to discard the edits of the tab it was
    /// about. Keyed by path, the reload went to the first tab holding the
    /// file, and a tab closed meanwhile had its file opened again.
    #[test]
    fn file_reload_asks_and_reloads_the_tab_it_asked_about() {
        let src = production_src();
        let body = code_only(&fn_body(src, "action_reload"));
        let sampled = body
            .find("let sample =")
            .expect("File → Reload no longer reads the tab before asking");
        let asked = body
            .find("confirm_reload_discarding_edits()")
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
            sampled < asked && asked < reloaded && reloaded < drained,
            "read the tab, ask, reload that tab, then drain"
        );
        assert_eq!(
            body.matches(".active()").count(),
            1,
            "File → Reload reads the active tab again after its question"
        );
        // The answer gates the reload, and only a yes is consent to
        // discard: asked whenever there is unsaved work, reloading only on
        // Reload, and with nothing unsaved reloading unconfirmed, so an
        // edit typed while the load is under way survives it. Asking and
        // then reloading anyway, or confirming a reload nobody was asked
        // about, passes every check above.
        let squashed: String = body.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(
            squashed.contains("letunsaved=cached_dirty||active_dirty()!=Some(false);")
                && squashed.contains(
                    "letconsent=if!unsaved{Some(codepp_shell::ReloadConsent::Unconfirmed)}\
                     elseifconfirm_reload_discarding_edits(){\
                     Some(codepp_shell::ReloadConsent::Confirmed)}else{None};\
                     ifletSome(consent)=consent{\
                     with_state(|st|st.shell.request_reload_tab(tab,consent));}"
                )
                && !body.contains("confirm_reload("),
            "File → Reload no longer reloads only on the answer to its question, or confirms \
             a reload nobody was asked about"
        );
        assert_eq!(
            body.matches("request_reload").count(),
            1,
            "File → Reload requests a reload outside its answer, or by path"
        );
        assert!(
            squashed.contains("t.path.is_some().then_some((t.id,t.dirty))"),
            "File → Reload no longer reads the id of a tab with a file to reload"
        );
        let ask = code_only(&fn_body(src, "confirm_reload_discarding_edits"));
        let frozen = ask
            .find("let _freeze = DrainFreeze::new();")
            .expect("File → Reload's question no longer holds a freeze");
        let modal = ask
            .find("alert.runModal() == 1000")
            .expect("File → Reload no longer answers Reload for the first button only");
        assert!(
            frozen < modal,
            "the freeze must be up before the alert runs"
        );
    }

    /// The file-changed prompt's Yes goes through `Shell::confirm_reload`
    /// with the UI, which decides from what the buffer holds whether the
    /// Yes consents to discarding anything, and reloads the file the
    /// prompt named. A confirmed reload requested here directly compiles
    /// and reads naturally, and discards text typed while the file
    /// reloads over a buffer that held nothing unsaved. The call must sit
    /// inside the Reload branch and nowhere else in the arm: hoisted out
    /// of it, Keep Mine reloads too.
    #[test]
    fn the_reload_prompt_lets_the_shell_decide_what_its_yes_consents_to() {
        let arm = block_after(
            &code_only(&fn_body(production_src(), "present_dialog")),
            "PendingDialog::ConfirmReload(path) => {",
        );
        let reload = block_after(&arm, "if alert.runModal() == 1001 {");
        assert!(
            reload.contains("shell.confirm_reload(&mut ui, path.clone());")
                && arm.matches("confirm_reload(").count() == 1
                && !arm.contains("request_reload")
                && !arm.contains(".active()"),
            "the reload prompt no longer passes its Yes, and only its Yes, to \
             `Shell::confirm_reload` for the file it named"
        );
        // Read with its strings, which `code_only` drops. NSAlert makes
        // its first button the default, so Keep Mine must be added first.
        let raw = block_after(
            &fn_body(production_src(), "present_dialog"),
            "PendingDialog::ConfirmReload(path) => {",
        );
        let keep = raw.find(r#"addButtonWithTitle(&NSString::from_str("Keep Mine"))"#);
        let reload = raw.find(r#"addButtonWithTitle(&NSString::from_str("Reload"))"#);
        assert!(
            matches!((keep, reload), (Some(k), Some(r)) if k < r)
                && raw.matches("addButtonWithTitle(").count() == 2
                && raw.contains("alert.window().setInitialFirstResponder(Some(&keep));"),
            "the unasked reload prompt's default and focused button must be Keep Mine, not Reload"
        );
    }

    /// Save on a file still loading goes to the save, which refuses it as
    /// still loading, and not to a panel: the tab has no path yet only
    /// because its load has not landed.
    #[test]
    fn a_save_of_a_file_still_loading_does_not_open_save_as() {
        let body = code_only(&fn_body(production_src(), "save_active_file"));
        assert!(
            body.contains("t.path.is_none() && t.pending_load.is_none()"),
            "Save treats a file still loading as untitled and opens Save As"
        );
    }

    /// Both editor views have Code++'s context menu in place of Scintilla's. It
    /// is for the view that was clicked, stays empty where the host may not
    /// act, and its command runs once it is gone, for the same buffer only.
    #[test]
    fn an_editors_context_menu_is_for_the_view_it_was_opened_in() {
        let squash = |body: String| code_only(&body).replace(char::is_whitespace, "");
        assert!(squash(fn_body(production_src(), "run"))
            .contains("editor_menu::install(&sci_view,editor,Pane::Main,&actions,mtm);"));
        assert!(squash(fn_body(&plugin_src(), "ensure_second_view"))
            .contains("editor_menu::install(&second_sci_view,editor,pane,&actions,mtm);"));
        let menu = include_str!("editor_menu.rs");
        let install = squash(fn_body(menu, "install"));
        assert!(install.contains("editor.send(codepp_scintilla_sys::SCI_USEPOPUP,never,0);"));
        assert!(install.contains("menu.setDelegate(Some(ProtocolObject::from_ref(actions)));"));
        let rebuild = squash(fn_body(menu, "rebuild"));
        let order = [
            "menu.removeAllItems();",
            "if!crate::state::state_is_free()||crate::drains_are_held(){return;}",
            "crate::panes::go_to_pane(pane)",
            "if!codepp_editor::editing::options().right_click_keeps_selection{\
             editor.caret_to_right_click(at.0,at.1);}",
            ".filter(|_|st.shell.front_pane()==pane)?",
            "fill(menu,&items,&mutcommands,actions,mtm);",
        ];
        let places = order.map(|part| rebuild.find(part).unwrap_or_else(|| panic!("no {part}")));
        assert!(places.is_sorted(), "{places:?}");
        let choose = squash(fn_body(menu, "choose"));
        assert!(choose.contains("crate::command::later(0.0,run_chosen);"));
        assert!(!choose.contains("carry_out"), "run inside the menu's loop");
        assert!(squash(fn_body(menu, "run_chosen"))
            .contains("ifcrate::quitting()||!crate::is_in_front(pane,tab){"));
    }

    /// Cut and Copy, from the menu bar, the toolbar and the context menu,
    /// take the caret's line where the settings ask for it, which Scintilla's
    /// own actions never do; and they stay the standard actions wherever else
    /// the keyboard is.
    #[test]
    fn cut_and_copy_in_an_editor_are_code_plus_plus_own() {
        let squash = |body: String| code_only(&body).replace(char::is_whitespace, "");
        let (menu, command) = (include_str!("menu.rs"), include_str!("command.rs"));
        for (own, standard) in [("Cut", "cut"), ("Copy", "copy")] {
            let action = format!("codepp{own}:");
            assert!(squash(fn_body(menu, "build_edit_menu")).contains(&action));
            assert!(include_str!("toolbar.rs").contains(&format!("Some(sel!({action}))")));
            assert!(squash(fn_body(menu, standard)).contains(&format!(
                "clipboard(sel!({standard}:),sender,crate::command::{standard});"
            )));
            assert!(squash(fn_body(menu, "validate")).contains(&format!(
                "action==sel!({action}){{returnclipboard_works(sel!({standard}:),"
            )));
            assert!(
                squash(fn_body(command, "carry_out")).contains(&format!("H::{own}=>{standard}(),"))
            );
            assert!(squash(fn_body(command, standard))
                .contains(&format!("with_state(|st|st.editor().{standard}());")));
        }
        assert!(squash(fn_body(menu, "clipboard"))
            .contains("ifcrate::panes::editor_has_keyboard(){in_editor();}elseif"));
    }

    /// Both editor views tell one callback, which knows which of them it is:
    /// the keyboard coming to a view brings it to the front, and what
    /// belongs to the view in front — the status bar, the Document Map — is
    /// left alone by the other. The layer caret and the latency probe are
    /// the main view's.
    #[test]
    fn each_view_says_which_one_it_is() {
        let squash = |body: String| code_only(&body).replace(char::is_whitespace, "");
        let lib = production_src();
        assert!(squash(fn_body(lib, "run")).contains("connect_view(sci_ptr,Pane::Main)"));
        assert!(squash(fn_body(&plugin_src(), "ensure_second_view"))
            .contains("crate::connect_view(ptr,codepp_shell::Pane::Second)"));
        assert_eq!(
            code_only(&all_production_code())
                .matches("scintilla_cocoa_set_notify_callback(")
                .count(),
            2,
            "a view is wired besides by `connect_view` and for a plugin"
        );
        let notify = squash(fn_body(lib, "on_sci_notify_inner"));
        for part in [
            "plugin::view_slot(pane)",
            "letin_front=pane==st.shell.front_pane();ifin_front{",
            "ifin_front==Some(true){docmap::refresh();}",
            "udl::on_style_needed(pane,target);",
            "SCN_FOCUSIN=>{ifpane==Pane::Main{caret::focus_in();}panes::view_focused(pane);}",
            "SCN_FOCUSOUTifpane==Pane::Main=>caret::sync()",
            ".filter(|_|pane==Pane::Main){p.mark_first_draw();p.painted();}",
        ] {
            assert!(notify.contains(part), "`{part}` is gone");
        }
        // Every caret sync asks first.
        assert_eq!(notify.matches("caret::sync()").count(), 3);
        assert_eq!(notify.matches("pane==Pane::Main{caret::").count(), 3);
    }

    /// The front moves to the view the keyboard went to only where the host
    /// may act, the views are shown with no borrow held and before their
    /// strips are laid out, and the keyboard follows the front last.
    #[test]
    fn the_views_follow_the_shell() {
        let squash = |body: String| code_only(&body).replace(char::is_whitespace, "");
        let panes = include_str!("panes.rs");
        let focused = squash(fn_body(panes, "view_focused"));
        assert!(
            focused.starts_with(
                "{ifstate_is_free()&&!crate::drains_are_held(){go_to_focused(pane);return;}later("
            ) && focused.contains("if!crate::drains_are_held()&&has_keyboard(pane){"),
            "a view comes to the front while the host may not act"
        );
        assert!(squash(fn_body(panes, "go_to_focused"))
            .contains("ifgo_to_pane(pane){later(,crate::deliver_queued);}"));
        assert!(squash(fn_body(panes, "later")).contains("performInModes_block(&modes,&block)"));

        let chrome = squash(fn_body(production_src(), "refresh_tab_chrome"));
        let at = |what: &str| {
            chrome
                .find(what)
                .unwrap_or_else(|| panic!("`refresh_tab_chrome` no longer has `{what}`"))
        };
        let shown = at("letkeyboard=panes::sync_views();");
        assert!(at("capture_active_dirty();") < shown);
        assert!(shown < at("column.strip.follow(tabs,shown);"));
        assert!(
            at("column.strip.sync(tabs,shown,pane==front,&st.actions,mtm);")
                < at("panes::give_keyboard(keyboard);")
        );
        let sync = squash(fn_body(panes, "sync_views"));
        assert!(
            sync.ends_with(
                "})?;ifcolumns.show(shown){crate::relayout_chrome_bands();}\
                 refocus.then_some(editor)}"
            ) && sync.matches(".show(").count() == 1,
            "the views are shown under the state's borrow, where what they notify is lost"
        );

        // A move or a clone: refused inside a document's own notification,
        // and no plugin hears of the documents it puts on and takes off the
        // views.
        for (name, calls) in [
            (
                "move_to_other_view",
                "Shell::can_move_to_other_pane,|shell,ui|{shell.move_to_other_pane(ui)}",
            ),
            (
                "clone_to_other_view",
                "Shell::can_clone_to_other_pane,|shell,ui|{shell.clone_to_other_pane(ui)}",
            ),
        ] {
            assert!(squash(fn_body(panes, name)).contains(calls), "{name}");
        }
        let moved = squash(fn_body(panes, "put_in_other_view"));
        let mut from = 0;
        for step in [
            "ifcodepp_plugin_host::sci_relay::document_is_notifying(){return;}",
            "crate::capture_active_dirty();",
            "can(&st.shell)",
            "if!can||crate::plugin::ensure_second_view().is_null(){return;}",
            "letplumbing=codepp_editor::HostPlumbing::enter();",
            "put(shell,&mutui)",
            "drop(plumbing);",
            "ifmoved{crate::refresh_tab_chrome();crate::drain_shell();}",
        ] {
            from += moved[from..]
                .find(step)
                .unwrap_or_else(|| panic!("`{step}` is gone or out of order"));
        }
    }

    /// A tab cloned into the other view is in both, so what is done to one
    /// of the two names its view as well as its tab.
    #[test]
    fn a_tab_in_both_views_is_told_apart_by_its_view() {
        let squash = |body: String| code_only(&body).replace(char::is_whitespace, "");
        let menu = include_str!("tab_menu.rs");
        for (body, what) in [
            (
                fn_body(production_src(), "is_in_front"),
                "with_state(|st|st.shell.front_pane()==pane).unwrap_or(false)&&active_tab_is(id)",
            ),
            (
                fn_body(production_src(), "confirm_discard_active"),
                "(live_dirty||t.dirty)&&worth_prompting&&!stays,",
            ),
            (
                fn_body(include_str!("tabs.rs"), "make_close_button"),
                "button.setTag(close_tag(pane,id));",
            ),
            (
                fn_body(include_str!("plugin.rs"), "dispatch_nppm"),
                "letneeds_rebind=shell.front()!=pre_front&&",
            ),
            (
                fn_body(menu, "close_multiple"),
                "if!crate::close_tab_in(close_in,target){",
            ),
            (
                fn_body(menu, "run"),
                "TabCommand::CloneToOtherView=>crate::panes::clone_to_other_view(),",
            ),
        ] {
            assert!(squash(body).contains(what), "`{what}` is gone");
        }
    }

    /// A session comes back with both views: each tab in its place before
    /// the file named at the start is opened, the second view made for what
    /// is in it or given up, and both bound.
    #[test]
    fn the_startup_restore_puts_both_views_back() {
        let squash = |body: String| code_only(&body).replace(char::is_whitespace, "");
        let body = squash(fn_body(production_src(), "restore_session"));
        let mut at = 0;
        for step in [
            "shell.restore_entry(&mutui,entry);",
            "st.shell.arrange_restored();",
            "st.shell.pane_is_shown(Pane::Second)",
            "ifsecond&&plugin::ensure_second_view().is_null(){\
             with_state(|st|st.shell.leave_second_view());}",
            "ifletSome(path)=initial_path{open_path(path);}",
            "shell.bind_both_views(&mutui);",
        ] {
            at += body[at..]
                .find(step)
                .unwrap_or_else(|| panic!("`{step}` is gone or out of order"));
        }
        assert!(body.contains("panes::split_as(st.shell.view_split());"));
        let drag = squash(fn_body(include_str!("panes.rs"), "drag_splitter_to"));
        assert!(drag.contains("with_state(|st|st.shell.set_view_split(kept_share(share)));"));
        assert!(
            squash(fn_body(production_src(), "apply_saved_view_settings"))
                .contains("forpaneinPane::BOTH{"),
            "the second view comes back without the View menu's toggles"
        );
    }

    /// The dirty marker must consult `Shell::is_unsaved_restore`, not
    /// `SCI_GETMODIFY` alone.
    ///
    /// A buffer restored from a crash-recovery backup sits at its
    /// Scintilla save point with no copy on disk, so the live modify bit
    /// reads clean for a buffer whose contents exist only in memory.
    /// DESIGN.md §7.4 records this as an open Win32 bug; the scan is
    /// what stops the Cocoa backend drifting back into it.
    ///
    /// **What this does and does not catch.** It is a presence check:
    /// mutation-verified against *deleting* the consultation, which is
    /// the realistic regression (a future refactor simplifying the
    /// helper down to the raw bit). It cannot see the call being made
    /// and its result then discarded — no source scan can. A runtime
    /// test would need a live `CocoaUiState`, i.e. a window server and a
    /// real `Shell`, which is why the second assertion below exists
    /// instead: keeping the number of live-modify-bit readers pinned at
    /// three is what stops a fourth site quietly growing its own,
    /// unrestored-aware copy of this logic.
    #[test]
    fn the_dirty_poll_accounts_for_restored_buffers() {
        // The call form, not the bare identifier: a body may carry a
        // comment naming `is_unsaved_restore` in prose, and matching that
        // made the guard pass against a mutation that removed the call.
        for poll in ["active_dirty", "refresh_shown_dirty"] {
            assert!(
                fn_body(production_src(), poll).contains(".is_unsaved_restore("),
                "{poll} no longer ORs is_unsaved_restore, so a restored \
                 buffer paints clean after an edit-then-undo"
            );
        }
        // And it must be the *only* place the raw bit is turned into a
        // marker, so there is one thing to keep correct.
        let src = production_src();
        // Call sites only — the pattern includes `send(` so the prose in
        // the doc comments above does not count as one.
        let raw = src
            .matches("st.editor().send(codepp_scintilla_sys::SCI_GETMODIFY")
            .count();
        assert_eq!(
            src.matches("send(codepp_scintilla_sys::SCI_GETMODIFY")
                .count(),
            raw + 1,
            "only refresh_shown_dirty reads a view's modify bit by its pane"
        );
        assert_eq!(
            raw, 2,
            "expected exactly two reads of the front's live modify bit in \
             lib.rs (active_dirty, and confirm_discard_active's independent \
             close gate) beside the poll of both views; found {raw}. A third \
             caller almost certainly wants active_dirty() instead."
        );
    }

    /// `TabButton::track` must not touch `self` after it mutates the
    /// model.
    ///
    /// Its commit path resyncs the tab strip, which sends
    /// `removeFromSuperview` to every control in it — including the
    /// button whose `mouseDown:` is still on the stack. The superview
    /// holds the only strong reference, and Objective-C dispatch does not
    /// retain the receiver, so a `self.` after that point is a
    /// use-after-free rather than a stale read. The loop therefore
    /// decides the gesture and acts on it only after `drop(freeze)`.
    ///
    /// A scan because the failure is a dangling pointer inside AppKit,
    /// reachable only from a real drag on a real window server, and
    /// because it would most likely *not* crash in a debug build — the
    /// freed memory is still mapped and usually still intact.
    /// Forcing a Legacy scroller style obliges us to repair Scintilla's
    /// tiling, on every paint.
    ///
    /// `SCIScrollView::tile` shifts the content view right by the
    /// line-number margin's width without accounting for scrollers that
    /// take space rather than float, and
    /// `ScintillaCocoa::SetScrollingSize` re-tiles whenever the document
    /// resizes — so a long line silently left the content view covering
    /// both scrollers and they vanished. That shipped, and reverting the
    /// style shipped too and left no bars at all.
    ///
    /// A scan because the failure is a layout interaction inside
    /// vendored Objective-C++ that only appears once a document is wider
    /// than the viewport: nothing in the suite can see it, and both
    /// previous attempts needed a user to find them.
    #[test]
    fn a_forced_scroller_style_comes_with_its_layout_repair() {
        let src = production_src();
        if !src.contains("setScrollerStyle(") {
            // Overlay scrollers: the vendored arithmetic is correct as
            // written and there is nothing to repair.
            return;
        }
        assert!(
            src.contains("fn enforce_scroller_layout("),
            "the scroller style is forced but the layout repair is gone; \
             Scintilla's own tile will let the content view cover the bars"
        );
        // The repair has to re-run after Scintilla re-tiles, which it
        // does on any document resize — so a one-shot call at startup is
        // not enough. `SCN_PAINTED` is the hook that follows those.
        let painted = fn_body(src, "on_sci_notify_inner");
        assert!(
            painted.contains("enforce_scroller_layout("),
            "the layout repair must run from the SCN_PAINTED arm, or it \
             lasts only until the first long line widens the document"
        );
        // The views made for plugins get the same permanent bars, so they
        // need the same repair after each of their own paints.
        let plugin = plugin_src();
        if fn_body(&plugin, "create_plugin_scintilla").contains("force_permanent_scrollers(") {
            let forward = fn_body(&plugin, "forward_plugin_sci_notify");
            let paint = forward
                .find("== SCN_PAINTED")
                .expect("a plugin view's SCN_PAINTED is no longer recognised");
            let repair = forward
                .find("enforce_scroller_layout(")
                .expect("a plugin view's scrollers are forced but never repaired");
            assert!(
                paint < repair,
                "a plugin view's scroller repair must run on its SCN_PAINTED"
            );
        }
        // Trimming the line-number ruler to the clip's height is only
        // half of keeping it out of the scrollbar band: Scintilla paints
        // the gutter a whole line-row at a time, so the trim leaves a
        // partial row that `PaintMargin` fills in full, and AppKit does
        // not clip a view to its own bounds by default. Without this the
        // gutter draws a few points past its own frame — invisible to
        // every instrument on this backend except a real screenshot,
        // which is why it is guarded here rather than tested.
        // The *call* form, not the bare identifier: the function body
        // carries a comment naming `setClipsToBounds` in prose, and
        // matching that made this guard pass against a mutation that
        // deleted the call. Same trap m3c's dirty-poll guard fell into.
        let repair = fn_body(src, "enforce_scroller_layout");
        assert!(
            repair.contains("ruler.setClipsToBounds("),
            "the ruler is no longer clipped to its bounds, so the gutter's \
             partial last row will overpaint into the scrollbar band"
        );
    }

    /// The horizontal floor follows the viewport down by the rule
    /// `floor_step` states, never by re-seeding, and remembers what it
    /// did before it does it.
    ///
    /// The floor exists so the blank area right of short lines stays
    /// clickable, and it once only rose — which is right until the window
    /// gets smaller, at which point the document is still as wide as the
    /// *old* viewport and a horizontal scrollbar appears for content that
    /// is not there. Reported after a maximise and un-maximise on a
    /// three-line file. When it comes down is `floor_step`'s, pinned by
    /// `scroll_floor_tests`; what a scan can see is that the clamp applies
    /// that rule to the view's own memory and does not re-seed instead.
    /// Re-seeding to let tracking recompute is the tempting alternative
    /// and loses a real long line's scroll range — see `floor_step`.
    #[test]
    fn the_horizontal_floor_never_reseeds_and_remembers_before_it_writes() {
        let body = fn_body(production_src(), "clamp_scroll_width_to_viewport");
        assert!(
            !body.contains("seed_horizontal_scroll("),
            "the clamp must not re-seed: SCI_SETSCROLLWIDTH zeroes \
             lineWidthMaxSeen and tracking only re-raises on a later paint, \
             so reading the width back in the same pass pins it to the \
             viewport and a long line's scroll range is lost"
        );
        let decide = body
            .find("floor_step(viewport, current, floor.held.get())")
            .expect("the clamp no longer decides by `floor_step` on the view's own memory");
        let remember = body
            .find("floor.held.set(step.held)")
            .expect("the clamp no longer records what the floor holds");
        let write = body
            .find("SCI_SETSCROLLWIDTH,")
            .expect("the clamp no longer installs the floor");
        assert!(
            decide < remember && remember < write,
            "the floor's memory must be brought up to date before the width \
             is written, so nothing the write sets off sees it stale"
        );
    }

    /// Every `static` declaration in `code`, from the keyword to the `=`
    /// or `;` that ends its type — so a type written on the next line is
    /// still part of it, and an `=` or `;` inside the type's own brackets
    /// (`Item = T`, `[u8; 4]`) does not end it early. The keyword only:
    /// not a `'static` lifetime, and not an identifier with the word in it.
    fn static_declarations(code: &str) -> Vec<&str> {
        code.match_indices("static")
            .filter(|&(at, word)| {
                let before = code[..at].chars().next_back();
                let after = code[at + word.len()..].chars().next();
                !before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '\'')
                    && after.is_some_and(char::is_whitespace)
            })
            .map(|(at, _)| {
                let rest = &code[at..];
                &rest[..end_of_static_type(rest)]
            })
            .collect()
    }

    /// Where the type of the `static` declaration at the start of `rest`
    /// ends: the first `=` or `;` outside any bracket. Everything scanned
    /// is in type position, so `<` and `>` are brackets here; the `>` of a
    /// `->` makes the depth run low, which can only end the scan at a later
    /// `=` than it would otherwise, never an earlier one.
    fn end_of_static_type(rest: &str) -> usize {
        let mut depth = 0i32;
        rest.char_indices()
            .find(|&(_, c)| match c {
                '<' | '[' | '(' => {
                    depth += 1;
                    false
                }
                '>' | ']' | ')' => {
                    depth -= 1;
                    false
                }
                '=' | ';' => depth <= 0,
                _ => false,
            })
            .map_or(rest.len(), |(i, _)| i)
    }

    #[test]
    fn a_static_is_read_to_the_end_of_its_type() {
        let sample = "\
fn f() -> &'static str { \"\" }
let is_static = 1;
static A: Cell<isize> = Cell::new(0);
thread_local! {
    static B:
        Rc<crate::ScrollFloor> = Rc::default();
}
static C: Box<dyn Iterator<Item = Rc<ScrollFloor>>> = todo();
static D: HashMap<[u8; 4], Rc<ScrollFloor>> = HashMap::new();
static E: Box<dyn Fn() -> Rc<ScrollFloor>> = todo();
";
        let found = static_declarations(sample);
        assert_eq!(found.len(), 5, "{found:?}");
        assert_eq!(found[0], "static A: Cell<isize> ");
        assert!(found[1].starts_with("static B:"));
        // B across a line break, C past the `=` of `Item = T`, D past the
        // `;` of an array length, E past a `->`: each read to the end of
        // its type, where the `ScrollFloor` in it is.
        for declaration in &found[1..] {
            assert!(declaration.contains("ScrollFloor"), "{declaration:?}");
            assert!(!declaration.contains("todo") && !declaration.contains("new"));
        }
    }

    /// `src` with the module `name` cut out, braces matched from its
    /// header. For `plugin.rs`'s test-only `smoke_support` surface, which
    /// plays a plugin's part and so sends what the host itself must not.
    fn without_module(src: &str, name: &str) -> String {
        let header = format!("mod {name} {{");
        let start = src
            .find(&header)
            .unwrap_or_else(|| panic!("no `mod {name}` to cut out"));
        let open = start + header.len() - 1;
        let mut depth = 0usize;
        for (i, c) in src[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return format!("{}{}", &src[..start], &src[open + i + 1..]);
                    }
                }
                _ => {}
            }
        }
        panic!("unterminated module {name}");
    }

    /// Every Scintilla view the horizontal floor runs on — the host's own,
    /// and each one made for a plugin — has its own memory, and gets the
    /// floor after its scroller repair on every paint.
    ///
    /// **Shared memory is the failure this pins, and it looks right.** A
    /// floor keyed on one memory for every view works for each view on its
    /// own; it breaks only when two paint in turn, because each then takes
    /// the other's width for the one it installed, lets go of its own, and
    /// leaves it behind when its view shrinks. The smoke scenario shows it
    /// on real views; this keeps it from coming back on every `cargo test`.
    ///
    /// The order is the one `on_sci_notify`'s `SCN_PAINTED` arm states:
    /// the floor measures the clip, which is the wrong, scroller-covering
    /// one until the repair has run, and a width raised off that is one
    /// the floor then holds. And a plugin hears of the paint only after
    /// both, so what it reads back is the settled view.
    #[test]
    fn every_view_the_floor_runs_on_keeps_its_own_memory() {
        let code = all_production_code();
        let statics = static_declarations(&code);
        assert!(
            statics.len() > 10,
            "found only {} statics in the crate; the scan below proves nothing",
            statics.len()
        );
        for declaration in statics {
            assert!(
                !declaration.contains("ScrollFloor"),
                "a `ScrollFloor` is held in a static — one memory for every \
                 view is the bug this guards: `{}`",
                declaration.split_whitespace().collect::<Vec<_>>().join(" ")
            );
        }

        // The host's views: each has its memory beside it, at every call,
        // and the floor comes after the repair.
        let src = production_src();
        let calls = code_only(src)
            .replace(char::is_whitespace, "")
            .matches("clamp_scroll_width_to_viewport(&")
            .count();
        let with_own_memory: usize = [
            // As `sci_view_of` hands them out.
            "clamp_scroll_width_to_viewport(&editor,view,floor)",
        ]
        .iter()
        .map(|call| {
            code_only(src)
                .replace(char::is_whitespace, "")
                .matches(call)
                .count()
        })
        .sum();
        let handed = code_only(&fn_body(include_str!("panes.rs"), "sci_view_of"))
            .replace(char::is_whitespace, "");
        assert!(
            handed
                .contains("Pane::Main=>Some((&self.sci_view,self.main_editor,&self.scroll_floor))")
                && handed.contains("(&*view.second_sci_view,view.editor,&view.scroll_floor)"),
            "a view is handed out with another's memory"
        );
        assert!(calls >= 3, "found only {calls} calls of the host's floor");
        assert_eq!(
            calls, with_own_memory,
            "a call of the floor on the host's view does not pass the host \
             view's own memory"
        );
        let painted = fn_body(src, "on_sci_notify_inner");
        let repair = painted
            .find("enforce_scroller_layout(")
            .expect("the host's SCN_PAINTED arm no longer repairs its scrollers");
        let floor = painted
            .find("clamp_scroll_width_to_viewport(")
            .expect("the host's SCN_PAINTED arm no longer floors its width");
        assert!(
            repair < floor,
            "the host view's floor measures the clip before it is repaired"
        );

        // The views made for plugins: each takes its memory from its own
        // entry in the table, gets the floor after its repair, and only
        // then is the plugin told of the paint.
        let plugin = plugin_src();
        assert!(
            fn_body(&plugin, "create_plugin_scintilla").contains("scroll_floor: Rc::default()"),
            "a view made for a plugin no longer starts with a memory of its own"
        );
        let floor_fn = fn_body(&plugin, "floor_plugin_scintilla");
        assert!(
            floor_fn.contains("Rc::clone(&entry.scroll_floor)")
                && floor_fn.contains("clamp_scroll_width_to_viewport("),
            "a plugin's view no longer gets the floor with its own memory"
        );
        let forward = fn_body(&plugin, "forward_plugin_sci_notify");
        let paint = forward
            .find("== SCN_PAINTED")
            .expect("a plugin view's SCN_PAINTED is no longer recognised");
        let repair = forward
            .find("enforce_scroller_layout(")
            .expect("a plugin view's scrollers are no longer repaired");
        let floor = forward
            .find("floor_plugin_scintilla(index, sci_view)")
            .expect("a plugin's view no longer gets the floor after its paints");
        let told = forward
            .find("target.send(")
            .expect("a plugin view's notifications no longer reach the plugin");
        assert!(
            paint < repair && repair < floor && floor < told,
            "a plugin view's paint must be repaired, then floored, then told \
             to the plugin"
        );

        // And no view made for a plugin has its width set any other way:
        // an unpaired `SCI_SETSCROLLWIDTH` is what collapses a document
        // view to one point wide.
        assert!(
            !without_module(&plugin, "smoke_support").contains("SCI_SETSCROLLWIDTH"),
            "plugin.rs sets a view's scroll width itself; the floor belongs \
             to `clamp_scroll_width_to_viewport`"
        );
    }

    #[test]
    fn the_tab_drag_loop_stops_touching_self_before_it_mutates() {
        let src = include_str!("tabs.rs");
        let src = match src.find("#[cfg(test)]") {
            Some(i) => &src[..i],
            None => src,
        };
        let start = src
            .find("drop(freeze);")
            .expect("track() no longer drops its freeze");
        // The tail runs to the end of the function; the next item after
        // it is the `Gesture` enum, which is the natural stop.
        let end = src[start..]
            .find("enum Gesture")
            .expect("Gesture enum no longer follows track()")
            + start;
        let tail = &src[start..end];
        assert!(
            !tail.contains("self."),
            "TabButton::track touches `self` after mutating the model, \
             which resyncs the strip and can deallocate the receiver \
             while its own mouseDown: is still on the stack"
        );
        // A click commits through the shared switch, and the gesture then
        // delivers what it queued as its own last statement — after the
        // freeze is down, which would otherwise make the drain a no-op.
        let body = fn_body(&code_only(src), "track");
        let thawed = statement_at(&body, "drop(freeze);", "track() no longer drops its freeze");
        let committed = body
            .find("Some(Gesture::Select) => crate::select_tab_in(pane, id),")
            .expect("a click on a tab no longer selects through `select_tab_in`");
        let drained = statement_at(
            &body,
            "crate::drain_shell();",
            "a click on a tab no longer delivers the switch it made",
        );
        assert!(
            thawed < committed && committed < drained,
            "track() must release its freeze, commit the gesture, then deliver"
        );
    }

    /// The tab context menu (`tab_menu`). Its menu runs a nested run loop
    /// that sends the chosen entry's action from inside it, while the
    /// tab's own handler is still on the stack and the drain is frozen;
    /// most entries rebuild the strip, which removes that tab. So:
    ///
    /// - both entry points (right click, Control-click) go through
    ///   `context_click`, which retains the receiver before anything runs
    ///   and reads the id first;
    /// - `show` brings the tab to the front and delivers that, pops the
    ///   menu under a freeze, releases the freeze, and only then carries
    ///   out the choice — on the tab the menu was about — and flushes;
    /// - an entry's action records the choice and does nothing else;
    /// - the menu turns automatic enabling off for itself, so the greying
    ///   is the shell's.
    ///
    /// None of this can run without a window server. Matched with
    /// whitespace removed, on code with comments and strings stripped.
    #[test]
    fn the_tab_context_menu_decides_inside_and_acts_outside() {
        let squash = |s: &str| s.split_whitespace().collect::<String>();
        // Bodies are cut from the code as written (`fn_body` looks for
        // `fn name(`) and squashed afterwards.
        let code_of = |src: &'static str| {
            code_only(match src.find("#[cfg(test)]") {
                Some(i) => &src[..i],
                None => src,
            })
        };
        let tabs = code_of(include_str!("tabs.rs"));
        let button = &tabs[tabs
            .find("pub struct TabButton;")
            .expect("no TabButton class")..];
        for handler in ["mouse_down", "tab_context_click"] {
            assert!(
                squash(&fn_body(button, handler)).contains("self.context_click(event);"),
                "`{handler}` no longer opens the context menu through `context_click`"
            );
        }
        let down = squash(&fn_body(button, "mouse_down"));
        assert!(
            down.contains("contains(NSEventModifierFlags::Control)"),
            "a Control-click no longer opens the tab's context menu"
        );
        let click = squash(&fn_body(&tabs, "context_click"));
        let retained = statement_at(&click, "let_me=self.retain();", "no retain");
        let id = statement_at(&click, "letid=self.ivars().id.get();", "no id read");
        let shown = statement_at(
            &click,
            "crate::tab_menu::show(pane,id,event);",
            "`context_click` no longer shows the menu",
        );
        assert!(
            retained < id && id < shown,
            "`context_click` must retain itself and read the id before the menu runs"
        );

        let menu = code_of(include_str!("tab_menu.rs"));
        let show = squash(&fn_body(&menu, "show"));
        let order = [
            "crate::select_tab_in(pane,id);",
            "crate::drain_shell();",
            "if!crate::is_in_front(pane,id){",
            "CHOSEN.with(|c|c.set(None));",
            "letfreeze=crate::DrainFreeze::new();",
            "NSMenu::popUpContextMenu_withEvent_forView(&menu,event,&anchor);",
            "drop(freeze);",
            "letchosen=CHOSEN.with(Cell::take);",
            "ifcrate::is_in_front(pane,id){run(command,id);",
        ];
        let mut at = 0;
        for step in order {
            let found = show[at..]
                .find(step)
                .unwrap_or_else(|| panic!("`show` lost, or reordered, `{step}`"));
            at += found + step.len();
        }
        assert!(
            show[at..].contains("crate::drain_shell();"),
            "`show` no longer flushes after carrying out the choice"
        );
        assert_eq!(
            show.matches("run(").count(),
            1,
            "`show` carries out a command somewhere other than after the menu"
        );
        let choose = squash(&fn_body(&menu, "choose"));
        assert!(
            choose.contains("CHOSEN.with(|c|c.set(command_of(tag)));")
                && !choose.contains("run(")
                && choose.matches(';').count() == 1,
            "an entry's action must only record the choice: {choose}"
        );
        let actions = code_of(include_str!("menu.rs"));
        let action = squash(&fn_body(&actions, "tab_menu_command"));
        assert!(
            action.contains("crate::tab_menu::choose(sender.tag());") && !action.contains("run("),
            "the tab menu's action no longer only records the choice"
        );
    }

    /// The rest of the tab menu's rules: its prompts hold their own freeze
    /// around their modal, the rename reads a committed field, the Trash
    /// is reached only past the confirmation and a look again at the tab,
    /// a guest instance is given the tab's state as it is when the entry
    /// runs, and no URL is built from a lossily decoded path.
    #[test]
    fn the_tab_menu_prompts_freeze_and_the_trash_waits_for_an_answer() {
        let squash = |s: &str| s.split_whitespace().collect::<String>();
        let src = include_str!("tab_menu.rs");
        let menu = code_only(match src.find("#[cfg(test)]") {
            Some(i) => &src[..i],
            None => src,
        });
        // The prompts that run their own modal hold their own freeze,
        // taken before the modal, and the Trash is reached only past the
        // confirmation and the look again at the tab.
        let rename = squash(&fn_body(&menu, "prompt_rename"));
        let frozen = statement_at(
            &rename,
            "let_freeze=crate::DrainFreeze::new();",
            "the rename prompt no longer freezes the drain",
        );
        let modal = rename
            .find("runModal()")
            .expect("the rename prompt runs no modal");
        let committed = statement_at(
            &rename,
            "field.validateEditing();",
            "the rename prompt no longer commits the field editor before reading",
        );
        let read = rename
            .find("field.stringValue()")
            .expect("the rename prompt no longer reads the field");
        assert!(
            frozen < modal && modal < committed && committed < read,
            "the rename prompt must freeze, run its modal, commit the edit, then read"
        );
        // A guest instance gets the tab's state as it is when the entry
        // runs, not as it was when the menu was built.
        assert!(
            squash(&fn_body(&menu, "new_instance"))
                .starts_with("{letdirty=active_has_unsaved_work();"),
            "Move/Open in New Instance no longer reads the dirty state at action time"
        );
        // URLs are made from the path's bytes, never a lossy decoding.
        assert!(
            !menu.contains("to_string_lossy()")
                && menu.contains("fileURLWithFileSystemRepresentation"),
            "tab_menu builds a URL from a lossily decoded path"
        );
        let trash = squash(&fn_body(&menu, "move_to_trash"));
        let frozen = trash
            .find("let_freeze=crate::DrainFreeze::new();")
            .expect("the Trash confirmation no longer freezes the drain");
        let asked = trash
            .find("runModal()")
            .expect("the Trash is reached unconfirmed");
        let gate = trash
            .find("if!confirmed||!crate::active_tab_is(id)")
            .expect("the Trash no longer checks the answer and the tab before moving the file");
        let trashed = trash
            .find("trashItemAtURL_resultingItemURL_error(")
            .expect("the file is no longer moved to the Trash");
        let closed = trash
            .find("crate::panes::leave_one_view();if!crate::active_tab_is(id)||!crate::action_close_tab()")
            .expect("the tab is no longer closed after the Trash");
        assert!(
            frozen < asked && asked < gate && gate < trashed && trashed < closed,
            "the Trash must be confirmed under a freeze, gated, then done, then the tab closed"
        );
        // The plugins are told once it is confirmed, and can move the
        // front as well: looked at again after them.
        let told = trash
            .find("crate::plugin::deliver_sync(&announced);")
            .expect("the deletion is no longer announced");
        let again = trash
            .find("if!crate::active_tab_is(id)||active_path().as_deref()!=Some(path.as_path()){")
            .expect("the front is not looked at after the plugins were told");
        assert!(gate < told && told < again && again < trashed);
        assert_eq!(
            trash[told..]
                .matches("deletion_done(id,false);return;")
                .count(),
            2
        );
        assert!(trash.ends_with("deletion_done(id,true);}"));
        assert!(
            trash.contains("bound==tab.scintilla_doc")
                && trash.contains("if!crate::active_tab_is(id)||!crate::action_close_tab()"),
            "the save point must go only to the tab's own bound document, and the close              only to the tab whose file moved"
        );
        assert!(
            squash(&fn_body(&menu, "build_menu")).contains("menu.setAutoenablesItems(false);"),
            "the tab menu no longer turns automatic enabling off, so its greying \
             would be `validateMenuItem:`'s guess rather than the shell's"
        );
    }

    /// The tab strip's hand-rolled handlers hold a reference to
    /// themselves for the span of the call. Each one rebuilds the strip
    /// (removing the very view whose handler is on the stack), delivers
    /// to plugins, and the middle click may run a Save prompt — and
    /// Objective-C dispatch does not retain the receiver. `track` records
    /// the hazard; the pin and the middle click share it.
    #[test]
    fn the_strip_handlers_retain_their_receiver() {
        let src = include_str!("tabs.rs");
        let src = code_only(match src.find("#[cfg(test)]") {
            Some(i) => &src[..i],
            None => src,
        });
        for (handler, call) in [
            ("track", "crate::select_tab_in(pane, id)"),
            ("other_mouse_down", "crate::close_tab_in("),
            ("mouse_down", "crate::toggle_pin_by_id("),
        ] {
            // `PinView`'s is the only `mouse_down` that is not a wrapper
            // around `track`.
            let body = if handler == "mouse_down" {
                let class = src.find("pub struct PinView;").expect("no PinView class");
                fn_body(&src[class..], handler)
            } else {
                fn_body(&src, handler)
            };
            let retained = body
                .find("self.retain();")
                .unwrap_or_else(|| panic!("`{handler}` no longer retains its receiver"));
            let acted = body
                .find(call)
                .unwrap_or_else(|| panic!("`{handler}` no longer calls `{call}`"));
            assert!(
                retained < acted,
                "`{handler}` must retain its receiver before `{call}`, which can free it"
            );
        }
    }

    /// One line of source with its `//` comment and every string literal
    /// removed, so a pattern quoted in a doc comment or in an assertion
    /// message is not counted as a real call.
    ///
    /// `ui_gtk`'s equivalent scanner shipped without this and reported
    /// three `scintilla_new()` calls where there was one.
    fn code_only(text: &str) -> String {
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

    /// Every source file in this crate, comments and string literals
    /// removed, each cut at its own first test module.
    fn all_production_code() -> String {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut out = String::new();
        for entry in std::fs::read_dir(&dir)
            .expect("ui_cocoa/src is readable")
            .flatten()
        {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                let cut = text.find("#[cfg(test)]").unwrap_or(text.len());
                out.push_str(&code_only(&text[..cut]));
            }
        }
        out
    }

    #[test]
    fn the_scanner_ignores_comments_and_strings() {
        let sample = "\
let a = scintilla_cocoa_new();
// let b = scintilla_cocoa_new();
/// `scintilla_cocoa_new()` returned null
let msg = \"found scintilla_cocoa_new() calls\";
";
        assert_eq!(
            code_only(sample).matches("scintilla_cocoa_new()").count(),
            1
        );
        // And it must not swallow real code that follows a string.
        assert!(
            code_only("let x = \"a\"; scintilla_cocoa_new();").contains("scintilla_cocoa_new()")
        );
        // Nor code after an escaped backslash, which does not escape the
        // quote after it.
        assert!(code_only("let p = \"C:\\\\\"; scintilla_cocoa_new();")
            .contains("scintilla_cocoa_new()"));
        // And an escaped quote does not end the string it sits in.
        assert_eq!(
            code_only(
                "let e = \"a \\\"scintilla_cocoa_new();\\\" b\"; let b = scintilla_cocoa_new();"
            )
            .matches("scintilla_cocoa_new()")
            .count(),
            1
        );
    }

    /// Scintilla views are made in four places, and none is ever
    /// released.
    ///
    /// `EditorHandle` is `Copy`, carries no lifetime, and holds raw
    /// pointers into a view — so nothing in the type system stops a copy
    /// outliving what it points at. This backend discharges that
    /// obligation structurally: the main editor and the Document Map's
    /// miniature are each created once in `run` and never finalised, and
    /// tabs get their own buffers through `SCI_SETDOCPOINTER` rather than
    /// through views of their own. The second view
    /// (`plugin::ensure_second_view`) is made once too. The fourth place is
    /// `create_plugin_scintilla`, and its views are kept for the process
    /// for the same reason from the other side: a plugin that captured a
    /// view's direct-call pair holds pointers the host cannot invalidate.
    ///
    /// DESIGN.md §7.4 names an `NSView`-per-tab design as the specific
    /// mistake this avoids, and says in as many words that a Cocoa
    /// backend which reaches for one view per tab inherits the problem.
    /// A runtime test cannot observe the failure — finalising a view
    /// faults inside vendored C++ on the next direct call rather than
    /// failing an assertion — so the guard is a source scan, the same
    /// tool and the same reasoning as `ui_gtk`'s.
    #[test]
    fn scintilla_views_are_made_in_four_places_and_never_released() {
        let src = all_production_code();
        assert!(
            src.len() > 20_000,
            "scanned only {} bytes; the walk is broken, so a clean result proves nothing",
            src.len()
        );
        let calls = src.matches("scintilla_cocoa_new()").count();
        assert_eq!(
            calls, 4,
            "this backend makes Scintilla views in exactly four places — the main \
             editor, the Document Map miniature and the second view, once each, \
             and the views made for plugins — found {calls}. The first two share tab \
             documents via SCI_SETDOCPOINTER; a *per-tab* view would leave every copied `EditorHandle` \
             dangling when a tab closes, which is the hazard this count guards. Adding \
             another permanent view is fine, but update this."
        );
        // The plugins' views: made in `create_plugin_scintilla` and held
        // by a raw pointer, so no `Retained` — and no destructor — can
        // ever release one; and published to the routing table once,
        // there, which only ever grows.
        let plugin = plugin_src();
        let create = fn_body(&plugin, "create_plugin_scintilla");
        assert_eq!(
            create.matches("scintilla_cocoa_new()").count(),
            1,
            "the views made for plugins are no longer made in `create_plugin_scintilla`"
        );
        assert!(
            !create.contains("Retained::from_raw("),
            "`create_plugin_scintilla` adopts the view into a `Retained`, which releases \
             it when dropped — and a plugin may hold its direct-call pair"
        );
        assert!(
            plugin.contains("    view: *mut c_void,"),
            "`PluginScintilla::view` is no longer a raw pointer; an owning field would \
             release the view when its entry is dropped"
        );
        for (what, publish) in [
            ("a routing slot", ".store(ptr, Ordering::Relaxed)"),
            ("the routing count", "PLUGIN_SCI_COUNT.store("),
        ] {
            assert_eq!(
                plugin.matches(publish).count(),
                1,
                "{what} is written somewhere besides `create_plugin_scintilla`; the table \
                 is read from any thread on the promise that it only ever grows"
            );
            assert!(
                create.contains(publish),
                "{what} is not published where it is made"
            );
        }
        assert!(
            !plugin.contains("PLUGIN_SCI_COUNT.fetch_sub(")
                && !plugin.contains("PLUGIN_SCI_COUNT.swap("),
            "the routing count is decreased somewhere; the table only ever grows"
        );
        // The shim exposes no release entry point, so there is no
        // supported way to finalise one — but removing a view from its
        // superview drops the last strong reference and has the same
        // effect. Nothing may do that to either view.
        for forbidden in [
            "sci_view.removeFromSuperview",
            "miniature.removeFromSuperview",
        ] {
            assert!(
                !src.contains(forbidden),
                "`{forbidden}` would drop the last reference to a permanent \
                 Scintilla view and leave its `EditorHandle` dangling"
            );
        }
    }

    /// The quota on plugin Scintilla views is applied in
    /// `create_plugin_scintilla`, unconditionally, before a view is made.
    ///
    /// The rule lives in `codepp_plugin_host` as a public function of
    /// another crate, so it lost the `dead_code` tripwire it had as a
    /// private helper here. Deleting just the call still warns (an unused
    /// import, an unused `made`), but deleting the snapshot and the import
    /// with it — or keeping the call and neutering it in place, as
    /// `let _ = …` — compiles cleanly and passes every unit test, which
    /// test the rule rather than its use. Each view is kept for the rest of
    /// the process, so a neutered quota is an unbounded leak with no other
    /// symptom. Pinned: the quota is given every view made so far and asked
    /// about the plugin that is calling, at the function's top level, before
    /// the view is made, and its refusal returns; the view is then recorded
    /// under that same plugin.
    #[test]
    fn the_plugin_view_quota_is_applied_before_a_view_is_made() {
        let plugin = plugin_src();
        let create = fn_body(&plugin, "create_plugin_scintilla");
        let refusal = "if let Err(why) = may_make_plugin_scintilla(&made, owner) {";
        // Every view's owner, collected whole: nothing chained after the
        // `collect` (an `.into_iter().take(n)…`, say) may shorten the list. Checked as "no
        // `.` next" rather than by the closing parentheses that follow, so
        // that rustfmt laying the closure out differently does not matter.
        let counted = "made.iter().map(|s| s.owner).collect::<Vec<_>>()";
        let snapshot = create
            .find(counted)
            .expect("the quota no longer counts every view made so far");
        assert!(
            !create[snapshot + counted.len()..]
                .trim_start()
                .starts_with('.'),
            "the list of views the quota counts is cut short after it is collected"
        );
        let check = create
            .find(refusal)
            .expect("`create_plugin_scintilla` no longer refuses on the quota");
        let make = create
            .find("scintilla_cocoa_new()")
            .expect("`create_plugin_scintilla` no longer makes a view");
        assert!(
            snapshot < check && check < make,
            "the quota must count every view and refuse before a view is made"
        );
        assert!(
            !create[snapshot..check].contains("let "),
            "something is rebound between counting the views and consulting the quota"
        );
        // `owner` is bound once, to the plugin being called: a second `let
        // owner` anywhere would change whom the quota is asked about or whom
        // the view is recorded under.
        assert!(
            create.matches("let owner").count() == 1
                && create.contains("let owner = codepp_plugin_host::calling_plugin();"),
            "`owner` is no longer the calling plugin, bound once"
        );
        assert!(
            occurs_at_depth_one(&create, refusal),
            "the quota is applied only under a condition, so some views go unchecked"
        );
        assert!(
            occurs_at_depth_one(
                &block_after(&create, refusal),
                "return std::ptr::null_mut();"
            ),
            "a refusal by the quota no longer stops the view being made"
        );
        // Recorded under the plugin that asked: the shorthand `owner`, not an
        // `owner: …` of anything else, which would leave the per-plugin
        // allowance counting nobody. Whitespace is dropped so the check does
        // not depend on how rustfmt lays the literal out.
        let recorded = block_after(&create, "made.push(PluginScintilla {")
            .split_whitespace()
            .collect::<String>();
        assert!(
            recorded.contains("owner,") && !recorded.contains("owner:"),
            "a view is no longer recorded under the plugin that asked for it, so the \
             per-plugin allowance counts nobody"
        );
    }

    /// The cap on plugin toolbar buttons is applied in
    /// `Toolbar::add_plugin_button`, unconditionally, before a button is
    /// made — the toolbar's counterpart of
    /// [`the_plugin_view_quota_is_applied_before_a_view_is_made`], whose
    /// comment gives the reason. Pinned: the rule is given every plugin
    /// button, at the function's top level, before a button is made; both
    /// of its stopping answers stop — a full bar refuses, and a command
    /// that has a button returns after replacing its image (falling through
    /// would add a button per request, out of the cap's reach, since the
    /// rule never refuses a command that has one); and nothing else adds a
    /// plugin button.
    #[test]
    fn the_plugin_toolbar_cap_is_applied_before_a_button_is_made() {
        let toolbar = toolbar_src();
        let add = fn_body(&toolbar, "add_plugin_button");
        let counted =
            "let commands: Vec<i32> = plugin.buttons.iter().map(|(id, _)| *id).collect();";
        let asked = "match plugin_toolbar_button_slot(&commands, cmd_id) {";
        let commands = add
            .find(counted)
            .expect("the cap no longer counts every plugin button")
            + counted.len();
        let slot = add
            .find(asked)
            .expect("`add_plugin_button` no longer asks the cap where a button goes");
        let make = add
            .find("new_button(")
            .expect("`add_plugin_button` no longer makes a button");
        assert!(
            commands <= slot && slot < make,
            "the cap must count every button and decide before a button is made"
        );
        assert!(
            !add[commands..slot].contains("let "),
            "something is rebound between counting the buttons and consulting the cap"
        );
        assert!(
            occurs_at_depth_one(&add, asked),
            "the cap is asked only under a condition, so some buttons go uncounted"
        );
        assert!(
            occurs_at_depth_one(
                &block_after(&add, "PluginToolbarButtonSlot::Existing(index) => {"),
                "return Ok("
            ),
            "a command that has a button no longer stops after replacing its image"
        );
        assert!(
            occurs_at_depth_one(
                &block_after(&add, "PluginToolbarButtonSlot::Full => {"),
                "return Err("
            ),
            "a full bar no longer refuses the button"
        );
        assert_eq!(
            toolbar.matches("buttons.push(").count(),
            1,
            "plugin buttons are recorded in some other number of places than one; the \
             cap counts the one list `add_plugin_button` pushes to"
        );
        assert!(
            add.contains("buttons.push("),
            "a plugin button is recorded somewhere besides `add_plugin_button`, past the cap"
        );
    }

    /// The Document Map's miniature must stay unfocusable, and the guard
    /// that keeps it so must not depend on a `with_state` borrow.
    ///
    /// Two properties, and both shipped broken once before this test
    /// existed. The miniature is a second Scintilla view bound to the
    /// *same editable document* as the editor, so focus on it means
    /// typing into the user's buffer with no visible caret
    /// (`CARETSTYLE_INVISIBLE`). Measured on the real app: Tab-cycling
    /// reached it and five keystrokes moved the document length.
    ///
    /// The first fix routed the guard through `with_state`, which is
    /// declined re-entrantly — and `makeFirstResponder:` *is* reachable
    /// from inside an outer borrow. A declined guard reads as "not the
    /// map" and **allows** the focus it exists to refuse, so it failed
    /// open and the bug reproduced unchanged. The borrow-free version is
    /// therefore load-bearing, not a tidy-up, and that is what the second
    /// assertion pins.
    ///
    /// A source scan because the failure needs a real window server and a
    /// real key-view loop, and because it fails by *absence* — nothing
    /// errors, focus simply lands somewhere it should not.
    #[test]
    fn the_docmap_miniature_cannot_take_keyboard_focus() {
        let win = include_str!("window.rs");
        let win = match win.find("#[cfg(test)]") {
            Some(i) => &win[..i],
            None => win,
        };
        let body = fn_body(win, "make_first_responder");
        assert!(
            body.contains("docmap::owns_view("),
            "`makeFirstResponder:` no longer consults `docmap::owns_view`, so the \
             Document Map's miniature can take Tab focus — and typing then edits \
             the shared document with no visible caret."
        );

        let map = include_str!("docmap.rs");
        let map = match map.find("#[cfg(test)]") {
            Some(i) => &map[..i],
            None => map,
        };
        assert!(
            !fn_body(map, "owns_view").contains("with_state("),
            "`docmap::owns_view` reads the window state again. That borrow is \
             declined re-entrantly on exactly the path this guard protects, and a \
             declined read reads as `false` — which *allows* the focus. Keep it on \
             the `PANEL_VIEW` thread-local."
        );

        // A floating dock group is a second window, and the main
        // window's override does not reach it — so the float window
        // class carries the same refusal.
        let dock = include_str!("dock.rs");
        let dock = match dock.find("#[cfg(test)]") {
            Some(i) => &dock[..i],
            None => dock,
        };
        assert!(
            fn_body(dock, "make_first_responder").contains("docmap::owns_view("),
            "the floating dock window no longer consults `docmap::owns_view`, so a \
             floated Document Map is a second route to typing into the shared \
             document with no visible caret."
        );
    }

    /// The workspace tree must sanitize what it *renders* and must never
    /// launch what it has not re-checked.
    ///
    /// Both halves are the bug DESIGN.md §7.4 records shipping on Win32:
    /// a file named `invoice\u{202E}fdp.exe` rendered as a `.pdf`, and the
    /// context menu's "Run by system" then handed the real `.exe` to
    /// `ShellExecuteW`. The defence is the value-vs-label split — the
    /// label is sanitized once, at insert, and no action ever derives a
    /// path from it — plus a `within_root` re-check at *click* time
    /// rather than at menu-build time.
    ///
    /// A source scan because neither property fails loudly: an
    /// unsanitized label looks like a filename, and a missing re-check
    /// only matters on a root change mid-menu. Both were verified against
    /// the live app as well — the rendered label comes back with U+FFFD
    /// where the override was, while the row's path keeps the real
    /// character.
    #[test]
    fn the_workspace_tree_sanitizes_labels_and_rechecks_before_launching() {
        let src = include_str!("workspace.rs");
        let src = match src.find("#[cfg(test)]") {
            Some(i) => &src[..i],
            None => src,
        };

        // Exactly one place turns a real filename into a label, so there
        // is one place to get it wrong.
        assert_eq!(
            src.matches("sanitize_filename_for_display(").count(),
            1,
            "the workspace tree must sanitize display names in exactly one place — \
             `insert_node`. A second call site is a second thing to forget."
        );
        assert!(
            fn_body(src, "insert_node").contains("sanitize_filename_for_display("),
            "`insert_node` no longer sanitizes the label, so a filename carrying a \
             bidi override can spoof its extension in the panel"
        );

        // Every action that opens or launches re-checks at click time.
        //
        // Matched on the **early-return gate** rather than on the bare
        // identifier, and that is not pedantry: the first version of this
        // assertion looked for `within_root(` anywhere in the body, and a
        // mutation that deleted the gate outright still passed, because
        // one *arm* of the same function happens to call it too. A guard
        // satisfied by a different call than the one it is guarding is
        // not a guard.
        for (function, gate) in [
            ("context_command", "if !within_root(&path) {"),
            ("activate_selected_row", "if !within_root(&path) {"),
        ] {
            assert!(
                fn_body(src, function).contains(gate),
                "`{function}` no longer opens with `{gate}`, so a root change \
                 between building the action and invoking it could reach a path \
                 outside the workspace"
            );
        }

        // And the one function that hands a path to the system is only
        // ever reached from a checked caller.
        assert!(
            fn_body(src, "open_in_default_app").contains("NSWorkspace"),
            "`open_in_default_app` no longer looks like the single launch site; \
             if launching moved, the `within_root` guards above may no longer \
             cover it"
        );
    }

    /// Every dockable panel `build_content` builds must be handed to the
    /// dock, which is what parents it.
    ///
    /// A view that is never parented is not an error anyone notices: it
    /// keeps its frame, reports `isHidden == false`, hands out its
    /// subviews, and answers every question a probe thinks to ask — it
    /// simply never draws. The workspace panel shipped exactly that way
    /// once (m4d), and only a screenshot would have caught it.
    ///
    /// The compiler covers the other half: `dock::DockHosts` carries one
    /// field per `DockPanel`, resolved by an exhaustive `match`, so a new
    /// panel variant that is not hosted fails to build. What the
    /// compiler cannot see is that `build_content` passes the *right
    /// views* into those fields, which is what this pins.
    #[test]
    fn every_panel_is_handed_to_the_dock() {
        let body = fn_body(production_src(), "build_content");
        let start = body
            .find("dock::DockHosts {")
            .expect("build_content no longer installs the dock");
        let end = body[start..].find('}').expect("unterminated DockHosts") + start;
        let hosts = &body[start..end];
        for (field, view) in [
            ("workspace", "workspace.container"),
            ("docmap", "docmap.container"),
            ("editor_cell", "editor_cell"),
            ("area", "dock_area"),
        ] {
            let expected = format!("{field}: {view}");
            assert!(
                hosts.contains(&expected),
                "`build_content` no longer hands `{view}` to the dock as `{field}` — that \
                 panel is built, stored and never drawn. A detached view still reports its \
                 frame, its subviews and `isHidden == false`, so nothing at runtime notices."
            );
        }
        // The editor cell is what the dock carves around, and the
        // permanent Scintilla views live inside it, in their columns —
        // never reparented.
        assert!(body.contains("editor_cell.addSubview(&columns.main.view)"));
        let panes = include_str!("panes.rs");
        let second = fn_body(panes, "add_second");
        assert!(second.contains("cell.addSubview(&column.view)"));
        assert!(second.contains("cell.addSubview(&splitter)"));
        let column = fn_body(panes, "new");
        assert!(column.contains("column.view.addSubview(&column.sci)"));
        assert!(column.contains("column.view.addSubview(&column.strip.container)"));
        assert!(body.contains("dock_area.addSubview(&editor_cell)"));
        assert!(body.contains("content.addSubview(&dock_area)"));
    }

    /// Unfold All's ceilings must not be defeated by the final reveal.
    ///
    /// `expandItem:expandChildren:YES` walks every reachable row and
    /// fires `outlineViewItemWillExpand:` for each — which is the lazy
    /// *loader*. So using it to reveal the result of a walk that stopped
    /// at a ceiling re-reads every folder the ceiling declined,
    /// recursively and synchronously, with no bound at all. Measured on a
    /// 340-directory tree with the folder ceiling lowered to 5: the
    /// correct reveal populates 20 directories, the recursive one
    /// populates all 341.
    ///
    /// A source scan because the failure is a *hang* on a pathological
    /// tree, which is exactly what no test suite wants to reproduce, and
    /// because the wrong call is the one that reads as obviously correct.
    #[test]
    fn the_unfold_reveal_cannot_re_enter_the_lazy_loader() {
        let src = include_str!("workspace.rs");
        let src = match src.find("#[cfg(test)]") {
            Some(i) => &src[..i],
            None => src,
        };
        assert!(
            !src.contains("expandItem_expandChildren("),
            "the workspace tree uses `expandItem:expandChildren:`, which fires \
             `outlineViewItemWillExpand:` for every row it reaches and so re-enters \
             `populate_if_needed` — defeating UNFOLD_MAX_FOLDERS/UNFOLD_MAX_ROWS \
             entirely. Reveal with `expand_populated`, which expands only folders \
             already read."
        );
        assert!(
            fn_body(src, "tick_unfold").contains("begin_reveal("),
            "the walk no longer hands off to the batched reveal phase"
        );

        // And the reveal itself must stay batched. Expanding 3 682
        // folders in one pass froze the app for 18 seconds — reported by
        // a user, and a freeze here blocks the editor and every other
        // tab, not just this panel. Both halves matter: the coalescing
        // (185× on its own) and the yielding.
        let reveal = fn_body(src, "tick_reveal");
        assert!(
            reveal.contains("beginUpdates()") && reveal.contains("endUpdates()"),
            "the reveal no longer coalesces its expansions — each `expandItem:` \
             recomputes the view's row array, so without this the cost is \
             quadratic in the tree (measured: 18s versus 97ms on 3 682 folders)"
        );
        assert!(
            reveal.contains("UNFOLD_TICK_BUDGET_MS"),
            "the reveal no longer yields on a time budget, so one tick can grow \
             without bound on a large tree"
        );
        assert!(
            reveal.contains("schedule_reveal_tick("),
            "the reveal no longer reschedules itself, so it would stop partway"
        );
    }

    /// The chrome layout must carve the dock area through the dock model
    /// on every pass, and must not position either dockable panel
    /// itself.
    ///
    /// The first half is what re-clamps a persisted band size against
    /// the live window — dropping it leaves the editor cell wherever the
    /// last carve put it while the window shrinks around it. The second
    /// is the ownership boundary: a `setFrame:` on a panel container
    /// from here would fight the group slot that hosts it, and would be
    /// wrong the moment the panel floats.
    #[test]
    fn the_layout_carves_the_dock_area_and_leaves_the_panels_to_it() {
        let src = include_str!("platform.rs");
        let src = match src.find("#[cfg(test)]") {
            Some(i) => &src[..i],
            None => src,
        };
        let body = fn_body(src, "relayout_chrome");
        assert!(
            body.contains("dock::layout_area("),
            "`relayout_chrome` no longer carves the dock area through \
             `dock::layout_area`, so a persisted band size is never re-clamped \
             against the live window and the editor cell can be starved on resize"
        );
        for forbidden in ["docmap.container", "workspace.container"] {
            assert!(
                !body.contains(forbidden),
                "`relayout_chrome` positions `{forbidden}` itself; the dock group that \
                 hosts the panel owns its frame, docked or floating"
            );
        }
        // And the editor cell's children are laid out against the
        // *cell*, not the window — a Bottom band sits between the two.
        assert!(
            body.contains("self.editor_cell.bounds()"),
            "`relayout_chrome` no longer lays the tab strip, editor and FIF dock out \
             inside the editor cell's bounds"
        );
    }

    /// The dock mechanism must never touch the two permanent Scintilla
    /// views, and must position floating windows outside its own borrow.
    ///
    /// The first is the reparenting carve-out to the single-view rule:
    /// the dock moves the Document Map's *container* between hosts and
    /// never the miniature inside it, so the module has no business
    /// naming either view. The second is the borrow discipline its docs
    /// state: `setFrame:display:` on a floating panel posts
    /// `windowDidResize:` synchronously, and that delegate mirrors the
    /// rect through `with_dock` — inside the borrow it would be declined
    /// on every reconcile, silently, and the model would hold the last
    /// rect the *user* dragged rather than the one just applied.
    #[test]
    fn the_dock_never_names_the_permanent_views_and_moves_floats_outside_its_borrow() {
        let src = include_str!("dock.rs");
        let src = match src.find("#[cfg(test)]") {
            Some(i) => &src[..i],
            None => src,
        };
        let code = code_only(src);
        assert!(code.len() > 10_000, "scanned only {} bytes", code.len());
        for forbidden in ["sci_view", "miniature", "scintilla_cocoa_new"] {
            assert!(
                !code.contains(forbidden),
                "dock.rs mentions `{forbidden}`: the dock hosts panel *containers* and must \
                 never reach the Scintilla views inside them"
            );
        }
        let body = fn_body(&code, "sync_floats");
        let borrow_ends = body
            .find(".unwrap_or_default()")
            .expect("sync_floats no longer snapshots the floats under the borrow");
        let applies = body
            .find("setFrame_display(")
            .expect("sync_floats no longer positions the floats");
        assert!(
            applies > borrow_ends,
            "sync_floats calls `setFrame:display:` inside the `with_dock` borrow; the \
             float delegate's mirror of that rect is then declined re-entrantly"
        );
        assert!(
            !fn_body(&code, "reconcile").contains("setFrame_display("),
            "reconcile positions a floating window under the dock borrow"
        );
    }

    /// A dock tab and a group caption must hold an owned reference to
    /// themselves for the span of their gesture.
    ///
    /// The reconcile a tab click or a caption drag triggers rebuilds the
    /// tab bar (or dismantles the whole group frame), sending
    /// `removeFromSuperview` to the very view whose `mouseDown:` is on
    /// the stack — and Objective-C dispatch does not retain the
    /// receiver. The tab strip records this as a use-after-free and
    /// keeps both guarantees, the owned reference and the act-after
    /// ordering; the dock must too. Found by the security audit of this
    /// module before it shipped.
    #[test]
    fn dock_gestures_retain_their_receiver() {
        let src = include_str!("dock.rs");
        let src = match src.find("#[cfg(test)]") {
            Some(i) => &src[..i],
            None => src,
        };
        for class in ["CaptionView", "TabView"] {
            let at = src
                .find(&format!("pub struct {class};"))
                .unwrap_or_else(|| panic!("no {class}"));
            let block_end = src[at..].find("\n);").expect("unterminated class block") + at;
            let body = fn_body(&src[at..block_end], "mouse_down");
            assert!(
                body.contains("let me = self.retain();"),
                "`{class}::mouseDown:` no longer retains its receiver for the gesture; the \
                 reconcile it triggers can free the view while this frame is still live"
            );
        }
    }

    /// A dock tab and a group caption must claim every point of
    /// themselves in `hitTest:`.
    ///
    /// Found by driving the app: a synthetic click at a tab's centre
    /// switched nothing, because the centre of an inactive tab is its
    /// `NSImageView`, which takes the mouse-down for its own drag-out
    /// behaviour and does nothing with it — so the tab's `mouseDown:`
    /// never ran. The caption's title label is the same hazard for the
    /// drag bar. A source scan because the failure is a dead click: no
    /// error, no wrong value, just a press that does nothing.
    #[test]
    fn dock_tabs_and_captions_claim_their_whole_area() {
        let src = include_str!("dock.rs");
        let src = match src.find("#[cfg(test)]") {
            Some(i) => &src[..i],
            None => src,
        };
        for class in ["CaptionView", "TabView"] {
            let at = src
                .find(&format!("pub struct {class};"))
                .unwrap_or_else(|| panic!("no {class}"));
            let block_end = src[at..].find("\n);").expect("unterminated class block") + at;
            let block = &src[at..block_end];
            assert!(
                block.contains("method_id(hitTest:)") && block.contains("claim_hit(self, point"),
                "`{class}` no longer overrides `hitTest:` through `claim_hit`, so a press \
                 on its image or label child is swallowed there and never reaches the \
                 gesture"
            );
        }
    }

    /// What a lookup answers once the delay is registered, and that this
    /// comes before the toolbar, the first view with a tooltip.
    #[test]
    fn the_tooltip_delay_is_shortened_at_launch() {
        use objc2_foundation::{NSString, NSUserDefaults};
        let key = NSString::from_str(super::TOOLTIP_DELAY_KEY);
        let defaults = NSUserDefaults::standardUserDefaults();
        let expected = if defaults.objectForKey(&key).is_some() {
            defaults.integerForKey(&key)
        } else {
            500
        };
        super::shorten_tooltip_delay();
        assert_eq!(defaults.integerForKey(&key), expected);
        let build = fn_body(include_str!("lib.rs"), "build_content");
        let shortened = build.find("\n    shorten_tooltip_delay();");
        assert!(
            shortened.is_some() && shortened < build.find("Toolbar::new("),
            "`build_content` no longer shortens the tooltip delay before it makes the toolbar"
        );
    }

    #[test]
    fn the_delegate_calls_activate_main_window() {
        let src = include_str!("delegate.rs");
        assert!(src.len() > 1_000, "source scan read too little to be real");
        assert!(
            src.contains("applicationDidFinishLaunching:"),
            "the delegate no longer implements applicationDidFinishLaunching:"
        );
        assert!(
            src.contains("activate_main_window"),
            "applicationDidFinishLaunching: no longer activates the window"
        );
        // And the floating dock groups: they are `hidesOnDeactivate`
        // panels, so one ordered front at restore — before the app has
        // ever been active — needs the activation to bring it back.
        assert!(
            fn_body(src, "did_become_active").contains("dock::order_floats_front"),
            "applicationDidBecomeActive: no longer re-orders the floating dock groups \
             front, so a float restored from session.xml stays hidden until something \
             else raises it"
        );
    }

    /// The Language menu's group marks must match on the **action** as
    /// well as the tag.
    ///
    /// A menu item's tag defaults to 0, which is `L_TEXT`'s own language
    /// id — so a submenu whose children are not language rows is marked
    /// for every buffer whose language is Normal Text, i.e. every
    /// untitled one. That is not hypothetical: adding the
    /// "User-Defined language" submenu, whose three items carry no tag,
    /// produced exactly this, and it was caught by driving the real app
    /// (`active_lang=Some(0)`, submenu ticked) rather than by the suite.
    ///
    /// A source scan because painting a mark needs a real `NSMenu` and
    /// a delegate callback AppKit makes only at display time.
    #[test]
    fn the_language_marks_match_the_action_not_only_the_tag() {
        let src = include_str!("menu.rs");
        let src = match src.find("#[cfg(test)]") {
            Some(i) => &src[..i],
            None => src,
        };
        assert!(src.len() > 5_000, "source scan read too little to be real");
        let body = fn_body(src, "mark_language_letter_groups");
        assert!(
            body.contains("child.action() == Some(sel!(codeppSetLanguage:))"),
            "`mark_language_letter_groups` matches on the tag alone again. Tag 0 is \
             `L_TEXT`, so any submenu holding a tagless item — the \"User-Defined \
             language\" submenu does — will tick for every untitled buffer."
        );
    }

    /// The loaded-UDL rows must be rebuilt *before* the marks are set.
    ///
    /// Both run from one `menuNeedsUpdate:`, and the order decides
    /// whether a UDL row added on this pass can carry the mark on the
    /// same pass. Reversed, the first open after a UDL is installed
    /// shows the row unmarked even when it is the active language.
    #[test]
    fn the_udl_rows_are_rebuilt_before_the_marks_are_set() {
        let src = include_str!("menu.rs");
        let src = match src.find("#[cfg(test)]") {
            Some(i) => &src[..i],
            None => src,
        };
        let body = fn_body(src, "menu_needs_update");
        let rebuild = body
            .find("rebuild_udl_rows(")
            .expect("`menuNeedsUpdate:` no longer rebuilds the loaded-UDL rows");
        let mark = body
            .find("mark_language_letter_groups(")
            .expect("`menuNeedsUpdate:` no longer refreshes the Language menu marks");
        assert!(
            rebuild < mark,
            "the Language menu marks are set before the UDL rows exist, so a row \
             added on this pass cannot be marked on it"
        );
    }

    /// `SCN_STYLENEEDED` must reach the UDL tokeniser.
    ///
    /// A UDL runs in `SCLEX_CONTAINER`, where Scintilla does no
    /// tokenising of its own — it asks the host. A backend that drops
    /// the notification renders every UDL buffer entirely unstyled, and
    /// nothing else misbehaves, so the symptom reads as "the UDL is
    /// broken" rather than "the host never answered".
    #[test]
    fn style_needed_drives_the_udl_tokeniser() {
        let src = production_src();
        let body = fn_body(src, "on_sci_notify_inner");
        assert!(
            body.contains("SCN_STYLENEEDED") && body.contains("udl::on_style_needed("),
            "`on_sci_notify_inner` no longer routes SCN_STYLENEEDED to the UDL \
             tokeniser, so UDL buffers render unstyled"
        );
    }

    /// The UDL paint must happen **after** the state borrow is released.
    ///
    /// Every `SCI_SETSTYLING` re-enters this backend's notification
    /// dispatch, and `with_state` declines a nested borrow rather than
    /// panicking — so painting inside the closure would silently skip
    /// each refresh those notifications drive. This backend has been
    /// caught by that contract three times already (m4a's Replace, the
    /// save-then-close gate, and the save-point marker), which is why it
    /// is pinned here rather than left to the comment.
    #[test]
    fn the_udl_paint_runs_outside_the_state_borrow() {
        let src = include_str!("udl.rs");
        let body = fn_body(src, "on_style_needed");
        let closure_end = body
            .find("});")
            .expect("`on_style_needed` no longer captures under a with_state closure");
        let paint = body
            .find("paint_style_needed(")
            .expect("`on_style_needed` no longer paints");
        assert!(
            paint > closure_end,
            "`on_style_needed` paints inside the `with_state` closure. Each \
             SCI_SETSTYLING re-enters the notification dispatch, where the held \
             borrow makes every refresh a silent no-op."
        );
    }

    /// ⇧⌘T must live on a **static** File-menu item.
    ///
    /// AppKit does not call `menuNeedsUpdate:` when it searches for a key
    /// equivalent, so a shortcut on a delegate-built item is dead until
    /// the user happens to open that menu once. Measured with a control:
    /// populated, the same synthetic ⇧⌘T resolves and opens a file;
    /// unpopulated it resolves to nothing on `NSMenu`'s own
    /// `performKeyEquivalent:`, on `NSApp::sendEvent`, and when posted.
    ///
    /// A source scan because the failure is *absence* — the command
    /// simply never runs — and observing it needs a real menu, a real
    /// key event and a populated recent-files list.
    #[test]
    fn the_restore_shortcut_is_not_on_a_delegate_built_item() {
        let src = include_str!("menu.rs");
        let src = match src.find("#[cfg(test)]") {
            Some(i) => &src[..i],
            None => src,
        };
        assert!(src.len() > 5_000, "source scan read too little to be real");
        assert!(
            fn_body(src, "add_recent_files_tail").contains("codeppRestoreRecentClosed:"),
            "Restore Recent Closed File left the File menu's static tail. Its ⇧⌘T \
             then only works after the menu has been opened once."
        );
        assert!(
            !fn_body(src, "rebuild_recent_region").contains("codeppRestoreRecentClosed:"),
            "Restore Recent Closed File is built by the menu delegate again, so its \
             ⇧⌘T is dead until the File menu is first opened."
        );
    }

    /// The recent-files rows must be removed *before* the state is read.
    ///
    /// Their tag is a list **index**, and `open_recent_at` resolves it
    /// against the live list at click time — so a row left in place when
    /// the read is declined could open a file other than the one it
    /// names. Ordering is the whole fix, and it is invisible at the call
    /// site: both orders compile, and both look right until the list
    /// changes under a declined rebuild. The Window and Language menus
    /// deliberately do the opposite, because their tags (a `Tab.id`, a
    /// language id) stay meaningful when stale.
    #[test]
    fn stale_recent_rows_are_cleared_before_the_state_is_read() {
        let src = include_str!("menu.rs");
        let src = match src.find("#[cfg(test)]") {
            Some(i) => &src[..i],
            None => src,
        };
        let body = fn_body(src, "rebuild_recent_region");
        let remove = body
            .find("menu.removeItemAtIndex(anchor)")
            .expect("`rebuild_recent_region` no longer removes the previous rows");
        let read = body
            .find("crate::recent_file_rows()")
            .expect("`rebuild_recent_region` no longer reads the recent-files list");
        assert!(
            remove < read,
            "`rebuild_recent_region` reads the state before clearing the old rows, so \
             a declined read leaves rows whose index tag can open the wrong file"
        );
    }

    /// The Style Configurator must apply the default style **before**
    /// re-applying the language.
    ///
    /// `apply_default_style` ends in `SCI_STYLECLEARALL`, which
    /// propagates the default over every other style index — wiping the
    /// lexer's per-style colours. `apply_lang` re-layers them. Reversed,
    /// the buffer comes back from the dialog rendered in one flat colour
    /// until something else happens to re-lex it, which is a plausible
    /// thing to get wrong when reordering and invisible in review.
    #[test]
    fn the_style_dialog_re_applies_the_language_after_the_default() {
        let src = include_str!("style_config.rs");
        let src = match src.find("#[cfg(test)]") {
            Some(i) => &src[..i],
            None => src,
        };
        assert!(src.len() > 2_000, "source scan read too little to be real");
        let body = fn_body(src, "show");
        let default = body
            .find("apply_default_style(")
            .expect("the Style Configurator no longer applies the default style");
        let lang = body
            .find("reapply_shown_langs(")
            .expect("the Style Configurator no longer re-applies the languages shown");
        assert!(
            default < lang,
            "the languages are applied before `apply_default_style`, so SCI_STYLECLEARALL wipes \
             the lexer colours it just restored and the buffer renders unstyled"
        );
    }

    /// The print view must be flipped.
    ///
    /// `Sci_Rectangle` has `top < bottom` with y increasing downward,
    /// and Scintilla's Cocoa surface is written against `SCIContentView`,
    /// which answers `isFlipped` YES and hands its context straight to
    /// `ScintillaCocoa::Draw`. An unflipped print view renders every page
    /// upside down — which no unit test can see, and which costs paper to
    /// discover.
    #[test]
    fn the_print_view_is_flipped() {
        let src = include_str!("print.rs");
        let src = match src.find("#[cfg(test)]") {
            Some(i) => &src[..i],
            None => src,
        };
        assert!(src.len() > 2_000, "source scan read too little to be real");
        assert!(
            fn_body(src, "is_flipped").contains("Bool::YES"),
            "the print view is no longer flipped, so Scintilla's y-down rectangles \
             render the page upside down"
        );
    }

    /// The print path must not use objc2's *checked* `CGContext`
    /// accessor.
    ///
    /// During a print preview AppKit makes a private
    /// `NSPrintPreviewGraphicsContext` current, which implements
    /// `CGContext` by forwarding — so `respondsToSelector:` answers YES
    /// and the send works, while `class_getInstanceMethod` finds
    /// nothing. objc2's generated accessor consults the latter under
    /// `debug_assertions` and panics before sending; the panic is caught
    /// at the callback boundary, so every preview page draws nothing
    /// while the page *count* stays right.
    ///
    /// That is the shape that hid it: release builds skip the
    /// verification and print correctly, so a PDF check and a
    /// release-build check both pass. It was found by a user running
    /// `cargo run`, which is the documented development workflow.
    #[test]
    fn the_print_path_sends_cg_context_unchecked() {
        let src = include_str!("print.rs");
        let src = match src.find("#[cfg(test)]") {
            Some(i) => &src[..i],
            None => src,
        };
        assert!(src.len() > 2_000, "source scan read too little to be real");
        // Comments stripped: this file's own docs discuss `.CGContext()`
        // and the accessor's old shape, and a scan that matched those
        // would flag itself — the same trap an m3c guard fell into by
        // matching an identifier inside a comment rather than the call.
        let code = code_only(src);
        assert!(
            !code.contains(".CGContext()"),
            "the print path uses objc2's checked `CGContext` accessor again. It panics \
             under debug_assertions against the preview's forwarding context, and the \
             caught panic renders every preview page blank."
        );
        for f in ["draw_page", "measure_page"] {
            assert!(
                fn_body(src, f).contains("current_cg_context("),
                "`{f}` no longer goes through `current_cg_context`"
            );
        }
        // The pointer is borrowed from the context, so the context has to
        // be a binding that outlives the drawing call. Handing it a
        // temporary compiles and dangles.
        assert!(
            !code.contains("current_cg_context(&NSGraphicsContext::"),
            "`current_cg_context` is being passed a temporary `NSGraphicsContext`. The \
             pointer it returns is borrowed from that context, which is dropped at the \
             end of the statement — leaving a dangling context for the draw."
        );
    }

    /// Scintilla's format cache must be released after a print run.
    ///
    /// `SCI_FORMATRANGEFULL(0, NULL)` frees what the measuring and
    /// drawing passes built up; `ScintillaDoc.html` §Printing states it as
    /// required after the last page. Leaking it is invisible until a long
    /// session has printed a few times.
    #[test]
    fn the_print_run_releases_the_format_cache() {
        let src = include_str!("print.rs");
        let src = match src.find("#[cfg(test)]") {
            Some(i) => &src[..i],
            None => src,
        };
        assert!(
            fn_body(src, "show").contains("release_format_cache("),
            "a print run no longer releases Scintilla's format cache"
        );
    }

    /// The font popup's label is sanitized and its value is read back by
    /// index, never from the title.
    ///
    /// A font face arrives from `styles.xml`, an ordinary file a user can
    /// be handed, so it is display text like any filename — this project
    /// has shipped three separate cases of hostile text reaching chrome
    /// unsanitized. But the face is *also* the functional value written
    /// back, so sanitizing in place would round-trip a hostile name as
    /// U+FFFD and quietly rewrite the user's stored font the first time
    /// they touched any other control. Hence the side table, the same
    /// value-vs-label split the workspace tree and the results dock use.
    #[test]
    fn the_font_popup_splits_its_label_from_its_value() {
        let src = include_str!("style_config.rs");
        let src = match src.find("#[cfg(test)]") {
            Some(i) => &src[..i],
            None => src,
        };
        assert!(src.len() > 2_000, "source scan read too little to be real");
        assert!(
            fn_body(src, "build_dialog").contains("sanitize_str_for_display("),
            "the font popup's titles are no longer sanitized, so a face name carrying \
             bidi controls renders reordered in the list"
        );
        let read = fn_body(src, "read_styles");
        assert!(
            read.contains("indexOfSelectedItem()") && !read.contains("titleOfSelectedItem()"),
            "the font face is read back from the popup's title again. The titles are \
             sanitized, so that rewrites the user's stored font to its U+FFFD form."
        );
    }

    /// A colour must be converted to sRGB before its components are read.
    ///
    /// `NSColorWell` hands back whatever space the picker produced —
    /// catalog and pattern colours among them — and `redComponent`
    /// raises an Objective-C exception for those. An ObjC exception
    /// crossing the FFI boundary is undefined behaviour, not a Rust
    /// panic `at_callback_boundary` could catch, so this is the
    /// difference between a fallback colour and an unexplained crash on
    /// a machine whose user picked from the Pencils palette.
    #[test]
    fn a_picked_colour_is_converted_before_its_components_are_read() {
        let src = include_str!("style_config.rs");
        let src = match src.find("#[cfg(test)]") {
            Some(i) => &src[..i],
            None => src,
        };
        let body = fn_body(src, "well_to_rgb");
        let convert = body
            .find("colorUsingColorSpace(")
            .expect("`well_to_rgb` no longer converts the picked colour's space");
        let read = body
            .find("redComponent()")
            .expect("`well_to_rgb` no longer reads the colour's components");
        assert!(
            convert < read,
            "`well_to_rgb` reads colour components before converting to sRGB; a catalog \
             or pattern colour then raises an ObjC exception across the FFI boundary"
        );
    }

    /// The colour scheme's two hazards, which no runtime test can see.
    ///
    /// The check that restyles the editor is queued, never run, from the
    /// appearance notification, which can arrive under a borrow of the
    /// window's state; and it is queued in the default run-loop mode
    /// only, so it never runs inside a modal or a tracked gesture. And
    /// every system colour is converted to sRGB before a component is
    /// read: a catalog or pattern colour raises an Objective-C exception
    /// from `redComponent`, which across the FFI boundary is undefined
    /// behaviour (the Style Configurator's `well_to_rgb` has the same
    /// rule, checked above).
    #[test]
    fn the_scheme_check_is_queued_in_the_default_mode_and_converts_its_colours() {
        let cut = |src: &'static str| match src.find("#[cfg(test)]") {
            Some(i) => &src[..i],
            None => src,
        };
        let hook = fn_body(
            include_str!("dropview.rs"),
            "view_did_change_effective_appearance",
        );
        assert!(
            hook.contains("crate::scheme::queue_check"),
            "the appearance notification no longer queues the scheme check"
        );
        assert!(
            !hook.contains("with_state") && !hook.contains("set_colour_scheme"),
            "the appearance notification restyles in place; it can arrive under a state borrow"
        );
        let scheme = cut(include_str!("scheme.rs"));
        let schedule = fn_body(scheme, "schedule");
        assert!(
            schedule.contains("NSDefaultRunLoopMode")
                && !schedule.contains("NSModalPanelRunLoopMode")
                && !schedule.contains("NSRunLoopCommonModes")
                && !schedule.contains("scheduledTimer"),
            "the scheme check is no longer queued in the default run-loop mode alone"
        );
        let srgb = fn_body(scheme, "srgb");
        let convert = srgb
            .find("colorUsingColorSpace(")
            .expect("`srgb` no longer converts the colour's space");
        let read = srgb
            .find("Component()")
            .expect("`srgb` no longer reads the colour's components");
        assert!(
            convert < read,
            "`srgb` reads colour components before converting to sRGB"
        );
        assert!(
            !fn_body(scheme, "resolve_colours").contains("Component()"),
            "`resolve_colours` reads a colour's components without going through `srgb`"
        );
    }

    /// `crates/ui_cocoa/src/plugin.rs`, cut at its own test module, with
    /// comments and string literals stripped ([`code_only`]).
    fn plugin_src() -> String {
        let src = include_str!("plugin.rs");
        let cut = src.find("#[cfg(test)]").unwrap_or(src.len());
        code_only(&src[..cut])
    }

    /// `crates/ui_cocoa/src/toolbar.rs`, cut at its first test module if
    /// it has one, with comments and string literals stripped
    /// ([`code_only`]).
    fn toolbar_src() -> String {
        let src = include_str!("toolbar.rs");
        let cut = src.find("#[cfg(test)]").unwrap_or(src.len());
        code_only(&src[..cut])
    }

    /// The `{ … }` block that `marker` introduces, braces included, by
    /// brace matching. `marker` must end in the `{` that opens the block.
    ///
    /// For asking what a block does *unconditionally* — pair it with
    /// [`occurs_at_depth_one`] — where a bare `contains` is satisfied by a
    /// `return` that sits under `if false` or in a closure.
    fn block_after(src: &str, marker: &str) -> String {
        assert!(
            marker.ends_with('{'),
            "`{marker}` must end at the block's opening brace"
        );
        let start = src.find(marker).unwrap_or_else(|| panic!("no `{marker}`"));
        let open = start + marker.len() - 1;
        let mut depth = 0usize;
        for (i, c) in src[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return src[open..=open + i].to_string();
                    }
                }
                _ => {}
            }
        }
        panic!("unterminated block after `{marker}`");
    }

    /// Whether `needle` occurs in `body` at brace depth 1 — i.e. as a
    /// statement of the function itself rather than inside a nested
    /// closure or block.
    ///
    /// The point of measuring depth rather than searching for the text
    /// is that both placements *compile* and both look right in a diff:
    /// the difference between calling a plugin inside a `with_state`
    /// closure and calling it after that closure returns is one level of
    /// indentation, and it decides whether the plugin's own re-entrant
    /// `NPPM_*` calls work or are silently declined.
    fn occurs_at_depth_one(body: &str, needle: &str) -> bool {
        depth_one_position(body, needle).is_some()
    }

    /// Where `needle` first occurs at brace depth 1 in `body`, measured
    /// as [`occurs_at_depth_one`] measures it. For asking that one
    /// statement comes before another, which a plain `find` cannot: it
    /// would also accept the later statement moved into a nested block
    /// or a closure.
    fn depth_one_position(body: &str, needle: &str) -> Option<usize> {
        let mut depth = 0usize;
        let bytes = body.as_bytes();
        for (i, c) in body.char_indices() {
            match c {
                '{' => depth += 1,
                '}' => depth = depth.saturating_sub(1),
                _ => {}
            }
            if depth == 1 && bytes[i..].starts_with(needle.as_bytes()) {
                return Some(i);
            }
        }
        None
    }

    /// Where `needle` sits as a statement of `body` itself, or a panic
    /// saying `what` went missing.
    fn statement_at(body: &str, needle: &str, what: &str) -> usize {
        depth_one_position(body, needle).unwrap_or_else(|| panic!("{what}"))
    }

    /// A plugin's `SendMessageW` reaches Scintilla only for the one
    /// handle the host actually owns.
    ///
    /// `scintilla_cocoa_send_message` casts its first argument to
    /// `ScintillaView*` and messages it, so forwarding an unvalidated
    /// pointer turns a plugin bug — or a hostile plugin — into a wild
    /// `objc_msgSend`. Win32 gets the equivalent protection for free
    /// (`SendMessage` to an unknown `HWND` returns 0 without
    /// dereferencing) and `ui_gtk` carries the same identity check for
    /// the same reason.
    ///
    /// A runtime test can show that *today's* code refuses a bogus
    /// pointer — and one was driven against the real app, returning 0 —
    /// but it cannot stop the check being removed later, because the
    /// symptom of removing it is a crash in someone else's process with
    /// someone else's plugin installed.
    #[test]
    fn an_unknown_handle_is_never_forwarded_to_scintilla() {
        let src = plugin_src();
        assert!(
            src.len() > 4_000,
            "scanned only {} bytes of plugin.rs; a clean result proves nothing",
            src.len()
        );
        // Exactly two sends: the same-thread one in `plugin_dispatch`
        // and the marshaled one in `send_sci_on_main`, which is only
        // ever reached *from* `plugin_dispatch` after the same check.
        let dispatch = fn_body(&src, "plugin_dispatch");
        let marshal = fn_body(&src, "send_sci_on_main");
        assert_eq!(
            src.matches("scintilla_cocoa_send_message(").count(),
            2,
            "plugin.rs sends to Scintilla from somewhere other than `plugin_dispatch` \
             and `send_sci_on_main`; every send must sit behind the \
             `is_known_scintilla` identity check"
        );
        assert_eq!(dispatch.matches("scintilla_cocoa_send_message(").count(), 1);
        assert_eq!(marshal.matches("scintilla_cocoa_send_message(").count(), 1);
        assert_eq!(
            src.matches("send_sci_on_main(").count(),
            2,
            "`send_sci_on_main` is called from somewhere other than `plugin_dispatch`"
        );
        let check = dispatch
            .find("is_known_scintilla(hwnd)")
            .expect("`plugin_dispatch` no longer identity-checks the handle it was given");
        // The check admits the host's own views and the views made for
        // plugins, and nothing else.
        let known = fn_body(&src, "is_known_scintilla");
        assert!(
            known.contains("is_valid_scintilla(hwnd) || is_plugin_scintilla(hwnd)")
                && known.matches("||").count() == 1,
            "`is_known_scintilla` must be exactly the host's views or a plugin's view"
        );
        let plugin_views = fn_body(&src, "is_plugin_scintilla");
        assert!(
            plugin_views.contains(".take(made)")
                && plugin_views.contains("PLUGIN_SCI_COUNT.load(Ordering::Acquire)"),
            "`is_plugin_scintilla` must read only the slots the count has published"
        );
        let send = dispatch
            .find("scintilla_cocoa_send_message(")
            .expect("`plugin_dispatch` no longer forwards to Scintilla at all");
        let hop = dispatch
            .find("send_sci_on_main(")
            .expect("`plugin_dispatch` no longer marshals a cross-thread SCI_*");
        assert!(
            check < send && check < hop,
            "`plugin_dispatch` forwards to Scintilla before checking the handle"
        );
    }

    /// A plugin's `SCI_*` reaches the `ScintillaView` on the main thread
    /// whichever thread it was sent from — and *only* from a worker does
    /// it take the `dispatch_sync` hop.
    ///
    /// Both halves are one-sided hazards. Dropping the affinity check
    /// sends `objc_msgSend` to an `NSView` from a plugin's worker thread
    /// (undefined, and usually a crash in someone else's process with
    /// someone else's plugin). Inverting it, or letting the marshal be
    /// reached from the main thread, is a `dispatch_sync` onto the queue
    /// the caller is standing on — which libdispatch detects and answers
    /// by aborting the process (measured: `SIGTRAP`, "`dispatch_sync`
    /// called on queue already owned by current thread"). The runtime
    /// half is the `cocoa_smoke` scenario, which needs a window server;
    /// this pins the shape on every runner.
    #[test]
    fn a_cross_thread_sci_message_is_marshaled_onto_the_main_queue() {
        let src = plugin_src();
        let dispatch = fn_body(&src, "plugin_dispatch");
        let direct = dispatch
            .find("scintilla_cocoa_send_message(")
            .expect("`plugin_dispatch` no longer sends to Scintilla directly");
        let gate = dispatch
            .find("if on_main_thread() {")
            .expect("`plugin_dispatch` no longer gates the direct send on `on_main_thread()`");
        let hop = dispatch
            .find("send_sci_on_main(")
            .expect("`plugin_dispatch` no longer marshals");
        assert!(
            gate < direct && direct < hop,
            "`plugin_dispatch` must send directly *inside* `if on_main_thread()` and \
             marshal in its `else`; found gate@{gate} direct@{direct} hop@{hop}"
        );
        let marshal = fn_body(&src, "send_sci_on_main");
        assert!(
            marshal.contains("DispatchQueue::main().exec_sync("),
            "`send_sci_on_main` no longer hops through `dispatch_sync` on the main queue"
        );
        assert!(
            !marshal.contains("with_state("),
            "`send_sci_on_main` takes the state borrow; a plugin sending SCI_* from \
             inside a `beNotified` that holds it would then be declined"
        );
        assert!(
            marshal.contains("assert!(") && marshal.contains("!on_main_thread()"),
            "`send_sci_on_main` no longer refuses to be called from the main thread"
        );
        assert!(
            !marshal.contains("debug_assert!("),
            "`send_sci_on_main`'s main-thread refusal is debug-only again; the misuse \
             it guards aborts a release build just the same, so the assert must be \
             unconditional to name the call site"
        );
        // The smoke-test surface rewrites the trust anchor the identity
        // check reads, so it must be `unsafe` to call and absent from a
        // release build. The attributes directly above the module are
        // what say so.
        let support = src
            .find("pub mod smoke_support")
            .expect("the smoke-test surface `smoke_support` is gone; cocoa_smoke needs it");
        let attrs: Vec<&str> = src[..support]
            .lines()
            .rev()
            .take_while(|l| l.trim_start().starts_with("#["))
            .collect();
        assert!(
            attrs.iter().any(|l| l.trim() == "#[cfg(debug_assertions)]"),
            "`smoke_support` is no longer compiled out of release builds; it rewrites \
             the handle-identity trust anchor and must not ship"
        );
        assert!(
            src.contains("pub unsafe fn arm_scintilla("),
            "`arm_scintilla` is a safe fn again; it rewrites `VALID_SCI` and must carry \
             an unsafe contract"
        );
        let affinity = fn_body(&src, "on_main_thread");
        assert!(
            affinity.contains("MainThreadMarker::new()") && !affinity.contains("with_state("),
            "`on_main_thread` must be `pthread_main_np` (via `MainThreadMarker`), not a \
             `with_state` read that a live borrow would decline"
        );
    }

    /// The smoke binary's hooks — `plugin::smoke_support`, which can
    /// rewrite the dispatcher's handle-identity trust anchor, and what it
    /// installs in the delivery path — are compiled under
    /// `cfg(debug_assertions)`, so what keeps them out of a shipped build
    /// is the profile it is built with leaving `debug-assertions` off. A
    /// comment in the workspace manifest says so; this holds it, in the
    /// manifest and in a checked-in `.cargo` config, for every profile but
    /// `dev` and `test`, whose builds do not ship.
    ///
    /// Strict by construction rather than a TOML parser: outside a `dev`
    /// or `test` table, anything that mentions `debug-assertions` must be
    /// the plain `debug-assertions = false`, so a dotted or quoted key, an
    /// inline table or a key at the root fails whatever it says, and no
    /// profile may inherit `dev` or `test`, which turn them on. What a
    /// build is given from outside the tree — `RUSTFLAGS`, `--config`,
    /// `CARGO_PROFILE_*` variables, a `.cargo` config above the
    /// workspace — is out of its reach.
    #[test]
    fn no_shipping_profile_turns_debug_assertions_on() {
        let check = |text: &str, origin: &str| {
            let mut table = String::new();
            for line in text.lines() {
                let line: String = line
                    .split('#')
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .collect();
                if line.starts_with('[') {
                    table = line;
                    continue;
                }
                // `[profile.<name>]`, or one of its `.package…` /
                // `.build-override` tables, which build with it.
                let profile = table
                    .strip_prefix("[profile.")
                    .and_then(|rest| rest.split(['.', ']']).next());
                if matches!(profile, Some("dev" | "test")) {
                    continue;
                }
                assert!(
                    !line.contains("debug-assertions") || line == "debug-assertions=false",
                    "`{line}` in {origin}'s `{table}` can turn debug-assertions on, which \
                     ships the smoke binary's hooks"
                );
                assert!(
                    !["dev", "test"].iter().any(|name| {
                        line.contains(&format!("inherits=\"{name}\""))
                            || line.contains(&format!("inherits='{name}'"))
                    }),
                    "`{line}` in {origin}'s `{table}` inherits debug-assertions from a \
                     development profile"
                );
            }
        };
        let manifest = include_str!("../../../Cargo.toml");
        check(manifest, "Cargo.toml");
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for config in [".cargo/config.toml", ".cargo/config"] {
            if let Ok(text) = std::fs::read_to_string(root.join(config)) {
                check(&text, config);
            }
        }
        // Sanity: a manifest read wrongly must not let this pass vacuously.
        assert!(
            manifest.contains("[profile.release]") && manifest.matches("[profile.").count() >= 2,
            "the workspace manifest no longer has the profiles this reads"
        );
    }

    /// A plugin is called with **no** `with_state` borrow held.
    ///
    /// `with_state` declines a re-entrant borrow rather than panicking,
    /// so calling a plugin from inside one does not fail loudly: every
    /// `NPPM_*` the plugin sends back simply returns 0, and the plugin
    /// concludes the host does not support the message. The lookup
    /// therefore takes a short borrow, drops it, and calls outside.
    ///
    /// Both placements compile and both read correctly in a diff, which
    /// is why this is pinned by depth rather than by eye.
    #[test]
    fn a_plugin_command_runs_outside_the_state_borrow() {
        let src = plugin_src();
        let body = fn_body(&src, "on_plugin_command");
        assert!(
            body.contains("with_state("),
            "`on_plugin_command` no longer looks the command up through the shell"
        );
        assert!(
            occurs_at_depth_one(&body, "let _ = catch_unwind("),
            "`on_plugin_command` calls the plugin from inside a nested closure — if that \
             is the `with_state` closure, every re-entrant NPPM_* call the plugin makes \
             is silently declined"
        );
    }

    /// Queued `NPPN_*` notifications are delivered after the drain's
    /// borrow has been dropped, for the same reason as above: a plugin's
    /// `beNotified` routinely calls back into `NPPM_*`.
    #[test]
    fn notifications_are_delivered_outside_the_drain_borrow() {
        let body = fn_body(production_src(), "drain_shell");
        assert!(
            occurs_at_depth_one(&body, "plugin::deliver_notifications();"),
            "`drain_shell` no longer delivers plugin notifications at statement level; \
             inside the `with_state` closure they would be declined"
        );
    }

    /// A language picked from the menu reaches the plugins as soon as it
    /// is made: through the shell's shared setter, which queues
    /// `NPPN_LANGCHANGED`, then a drain once the state borrow has ended.
    /// Each of these is a placement no runtime test can see. A drain
    /// moved into the borrow compiles and is declined; a hand-rolled
    /// re-lex compiles and tells the plugins nothing, which is how this
    /// menu went without the notification until Phase 5. `ui_gtk` pins
    /// its menu the same way.
    #[test]
    fn a_language_pick_is_announced_to_plugins_at_once() {
        let body = fn_body(&code_only(production_src()), "apply_language");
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
            "deliver through `drain_shell`, which waits while a nested loop holds the \
             freeze and stops once the quit has begun"
        );
        // `all_production_code` cuts each file at its first test module, so
        // a caller placed after one is not counted; none is today.
        assert_eq!(
            all_production_code().matches("set_active_lang(").count(),
            1,
            "a second caller of the shell's setter must deliver what it queues too; \
             route it through `apply_language`"
        );
    }

    /// A plugin's crash ends the process here, so the session is saved
    /// right before plugin code runs for the user, and the plugin that
    /// ended the last Code++ is asked about before any is loaded.
    #[test]
    fn a_plugins_crash_costs_little_and_is_asked_about_first() {
        let src = plugin_src();
        for (function, gate, runs) in [
            (
                "on_plugin_command",
                "if codepp_plugin_host::calling_plugin().is_none() && !crate::DrainFreeze::active() {",
                "cmd.run()",
            ),
            (
                "load_pending_plugins",
                "if with_state(|st| st.shell.has_plugin_load_to_start()).unwrap_or(false) {",
                "load_plugins_where(",
            ),
        ] {
            let body = code_only(&fn_body(&src, function));
            assert!(
                block_after(&body, gate).contains("crate::save_session_now();"),
                "{function} no longer saves the session"
            );
            assert!(
                body.find(gate) < body.find(runs),
                "{function} saves too late"
            );
        }
        let loads = code_only(&fn_body(&src, "load_pending_plugins"));
        assert!(block_after(&loads, "if crate::DrainFreeze::active() {").contains("return;"));
        let install = code_only(&fn_body(include_str!("plugin_crash.rs"), "install"));
        let taken = install.find("take_crashed_plugin(&marker)");
        assert!(taken.is_some() && taken < install.find("set_crash_marker(&marker, &plugins);"));
        let launched = code_only(&fn_body(
            include_str!("delegate.rs"),
            "did_finish_launching",
        ));
        let asked = launched.find("crate::plugin_crash::install,");
        assert!(asked.is_some() && asked < launched.find("crate::plugin::restore_panel_plugins,"));
        let asks = code_only(&fn_body(include_str!("plugin_crash.rs"), "asks_to_disable"));
        assert!(asks.contains("alert.window().setInitialFirstResponder(Some(&keep));"));
        assert!(
            asks.find("let keep = alert.addButtonWithTitle(") < asks.rfind("addButtonWithTitle(")
        );
    }

    /// Nothing is `dlopen`ed at startup.
    ///
    /// DESIGN.md §8 makes this a hard constraint — "zero plugins loaded
    /// until first user interaction touches them" — and §6.4 puts the
    /// load on the first Plugins-menu open. `run` therefore calls
    /// `discover`, which records paths and maps nothing.
    ///
    /// **The guard is on the call site, not on `run`'s body**, and the
    /// difference is not pedantry: the first version of this test
    /// asserted that `run` does not mention the loader,
    /// and a mutation that moved the load one helper function away
    /// passed it cleanly. Pinning the number of call sites in the whole
    /// crate — and which functions own them — closes that, because any
    /// new path to the loader is a call site wherever it is hidden.
    ///
    /// There are **two** permitted triggers, both first-user-interaction
    /// per §6.4: the first Plugins-menu open (`ensure_loaded_and_rebuild`)
    /// and a plugin hotkey (`fire_plugin_chord`) — a cached shortcut
    /// firing before its plugin is loaded is the very case the
    /// `shortcuts.xml` cache exists to serve, and loading in response
    /// is exactly the lazy-load §6.4 describes. Neither is on `run`'s
    /// startup path, which is the property that actually matters.
    ///
    /// And **one** startup pass, the exception §8 names: the plugins a
    /// restored dock panel belongs to (`restore_panel_plugins`), loaded
    /// from the application delegate once the app runs, never from `run`,
    /// and through the scoped loader, which admits nothing else. So the
    /// loader proper is pinned too — its two callers, and the one place
    /// the scope that loads at startup is asked for.
    #[test]
    fn startup_discovers_plugins_without_loading_them() {
        assert!(
            fn_body(production_src(), "run").contains("plugin::discover();"),
            "startup no longer discovers plugins, so the Plugins menu has nothing to load"
        );
        assert!(
            !fn_body(production_src(), "run").contains("load_pending_plugins("),
            "run() maps plugins at startup; loading must stay on first user interaction"
        );
        // Count across the *whole crate*, not just plugin.rs: the
        // hotkey path is reached from a keyDown-monitor closure that
        // lives in lib.rs, so a future edit could inline the load
        // there, one file away from where a plugin.rs-only scan looks.
        assert_eq!(
            all_production_code()
                .matches("load_pending_plugins()")
                .count(),
            // Two triggers, plus the definition itself.
            3,
            "plugin dylibs are mapped from an unexpected place; the only permitted \
             triggers are the first Plugins-menu open and a plugin hotkey \
             (DESIGN.md §6.4, §8)"
        );
        let src = plugin_src();
        assert!(
            fn_body(&src, "ensure_loaded_and_rebuild").contains("load_pending_plugins()"),
            "the menu's lazy-load handler no longer loads plugins"
        );
        assert!(
            fn_body(&src, "fire_plugin_chord").contains("load_pending_plugins()"),
            "the plugin-hotkey path no longer lazy-loads; a cached shortcut would \
             be dead until the user opened the Plugins menu"
        );

        let all = all_production_code();
        assert_eq!(
            all.matches("load_plugins_where(").count(),
            // The three load functions, plus the definition itself.
            4,
            "the scoped loader has a caller beyond the lazy triggers, the \
             startup restore and the lexer plugins' pass after the first paint"
        );
        assert!(
            fn_body(&src, "load_lexer_plugins")
                .contains("load_plugins_where(LoadScope::LexerPlugins)"),
            "the lexer plugins' pass no longer limits itself to lexer plugins"
        );
        assert_eq!(
            all.matches("next_lexer_plugin_to_load").count(),
            1,
            "the lexer plugins' scope is asked for somewhere other than the scoped loader"
        );
        assert!(
            fn_body(&src, "load_pending_plugins").contains("load_plugins_where(LoadScope::All)"),
            "the lazy triggers no longer load through the scoped loader"
        );
        assert!(
            fn_body(&src, "restore_panel_plugins")
                .contains("load_plugins_where(LoadScope::RestoredPanels)"),
            "the startup restore no longer limits itself to restored panels' plugins"
        );
        assert_eq!(
            all.matches("next_restored_panel_plugin_to_load").count(),
            1,
            "the startup scope is asked for somewhere other than the scoped loader"
        );
        assert_eq!(
            all.matches("restore_panel_plugins").count(),
            // The definition, and the delegate's one call.
            2,
            "the startup restore is reached from somewhere other than the delegate"
        );
        let delegate = code_only(include_str!("delegate.rs"));
        assert!(
            fn_body(&delegate, "did_finish_launching")
                .contains("crate::plugin::restore_panel_plugins"),
            "the startup restore is no longer run once the application has launched"
        );
        assert!(
            !fn_body(production_src(), "run").contains("restore_panel_plugins"),
            "run() restores plugin panels before the run loop — before the \
             window can be ordered front"
        );
    }

    /// Every plugin-supplied string that reaches chrome is sanitized.
    ///
    /// A plugin's `getName()`, its `FuncItem` labels and a loader error
    /// naming a file are all attacker-influenceable text rendered in
    /// menus and in a dialog — the same class as filenames, and the
    /// class DESIGN.md §7.4 records three prior incidents of.
    #[test]
    fn plugin_supplied_chrome_text_is_sanitized() {
        let src = plugin_src();
        for (func, what) in [
            ("funcitem_label", "a plugin's menu item labels"),
            ("rebuild_menu", "a plugin's own name in the Plugins menu"),
            (
                "show_plugin_manager",
                "the Plugin Manager's name and status columns",
            ),
        ] {
            assert!(
                fn_body(&src, func).contains("sanitize_str_for_display("),
                "`{func}` no longer sanitizes {what}"
            );
        }
    }

    /// A recent-files label is a path, and a path is attacker-influenced
    /// display text. Same value-vs-label split as the workspace tree and
    /// the Find-in-Files dock: the row's *functional* value is its index,
    /// carried in the tag, and is never parsed back out of the label.
    #[test]
    fn recent_file_labels_are_sanitized() {
        let src = production_src();
        assert!(
            fn_body(src, "recent_file_rows").contains("sanitize_str_for_display("),
            "recent-files menu labels are no longer sanitized, so a filename \
             carrying bidi controls renders reordered in the File menu"
        );
    }

    /// `crates/ui_cocoa/src/dock.rs`, cut at its own test module.
    fn dock_src() -> String {
        let src = include_str!("dock.rs");
        let cut = src.find("#[cfg(test)]").unwrap_or(src.len());
        code_only(&src[..cut])
    }

    /// The argument text of every `with_dock(…)` call in `src`, by paren
    /// matching. `src` must already have had its comments and string
    /// contents removed ([`code_only`]); a character literal is stepped
    /// over, so `'('` cannot unbalance the count, while a lifetime —
    /// `'static`, which has no closing quote two characters on — is not
    /// mistaken for one.
    fn with_dock_arguments(src: &str) -> Vec<String> {
        let bytes = src.as_bytes();
        let mut out = Vec::new();
        for (at, _) in src.match_indices("with_dock(") {
            let open = at + "with_dock".len();
            let mut depth = 0usize;
            let mut i = open;
            while i < bytes.len() {
                match bytes[i] {
                    b'\'' if bytes.get(i + 2) == Some(&b'\'') => i += 2,
                    b'\''
                        if bytes.get(i + 1) == Some(&b'\\') && bytes.get(i + 3) == Some(&b'\'') =>
                    {
                        i += 3;
                    }
                    b'(' => depth += 1,
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            out.push(src[open..i.min(src.len())].to_owned());
        }
        out
    }

    /// What bounds the `DMN_*` round trip is an ordering no unit test can
    /// see: what a plugin is owed is *recorded* under the dock borrow, in
    /// `panel_notices`, and only then sent, with no borrow held, by
    /// `plugin::deliver_dock_notices`. A handler that shows or hides a
    /// panel reconciles again from inside the send; if the record were
    /// written after the send, that nested pass would find the change
    /// untold and send it again, from inside which the next pass would do
    /// the same. The twin of the Win32 and GTK tests of the same name.
    #[test]
    fn the_container_is_recorded_before_the_notification_is_sent() {
        let dock = dock_src();
        let apply = fn_body(&dock, "apply_layout");
        assert!(
            apply.contains("notify_plugin_panels();"),
            "the reconcile no longer tells the plugins"
        );
        let notify = fn_body(&dock, "notify_plugin_panels");
        let record = notify
            .find("with_dock(panel_notices)")
            .expect("the plugins' records are no longer written under the dock borrow");
        let send = notify
            .find("deliver_dock_notices(notices)")
            .expect("the notices are no longer sent");
        assert!(record < send, "the send now precedes the record");

        let notices = fn_body(&dock, "panel_notices");
        let squashed: String = notices.split_whitespace().collect();
        assert!(
            squashed.contains("entry.told.update("),
            "panel_notices no longer writes the record"
        );
        assert!(
            !notices.contains("deliver_dock_notices") && !notices.contains(".send("),
            "panel_notices sends while the dock borrow is live"
        );
        let deliver = fn_body(&plugin_src(), "deliver_dock_notices");
        assert!(
            !deliver.contains(".told"),
            "the record moved into the send loop, after the send it must precede"
        );
    }

    /// One delivery applies both shared rules for a notice queue:
    /// `codepp_plugin_host::docking::MAX_NOTICES_PER_DELIVERY` stops
    /// plugins whose handlers keep changing the layout from holding the
    /// UI thread, and a notice that waited behind a handler is checked
    /// again before it goes out, by the shared `still_applies`. The rules
    /// are unit-tested where they live; what only a scan can see here is
    /// that this backend still calls them, and in the order that makes
    /// them work — the smoke scenarios that would notice otherwise are
    /// display-gated. The latch that keeps a handler's re-entry one level
    /// deep is pinned with them, its check and its raising both. Matched
    /// as squashed whole statements, the latch through the cap as one
    /// run, so a copy of the rule or of the number, a condition weakened
    /// around the call, the latch not raised, the count not advanced or
    /// advanced outside the loop, or the check moved after the send all
    /// fail; the rule's call is matched without its closing parenthesis,
    /// so a rustfmt reflow that adds a trailing comma does not. The twin
    /// of `ui_gtk`'s test of the same name.
    #[test]
    fn the_delivery_applies_the_shared_cap_and_staleness_rule() {
        let plugin = plugin_src();
        let deliver: String = fn_body(&plugin, "deliver_dock_notices")
            .split_whitespace()
            .collect();
        let queued = deliver
            .find("queue_dock_notices(notices);")
            .expect("the notices no longer go through the bounded queue");
        let capped = deliver
            .find(concat!(
                "ifDOCK_NOTICES_DELIVERING.with(Cell::get){return;}",
                "let_delivering=crate::FlagGuard::set(&DOCK_NOTICES_DELIVERING);",
                "letmuttaken=0usize;",
                "whileletSome(notice)=DOCK_NOTICES.with(|q|q.borrow_mut().pop_front()){",
                "taken+=1;",
                "iftaken>codepp_plugin_host::docking::MAX_NOTICES_PER_DELIVERY{",
            ))
            .expect(
                "the latch, its raising, the count or the shared cap is gone from the delivery, \
                 or out of order",
            );
        let checked = deliver
            .find("if!crate::dock::notice_still_applies(&notice){continue;}")
            .expect("a notice that waited behind a handler is no longer checked before it is sent");
        let sent = deliver
            .find("send_dock_notification(")
            .expect("the delivery no longer sends the notices");
        assert!(queued < capped, "the notices are queued after the latch");
        assert!(
            capped < checked && checked < sent,
            "a notice is sent before it is checked"
        );
        let queue: String = fn_body(&plugin, "queue_dock_notices")
            .split_whitespace()
            .collect();
        assert!(
            queue.contains(
                "letroom=codepp_plugin_host::docking::MAX_NOTICES_PER_DELIVERY.saturating_sub(q.len());"
            ) && queue.contains("q.extend(notices.into_iter().take(room));"),
            "the queue is no longer bounded by what one delivery may send"
        );
        let applies: String = fn_body(&dock_src(), "notice_still_applies")
            .split_whitespace()
            .collect();
        assert!(
            applies.contains(".any(|p|p.live()&&p.serial==notice.serial);"),
            "a notice is no longer matched to the registration it was raised for"
        );
        assert!(
            applies.contains(
                "live&&codepp_plugin_host::docking::still_applies(&d.layout,notice.panel,notice.code"
            ),
            "the staleness check no longer applies the shared rule to a registration that stands"
        );
        // The bound holds only while the queue has one way in: no code but
        // the delivery and the bounded queue touches it, whatever the call
        // — `with`, `with_borrow_mut`, `take`, a reference taken to it. So
        // every mention of the queue's own name counts, as a whole word:
        // not `SENT_DOCK_NOTICES` or `DOCK_NOTICES_DELIVERING`. The smoke
        // binary's support code is compiled into debug builds, and so into
        // this text: it is cut out first, and held to reading the queue.
        let uses = |text: &str| -> Vec<usize> {
            let word = |c: char| c == '_' || c.is_alphanumeric();
            text.match_indices("DOCK_NOTICES")
                .map(|(at, _)| at)
                .filter(|&at| {
                    !text[..at].chars().next_back().is_some_and(word)
                        && !text[at + "DOCK_NOTICES".len()..]
                            .chars()
                            .next()
                            .is_some_and(word)
                })
                .collect()
        };
        let smoke = block_after(&plugin, "pub mod smoke_support {");
        let production = plugin.replacen(&smoke, "", 1);
        // Its declaration, and the two functions allowed to touch it.
        assert_eq!(
            uses(&production).len(),
            1 + uses(&fn_body(&plugin, "deliver_dock_notices")).len()
                + uses(&fn_body(&plugin, "queue_dock_notices")).len(),
            "something other than the delivery and the bounded queue touches the queue"
        );
        assert!(
            uses(&smoke).into_iter().all(|at| {
                smoke[at..]
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .take("DOCK_NOTICES.with(|q|q.borrow()".len())
                    .eq("DOCK_NOTICES.with(|q|q.borrow()".chars())
            }),
            "the smoke binary's support code changes the queue"
        );
    }

    /// A queued notice is matched to the registration it was raised for
    /// by serial (`notice_still_applies`), which holds only while no two
    /// registrations share one: each registration takes the next value
    /// and keeps it, nothing else touches the counter, and the notices
    /// carry their registration's own. The smoke scenario forges a
    /// predecessor's notice and sees it refused; this pins the serials
    /// where it does not run. The twin of `ui_gtk`'s test of the same
    /// name.
    #[test]
    fn a_notice_names_the_registration_it_was_raised_for() {
        // Whether the struct literal `literal` opens in `text` sets its
        // `serial` field from a binding of that name.
        let keeps_serial = |text: &str, literal: &str| {
            text.split(literal)
                .nth(1)
                .and_then(|rest| rest.split('}').next())
                .is_some_and(|fields| {
                    fields
                        .split(',')
                        .any(|field| field == "serial" || field == "serial:serial")
                })
        };
        let dock = dock_src();
        let register: String = fn_body(&dock, "register_plugin_panel")
            .split_whitespace()
            .collect();
        assert!(
            register
                .contains("letserial=NEXT_REGISTRATION.with(|next|next.replace(next.get()+1));"),
            "a registration no longer takes the next serial"
        );
        assert!(
            keeps_serial(&register, "PluginPanel{"),
            "a registration no longer keeps the serial it took"
        );
        // Its declaration and that one allocation.
        assert_eq!(
            dock.matches("NEXT_REGISTRATION").count(),
            2,
            "something other than a registration touches the serial counter"
        );
        let notices: String = fn_body(&dock, "panel_notices").split_whitespace().collect();
        assert!(
            notices.contains("(entry.panel,entry.handle,entry.caller,entry.serial)")
                && keeps_serial(&notices, "DockNotice{"),
            "the notices no longer carry their registration's serial"
        );
    }

    /// Once the quit has begun no plugin is told anything more about its
    /// panels, whichever way a notification would have gone. The sender
    /// itself refuses — every `DMN_*` goes out through it — and its
    /// callers stop sooner: nothing new is raised, the rest of a delivery
    /// already under way is dropped unsent, and a panel closed meanwhile
    /// sends no `DMN_CLOSE`. The smoke scenario drives the behaviour, and
    /// with the sender's backstop in place it cannot see any one of the
    /// others go; this pins each, and runs where the smoke binary does
    /// not. The twin of `ui_gtk`'s test of the same name.
    #[test]
    fn no_dock_notice_reaches_a_plugin_once_the_quit_has_begun() {
        let notify: String = fn_body(&dock_src(), "notify_plugin_panels")
            .split_whitespace()
            .collect();
        let gate = notify
            .find("ifcrate::quitting(){return;}")
            .expect("plugins are told about their panels after the quit has begun");
        let record = notify
            .find("with_dock(panel_notices)")
            .expect("the plugins' records are no longer written");
        assert!(gate < record, "the quit gate comes after the telling");

        let plugin = plugin_src();
        let deliver: String = fn_body(&plugin, "deliver_dock_notices")
            .split_whitespace()
            .collect();
        let popped = deliver
            .find("whileletSome(notice)=DOCK_NOTICES.with(|q|q.borrow_mut().pop_front()){")
            .expect("the delivery no longer drains the queue");
        let stopped = deliver
            .find("ifcrate::quitting(){DOCK_NOTICES.with(|q|q.borrow_mut().clear());break;}")
            .expect("a delivery under way no longer stops once the quit has begun");
        let sent = deliver
            .find("send_dock_notification(")
            .expect("the delivery no longer sends the notices");
        assert!(
            popped < stopped && stopped < sent,
            "the quit is checked outside the loop, or after the send"
        );

        let close: String = fn_body(&plugin, "close_plugin_panel")
            .split_whitespace()
            .collect();
        assert!(
            close.contains("if!DMN_CLOSE_ACTIVE.with(Cell::get)&&!crate::quitting(){"),
            "a panel closed once the quit has begun still sends DMN_CLOSE"
        );

        let sender: String = fn_body(&plugin, "send_dock_notification")
            .split_whitespace()
            .collect();
        assert!(
            sender.starts_with("{ifcrate::quitting(){return;}"),
            "the sender no longer refuses, first thing, once the quit has begun"
        );
        for after in ["smoke_sent(", "target.send("] {
            assert!(
                sender.contains(after),
                "the sender no longer reaches `{after}`"
            );
        }

        assert!(
            fn_body(production_src(), "quitting").contains("QUITTING.with(Cell::get)"),
            "`quitting` no longer reads the flag `quit` raises"
        );
    }

    /// A group moved or resized outside the model's arrangement — the
    /// window, a chrome band or a splitter resized, a float moved by
    /// AppKit — owes its plugin panels a `DMN_FLOATDROPPED`, and the two
    /// places that learn of it must not send it: `place_children` runs
    /// under the dock borrow and usually inside a `with_state` one, where
    /// a plugin's `NPPM_*` would be declined, and both run at every step
    /// of a live resize. They queue the check, and the check waits for the
    /// run loop's default mode — not the main dispatch queue, whose blocks
    /// run inside event tracking too, so a plugin would be told at every
    /// step of the drag.
    #[test]
    fn geometry_changes_queue_the_placement_check_and_never_notify() {
        let dock = dock_src();
        for hook in ["place_children", "on_float_configured"] {
            let body = fn_body(&dock, hook);
            assert!(
                body.contains("schedule_placement_check();"),
                "{hook} no longer queues the placement check"
            );
            for sends in [
                "notify_plugin_panels",
                "deliver_dock_notices",
                "panel_notices",
            ] {
                assert!(
                    !body.contains(sends),
                    "{hook} tells the plugins itself (`{sends}`)"
                );
            }
        }
        let schedule = fn_body(&dock, "schedule_placement_check");
        assert!(
            schedule.contains("NSDefaultRunLoopMode") && schedule.contains("performInModes_block"),
            "the placement check no longer waits for the default run-loop mode"
        );
        assert!(
            !schedule.contains("DispatchQueue") && !schedule.contains("exec_async"),
            "the placement check runs from the main dispatch queue, inside event tracking"
        );
        assert!(
            schedule.contains("notify_plugin_panels"),
            "the placement check no longer tells the plugins"
        );
    }

    /// Code holding the dock borrow never calls `with_state` — the rule
    /// the dock module's docs give for keeping the two `RefCell`s from
    /// deadlocking on each other. Checks every argument handed to
    /// `with_dock`, closure or function name; the body of a function
    /// passed by name is not followed, so it keeps the same rule by hand.
    /// The twin of `ui_gtk`'s test of the same name.
    #[test]
    fn nothing_under_the_dock_borrow_asks_for_the_state() {
        let arguments = with_dock_arguments(&dock_src());
        assert!(
            arguments.len() > 20,
            "found only {} `with_dock` calls: the scan is not reading the module",
            arguments.len()
        );
        for argument in &arguments {
            assert!(
                !argument.contains("with_state"),
                "a `with_dock` call asks for the state under the dock borrow: {argument}"
            );
        }
        // The scanner itself: a call whose argument asks for the state is
        // found, and a character literal does not end the argument early.
        let sample = code_only("with_dock(|d| { let c = ')'; with_state(|st| st.x) });");
        let found = with_dock_arguments(&sample);
        assert_eq!(found.len(), 1);
        assert!(
            found[0].contains("with_state"),
            "the scanner lost the argument: {found:?}"
        );
    }

    /// A refused registration logs the plugin's two strings as the chrome
    /// would draw them — the twin of the Win32 and GTK tests of the same
    /// name, which say why.
    #[test]
    fn a_refused_registration_is_logged_sanitized() {
        let flat = plugin_src()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for (field, sanitized) in [
            (
                "module",
                "codepp_shell::sanitize_str_for_display(&params.module_name)",
            ),
            (
                "panel",
                "codepp_shell::plugin_dock_title(&params.name, &params.module_name)",
            ),
        ] {
            assert!(
                flat.contains(&format!("{field} = {sanitized}")),
                "the refusal log's {field} field is not sanitized"
            );
        }
        assert!(
            !flat.contains("= params.name") && !flat.contains("= params.module_name"),
            "a log field records the plugin's raw text"
        );
    }

    /// The quit's order is the saved session's integrity: the UI state is
    /// captured and the dock layout pinned *before* the plugins hear they
    /// are shutting down — so one that hides its panel from
    /// `NPPN_SHUTDOWN` does not change what the next start restores — and
    /// the session is written after. `applicationWillTerminate:` runs it
    /// first, while the state is still installed, and the close button
    /// reaches it through `terminate:` rather than by closing the window.
    /// None of it changes a type, so none of it would fail to compile.
    #[test]
    fn the_quit_pins_the_layout_before_the_plugins_hear_of_it() {
        let src = production_src();
        let quit = fn_body(src, "quit");
        // Each step's whole call, so two steps merged into one boundary —
        // where a panic in the first would skip the second — fail here.
        let steps = [
            r#"at_callback_boundary("lib:quit:preferences", false, preferences::store_open);"#,
            r#"at_callback_boundary("lib:quit:capture", (), capture_ui_state_to_shell);"#,
            r#"at_callback_boundary("lib:quit:freeze", (), dock::freeze_session);"#,
            r#"at_callback_boundary("lib:quit:notify", (), plugin::notify_shutdown);"#,
            r#"at_callback_boundary("lib:quit:save", (), persist_session);"#,
        ];
        let at: Vec<usize> = steps
            .iter()
            .map(|step| {
                quit.find(step).unwrap_or_else(|| {
                    panic!("the quit no longer runs `{step}` at a boundary of its own")
                })
            })
            .collect();
        assert!(
            at.windows(2).all(|pair| pair[0] < pair[1]),
            "the quit's steps are out of order: {steps:?} at {at:?}"
        );
        for gated in ["drain_shell", "save_session_now", "pump_dialogs"] {
            assert!(
                fn_body(src, gated).contains("QUITTING.with("),
                "`{gated}` no longer stops once the quit has begun"
            );
        }
        let close = fn_body(src, "main_window_should_close");
        assert!(
            close.contains(".terminate(None)"),
            "the close button no longer quits through `terminate:`"
        );

        let delegate = code_only(include_str!("delegate.rs"));
        let terminate = fn_body(&delegate, "will_terminate");
        let quit_at = terminate
            .find("crate::quit()")
            .expect("applicationWillTerminate: no longer runs the quit");
        let teardown_at = terminate
            .find("uninstall()")
            .expect("applicationWillTerminate: no longer tears the state down");
        assert!(
            quit_at < teardown_at,
            "the quit runs after the state it saves from is torn down"
        );
    }

    /// A plugin's mark is painted from `validateMenuItem:` and set from
    /// inside the NPPM dispatch — so both read and write the plugin
    /// module's own record, never `with_state`, which the dispatch's borrow
    /// would decline, and which AppKit may be inside when it validates.
    #[test]
    fn plugin_marks_are_painted_without_the_state() {
        let menu_src = include_str!("menu.rs");
        let menu = code_only(&menu_src[..menu_src.find("#[cfg(test)]").unwrap_or(menu_src.len())]);
        assert!(
            fn_body(&menu, "validate").contains("crate::plugin::menu_mark("),
            "plugin commands' marks are no longer painted from validateMenuItem:"
        );
        let plugin = plugin_src();
        for f in ["menu_mark", "set_menu_check", "live_command_item"] {
            assert!(
                !fn_body(&plugin, f).contains("with_state("),
                "`{f}` reaches for the state"
            );
        }
    }

    /// Edit → EOL Conversion's wiring, which only a run on a Mac could see
    /// fail. Each row targets Code++'s own receiver: the Edit menu's other
    /// items go down the responder chain to the Scintilla view, where
    /// nothing implements `codeppConvertEol:`, so a row given a nil target
    /// would stay greyed for good. `validateMenuItem:` greys the rows from
    /// the shell. A row converts through the shell and repaints the tab
    /// strip once the borrow has ended: the conversion's notification is
    /// declined inside it.
    #[test]
    fn the_eol_conversion_rows_reach_code_plus_plus_and_repaint_after() {
        let squash = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
        let menu = {
            let src = include_str!("menu.rs");
            let cut = src.find("#[cfg(test)]").unwrap_or(src.len());
            code_only(&src[..cut])
        };
        let edit = squash(&fn_body(&menu, "build_edit_menu"));
        assert!(
            edit.contains("incodepp_shell::EOL_CONVERSION_ROWS.iter().enumerate(){"),
            "the rows no longer come from the shell's table"
        );
        assert!(
            edit.contains("sel!(codeppConvertEol:),,Some(actions),"),
            "a row no longer targets Code++'s receiver"
        );
        assert!(
            squash(&fn_body(&menu, "validate")).contains(
                "elseifaction==sel!(codeppConvertEol:){returncrate::eol_conversion_offered_by_tag(tag);}"
            ),
            "validateMenuItem: no longer greys the rows from the shell"
        );
        let lib = code_only(production_src());
        let body = fn_body(&lib, "convert_active_eol");
        assert_eq!(
            body.matches("with_state(").count(),
            1,
            "the state is taken once"
        );
        let borrow = block_after(&body, "with_state(|st| {");
        assert!(
            borrow.contains(".convert_active_eol(&mut ui, ending)"),
            "a row no longer converts through Shell::convert_active_eol"
        );
        assert!(
            !borrow.contains("refresh_tab_chrome"),
            "the tab strip is repainted inside the borrow, where its dirty read is declined"
        );
        assert!(
            occurs_at_depth_one(&body, "if converted {")
                && occurs_at_depth_one(
                    &block_after(&body, "if converted {"),
                    "refresh_tab_chrome();"
                ),
            "a conversion no longer repaints the tab strip once the borrow has ended"
        );
    }
}
