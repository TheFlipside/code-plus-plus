# Code++ — Development Environment Setup

This document walks through everything that must be installed on each supported platform to get a working development environment for Code++. It is the source of truth for "how do I get from a fresh OS to `cargo run -p codepp-app`."

If a step here is wrong or out of date, fix it in this file in the same commit that fixes the underlying issue. Setup docs that lie waste more time than no setup docs at all.

---

## 1. What You Need on Every Platform

Independent of OS, every contributor needs:

- **Rust toolchain** managed by `rustup`, on the channel pinned in `rust-toolchain.toml` at the repo root. Never install Rust through the system package manager — distro-shipped Rust drifts and breaks `cc`-driven builds.
- **Git** with submodule support. Code++ vendors Scintilla and Lexilla as submodules, so `git clone` alone is not enough.
- **A C/C++ toolchain** that supports C++20, which Lexilla requires since 5.6. Upstream supports GCC 14 and MSVC 2022; an older GCC may or may not do. The exact toolchain differs per platform (see below) but the requirement does not — `crates/scintilla-sys/build.rs` invokes the `cc` crate, which expects a working host compiler.
- **`pkg-config`** on Linux and macOS (Windows uses MSVC's own resolution). Required to find GTK and other system libraries from `build.rs`.

Once those are present, the cross-platform bring-up is identical:

```sh
git clone --recurse-submodules https://git.fiedler.live/tux/code-plus-plus.git
cd code-plus-plus
cargo build --workspace
cargo run -p codepp-app
```

If you cloned without `--recurse-submodules`:

```sh
git submodule update --init --recursive
```

The first build compiles vendored Scintilla and Lexilla from C/C++ source. Expect 1–3 minutes on first build, seconds on incremental builds.

---

## 2. Windows

Windows is the **primary development platform** through Phase 4. Get this one working first.

### 2.1 Visual Studio Build Tools 2022 (or Visual Studio 2022)

Required for the MSVC C++ compiler, the Windows 10/11 SDK, and the linker. Scintilla's Win32 backend is C++, so `cl.exe` and `link.exe` must be on PATH for `cc` to find them.

- Download: https://visualstudio.microsoft.com/downloads/ (Build Tools or Community edition — both work).
- Workloads to select in the installer:
  - **Desktop development with C++**
- Individual components to confirm are checked:
  - MSVC v143 (or later) — VS 2022 C++ x64/x86 build tools
  - Windows 11 SDK (latest)
  - C++ CMake tools for Windows (optional but useful)

After install, open a **Developer Command Prompt for VS 2022** or a **Developer PowerShell** so `cl.exe` is on PATH. Plain PowerShell will not work for `cargo build` unless you have separately initialized the MSVC environment.

### 2.2 Rust toolchain

- Install `rustup`: https://rustup.rs/ → run `rustup-init.exe`.
- When prompted for the host triple, accept the default `x86_64-pc-windows-msvc`. **Do not pick the GNU toolchain** — Code++ targets MSVC.
- After install: `rustup default stable`, then `rustup show` to verify.

The repo's `rust-toolchain.toml` will pin a specific stable version on first `cargo` invocation; rustup downloads it automatically.

### 2.3 Git

- Install Git for Windows: https://git-scm.com/download/win.
- On the installer's line-ending page, pick "Checkout as-is, commit Unix-style line endings" (`core.autocrlf=input`). It is not the default: that is "Checkout Windows-style, commit Unix-style line endings" (`core.autocrlf=true`), which checks text files out with CRLF, and a shell script with CRLF line endings breaks in bash. Rust sources are LF whichever you pick: `.gitattributes` pins `*.rs` to LF, because source-scan tests read their own file with `include_str!` and must see the same bytes on every machine. A clone made before that rule keeps its CRLF `.rs` files until they are next rewritten.

### 2.4 Verify

In a Developer PowerShell:

```powershell
cl                          # should print "Microsoft (R) C/C++ Optimizing Compiler"
rustc --version             # should print rustc 1.x.y (...)
cargo --version
git --version
git submodule status        # should list scintilla and lexilla under crates/scintilla-sys/vendor/
cargo build --workspace     # full build
cargo run -p codepp-app     # launches the app
```

If `cl` is not found, you opened the wrong shell. Use the **Developer** PowerShell, not the regular one.

### 2.5 Optional but recommended

- **Windows Terminal** for a usable shell experience.
- **VS Code** with `rust-analyzer` and `CodeLLDB` extensions — debugging native Rust + Win32 is much easier with a real debugger.
- **Sysinternals Process Explorer** for the Phase 1 demo verification (memory and DLL load checks).

### 2.6 Developer Mode (needed for the FIF symlink adversarial tests)

The find-in-files worker's per-file open uses
`FILE_FLAG_OPEN_REPARSE_POINT` on Windows so a path swapped for a
symlink or junction between enumeration and open is refused rather
than followed. The regression tests for that guard need to *create*
a symlink at test-setup time, which requires
`SeCreateSymbolicLinkPrivilege` — granted to processes running under
Windows Developer Mode, or to elevated shells.

Two tests are `#[ignore]`d for this reason:

  * `codepp_shell::fif::tests::read_capped_refuses_a_symlink`
  * `codepp_shell::fif::tests::atomic_write_cannot_be_redirected_by_a_planted_temp_symlink`

The default `cargo test` run reports them as ignored — visible in the
per-target summary line — so a runner in the wrong state can't
silently drop coverage. To exercise them, enable Developer Mode
(**Settings → System → For developers → Developer Mode**, or from an
**elevated** PowerShell — the `HKLM` write requires it, same shell
class the §2.4 `cl` note already establishes:
`reg add HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock
/v AllowDevelopmentWithoutDevLicense /t REG_DWORD /d 1 /f`) and run:

```powershell
cargo test -p codepp-shell --lib -- --include-ignored
```

The self-hosted `windows`-label CI runner should have Developer Mode
enabled and run the workspace tests with `--include-ignored`. Without
that, the `FILE_FLAG_OPEN_REPARSE_POINT` arm in `read_capped` has no
active regression coverage — the sibling `read_capped_refuses_a_junction`
test still runs (directory junctions don't need the privilege), but
it exercises a different reject path (`ERROR_ACCESS_DENIED` on the
directory open) and would still pass even if the flag were removed.

### 2.7 Tests that need a shown window

No window reads as visible on the `windows` CI runner. It is installed
as a Windows service, so its tests presumably run in session 0, which
has no interactive desktop; the session was not checked on the runner.
There, `IsWindowVisible` answered FALSE for a child window that, like
its top-level parent, had `WS_VISIBLE` in its style, as read back with
`GetWindowLongPtrW`. `IsWindowVisible` checks the window's
ancestors up to and including the desktop window, so by elimination the
desktop window there does not have `WS_VISIBLE`. That was not observed
directly, and neither was why: creating a service-like window station
locally needs administrator rights. On a developer machine the same
test passed alone, in the full suite, on a second desktop, and launched
with `SW_HIDE`.

So a test cannot make a window read as visible on the runner, neither by
creating it with `WS_VISIBLE` nor by setting the bit with
`SetWindowLongPtrW`. Pass the visibility in to the code that decides,
and test that decision without windows; check a query like
`IsWindowVisible` against a shown window only where the desktop window
reads as visible, as the `return_focus` tests in `dock_panels.rs` do.
A test should not move keyboard focus and assert where it went either,
since that depends on the window manager too: leave the `SetFocus` call
itself to a live run.

---

## 3. Linux

Linux support lands in Phase 5. As of Phase 5 m1 the Linux build compiles real Scintilla against GTK 3, so `libgtk-3-dev` (or your distro's equivalent) is a **hard requirement** for `cargo build --workspace` — not an optional extra. GTK 3 rather than GTK 4 because Scintilla has no GTK 4 backend; see DESIGN.md §4.1.

The instructions below cover Ubuntu 24.04 / Debian 12. Translate to your distro's package names as needed.

### 3.1 System packages

```sh
sudo apt update
sudo apt install -y \
    build-essential \
    pkg-config \
    git \
    curl \
    libgtk-3-dev \
    libglib2.0-dev \
    libpango1.0-dev \
    libcairo2-dev \
    libgdk-pixbuf-2.0-dev
```

- `build-essential` provides `gcc`, `g++`, `make`, and `libc6-dev` — required by `cc` for Scintilla.
- `libgtk-3-dev` and its companions are required from Phase 5 m1 onward — `crates/scintilla-sys/build.rs` probes `gtk+-3.0` via `pkg-config` and fails the build if it is missing. Self-hosted CI runners with the `linux` label need it installed too.

On Fedora:

```sh
sudo dnf install -y gcc gcc-c++ make pkgconf-pkg-config git curl gtk3-devel
```

On Arch:

```sh
sudo pacman -S --needed base-devel pkgconf git curl gtk3
```

### 3.2 Rust toolchain

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source "$HOME/.cargo/env"
rustup default stable
```

Do not install `rustc` or `cargo` from `apt`/`dnf`/`pacman` — distro packages lag and conflict with `rustup`'s pinning.

### 3.3 Verify

```sh
gcc --version
g++ --version
pkg-config --modversion gtk+-3.0   # required: scintilla-sys probes this on Linux
rustc --version
cargo --version
git submodule status
cargo build --workspace
cargo run -p codepp-app          # opens the GTK window
```

The FFI smoke test that proves Scintilla is really linked and really
working needs a display, so it is marked `#[ignore]` and does not run in
the default `cargo test`. Run it explicitly:

```sh
cargo test -p codepp-scintilla-sys -p codepp-ui-gtk -- --ignored
xvfb-run cargo test -p codepp-scintilla-sys -p codepp-ui-gtk -- --ignored
```

Add `G_DEBUG=fatal-warnings` to either: a GTK warning or critical is
otherwise one printed line in a run that passes, and the scenarios print
none. A warning GTK prints about the environment aborts the run too:
`Locale not supported by C library` is one, when `LANG` names a locale
that is not installed.

`ui_gtk` carries display-gated scenarios for the same reason: they drive
real GTK widgets, a real Scintilla among them, to pin the doc-pointer
discipline that lets one view serve many tabs, the print-export path,
the cross-thread `SCI_*` marshal, plugin dock panels, the Preferences
dialog, and what a plugin asks the host to make (a Scintilla widget of
its own, a toolbar button, a modeless-dialog registration). They all run
from **one** `#[test]`,
`display_tests::gtk_display_scenarios`, and a new scenario must be added
to it rather than given a `#[test]` of its own.

That is a hard requirement, not a tidiness preference. `gtk::init()`
records the thread that first called it and *panics* on a call from any
other, and libtest runs every `#[test]` on its own spawned worker —
including at `--test-threads=1`, which serialises tests without pinning
them to a thread. A second display-gated `#[test]` therefore fails
outright with `Attempted to initialize GTK from two different threads`,
deterministically rather than intermittently. This is not hypothetical:
these scenarios were previously three separate tests carrying a
`--test-threads=1` instruction, and two of the three failed on every run
until Phase 5 consolidated them.

### 3.4 Self-hosted CI runner provisioning

The `linux`-labelled Forgejo runner needs `libgtk-3-dev` installed on
the host. `.forgejo/workflows/ci.yml` deliberately installs nothing (see
DESIGN.md §9.3 — no `actions/cache`, no third-party setup actions), so
this is a one-time manual step per runner. Without it, `cargo build
--workspace` fails in `crates/scintilla-sys/build.rs` at the
`pkg_config` probe.

Expect the Linux runner's first build after this change to take 1–3
minutes longer: it now compiles the vendored Scintilla and Lexilla C++
sources, which it previously skipped.

The runner must also run the tests as an ordinary account, not as root.
Two of the plugin-panel key tests need a file their own account cannot
read, and the recovery-backup tests in `codepp-shell` need a folder it
cannot write; root reads and writes everything. Run as root they skip on
a developer's machine, but they *fail* when `CI` is set: `cargo test`
hides a passing test's output, so a skip there would drop the coverage
while the run stayed green — the trap §2.6 describes for the Windows
symlink tests.

The platform tests also open a pseudo-terminal (`/dev/ptmx`, with
devpts mounted), to check that opening a terminal does not make it the
controlling one. A container that lacks either fails that test
rather than skipping it.

---

## 4. macOS

macOS support landed in Phase 5: the Cocoa backend builds, runs and hosts plugins, and `cargo run -p codepp-app` opens it. It runs on macOS 12 and later, which Scintilla 5.7 requires; `.cargo/config.toml` sets the build's target version.

### 4.1 Xcode Command Line Tools

```sh
xcode-select --install
```

Provides `clang`, `make`, `git`, and the macOS SDK. The full Xcode app is **not** required.

### 4.2 Homebrew (optional but standard)

```sh
/bin/bash -c "$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)"
```

### 4.3 Rust toolchain

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source "$HOME/.cargo/env"
rustup default stable
```

`rustup` selects `aarch64-apple-darwin` on Apple Silicon and `x86_64-apple-darwin` on Intel — both are supported.

### 4.4 No extra system libraries

Nothing to install beyond the Command Line Tools. Cocoa and QuartzCore
come from the SDK they ship, and `crates/scintilla-sys/build.rs` links
them by name — macOS has no pkg-config equivalent for system
frameworks, so unlike the Linux path there is no dev package to add.
`objc2`, `objc2-app-kit` and `objc2-foundation` are ordinary Cargo
dependencies and need no system-level setup.

From Phase 5 m1 the macOS build compiles the vendored Scintilla Cocoa
backend (`vendor/scintilla/cocoa/*.mm`) as Objective-C++, so the first
build takes 1–3 minutes longer than it used to — it previously skipped
the native build entirely and produced an empty rlib.

On macOS 27, set `CARGO_PROFILE_RELEASE_STRIP=none` for any release
build you run yourself: before Rust 1.98, what rustc strips may not load
there (DESIGN.md §9.1). Debug builds are not stripped.

### 4.5 Verify

```sh
clang --version
rustc --version
cargo --version
git submodule status
cargo build --workspace
cargo run -p codepp-app          # opens the Cocoa window
```

The smoke test that proves Scintilla is really linked and really
working drives a real `NSView` hierarchy, so it needs a window server
and is opt-in — the same convention as the GTK display tests in §3.3:

```sh
cargo test -p codepp-ui-cocoa --test cocoa_smoke -- --ignored
```

A plain `cargo test` reports it as ignored in the summary line rather
than skipping it silently, so a runner without a window session cannot
drop the coverage while still looking green.

It runs ten scenarios from one `main` — the direct-call round trip,
a line copied and pasted (your clipboard is put back afterwards),
notification delivery, the cross-thread `SCI_*` marshal (a plugin
worker thread's message hopping onto the main queue), plugin dock
panels hosted by a real dock (a plugin's `NSView` adopted, refused,
hidden and taken back), what a plugin is told about how its panels are
shown (`DMN_SWITCHIN` / `DMN_SWITCHOFF` / `DMN_FLOATDROPPED`, recorded
as they are sent, since the rig has no plugin to send them to), and
what a plugin asks the host to make (a Scintilla view of its own, a
toolbar button with its dark image, a modeless-dialog registration),
the colour scheme read from the application's appearance as
Preferences → Dark Mode sets it, a right click in the text finding
the word under it for the context menu, whose color squares ask to be
shown, and the Preferences panel's category list showing every name
whole. The notices scenario floats a panel, so a small borderless window
may flash up while it runs. A new display-gated scenario belongs in
`smoke::run` beside them, for the same reason the GTK scenarios share
one `#[test]` (§3.3); the private items it needs are reached through
the crate's `#[doc(hidden)]` `smoke_support` re-export rather than by
moving the scenario in-crate, where libtest could never hand it the
main thread. That surface exists only in debug builds, so a
`--release` run of the smoke binary reports the last seven scenarios as
ignored.

Launched from a **non-interactive** shell (an agent session, `ssh`,
a CI runner with no GUI login), `NSApplication::sharedApplication`
can block for minutes before the first scenario starts — measured at
four minutes here, with the scenarios then completing in about a
second. The stall precedes every line of test code, so it is not a
hang in the scenarios; run it from a terminal inside the GUI session
if the wait matters.

Note it is a `harness = false` test. That is load-bearing: AppKit is
main-thread-only and **libtest never yields the main thread** — it runs
every `#[test]` on a spawned worker even at `--test-threads=1`
(measured, not assumed). Replacing the harness gives the test file its
own `main`, which cargo runs on the real main thread. `ui_gtk` does not
need this because GTK only requires all its calls happen on *one*
thread, not specifically the first.

Two harmless `NSLog` lines appear on every macOS run:

```text
Wait cursor is invalid.
Reverse arrow cursor is invalid.
```

They come from vendored source (`cocoa/ScintillaView.mm:1255`, `:1264`)
looking for cursor images in a framework bundle's resources. Code++
static-links Scintilla rather than shipping its framework, so those two
cursors fall back to system defaults. Cosmetic; not a build problem.

The `macos`-labelled runner must run the tests as an ordinary account,
not as root, for the reason §3.4 gives for Linux: the plugin-panel key
tests (`codepp-platform`'s `panel_key`, shared by both platforms) need a
file their own account cannot read, and the recovery-backup tests in
`codepp-shell` need a folder it cannot write; both fail rather than skip
when `CI` is set. The macOS-only key tests also call `/bin/chmod +a` to put
extended ACLs on files in a temporary directory, so the runner's temp
directory must be on a volume that keeps ACLs (APFS does).

---

## 5. Common Tasks After Setup

### Keep the tests off your own configuration

`cargo test --workspace` writes the real Code++ configuration directory. The
shell's tests push temporary paths onto `recent_files.xml` and a search onto
`find_history.xml`, so a few runs replace your recent-files list. Until the
tests get a directory of their own (DESIGN.md §7.4), point the configuration
at a scratch directory:

```sh
XDG_CONFIG_HOME="$(mktemp -d)" cargo test --workspace    # Linux
```

On Windows set `APPDATA` instead. On macOS only `HOME` moves it; keep
`CARGO_HOME` and `RUSTUP_HOME` pointing at the real ones when you override
it, or rustup installs a fresh toolchain into the scratch home. The macOS CI
step does that (`.forgejo/workflows/ci.yml`).

### Check a Notepad++ plugin against Code++ (Windows)

`tools/npp-plugin-test` hosts a plugin DLL the way the editor does and
prints what happened. It opens no editor and no session, its host window
stays hidden unless `--interactive` asks for it, and the harness itself
writes nothing outside a scratch folder in `%TEMP%` (a plugin's own code
is another matter, below):

```powershell
cargo build --workspace
target\debug\npp-plugin-test.exe C:\path\to\NppExec\NppExec.dll
target\debug\npp-plugin-test.exe target\debug\cppmimetools.dll `
    --text hello --select-all --run "Base64 Encode" --run "Base64 Decode"
target\debug\npp-plugin-test.exe target\debug\example_hello.dll --interactive
```

It stages each DLL in Notepad++'s layout (a DLL that already sits in a
folder named after it brings that folder along), loads it through the
same three-phase load the editor uses, delivers `NPPN_TBMODIFICATION`,
`NPPN_BUFFERACTIVATED` and `NPPN_READY`, runs any `--run` commands, types
any `--type` text into the main view, sends
`NPPN_BEFORESHUTDOWN` and `NPPN_SHUTDOWN`, destroys the host window, and
prints a line-oriented report: the plugin's name and menu items, every `NPPM_*` and `SCI_*`
message it sent, the ones Code++ does not handle (`unhandled:`), the dock
panels, toolbar buttons, status texts and clipboard payloads it offered,
and the buffer's final text. `--help` lists the options.

What its two Scintilla views notify (`SCN_*`) is passed on to the
plugins' `beNotified`, as the editor passes it on. `--type` is for a
plugin that answers `SCN_CHARADDED`, which only a typed character raises:

```powershell
target\debug\npp-plugin-test.exe target\debug\example_hello.dll `
    --text "" --run "Close Brackets While Typing" --type "f(x"
```

A dialog that comes up during the load, a notification or the teardown —
a plugin refusing its host, as NppExec did when it could not read the
version — would hang an unattended run, so a watchdog closes it and the
run fails; one a `--run` command opens on purpose (an About box) is closed
and only reported. Closing escalates from Close to Cancel, No and OK, so
an unattended run may accept a prompt. A step that takes longer than
`--timeout` (30 s) ends the run. Exit status 0 is a pass, 1 a failure
(the `failure:` lines say why), 2 bad arguments, 3 a step timed out; a
plugin that crashes the process ends it with the crash's own status.
The `verdict:` line is printed last, after the teardown.

What a plugin *asks the host* to do is recorded, not done: opening
another file, saving elsewhere, setting the clipboard through
`CODEPPM_SETCLIPBOARD`. A plugin's own code is not contained: a `--run`
command can call Windows directly, and the upstream NppExport writes the
clipboard itself. The staged copy stays locked until the process exits,
since the host never unmaps a library, so each run leaves its scratch
folder behind, with a lock file it holds open until the process exits.
A later run removes such a folder once its lock is free and it is more
than ten minutes old, so `%TEMP%` holds the folders of recent runs only;
a folder kept with `--keep` is never removed.

`cargo test -p codepp-npp-plugin-test` runs the harness against the four
in-tree plugins. It does not rebuild them, so build the workspace first,
or a stale DLL is what gets tested; under `CI` a missing one is a
failure, not a skip. To include real third-party plugins, which cannot
live in the tree, name them in `CODEPP_NPP_PLUGINS`, `;`-separated; each
must load and pass its lifecycle without a dialog. This is opt-in, under
`CI` too: with the variable unset that test skips.

```powershell
$env:CODEPP_NPP_PLUGINS = "C:\npp\plugins\NppExec\NppExec.dll;C:\npp\plugins\mimeTools\mimeTools.dll"
cargo test -p codepp-npp-plugin-test --test plugins third_party -- --nocapture
```

The Windows CI runner should set it to the plugins of a portable
Notepad++ kept on the runner, so every change is checked against real
plugins rather than only Code++'s own.

The harness has been run on a developer machine only, not yet on the CI
runner, whose desktop reads as hidden to every window (§2.7). The
watchdog reads each window's own `WS_VISIBLE` style rather than
`IsWindowVisible` for that reason, and `--timeout` bounds every step
there regardless, but how dialogs behave on the runner is unverified.

### Test the Windows updater binding against the real DLL (Windows)

`codepp_platform::winsparkle` binds `WinSparkle.dll`, which is not in
the tree: the release packaging downloads it for the installer
(DESIGN.md §11.8). Its
unit tests need no DLL. One more drives the real one through the
binding, and is opt-in for that reason:

```powershell
$env:CODEPP_WINSPARKLE_DLL = "C:\path\to\WinSparkle-0.9.4\x64\Release\WinSparkle.dll"
cargo test -p codepp-platform --lib -- winsparkle::tests::the_real_dll --ignored
```

Take the DLL from `WinSparkle-0.9.4.zip` on WinSparkle's GitHub
releases page (`vslavik/winsparkle`). The zip's SHA-256 is
`6037df37fc263bd1650a1c4949681a9d40ffe991d01f35892a406cb5d103c976`. The
binding refuses any other version. The test serves a feed with nothing
newer from `127.0.0.1` and asks for a check without a window, so
nothing appears on screen, no registry key is written, and nothing is
downloaded or installed. It starts the library, which a process can do
once, so it is the only test that may.

To see what the library itself does with a feed that *does* offer an
update, without its windows reaching your screen, start the process on
a desktop of its own (`CreateDesktopW`, then `STARTUPINFO.lpDesktop`):
that is how the measurements in DESIGN.md §11.11 were taken.

### Build a copy of Code++ that can update itself (Windows)

An ordinary build has no updater: "?" → "Update Code++" stays greyed
and nothing is ever checked. A copy can update itself only when all of
this holds (DESIGN.md §11, `codepp_shell::updater`):

- The build was given the feed's URL and the public key updates are
  signed with, in its environment:

  ```powershell
  $env:CODEPP_UPDATE_FEED_URL = "https://…/win.xml"
  $env:CODEPP_UPDATE_PUBLIC_KEY = "<base64 of the 32-byte Ed25519 public key>"
  cargo build --release -p codepp-app
  ```

  Both are compiled in (`option_env!`), and cargo rebuilds when either
  changes. The URL must be `https:`; `http://127.0.0.1:<port>/…` is
  taken too, for a feed served on the same machine in a test.
- The copy was installed by the `.msi`, which records its folder under
  `Software\Code++\Installer` (`InstallFolder`), in `HKEY_LOCAL_MACHINE`
  or `HKEY_CURRENT_USER` by the installation's kind.
- The installation is for one account or for the whole machine; both
  update themselves (DESIGN.md §11.4). A per-machine update installs
  elevated, so it raises a UAC consent prompt that cannot be automated —
  a driven test clicks it by hand.
- `WinSparkle.dll`, version 0.9.4, is beside `codepp.exe`, where the
  `.msi` puts it.

So a build tree never has one, whatever its environment. To try the
whole path, package two versions with the variables set, install the
older for your account (`MSIINSTALLPERUSER=1 ALLUSERS=2`, as under
"Build the installers locally"), and serve a feed that offers the
newer, signed with `winsparkle-tool sign`. Use a key made for the test
(`winsparkle-tool generate-key`), never the project's. Run the installed
copy with `APPDATA` and `TEMP` pointed at scratch folders, and with
`CODEPP_LOG=codepp_shell=debug` to see what the updater's worker decides:
why a copy has no updater is logged at `debug`.

The feed fetch's TLS half has an opt-in test, since it leaves the
machine:

```powershell
$env:CODEPP_FEED_TEST_URL = "https://<a URL that answers 200>"
$env:CODEPP_FEED_TEST_BAD_TLS_URLS = "https://expired.badssl.com/ https://wrong.host.badssl.com/ https://self-signed.badssl.com/"
cargo test -p codepp-platform --lib update_feed::tests::https -- --ignored
```

### Build a copy of Code++ that can update itself (macOS)

`cargo run -p codepp-app` has no updater: "?" → "Update Code++" stays
greyed and nothing is ever checked. On macOS the updater is Sparkle,
which reads everything it needs from the bundle (DESIGN.md §11,
`crates/ui_cocoa/src/updater.rs`), so a copy can update itself only
when it runs from a `Code++.app` that

- names a feed and a key in its `Info.plist` (`SUFeedURL`,
  `SUPublicEDKey`), and
- holds `Contents/Frameworks/Sparkle.framework`.

The packaging script writes both when its environment has the feed and
the key, and builds a bundle without an updater otherwise:

```sh
export CODEPP_RELEASE_VERSION=0.1.0
export CARGO_PROFILE_RELEASE_STRIP=none   # the packaging strips (DESIGN.md §9.1)
cargo build --release --locked --target aarch64-apple-darwin -p codepp-app -p codepp-cppmimetools -p codepp-cppconverter -p codepp-cppexport
echo stand-in > notices.md
CODEPP_UPDATE_FEED_URL=http://127.0.0.1:8765/tux/code-plus-plus/raw/branch/appcast/macos-arm64.xml \
CODEPP_UPDATE_PUBLIC_KEY="<base64 of the 32-byte Ed25519 public key>" \
    bash .forgejo/scripts/package-unix.sh aarch64-apple-darwin macos-arm64 notices.md dist-local
```

The feed's address must be `https:`, or `http://127.0.0.1:<port>/…`
for a feed served on the same machine, and must end in
`/macos-arm64.xml` (`/macos-x64.xml` for the Intel build). The script
downloads Sparkle's release archive from GitHub and checks its hash.

To try the whole path, package two versions (the version is
`CODEPP_RELEASE_VERSION`), sign the newer zip, which also writes the
signed feed, and serve both from `127.0.0.1` under the paths Forgejo
uses (`/<owner>/<repo>/raw/branch/appcast/<feed>` and
`/<owner>/<repo>/releases/download/<tag>/<file>`):

```sh
FORGEJO_URL=http://127.0.0.1:8765 REPO=tux/code-plus-plus TAG=v0.2.0 VERSION=0.2.0 \
CODEPP_UPDATE_PUBLIC_KEY="<the public key, base64>" UPDATE_SIGNING_KEY="<the seed, base64>" \
    python3 .forgejo/scripts/update_feed.py sign dist-local/codepp-macos-arm64-0.2.0.zip macos-arm64.xml
```

The script holds the bundle in the zip against those: it must ask for
the feed at `FORGEJO_URL` and `REPO`, carry that public key, and be
`VERSION`. It needs `openssl` 3 or later on `PATH`, which Homebrew's is
and the system's LibreSSL is not. Use a key made for the test, never
the project's: `openssl genpkey -algorithm ed25519`, whose 32-byte seed
and public key in base64 (the last 32 bytes of `openssl pkey -outform
DER` and of `openssl pkey -pubout -outform DER`) are what
`UPDATE_SIGNING_KEY` and `CODEPP_UPDATE_PUBLIC_KEY` take. Sparkle's own
`sign_update --verify`, from its release archive, checks a feed or a
signature the script made.

Two things to know before running such a copy on a Mac that has a real
Code++:

- **Start the test copy by its binary, with a scratch `HOME`:**
  `HOME=<scratch> dist/Code++.app/Contents/MacOS/codepp`. Code++ finds
  its configuration through `$HOME`, and a copy started any other way
  (`open`, a double click, **Sparkle's "Install and Relaunch"**) gets
  the real one from LaunchServices. `LSEnvironment` in the bundle's
  `Info.plist` does not change that: it sets other variables and not
  `HOME` (measured on macOS 27). The relaunched copy then saves the
  real `session.xml`, writes `updater.xml` and copies its plugins over
  the staged ones. So stop a test at "Ready to Install", or accept that
  the relaunch runs against the real configuration. Quitting the app
  there still installs the update, since Sparkle installs a downloaded
  one as the app quits, but starts nothing.
- **Give the test bundles a bundle identifier of their own**
  (`plutil -replace CFBundleIdentifier`, then `codesign --force --sign -`):
  Sparkle keeps its state in the user defaults of that identifier
  (`SULastCheckTime`, a skipped version), which a scratch `HOME` does
  not move either.

`CODEPP_LOG=info` shows when the framework is loaded, and
`codepp_ui_cocoa=debug` why a copy has no updater. Code++'s own record
of its last check is `updater.xml` in the configuration folder; delete
it to make a check due at the next start.

### Add or change an `NPPM_*` / `NPPN_*` / docking constant, menu id or language number

Verify the number against Notepad++'s published headers, mechanically:

```sh
python tools/npp-abi-check/check.py
```

It fetches upstream's `Notepad_plus_msgs.h` and diffs every place Code++
declares the message ABI — `crates/plugin-host/src/dispatch.rs`,
`plugins/nppcompat-headers/Notepad_plus_msgs.h`, and the few messages
`crates/plugin-sdk/src/lib.rs` repeats — reporting any name whose number
disagrees. A second pass fetches upstream's `Docking.h` and
`dockingResource.h` and diffs the docking constants (`DMN_*`, `DWS_*`,
`CONT_*`, `DOCKCONT_MAX`) in `plugins/nppcompat-headers/Docking.h`,
`crates/plugin-host/src/ffi.rs` and `crates/plugin-sdk/src/lib.rs`. A
third pass fetches upstream's `menuCmdID.h` and diffs the `IDM_*` menu
command ids in `plugins/nppcompat-headers/menuCmdID.h` and
`crates/plugin-host/src/idm.rs`, whose ids `codepp_shell`'s
`host_command` reads for `NPPM_MENUCOMMAND` on every backend. A fourth pass reads the `enum LangType`
in upstream's `Notepad_plus_msgs.h`, which numbers the languages by
position, and diffs the enum in our header of that name and the
`lang_ids!` list in `crates/core/src/lang.rs`. There a language
upstream has and ours lacks fails too, since a plugin may send its
number, and so does an enumerator of upstream's the pass cannot number,
and a language our header declares as a `#define`, other than an older
name for an enumerator. The pass expands no macro, so it refuses an
upstream header where a compiler could read another enum than it does:
one that names `LangType` anywhere but where the enum opens, opens it
inside a brace, uses `<%` for a brace, or defines a macro named like a
language or holding `enum`, `LangType`, a language's name or a brace.
In every pass a name of ours that upstream does not define fails (a
message upstream renamed while keeping its number is only listed as
renamed, as long as upstream's new name keeps that number), and so does
a declaration in a form the check does
not read: a Code++ addition needs a name of its own outside Notepad++'s,
as `CODEPPM_*` messages have. The message pass compares the bases the
messages count from, `NPPMSG`, `RUNCOMMAND_USER` and `NPPN_FIRST`, too,
by the number each stands for, and a `WM_USER` of our own against
upstream's own, or Windows' 0x0400 when upstream defines none. Every C
header is read as the C lexer leaves it for the preprocessor's
directives, so a definition kept in a comment or a string does not
count, and a name of ours that either side defines twice, in any
spelling, fails; one of upstream's we do not use is only warned of. A
header the check cannot read the way a compiler does, such as one with a
comment or a string never closed, a `%:` directive, a trigraph or a raw
string, or an upstream header with a conditional directive or any
directive but a definition, `#undef`, `#pragma once` or an include of a
plain header name, ends the run with a message naming it, and a
definition that uses a macro whose body has a `+`, `<` or `|` outside
its parentheses, which a compiler substitutes as text, fails as one the
check could not evaluate. For an offline run pass local copies with
`--header`, `--docking-header`, `--docking-resource` and
`--menu-header`. Run it by its path, as above: it imports
`abi_sources.py` and `abi_enums.py`, beside it, and `python -I` or `-P`
leaves that folder off the import path.

This is not optional diligence. Six message numbers were wrong for
two phases, three of them landing on *other* real Notepad++ messages,
and the in-repo lock test could not see it because it pins the Rust
constants against the same hand-written literals. The docking family
then turned out to have drifted the same way — `DMN_FIRST` was
`0x1000` against upstream's 1050, so no `DMN_*` the host sent was
recognisable — because the checker did not read the docking headers
yet. The menu ids were worse again: eleven of the 32 Win32 mapped were
wrong, several on other Notepad++ commands, and so were 27 in the
compat `menuCmdID.h`. And the language numbers from 86 up were Code++'s
own until the checker read the enum: a plugin asking about a Go buffer
was told GDScript's number. An in-tree plugin compiled against the same
constants cannot catch this; only a comparison with upstream (or a
probe plugin loaded into a real Notepad++) can. A wrong number is not
an unanswered message — it is a different message answered
confidently. See DESIGN.md §7.4.

When changing the checker itself, keep its three files clean under
black, isort, flake8, pylint and `mypy --strict`, all at their default
settings, as `check.py`'s docstring asks. `abi_sources.py` reads the
sources, `abi_enums.py` reads an enum's list, and `check.py` runs the
passes, which keeps each under pylint's 1000-line limit. pylint would
have caught a bug in the first draft of the menu pass that, after one
mismatch, hid the rest of the pass's report. And keep its work linear
in the size of what it reads: half of that comes off the network, and a
backtracking regular expression, a list built of every match of one, a
resolution by repeated passes and Python's own parser, handed a long
f-string, each turned a crafted header under the 1 MiB cap into a minute
or more of CPU until they were replaced or screened. So it hands the
parser only an expression of at most 1024 characters, every one of them
one a constant is written with, and keeps the parser's warnings off the
terminal. For the same reason a download is one request, answered
`200 OK` without a redirect and framed by a `Content-Length`, as
upstream's are, and the run's downloads have two minutes between them;
and the checker bounds every value it evaluates, escapes a server's
error text and cuts it short, and prints what the console cannot encode
escaped. Keep those too.

Nothing from upstream is vendored: the tool fetches, prints names and
integers, and writes nothing into the tree.

### Update vendored Scintilla / Lexilla

**Source provenance.** Lexilla's canonical git source is
`https://github.com/ScintillaOrg/lexilla.git`, the official repository of the
Scintilla project. Scintilla has no official git repository; its source is on
SourceForge in Mercurial, which cannot be a git submodule. The submodule is
therefore `https://git.fiedler.live/tux/scintilla.git`, a repository of our
own. Its history up to the tag `rel-5-5-2` is that of
`https://github.com/mirror/scintilla`, a community bridge that stopped
following upstream in September 2024. From `rel-5-7-0` on, each release is one
commit made from the official tarball, whose URL and SHA-256 the commit
message names. Nothing of Code++'s goes in there: our changes to Scintilla are
in `crates/scintilla-sys/cxx/` and `build.rs`, which applies them to a copy.
The submodule is pinned to a commit SHA, so a committed pin is safe from
anything that later happens to that repository. Choosing a new pin is not,
which is why a bump checks the source against the official tarball again.

**Import a Scintilla release** into that repository first. Do it on Linux or
macOS, since git on Windows does not record the tarball's executable bits. Set
the version as the download page
(<https://www.scintilla.org/ScintillaDownload.html>) and the tag write it:

```sh
v=XYZ tag=rel-X-Y-Z
cd "$(mktemp -d)"
git clone -c core.autocrlf=false ssh://git@git.fiedler.live/tux/scintilla.git import
curl -fL --proto '=https' -O "https://www.scintilla.org/scintilla$v.tgz"
shasum -a 256 "scintilla$v.tgz"
mkdir upstream && tar xzf "scintilla$v.tgz" -C upstream
cd import
git rm -rq .
cp -R ../upstream/scintilla/. .
find . -name '*.orig' -not -path './.git/*'
```

The last line lists leftovers some tarballs contain. Delete them, then commit,
naming the tarball's URL and SHA-256 in the message, and compare the result
with the tarball:

```sh
git add -A -f .
git commit
git tag "$tag"
mkdir ../check && git archive "$tag" | tar x -C ../check
diff -r ../check ../upstream/scintilla
```

Push only if `diff` lists nothing but the files you deleted:

```sh
git push origin main "$tag"
```

The submodules pin specific Scintilla and Lexilla release tags. To bump:

```sh
cd crates/scintilla-sys/vendor/scintilla
git fetch --tags
git checkout rel-X-YY-Z
cd ../lexilla
git fetch --tags
git checkout rel-X-YY-Z
cd ../../../..
cargo build -p codepp-scintilla-sys     # recompile against new source
cargo test -p codepp-scintilla-sys      # smoke test must pass
```

Before committing the new pin, compare each submodule's files with the release
archive downloaded afresh from scintilla.org (`git archive HEAD` and `diff -r`,
as above), and reject the bump if they differ in anything but leftovers and
repository housekeeping files.

The build stops if upstream changed something Code++ replaces: a function of
`Editor.cxx`, a line `stage_include`, `CORE_PATCHES`,
`GTK_PATCHES`, `COCOA_PATCHES` or `LEXER_PATCHES` rewrites or, in the macOS build only, `QuartzTextLayout.h`. Port the change, then update the fingerprint in
`build.rs` if it has one. A bump is therefore not checked until it has built on
Linux and macOS too, there or in CI.

Commit the submodule pointer bumps in the same commit that adapts any code to API changes.

Comments in `crates/editor/src/theme.rs`, `crates/scintilla-sys/src/lib.rs` and
`crates/core/src/lang.rs`, and `docs/lexers-coverage.md`, cite lexers by line
number and sometimes by function. Those are of the Lexilla release the comment
was written against, up to 5.4.9, and are not updated at a bump: go by the
names of the lexer's word lists and styles. R, YAML, diff and props were
restructured in 5.5 and 5.6.

**After pulling a bump**, update the submodules too: `git pull` leaves them
where they were, and the build then stops at one of the checks above, though
upstream changed nothing.

```sh
git submodule sync
git submodule update --init --recursive
```

The first line is needed once only, in a clone made before the Scintilla
submodule's address changed in December 2026. `git config submodule.recurse true`
makes `git pull` do the second by itself from then on. It covers other commands
too, `checkout` and `reset` among them: leave it off in a clone where you bump a
submodule, or a branch switch or `git reset --hard` can move the submodule off
the release you are trying.

### Check the documentation

```sh
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --document-private-items
```

CI runs this on every runner (DESIGN.md §9.3). Private items are
documented because these crates' docs are written for maintainers and
link private helpers by design. `[workspace.lints.rustdoc]` in the root
`Cargo.toml` allows that one lint, and every other rustdoc warning
fails. Each runner sees different cfg-gated docs, so check another
platform's with the `--target` and the variables in the next section.
If an error shows no file location, `--message-format json` has it:
the human-readable output omits it when rustdoc merges a module's outer
and inner docs.

Three habits keep it passing on every target:
- Link only items that exist wherever the doc is compiled. The crate
  docs of the cfg-gated `ui_*` crates are compiled on every OS, while
  their items exist on one, so name those, test modules, and
  `debug_assertions`-only or other-OS items in a code span instead.
- Brackets that are not a link, such as `wordlist[0]`, go in a code
  span.
- Give a module its docs in one place. With a `///` on its `mod` line
  as well as its own `//!`, rustdoc resolves the module doc's links
  from the parent instead of the module.

### Catch cross-platform breakage before pushing

CI fans out across three runners, so a change that only builds on your
host burns a full CI cycle to tell you. `cargo check --target` catches
most of it locally in seconds — no cross-linker needed, because `check`
does not link:

```sh
rustup target add aarch64-apple-darwin x86_64-pc-windows-msvc
CODEPP_SKIP_NATIVE_BUILD=1 cargo check --workspace --all-targets \
    --target aarch64-apple-darwin
CODEPP_SKIP_NATIVE_BUILD=1 cargo check -p codepp-ui-win32 --all-targets \
    --target x86_64-pc-windows-msvc
```

`CODEPP_SKIP_NATIVE_BUILD=1` is what makes this work from another host.
`cargo check` still runs build scripts, and
`crates/scintilla-sys/build.rs` compiles the vendored Scintilla and
Lexilla for the *target*: the Win32 backend needs a Windows SDK, and
the Cocoa backend is Objective-C++ that needs Apple's clang and the
macOS SDK. The variable skips that compile. Without it, only the crates
that do not depend on `codepp-scintilla-sys`, such as `codepp-core`,
`codepp-platform` and `codepp-udl`, check cleanly, and everything else
stops in that build script. From Windows, for example, a macOS check
fails there with `failed to find tool "c++"`.

The backends are what these checks are for. `ui_win32`, the largest
crate in the workspace, and `ui_cocoa` are each gated on their own OS,
so a build anywhere else compiles them to an *empty* rlib and verifies
nothing. The Windows check names `codepp-ui-win32` rather than the
workspace because `codepp-app`'s and the plugins' build scripts compile
a Windows resource with `rc.exe` for that target, which the variable
does not skip. The GTK bindings' own build scripts, which the variable
does not reach, ask `pkg-config` for the target's GTK development
files, and so does `codepp-platform`'s on a Linux target, through
`glib-sys`, for the HMAC its plugin panel key takes from GLib. So
nearly every crate needs them for a Linux check. The bindings use
`system-deps`, which skips `pkg-config` for a library whose
`SYSTEM_DEPS_<NAME>_NO_PKG_CONFIG` is set, as long as
`SYSTEM_DEPS_<NAME>_LIB` names a library to link. A type check links
nothing, so any name will do, and these ten cover the workspace:

```sh
for n in GLIB_2_0 GOBJECT_2_0 GIO_2_0 GDK_PIXBUF_2_0 CAIRO CAIRO_GOBJECT \
         PANGO ATK GDK_3_0 GTK_3_0; do
  export SYSTEM_DEPS_${n}_NO_PKG_CONFIG=1 SYSTEM_DEPS_${n}_LIB=x
done
CODEPP_SKIP_NATIVE_BUILD=1 cargo check --workspace --all-targets \
    --target x86_64-unknown-linux-gnu
```

The names are the bindings' `[package.metadata.system-deps]` keys in
shouty snake case, so `gtk+_3_0` is `GTK_3_0`. If an update of the
bindings adds a library, the check fails in that `-sys` crate's build
script; add the key its `Cargo.toml` names. Like the skipped native
build, the placeholder names break anything that links, so keep them
out of a real Linux build.

`cargo check` never links, so skipping the native build costs nothing
there. Anything that *does* link — a binary or a test target — fails
with unresolved `scintilla_*` symbols instead, and the build script
hard-errors if it sees the variable alongside `CI`. Never set it in a
workflow or runner environment.

**A stand-in `rc.exe` covers the rest of the Windows workspace.**
Neither `cargo check` nor `cargo doc` links, so the resource that
`codepp-app`'s and the plugins' build scripts compile only has to exist.
An executable named `rc.exe` early on `PATH` that creates the file after
`/fo` lets the whole workspace check for Windows:

```sh
mkdir -p ~/.local/fake-rc
cat > ~/.local/fake-rc/rc.exe <<'EOF'
#!/bin/sh
# Stand-in for the Windows SDK's rc.exe, for builds that do not link:
# it creates the .res named after /fo and exits 0.
set -eu
while [ "$#" -gt 0 ]; do
  if [ "$1" = /fo ]; then shift; : > "$1"; fi
  shift
done
EOF
chmod +x ~/.local/fake-rc/rc.exe
PATH="$HOME/.local/fake-rc:$PATH" CODEPP_SKIP_NATIVE_BUILD=1 \
    cargo check --workspace --all-targets --target x86_64-pc-windows-msvc
```

Keep it off `PATH` for anything that links: the empty file it writes is
not a real resource.

**This does not cover host-conditional dependencies.** Cargo matches
`[target.'cfg(...)'.build-dependencies]` against the **host** triple,
not the `--target` one, because build scripts run on the host. A build
dependency gated that way is present on your machine and absent on a
runner with a different OS, and no amount of `--target` checking on one
host will reveal it — this bit `pkg-config` in Phase 5 m1 and broke
both the macOS and Windows runners with `E0433: cannot find module or
crate pkg_config` while Linux stayed green. Declare build dependencies
unconditionally and branch on `CARGO_CFG_TARGET_OS` inside `build.rs`
instead; that variable describes the *target*, which is what such
decisions actually want.

### Diagnostics and performance measurement

```sh
codepp --help                 # flags and environment
codepp --verbose              # turn the tracing sink on at `info`
CODEPP_LOG=codepp_shell=debug codepp   # per-crate filter; no flag needed
codepp --perf file.rs         # log the DESIGN.md §8 measurements
```

The sink is **off** unless asked for, so the ~230 `tracing::` call sites
cost nothing in a normal run (DESIGN.md §5.5). Before this existed there
was no subscriber at all and every one of them was silently discarded.

On Windows `codepp.exe` is a GUI-subsystem program, so it has no console
of its own (DESIGN.md §9.1). A run that asked for output with one of the
lines above joins the console of the terminal it was started from;
output redirected to a file or a pipe goes there instead, as usual. Two
things differ from a console program. `cmd` and PowerShell do not wait
for it, so `codepp --help` prints after the prompt has come back: pipe
it (`codepp --help | more`) or use `start /wait codepp --help` to wait.
And a plain `codepp file.txt` joins nothing, so it prints nothing to the
terminal, and Ctrl+C there or closing the terminal does not end it; with
`--verbose`, `--perf` or `CODEPP_LOG` both do. A panic joins the
terminal to print its message, in a plain run too.

On Windows one Code++ runs for each configuration folder: a second
start hands its file to the first and exits (DESIGN.md §7.4, the entry
on "Edit with Code++"). So a `codepp` started while a Code++ on the
same folder is open, the installed one included, opens no window of its
own. `cargo run -p codepp-app` then brings the other one to the front,
`--perf` measures nothing, and with `--verbose` the one line logged
says the start was handed over. To run a build beside the Code++ you
work in, give it a configuration folder of its own, as every scripted
run has: set `APPDATA` to a scratch folder for that process. The
Code++ that runs holds `instance-<machine>-s<N>.lock` in its folder
open, `N` being the Windows session's number. The file stays when
Code++ has gone, and nothing is wrong with one that is left.

`CODEPP_LOG` *overrides* `--verbose` rather than adding to it, so
combining a narrow filter with `--perf` silently drops the
measurements — name the target explicitly if you want both:
`CODEPP_LOG=codepp_shell=debug,codepp::perf=info codepp --perf`.

`--perf` reports cold start (`main()` to first draw) once, and the
keystroke-latency distribution **at exit** — so quit the window
normally rather than killing the process, or the distribution is lost.

**Delete `session.xml` before measuring memory or cold start.** Code++
restores the previous session by design, so launching the binary and
reading `phys_footprint` measures whatever was last open — which drifts
upward over a working day and is not the "one empty buffer" figure
DESIGN.md §8 budgets. Measured on macOS: 18.5 MB clean, 29.3 MB with one
10 000-line file open, 76 MB with an accumulated five-file session. That
mistake stood in §8 for four milestones.

`--perf` reports two distributions: keystroke latency, and the **gap
between arriving keystrokes**. Read the second before the first — a
latency p99 means something different at 8 characters per second than
at 20, and it is the only way to know what an input tool actually
delivered. `xdotool type --delay N` types a character every *N/2* ms
despite its man page, so trusting the flag understates the rate by 2×.

Read DESIGN.md §8 before drawing conclusions. It records the measured
figures on both backends now — GTK at p99 4.62 ms at a fast-human rate,
inside the 5 ms budget; Win32 at p99 ≈ 7–9 ms and cold start ≈ 94 ms,
both outside their budgets — plus the GTK tail above ~15 char/s whose
cause is still unidentified and three retracted earlier conclusions.

All three backends close the cold-start interval on Scintilla's
`SCN_PAINTED`, so the figures are the same quantity. macOS did **not**
until Phase 5 m4b: it marked before `-[NSApplication run]`, which is
before the window is ordered front and before anything paints, and its
m1–m3a figures are retracted for that reason. macOS's figures arrived in
Phase 5 m4b, from a local `NSEvent` monitor: p99 ≈ 20 ms, 4x the
budget and the worst of the three. That one is profiled and
partly fixed: every keystroke repaints every visible line, and a
`CTLine` cache in `crates/scintilla-sys/cxx/QuartzTextLayout.h` took a
third off it (p99 15.6 ms at 64 visible lines, 4.0 ms at 14). Latency
scales with window height; §8 lists five refuted causes so they are not
re-tried.

To reproduce the Win32 numbers on a Windows session, `SendKeys.SendWait`
from a PowerShell harness is what those measurements used — the
tool's sync-per-key round trip is ~35 ms on its own, so a
`Start-Sleep -Milliseconds 100` between calls lands near the ≈7 char/s
"fast typist" band, and `Start-Sleep -Milliseconds 15` saturates near
20 char/s (the tool's own delivery cost bounds it, so the sleep
below ~15 ms stops mattering). Drive the process's
`MainWindowHandle` rather than `FindWindowW`; that avoids depending
on the main-window class name (`CodePlusPlusMainWindow` at the time
of writing) and works even if the process took a moment to register
its class. Quit with a `PostMessageW WM_CLOSE`, not `Stop-Process` —
the distribution is emitted at pump-exit and is lost on a kill.

To drive a Win32 *dialog* from a script rather than the editor,
three things make it deterministic. Launch the binary with `APPDATA`
pointed at a scratch directory (the child process's environment
only), so the run restores a `session.xml` you wrote and never
touches the real one. Post `WM_COMMAND` with the menu id to
`MainWindowHandle` instead of sending keystrokes — no focus games,
and it works from a non-interactive session. Read a `MessageBoxW`'s
body through `GetDlgItem(hwnd, 0xFFFF)` and `GetWindowTextW` (declared
`CharSet.Unicode`; the ANSI marshal truncates at the first NUL) and
dump it as code points, since a bidi override is invisible in a
console. This is how the `show_error_dialog` sanitization was checked
against a pre-change build (DESIGN.md §7.4).

### Build the installers locally

The release workflow's packaging scripts run on a developer machine too, against a release build of the same target. They need the bundled crates' notices, which the workflow generates with `cargo about`; any non-empty file stands in for a local try. `docs/RELEASING.md` §1 says what each package holds.

Windows, for the zip and the `.msi`. The installer is built with WiX, which runs on .NET, so `dotnet` must be on PATH (`winget install Microsoft.DotNet.SDK.10`). The script downloads the WiX version it names from nuget.org, and WinSparkle's release zip from GitHub, at each run, checks them against the hashes it holds, and installs nothing:

```powershell
$env:CODEPP_RELEASE_VERSION = '0.1.0-dev.local'
cargo build --release --locked --target x86_64-pc-windows-msvc -p codepp-app -p codepp-cppmimetools -p codepp-cppconverter -p codepp-cppexport
Set-Content notices.md 'stand-in'
powershell -NoProfile -ExecutionPolicy Bypass -File .forgejo\scripts\package-windows.ps1 -Target x86_64-pc-windows-msvc -Label windows-x64 -Notices notices.md -OutDir dist-local
```

To try the installer without administrator rights, install it for your account alone, and remove it the same way:

```powershell
msiexec /i dist-local\codepp-windows-x64-0.1.0-dev.local.msi MSIINSTALLPERUSER=1 ALLUSERS=2
msiexec /x dist-local\codepp-windows-x64-0.1.0-dev.local.msi
```

After a change to `packaging/windows/codepp.wxs`, run Windows Installer's own checks on the result. They come with WiX, which the packaging script does not leave behind, so install it once as a tool, at the version the script names (`dotnet tool install --global wix --version 5.0.2`), and then `wix msi validate <file>.msi`. Four warnings are expected (ICE40, ICE57, ICE61, ICE69; DESIGN.md §9.2 says why each); an error is not.

Linux, for the tarball and the `.deb`, on Debian or Ubuntu (`dpkg-deb` and `dpkg-shlibdeps` come with `build-essential`):

```sh
export CODEPP_RELEASE_VERSION=0.1.0-dev.local
cargo build --release --locked --target x86_64-unknown-linux-gnu -p codepp-app -p codepp-cppmimetools -p codepp-cppconverter -p codepp-cppexport
echo stand-in > notices.md
bash .forgejo/scripts/package-unix.sh x86_64-unknown-linux-gnu linux-amd64 notices.md dist-local
apt-get -s install ./dist-local/codepp-linux-amd64-0.1.0-dev.local.deb   # what installing it would do, without root
```

macOS is the same script with `aarch64-apple-darwin macos-arm64` (or `x86_64-apple-darwin macos-x64`), and writes the zip and the `.dmg`. Build with `CARGO_PROFILE_RELEASE_STRIP=none` there: the script strips the files itself (DESIGN.md §9.1).

### Run a single phase's demo

Each phase in DESIGN.md §7.2 has a Demo column. The current phase's demo is always reachable via:

```sh
cargo run -p codepp-app
```

with manual steps from the Demo description.

---

## 6. Troubleshooting

| Symptom | Cause | Fix |
| --- | --- | --- |
| `error: linker 'link.exe' not found` on Windows | MSVC not on PATH | Open a **Developer** PowerShell, not a plain one. |
| `gtk+-3.0 not found` / `pkg-config exited with status code 1` on Linux | `libgtk-3-dev` missing | Install GTK dev packages from §3.1. |
| `error: failed to run custom build command for codepp-scintilla-sys` | Submodules not initialized | `git submodule update --init --recursive`. |
| Build is slow on every `cargo build` | Incremental compilation off, or full rebuild of Scintilla each time | Confirm no `cargo clean` in your loop; Scintilla object files are cached in `target/`. |
| Plugin DLL fails to load with "not a valid Win32 application" | Plugin built for x86, app built for x64 (or vice versa) | Rebuild the plugin for the matching architecture. |

For anything not listed: file an issue with the full output of `cargo build --workspace -vv`, your platform, and your rustc/toolchain version.
