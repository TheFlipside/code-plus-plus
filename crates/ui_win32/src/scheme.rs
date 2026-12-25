//! Whether Code++ is drawn light or dark on Windows (DESIGN.md §7.4, the
//! dark-mode entry).
//!
//! Preferences → Dark Mode chooses light, dark, or the system's, and the
//! system's is Windows' "Choose your app mode" setting, which Windows
//! keeps as `AppsUseLightTheme` under the current user's `Personalize`
//! key ([`system_is_dark`]). The scheme is resolved once at startup,
//! before anything is styled ([`initial`]), and again when Windows says
//! the setting changed (`WM_SETTINGCHANGE` with `"ImmersiveColorSet"`) and
//! when the Preferences dialog closes with a new choice ([`check`]).
//!
//! The editor, the Document Map's miniature, the caret line and the fold
//! margin, printing and the main window's title bar follow the scheme,
//! and so do the menus (`dark_menus`) and the main window's chrome
//! (`dark_chrome`), and the dialogs (`dark_dialogs`): Code++'s own, a
//! plugin's themed through `NPPM_DARKMODESUBCLASSANDTHEME`, and its dock
//! panels.
//!
//! The scheme in effect is kept here as well as in the shell, for code
//! that runs with no state borrow (printing) and for `Win32Ui`, which is
//! made afresh at every split. The shell is the one that decides: it
//! records a change and then calls `Win32Ui::set_colour_scheme`, which
//! is the one place this copy is written after startup.

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::Ordering;

use codepp_core::colour::ColourScheme;
use codepp_core::preferences::Appearance;
use windows::core::{w, BOOL};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use crate::{state_from_hwnd, PluginCallGuard, PLUGIN_CALL_ACTIVE};

thread_local! {
    /// The scheme the UI thread draws in. Light until startup has
    /// resolved it.
    static CURRENT: Cell<ColourScheme> = const { Cell::new(ColourScheme::Light) };
}

/// The id of the timer [`check`] sets on the main window when it cannot
/// reach the window's state, as inside a plugin call that holds it. The
/// letters "CPSC" so a plugin's own timer on the same window is unlikely
/// to share it.
pub(crate) const RETRY_TIMER_ID: usize = 0x4350_5343;

/// How long [`check`] waits before it tries again.
const RETRY_AFTER_MS: u32 = 250;

/// The scheme the UI thread draws in.
pub(crate) fn current() -> ColourScheme {
    CURRENT.with(Cell::get)
}

/// Record the scheme the shell has decided on. Called by
/// `Win32Ui::set_colour_scheme` and by [`initial`].
pub(crate) fn set_current(scheme: ColourScheme) {
    CURRENT.with(|c| c.set(scheme));
}

/// The scheme `appearance` stands for, given whether the system's own
/// appearance is dark.
pub(crate) const fn scheme_for(appearance: Appearance, system_dark: bool) -> ColourScheme {
    match appearance {
        Appearance::Light => ColourScheme::Light,
        Appearance::Dark => ColourScheme::Dark,
        Appearance::FollowSystem => {
            if system_dark {
                ColourScheme::Dark
            } else {
                ColourScheme::Light
            }
        }
    }
}

/// Whether Windows' app mode is dark: `AppsUseLightTheme` is 0 under
/// `HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize`.
///
/// The value is what Settings → Personalization → Colors → "Choose your
/// app mode" writes. A Windows that has no such value, as one older than
/// Windows 10 1809, is light, and so is a value that cannot be read.
pub(crate) fn system_is_dark() -> bool {
    let mut value: u32 = 1;
    let mut size = u32::try_from(std::mem::size_of::<u32>()).unwrap_or(4);
    // SAFETY: both strings are NUL-terminated literals; `value` and
    // `size` are live locals that outlive the call, and `size` states
    // `value`'s size in bytes, which is all `RRF_RT_REG_DWORD` writes.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast::<c_void>()),
            Some(&raw mut size),
        )
    };
    status.is_ok() && value == 0
}

/// The scheme to start in, recorded here. The caller records it with
/// `Shell::set_initial_colour_scheme` too.
pub(crate) fn initial(appearance: Appearance) -> ColourScheme {
    let scheme = scheme_for(appearance, system_is_dark());
    tracing::info!(
        scheme = scheme.name(),
        ?appearance,
        "colour scheme at startup"
    );
    set_current(scheme);
    scheme
}

/// Draw `hwnd`'s title bar in `scheme`, through DWM's
/// `DWMWA_USE_IMMERSIVE_DARK_MODE` (documented from Windows 11; older
/// Windows refuse it, and the title bar stays light). Whether DWM took
/// it.
pub(crate) fn apply_title_bar(hwnd: HWND, scheme: ColourScheme) -> bool {
    let dark = BOOL::from(scheme == ColourScheme::Dark);
    // SAFETY: `dark` is a live local of the size passed; DWM checks the
    // window handle.
    let result = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const dark).cast::<c_void>(),
            u32::try_from(std::mem::size_of::<BOOL>()).unwrap_or(4),
        )
    };
    if let Err(e) = &result {
        tracing::debug!(error = ?e, "the title bar's dark mode was refused");
    }
    result.is_ok()
}

/// Resolve the scheme again, from the Preferences' choice and the
/// system's appearance, and hand it to the shell, which restyles and
/// tells the plugins when it changed. Called when Windows says its app
/// mode changed, and when the Preferences dialog closes.
///
/// Where the window's state cannot be had, inside a call into a plugin
/// that holds it say, a timer tries again shortly: dropping the change
/// would leave the editor in the old scheme until the next one.
///
/// # Safety
///
/// Called on the UI thread that owns `hwnd`, with no `WindowState`
/// borrow held: the plugins are told of a change from here, and may call
/// back into the host.
pub(crate) unsafe fn check(hwnd: HWND) {
    // Once the quit has begun the session to save is the one on screen,
    // and no plugin may be told anything more.
    if crate::quitting() {
        return;
    }
    // SAFETY: the caller's contract.
    let changed = unsafe {
        let Some(state) = state_from_hwnd(hwnd) else {
            check_again_soon(hwnd);
            return;
        };
        let scheme = scheme_for(
            state.shell.preferences.dark_mode.appearance,
            system_is_dark(),
        );
        let (shell, mut ui) = state.split();
        // Restyling a User Defined Language buffer sends
        // `SCN_STYLENEEDED` back into the window procedure while the split
        // above is live, and its arm would take a second `&mut
        // WindowState`: the guard makes it decline, as `convert_doc_eols`
        // has it decline. It drops at the end of this block, before any
        // plugin is told.
        let _call_guard =
            (!PLUGIN_CALL_ACTIVE.load(Ordering::Acquire)).then(PluginCallGuard::enter);
        shell.set_colour_scheme(&mut ui, scheme)
    };
    if changed {
        // SAFETY: the caller's contract; no borrow is held here. The
        // dialogs follow first, so that a plugin told of the change
        // finds its dialogs styled already, and its own restyling comes
        // after the host's.
        unsafe {
            crate::dark_dialogs::apply();
            crate::fire_queued_notifications(hwnd);
        }
    }
}

/// Check again in [`RETRY_AFTER_MS`], once: the timer is stopped when it
/// fires, and set again only by a check that still cannot reach the
/// window's state. Setting it while it is set restarts it, so retries
/// never stack, and they last only as long as whatever holds the state.
///
/// # Safety
///
/// Called on the UI thread that owns `hwnd`.
pub(crate) unsafe fn check_again_soon(hwnd: HWND) {
    // SAFETY: the caller's contract.
    if unsafe { SetTimer(Some(hwnd), RETRY_TIMER_ID, RETRY_AFTER_MS, None) } == 0 {
        tracing::debug!("the colour scheme's retry timer could not be set");
    }
}

/// The retry timer fired: stop it, and check again.
///
/// # Safety
///
/// As [`check`].
pub(crate) unsafe fn on_retry_timer(hwnd: HWND) {
    // SAFETY: the caller's contract.
    unsafe {
        let _ = KillTimer(Some(hwnd), RETRY_TIMER_ID);
        check(hwnd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_choice_resolves_as_it_says() {
        for system_dark in [false, true] {
            assert_eq!(
                scheme_for(Appearance::Light, system_dark),
                ColourScheme::Light
            );
            assert_eq!(
                scheme_for(Appearance::Dark, system_dark),
                ColourScheme::Dark
            );
        }
        assert_eq!(
            scheme_for(Appearance::FollowSystem, false),
            ColourScheme::Light
        );
        assert_eq!(
            scheme_for(Appearance::FollowSystem, true),
            ColourScheme::Dark
        );
    }

    #[test]
    fn the_current_scheme_is_what_was_last_recorded() {
        set_current(ColourScheme::Dark);
        assert_eq!(current(), ColourScheme::Dark);
        set_current(ColourScheme::Light);
        assert_eq!(current(), ColourScheme::Light);
    }

    #[test]
    fn the_system_setting_can_be_read() {
        // Whatever the machine is set to, the read answers without
        // panicking; a missing value is light.
        let _ = system_is_dark();
    }
}

/// Source guards for what no unit test can see: where the scheme is
/// resolved, and that nothing in the backend's styling keeps the light
/// palette.
#[cfg(test)]
mod guards {
    /// `text` with all whitespace removed, so `cargo fmt` cannot fail a
    /// needle.
    fn squashed(text: &str) -> String {
        text.chars().filter(|c| !c.is_whitespace()).collect()
    }

    /// `lib.rs` up to its first test module, squashed.
    fn production() -> String {
        let lib = include_str!("lib.rs");
        squashed(lib.split("#[cfg(test)]").next().unwrap_or(lib))
    }

    /// The body of the item that begins at `start`: from its first `{` to
    /// the brace that closes it.
    fn body_from(src: &str, start: &str) -> String {
        let at = src
            .find(start)
            .unwrap_or_else(|| panic!("`{start}` is not in lib.rs"));
        let open = at + src[at..].find('{').expect("a body");
        let mut depth = 0usize;
        for (i, c) in src[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return src[open..=open + i].to_owned();
                    }
                }
                _ => {}
            }
        }
        panic!("`{start}`'s body does not close");
    }

    /// The scheme is resolved and recorded before the first styling, so
    /// the first paint is in it and no plugin is told of a change.
    #[test]
    fn the_scheme_is_resolved_before_anything_is_styled() {
        let src = production();
        let run = body_from(&src, "pubfnrun(");
        let resolved = run
            .find("scheme::initial(shell.preferences.dark_mode.appearance)")
            .expect("run resolves the scheme");
        let recorded = run
            .find("shell.set_initial_colour_scheme(initial_scheme)")
            .expect("run records it with the shell");
        let styled = run
            .find("ui.apply_default_style(&shell.styles)")
            .expect("run styles the editor");
        assert!(resolved < recorded && recorded < styled);
    }

    /// Windows' app-mode change resolves the scheme again, through the
    /// shell, rather than telling the plugins of every system flip under
    /// a guard that declines their questions.
    #[test]
    fn a_system_change_goes_through_the_check() {
        let src = production();
        let arm = body_from(&src, "WM_SETTINGCHANGE=>");
        assert!(arm.contains("scheme::check(hwnd)"), "{arm}");
        assert!(!arm.contains("Notification::DarkModeChanged"), "{arm}");
        assert!(!arm.contains("PluginCallGuard"), "{arm}");
    }

    /// The editor's styling takes the scheme in effect: no method of
    /// `Win32Ui`'s `UiPlatform` impl names the light palette.
    #[test]
    fn the_editor_is_styled_in_the_scheme_in_effect() {
        let src = production();
        let ui = body_from(&src, "implUiPlatformforWin32Ui");
        assert!(
            !ui.contains("&LIGHT"),
            "Win32Ui styles with the light palette"
        );
        assert!(
            !ui.contains("ColourScheme::Light,"),
            "Win32Ui pins the light scheme"
        );
        assert!(ui.contains("scheme::set_current(scheme)"));
        let style = body_from(&ui, "fnapply_default_style(");
        for needle in [
            "entry.colours(scheme)",
            "apply_caret_and_selection(&view,palette)",
            "apply_fold_colours(&view,fold_colours(scheme))",
            "forviewinself.editor_views(){",
            "self.docmap_editor.style_set_back(STYLE_DEFAULT,bg_cref)",
        ] {
            assert!(
                style.contains(needle),
                "apply_default_style lacks `{needle}`"
            );
        }
    }

    /// The restyle runs under `PluginCallGuard`, so a notification it sends
    /// back into the window procedure cannot take a second `&mut
    /// WindowState`; and the guard is gone before the plugins are told.
    #[test]
    fn the_restyle_runs_under_the_guard() {
        let src = squashed(include_str!("scheme.rs"));
        let src = src.split("#[cfg(test)]").next().unwrap_or(&src);
        let check = body_from(src, "pub(crate)unsafefncheck(");
        let guard = check
            .find("then(PluginCallGuard::enter)")
            .expect("check arms the guard");
        let restyle = check
            .find("shell.set_colour_scheme(&mutui,scheme)")
            .expect("check restyles through the shell");
        let tell = check
            .find("crate::fire_queued_notifications(hwnd)")
            .expect("check tells the plugins");
        let block_end = check[restyle..]
            .find('}')
            .map(|i| restyle + i)
            .expect("block");
        assert!(guard < restyle && block_end < tell, "{check}");
    }

    /// The retry timer is answered: without its arm in `WM_TIMER` a check
    /// that could not reach the state would set a timer nobody stops and
    /// never be made again. And Windows' app-mode change is checked again
    /// a moment later.
    #[test]
    fn the_retry_timer_is_answered() {
        let src = production();
        let timer = body_from(&src, "WM_TIMER=>");
        let arm = body_from(&timer, "ifwparam.0==scheme::RETRY_TIMER_ID");
        assert!(arm.contains("scheme::on_retry_timer(hwnd)"), "{arm}");
        assert!(arm.contains("catch_unwind"), "{arm}");
        let change = body_from(&src, "WM_SETTINGCHANGE=>");
        let check = change.find("scheme::check(hwnd);").expect("checked");
        let again = change
            .find("scheme::check_again_soon(hwnd);")
            .expect("checked again");
        assert!(check < again, "{change}");
    }

    /// The menus follow the scheme at startup, before the window is first
    /// shown, and at every change; and a high-contrast switch applies them
    /// again.
    #[test]
    fn the_menus_follow_the_scheme() {
        let src = production();
        let run = body_from(&src, "pubfnrun(");
        let recorded = run
            .find("shell.set_initial_colour_scheme(initial_scheme)")
            .expect("run records the scheme");
        let menus = run
            .find("dark_menus::apply(main_hwnd,initial_scheme)")
            .expect("run applies it to the menus");
        let shown = run
            .find("ShowWindow(main_hwnd,show_cmd)")
            .expect("run shows the window");
        assert!(recorded < menus && menus < shown);
        let ui = body_from(&src, "implUiPlatformforWin32Ui");
        let change = body_from(&ui, "fnset_colour_scheme(");
        assert!(
            change.contains("dark_menus::apply(main_hwnd,scheme)"),
            "{change}"
        );
        let setting = body_from(&src, "WM_SETTINGCHANGE=>");
        let hc = body_from(&setting, "ifwparam.0==SPI_SETHIGHCONTRAST.0asusize");
        assert!(
            hc.contains("dark_menus::apply(hwnd,scheme::current())"),
            "{hc}"
        );
    }

    /// The menu bar's messages are answered only when drawn, and otherwise
    /// left to Windows; the line under the bar is painted after Windows has
    /// drawn the frame, whose answer is returned.
    #[test]
    fn the_menu_bar_messages_fall_back_to_windows() {
        let src = production();
        for (arm, call) in [
            (
                "dark_menus::WM_UAHDRAWMENU=>",
                "dark_menus::draw_bar(hwnd,lparam)",
            ),
            (
                "dark_menus::WM_UAHDRAWMENUITEM=>",
                "dark_menus::draw_bar_item(hwnd,lparam)",
            ),
        ] {
            let body = body_from(&src, arm);
            let drawn = body.find(call).expect("the arm draws");
            let answer = body
                .find("ifdrawn{LRESULT(1)}else{DefWindowProcW(hwnd,msg,wparam,lparam)}")
                .expect("and answers by whether it drew");
            assert!(body.contains("catch_unwind"), "{body}");
            assert!(!body.contains("state_from_hwnd"), "{body}");
            assert!(drawn < answer, "{body}");
        }
        let nc = body_from(&src, "WM_NCPAINT|WM_NCACTIVATE=>");
        let framed = nc
            .find("letanswer=DefWindowProcW(hwnd,msg,wparam,lparam);")
            .expect("Windows draws the frame");
        let line = nc
            .find("dark_menus::paint_bar_bottom_line(hwnd)")
            .expect("the line is painted over");
        assert!(framed < line && nc.ends_with("answer}"), "{nc}");
        assert!(!nc.contains("state_from_hwnd"), "{nc}");
        // The handlers themselves read no window state either.
        let menus = squashed(include_str!("dark_menus.rs"));
        let menus = menus.split("#[cfg(test)]").next().unwrap_or(&menus);
        assert!(!menus.contains("state_from_hwnd"));
        assert!(!menus.contains("WindowState"));
    }

    /// The chrome follows the scheme at startup, once its controls are
    /// registered, at every change and on a high-contrast switch; and the
    /// host's own controls are the only ones registered, so no plugin
    /// window is restyled.
    #[test]
    fn the_chrome_follows_the_scheme() {
        let src = production();
        let run = body_from(&src, "pubfnrun(");
        for control in [
            "(scintilla_hwnd,dark_chrome::Kind::Themed)",
            "(docmap_scintilla_hwnd,dark_chrome::Kind::Themed)",
            "(workspace_action_unfold,dark_chrome::Kind::Themed)",
            "(workspace_action_fold,dark_chrome::Kind::Themed)",
            "(workspace_action_locate,dark_chrome::Kind::Themed)",
            "(fif_dock_close,dark_chrome::Kind::Themed)",
            "(workspace_tree_hwnd,dark_chrome::Kind::Tree)",
            "(fif_listview_hwnd,dark_chrome::Kind::List)",
        ] {
            assert!(run.contains(control), "run does not register `{control}`");
        }
        let registered = run
            .find("dark_chrome::register(hwnd,kind);")
            .expect("registers");
        let applied = run
            .find("dark_chrome::apply(main_hwnd,initial_scheme);")
            .expect("run applies the scheme to the chrome");
        let shown = run.find("ShowWindow(main_hwnd,show_cmd)").expect("shows");
        assert!(registered < applied && applied < shown);
        let ui = body_from(&src, "implUiPlatformforWin32Ui");
        let change = body_from(&ui, "fnset_colour_scheme(");
        assert!(
            change.contains("dark_chrome::apply(main_hwnd,scheme);"),
            "{change}"
        );
        let setting = body_from(&src, "WM_SETTINGCHANGE=>");
        let hc = body_from(&setting, "ifwparam.0==SPI_SETHIGHCONTRAST.0asusize");
        assert!(
            hc.contains("dark_chrome::apply(hwnd,scheme::current());"),
            "{hc}"
        );
        // The only callers of `register`: `run`'s list, the second
        // view, and the dock groups, which are the host's own windows.
        let docks = squashed(include_str!("dock_panels.rs"));
        let docks = docks.split("#[cfg(test)]").next().unwrap_or(&docks);
        assert_eq!(src.matches("dark_chrome::register(").count(), 2);
        assert_eq!(
            docks
                .matches("crate::dark_chrome::register(hwnd,crate::dark_chrome::Kind::Redraw);")
                .count(),
            1
        );
    }

    /// Every chrome window erases through `dark_chrome`, the panels' static
    /// text and buttons take its colours, the toolbar's buttons its
    /// per-button hook, and the status bar and the tab strip are painted
    /// whole only while the chrome is dark.
    #[test]
    fn the_chrome_is_painted_dark() {
        let src = production();
        for proc in [
            "fnfif_dock_wnd_proc(",
            "fnsplitter_wnd_proc(",
            "fnworkspace_panel_wnd_proc(",
            "fndocmap_panel_wnd_proc(",
        ] {
            let body = body_from(&src, proc);
            assert!(
                body.contains("WM_ERASEBKGND=>dark_chrome::erase(hwnd,wparam),"),
                "{proc} does not erase through dark_chrome"
            );
        }
        for proc in ["fnfif_dock_wnd_proc(", "fnworkspace_panel_wnd_proc("] {
            let body = body_from(&src, proc);
            assert!(
                body.contains("WM_CTLCOLORSTATIC=>{dark_chrome::ctl_color(wparam)"),
                "{proc}"
            );
            assert!(
                body.contains("WM_CTLCOLORBTN=>matchdark_chrome::ctl_color(wparam)"),
                "{proc}"
            );
        }
        let docks = squashed(include_str!("dock_panels.rs"));
        let docks = docks.split("#[cfg(test)]").next().unwrap_or(&docks);
        for proc in ["fndock_group_wnd_proc(", "fndock_side_splitter_wnd_proc("] {
            let body = body_from(docks, proc);
            assert!(
                body.contains("WM_ERASEBKGND=>crate::dark_chrome::erase(hwnd,wparam),"),
                "{proc} does not erase through dark_chrome"
            );
        }
        let status = body_from(&src, "extern\"system\"fnstatus_bar_subclass_proc(");
        assert!(
            status.contains("WM_PAINTifdark_chrome::is_dark()=>{dark_chrome::paint_status_bar(hwnd);LRESULT(0)}"),
            "{status}"
        );
        let tabs = body_from(&src, "extern\"system\"fntab_subclass_proc(");
        assert!(
            tabs.contains(
                "WM_PAINTifdark_chrome::is_dark()&&paint_tab_strip_dark(hwnd)=>LRESULT(0),"
            ),
            "{tabs}"
        );
        let prepaint = src
            .find("FillRect(nmcd.hdc,&rawconstnmcd.rc,dark_chrome::face_brush());")
            .expect("the toolbar's back is the chrome's");
        let item = src
            .find("ifletSome(answer)=dark_chrome::toolbar_item(nmcd){returnanswer;}")
            .expect("the toolbar's buttons take the dark hook");
        assert!(prepaint < item);
    }

    /// `apply` makes the `+` the kind of item the bar's drawing needs before
    /// the bar is redrawn: an owner-drawn item keeps Windows from asking
    /// the window to draw the bar at all.
    #[test]
    fn the_plus_is_swapped_before_the_bar_is_redrawn() {
        let src = squashed(include_str!("dark_menus.rs"));
        let src = src.split("#[cfg(test)]").next().unwrap_or(&src);
        let apply = body_from(src, "pub(crate)unsafefnapply(");
        let swap = apply
            .find("letswapped=crate::menu_bar_plus::set_owner_drawn_recorded(!dark);")
            .expect("apply swaps the +");
        let active = apply
            .find("ACTIVE.with(|a|a.set(dark&&swapped));")
            .expect("the bar is drawn by hand only once the swap worked");
        let redraw = apply.find("DrawMenuBar(hwnd)").expect("apply redraws");
        assert!(swap < active && active < redraw, "{apply}");
    }

    /// A changed choice in Preferences is applied once the settings are
    /// stored, that borrow has ended and the dialog has gone.
    #[test]
    fn a_new_choice_in_preferences_is_checked() {
        let src = production();
        assert!(
            body_from(&src, "fnstore_preferences(").contains("shell.set_preferences(&mutui,new);")
        );
        let closed = body_from(&src, "fnpreferences_closed(");
        let changed = closed.find("ifappearance_changed{").expect("the question");
        assert!(closed[changed..].contains("unsafe{scheme::check(hwnd)};"));
        let dialog = squashed(include_str!("preferences.rs"));
        let steps = [
            "=store(hwnd){",
            "DestroyWindow(hwnd);",
            "crate::preferences_closed(owner,appearance_changed);",
        ]
        .map(|step| dialog.find(step).expect(step));
        assert!(steps.is_sorted(), "{steps:?}");
    }
}
