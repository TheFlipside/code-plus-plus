//! The harness, run as the CLI it is, against real plugin DLLs.
//!
//! Each case starts `npp-plugin-test` as its own process, so a plugin
//! that crashes takes down that case alone and shows in its exit
//! status, and so the plugins' global state cannot leak between cases.
//!
//! The in-tree plugins (`example-hello` and the three clean-room
//! defaults) are found beside the harness binary, where `cargo build
//! --workspace` puts them. A case whose DLL is missing skips with a
//! message on a developer's machine and fails when `CI` is set, so CI
//! cannot go green on a build that never ran it. `cargo test -p
//! codepp-npp-plugin-test` does not rebuild those DLLs, so locally a
//! stale one from an earlier build is what gets tested; build the
//! workspace first. CI does (`.forgejo/workflows/ci.yml`).
//!
//! Third-party plugins — the real Notepad++ plugins DESIGN.md §5.6 asks
//! this harness to load, which cannot live in the tree (most are GPL) —
//! are named in `CODEPP_NPP_PLUGINS`, a `;`-separated list of DLL paths.
//! That is opt-in, under CI too: with it unset the case skips. Each
//! plugin must load, and its load and lifecycle must pass without a
//! dialog; their messages Code++ does not handle are reported, not
//! failed. See DEVELOPMENT.md.

#![cfg(target_os = "windows")]

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use codepp_plugin_host::PLUGIN_CMD_ID_BASE;

const HARNESS: &str = env!("CARGO_BIN_EXE_npp-plugin-test");

/// The env var naming third-party plugin DLLs.
const THIRD_PARTY_VAR: &str = "CODEPP_NPP_PLUGINS";

/// A finished run: its exit status, its report and its stderr.
struct Outcome {
    code: Option<i32>,
    report: String,
    stderr: String,
}

impl Outcome {
    fn lines(&self, prefix: &str) -> Vec<&str> {
        self.report
            .lines()
            .filter(|l| l.starts_with(prefix))
            .collect()
    }

    fn has(&self, line: &str) -> bool {
        self.report.lines().any(|l| l == line)
    }

    /// The report and stderr, for an assertion's message.
    fn shown(&self) -> String {
        format!("{}\n--- stderr ---\n{}", self.report, self.stderr)
    }

    fn assert_pass(&self) {
        assert_eq!(self.code, Some(0), "{}", self.shown());
        assert!(self.has("verdict: PASS"), "{}", self.shown());
    }
}

/// Run the harness with `args`, plugins last.
fn run<S: AsRef<OsStr>>(args: &[S]) -> Outcome {
    let output = Command::new(HARNESS)
        .args(["--timeout", "20"])
        .args(args)
        .output()
        .expect("start the harness");
    Outcome {
        code: output.status.code(),
        report: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// An in-tree plugin's DLL beside the harness, or `None` (with a skip
/// message) when it was not built. Fails instead under CI.
fn in_tree(name: &str) -> Option<PathBuf> {
    let dll = Path::new(HARNESS)
        .parent()
        .expect("the harness has a folder")
        .join(format!("{name}.dll"));
    if dll.is_file() {
        return Some(dll);
    }
    assert!(
        std::env::var_os("CI").is_none(),
        "{} is missing; CI must run `cargo build --workspace` before the tests",
        dll.display()
    );
    eprintln!(
        "skipping: {} is not built; run `cargo build --workspace` first",
        dll.display()
    );
    None
}

/// Run one in-tree plugin on `text`, selected, through `commands`.
fn run_on_text(dll: &Path, text: &str, commands: &[&str]) -> Outcome {
    let mut args: Vec<&OsStr> = vec![
        OsStr::new("--text"),
        OsStr::new(text),
        OsStr::new("--select-all"),
    ];
    for command in commands {
        args.push(OsStr::new("--run"));
        args.push(OsStr::new(command));
    }
    args.push(dll.as_os_str());
    run(&args)
}

#[test]
fn example_hello_loads_and_its_command_reaches_the_real_scintilla() {
    let Some(dll) = in_tree("example_hello") else {
        return;
    };
    let out = run(&[
        OsStr::new("--run"),
        OsStr::new("Insert Hello"),
        dll.as_os_str(),
    ]);
    out.assert_pass();
    assert!(out.has("  load: ok"), "{}", out.shown());
    assert!(out.has("  name: \"Example Hello\""), "{}", out.shown());
    assert!(
        out.has(&format!(
            "  item 0: \"Insert Hello\" cmd={PLUGIN_CMD_ID_BASE}"
        )),
        "{}",
        out.shown()
    );
    assert!(
        out.has(&format!(
            "command: \"Insert Hello\" cmd={PLUGIN_CMD_ID_BASE}"
        )),
        "{}",
        out.shown()
    );
    // The command asked the host which view is current, then sent the
    // text to that view through `SendMessage`, where the real Scintilla
    // inserted it at the caret.
    assert!(
        out.has("nppm: NPPM_GETCURRENTSCINTILLA x1"),
        "{}",
        out.shown()
    );
    assert!(out.has("sci: SCI_INSERTTEXT x1"), "{}", out.shown());
    let buffer = out.lines("buffer: ");
    assert!(
        buffer
            .first()
            .is_some_and(|b| b.starts_with("buffer: \"Hello from plugin")),
        "{}",
        out.shown()
    );
    // Its first panel is registered from NPPN_TBMODIFICATION, which only
    // reaches it if the load-time notifications were delivered.
    assert!(
        out.has("dock: \"Example Hello Panel\" module=\"example_hello.dll\" dlg_id=1"),
        "{}",
        out.shown()
    );
    // Nothing it sends goes unanswered, and nothing was declined.
    assert!(out.lines("unhandled: ").is_empty(), "{}", out.shown());
    assert!(out.lines("declined: ").is_empty(), "{}", out.shown());
}

/// A plugin's command asks for one of Notepad++'s, which the harness has no
/// counterpart of and records, and goes on.
#[test]
fn example_hello_asks_for_a_new_tab_and_writes_on() {
    let Some(dll) = in_tree("example_hello") else {
        return;
    };
    let args = ["--text", "", "--run", "New Tab With Hello"].map(OsStr::new);
    let out = run(&[args[0], args[1], args[2], args[3], dll.as_os_str()]);
    out.assert_pass();
    assert!(out.has("request: menu command 41001"), "{}", out.shown());
    assert!(out.has("buffer: \"Hello from plugin\""), "{}", out.shown());
}

/// Scintilla's own notifications reach a plugin's `beNotified`: with its
/// "Close Brackets While Typing" ticked, example-hello answers the
/// `SCN_CHARADDED` of a typed opening bracket with the closing one, by a
/// `SCI_INSERTTEXT` it sends from inside the notification, and leaves
/// the caret between the two.
#[test]
fn example_hello_closes_a_typed_bracket_from_scn_charadded() {
    let Some(dll) = in_tree("example_hello") else {
        return;
    };
    let typed = |commands: &[&str]| {
        let mut args: Vec<&OsStr> = vec![OsStr::new("--text"), OsStr::new("")];
        for command in commands {
            args.push(OsStr::new("--run"));
            args.push(OsStr::new(command));
        }
        args.extend([OsStr::new("--type"), OsStr::new("f(x[\""), dll.as_os_str()]);
        run(&args)
    };

    let out = typed(&["Close Brackets While Typing"]);
    out.assert_pass();
    assert!(out.has("buffer: \"f(x[\\\"\\\"])\""), "{}", out.shown());
    // One insertion for each of the three characters that open something,
    // and none for the two that do not.
    assert!(out.has("sci: SCI_INSERTTEXT x3"), "{}", out.shown());
    assert!(out.lines("unhandled: ").is_empty(), "{}", out.shown());
    assert!(out.lines("declined: ").is_empty(), "{}", out.shown());

    // Unticked, which is how it starts, and ticked and unticked again,
    // the plugin leaves the typing as it is.
    for commands in [
        &[][..],
        &["Close Brackets While Typing", "Close Brackets While Typing"],
    ] {
        let out = typed(commands);
        out.assert_pass();
        assert!(out.has("buffer: \"f(x[\\\"\""), "{}", out.shown());
        assert!(
            out.lines("sci: SCI_INSERTTEXT").is_empty(),
            "{}",
            out.shown()
        );
    }
}

#[test]
fn cppmimetools_encodes_base64_and_decodes_it_back() {
    let Some(dll) = in_tree("cppmimetools") else {
        return;
    };
    // Six bytes encode to eight characters with no padding, so the
    // expected text does not depend on whether the encoder pads.
    let encoded = run_on_text(&dll, "hello!", &["Base64 Encode"]);
    encoded.assert_pass();
    assert!(encoded.has("buffer: \"aGVsbG8h\""), "{}", encoded.shown());
    assert!(
        encoded.has("sci: SCI_REPLACETARGET x1"),
        "{}",
        encoded.shown()
    );
    assert!(encoded.has("  name: \"MIME Tools\""), "{}", encoded.shown());
    // Separators are null-`pFunc` items, reported as such.
    assert!(
        encoded
            .lines("  item ")
            .iter()
            .any(|l| l.ends_with(": separator")),
        "{}",
        encoded.shown()
    );

    let decoded = run_on_text(&dll, "aGVsbG8h", &["Base64 Decode"]);
    decoded.assert_pass();
    assert!(decoded.has("buffer: \"hello!\""), "{}", decoded.shown());

    // And the two in one run, each on the whole buffer.
    let both = run_on_text(&dll, "hello!", &["Base64 Encode", "Base64 Decode"]);
    both.assert_pass();
    assert!(both.has("buffer: \"hello!\""), "{}", both.shown());
    assert!(both.has("sci: SCI_REPLACETARGET x2"), "{}", both.shown());

    // The unpadded form decodes back.
    let round_trip = run_on_text(&dll, "hello", &["Base64 Encode", "Base64 Decode strict"]);
    round_trip.assert_pass();
    assert!(
        round_trip.has("buffer: \"hello\""),
        "{}",
        round_trip.shown()
    );
}

/// Each Base64 command reaches its own code. Every answer below was
/// measured against the upstream mimeTools, and each input tells its
/// command apart from the others enough that swapping any two menu
/// items' callbacks fails here (swapping strict and lenient decoding was
/// tried). A one-way miswiring can slip through: "with padding" gives
/// the same answer as "with Unix EOL" on a short input.
#[test]
fn cppmimetools_each_base64_command_does_its_own_job() {
    let Some(dll) = in_tree("cppmimetools") else {
        return;
    };
    let a49 = "A".repeat(49);
    let unix_lines = format!("{}\\nQQ==", "QUFB".repeat(16));
    for (command, text, answer) in [
        ("Base64 Encode", "hello", "aGVsbG8"),
        ("Base64 Encode with padding", "hello", "aGVsbG8="),
        (
            "Base64 Encode with Unix EOL",
            a49.as_str(),
            unix_lines.as_str(),
        ),
        ("Base64 Encode by line", "hello\r\nab", "aGVsbG8\\r\\nYWI"),
        // Padding mid-stream: skipped by one decoder, refused by the
        // strict one, which leaves the selection as it was.
        ("Base64 Decode", "aGVs=bG8", "hello"),
        ("Base64 Decode strict", "aGVs=bG8", "aGVs=bG8"),
        ("Base64 Decode by line", "aGVs bG8=", "hel lo"),
    ] {
        let out = run_on_text(&dll, text, &[command]);
        out.assert_pass();
        assert!(
            out.has(&format!("buffer: \"{answer}\"")),
            "{command}: {}",
            out.shown()
        );
    }
}

#[test]
fn cppconverter_converts_to_hex_and_back() {
    let Some(dll) = in_tree("cppconverter") else {
        return;
    };
    // The upstream NppConverter's default format: no separator, and a
    // line break in the document's line ending after each 16 bytes.
    let encoded = run_on_text(&dll, "hello", &["ASCII -> HEX"]);
    encoded.assert_pass();
    assert!(encoded.has("buffer: \"68656C6C6F\""), "{}", encoded.shown());
    assert!(
        encoded.has("sci: SCI_REPLACETARGET x1"),
        "{}",
        encoded.shown()
    );
    let long = run_on_text(&dll, "0123456789abcdefg", &["ASCII -> HEX"]);
    long.assert_pass();
    assert!(
        long.has("buffer: \"30313233343536373839616263646566\\r\\n67\""),
        "{}",
        long.shown()
    );

    // Pairs decode with or without whitespace between them.
    for hex in ["68656C6C6F", "68 65 6C 6C 6F"] {
        let decoded = run_on_text(&dll, hex, &["HEX -> ASCII"]);
        decoded.assert_pass();
        assert!(decoded.has("buffer: \"hello\""), "{}", decoded.shown());
    }
}

/// Run `command` of `dll` on `text` with the selection `select` makes,
/// given as harness arguments.
fn run_on_selection(dll: &Path, text: &str, select: &[&str], command: &str) -> Outcome {
    let mut args: Vec<&OsStr> = vec![OsStr::new("--text"), OsStr::new(text)];
    args.extend(select.iter().map(OsStr::new));
    args.extend([OsStr::new("--run"), OsStr::new(command), dll.as_os_str()]);
    run(&args)
}

/// A selection of several ranges is left as it is, with the reason on
/// the status bar, by both plugins that transform a selection; a
/// rectangle on one line is one range and is converted.
///
/// Before this was refused, a rectangle over three lines had the
/// unselected text between its pieces replaced too (`abc def`, `ghi jkl`
/// and `mno pqr`, a rectangle over the second words, became
/// `abc ZGVmDQpqa2wNCnBxcg0K`), and a multiple selection had the
/// encoding of all its ranges written over the main one. The upstream
/// mimeTools does nothing for such a selection, and the upstream
/// `NppConverter` loses text (measured, Notepad++ 8.9.9.1).
#[test]
fn a_selection_of_several_ranges_is_left_alone() {
    // Lines start at 0, 9 and 18: 13..16 is `jkl`, and a rectangle from
    // 4 to 25 is columns 4 to 7 of all three lines. In the hex text lines
    // start at 0 and 15: 0..6 is `414243` and 22..28 `4A4B4C`.
    let text = "abc def\r\nghi jkl\r\nmno pqr\r\n";
    let shown = "abc def\\r\\nghi jkl\\r\\nmno pqr\\r\\n";
    let hex_text = "414243 444546\r\n474849 4A4B4C\r\n";
    let hex_shown = "414243 444546\\r\\n474849 4A4B4C\\r\\n";
    let mut ran = false;
    for (plugin, status) in [
        ("cppmimetools", "MIME Tools: select one range, not several"),
        ("cppconverter", "Converter: select one range, not several"),
    ] {
        let Some(dll) = in_tree(plugin) else {
            continue;
        };
        ran = true;
        let (encode, encoded) = if plugin == "cppmimetools" {
            ("Base64 Encode", "abc ZGVm\\r\\nghi jkl\\r\\nmno pqr\\r\\n")
        } else {
            ("ASCII -> HEX", "abc 646566\\r\\nghi jkl\\r\\nmno pqr\\r\\n")
        };
        let several: [&[&str]; 4] = [
            &["--select", "0..3", "--select", "13..16"],
            &["--select", "16..13", "--select", "0..3"],
            &["--select-rect", "4..25"],
            // Past the end is the end: a rectangle to the last, empty line.
            &["--select-rect", "4..18446744073709551615"],
        ];
        for select in several {
            let out = run_on_selection(&dll, text, select, encode);
            out.assert_pass();
            assert!(
                out.has(&format!("buffer: \"{shown}\"")),
                "{plugin} {select:?}: {}",
                out.shown()
            );
            assert!(
                out.lines("status-bar: ")
                    .iter()
                    .any(|l| l.ends_with(&format!("{status:?}"))),
                "{plugin} {select:?}: {}",
                out.shown()
            );
            assert!(
                out.lines("sci: SCI_REPLACETARGET").is_empty(),
                "{plugin} {select:?}: {}",
                out.shown()
            );
        }
        let one_line = run_on_selection(&dll, text, &["--select-rect", "4..7"], encode);
        one_line.assert_pass();
        assert!(
            one_line.has(&format!("buffer: \"{encoded}\"")),
            "{plugin}: {}",
            one_line.shown()
        );
        // One range given with --select is an ordinary selection.
        let plain = run_on_selection(&dll, text, &["--select", "7..4"], encode);
        plain.assert_pass();
        assert!(
            plain.has(&format!("buffer: \"{encoded}\"")),
            "{plugin}: {}",
            plain.shown()
        );
        if plugin == "cppconverter" {
            let out = run_on_selection(
                &dll,
                hex_text,
                &["--select", "0..6", "--select", "22..28"],
                "HEX -> ASCII",
            );
            out.assert_pass();
            assert!(
                out.has(&format!("buffer: \"{hex_shown}\"")),
                "{}",
                out.shown()
            );
        } else {
            let out = run_on_selection(
                &dll,
                "aGVs\r\nbG8h\r\n",
                &["--select", "0..4", "--select", "6..10"],
                "Base64 Decode",
            );
            out.assert_pass();
            assert!(
                out.has("buffer: \"aGVs\\r\\nbG8h\\r\\n\""),
                "{}",
                out.shown()
            );
        }
    }
    if !ran {
        eprintln!("skipping: neither plugin is built");
    }
}

#[test]
fn cppexport_hands_its_html_to_the_host() {
    let Some(dll) = in_tree("cppexport") else {
        return;
    };
    let out = run(&[
        OsStr::new("--run"),
        OsStr::new("Copy HTML to Clipboard"),
        dll.as_os_str(),
    ]);
    out.assert_pass();
    // Through Code++'s own extension message, which the harness records
    // rather than putting on the real clipboard.
    assert!(out.has("nppm: CODEPPM_SETCLIPBOARD x1"), "{}", out.shown());
    let offered = out.lines("clipboard: format=html bytes=");
    assert_eq!(offered.len(), 1, "{}", out.shown());
    let bytes: usize = offered[0]
        .trim_start_matches("clipboard: format=html bytes=")
        .parse()
        .expect("a byte count");
    assert!(bytes > 0, "{}", out.shown());
    assert!(
        out.has("status-bar: 0 \"Export: HTML copied to clipboard\""),
        "{}",
        out.shown()
    );
}

#[test]
fn the_four_in_tree_plugins_load_in_one_pass() {
    let dlls: Vec<PathBuf> = ["example_hello", "cppmimetools", "cppconverter", "cppexport"]
        .into_iter()
        .filter_map(in_tree)
        .collect();
    if dlls.len() < 4 {
        return;
    }
    let out = run(&dlls);
    out.assert_pass();
    assert_eq!(out.lines("  load: ok").len(), 4, "{}", out.shown());
    // Every item, separators included, takes the next command id in
    // load order, so across the four the ids are one unbroken run from
    // the base with none repeated. Load order is discovery's (plugin
    // folders sorted by name, as in the editor), not the command line's:
    // cppconverter loads first and its first item takes the base.
    let items = out.lines("  item ").len();
    let mut ids: Vec<i32> = out
        .lines("  item ")
        .iter()
        .filter_map(|l| l.rsplit_once(" cmd=").map(|(_, id)| id))
        .map(|id| {
            id.split(' ')
                .next()
                .unwrap_or(id)
                .parse()
                .expect("a command id")
        })
        .collect();
    let commands = ids.len();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(
        ids.len(),
        commands,
        "a command id repeats:
{}",
        out.shown()
    );
    assert_eq!(ids.first(), Some(&PLUGIN_CMD_ID_BASE), "{}", out.shown());
    let last = PLUGIN_CMD_ID_BASE + i32::try_from(items).expect("item count") - 1;
    assert_eq!(ids.last(), Some(&last), "{}", out.shown());
    assert!(
        out.has(&format!(
            "  item 0: \"ASCII -> HEX\" cmd={PLUGIN_CMD_ID_BASE}"
        )),
        "{}",
        out.shown()
    );
}

#[test]
fn a_file_that_is_not_a_plugin_fails_cleanly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bogus = dir.path().join("Bogus.dll");
    std::fs::write(&bogus, b"not a library").expect("write");
    let out = run(&[bogus.as_os_str()]);
    assert_eq!(out.code, Some(1), "{}", out.shown());
    assert!(out.has("verdict: FAIL"), "{}", out.shown());
    assert_eq!(out.lines("  load: failed ").len(), 1, "{}", out.shown());
}

#[test]
fn a_command_that_names_nothing_fails() {
    let Some(dll) = in_tree("example_hello") else {
        return;
    };
    let out = run(&[
        OsStr::new("--run"),
        OsStr::new("No Such Item"),
        dll.as_os_str(),
    ]);
    assert_eq!(out.code, Some(1), "{}", out.shown());
    assert!(
        out.has("command: \"No Such Item\" unmatched"),
        "{}",
        out.shown()
    );
}

#[test]
fn help_and_bad_arguments() {
    let help = Command::new(HARNESS)
        .arg("--help")
        .output()
        .expect("start the harness");
    assert_eq!(help.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&help.stdout),
        codepp_npp_plugin_test::options::USAGE
    );
    for args in [&[][..], &["x.dll", "--frobnicate"][..]] {
        let status = Command::new(HARNESS)
            .args(args)
            .output()
            .expect("start the harness")
            .status;
        assert_eq!(status.code(), Some(2), "{args:?}");
    }
}

#[test]
fn third_party_plugins_load() {
    let Some(list) = std::env::var_os(THIRD_PARTY_VAR) else {
        eprintln!(
            "skipping: set {THIRD_PARTY_VAR} to a ;-separated list of Notepad++ plugin DLLs \
             to check them (see DEVELOPMENT.md)"
        );
        return;
    };
    let dlls: Vec<PathBuf> = std::env::split_paths(&list).collect();
    assert!(!dlls.is_empty(), "{THIRD_PARTY_VAR} names no plugin");
    // One process per plugin, every plugin run, the failures reported
    // together: a crash in one is that plugin's, and the next still runs.
    let mut failed = Vec::new();
    for dll in dlls {
        let out = run(&[OsStr::new("--"), dll.as_os_str()]);
        println!("{}", out.report);
        if out.code != Some(0) {
            failed.push(format!(
                "{} (exit {:?}):\n{}",
                dll.display(),
                out.code,
                out.shown()
            ));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n\n"));
}
