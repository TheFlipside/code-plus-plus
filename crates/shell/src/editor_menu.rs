//! The editor's context menu, shared by the three backends.
//!
//! Scintilla has a menu of its own for a right click, with nothing but the
//! edit commands in it, and no way to add to it. So the backends switch it
//! off (`SCI_USEPOPUP`) and show this one, which starts with the same entries
//! and goes on with the token styles. What this module owns is what the
//! backends must not drift on: the entries, their words, and which are
//! greyed. Each runs a [`HostCommand`], which every backend already carries
//! out for plugins.

use codepp_core::colour::ColourScheme;
use codepp_editor::occurrences::CanDo;
use codepp_editor::theme::palette;

use crate::{
    HostCommand, CLEAR_STYLES_ROW, CLEAR_STYLE_MENU, STYLE_ONE_TOKEN_TITLE, STYLE_TOKEN_MENU,
};

/// An entry of the menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorMenuItem {
    /// A line between entries.
    Separator,
    /// An entry that runs a command.
    Command {
        /// Its words.
        label: &'static str,
        /// What it runs.
        command: HostCommand,
        /// Whether it can be chosen, or is greyed.
        enabled: bool,
        /// The color of the square in front of it, as `0xRRGGBB`.
        swatch: Option<u32>,
    },
    /// An entry that opens a menu of its own.
    Submenu {
        /// Its words.
        label: &'static str,
        /// Whether it can be opened, or is greyed.
        enabled: bool,
        /// What is in it.
        items: Vec<EditorMenuItem>,
    },
}

/// The context menu of a view in which `can` can be done
/// (`EditorHandle::can_do`), with the colors of `scheme`.
#[must_use]
pub fn editor_menu(can: CanDo, scheme: ColourScheme) -> Vec<EditorMenuItem> {
    use EditorMenuItem::Separator;
    use HostCommand as H;
    let entry = |label, command, enabled| EditorMenuItem::Command {
        label,
        command,
        enabled,
        swatch: None,
    };
    let styles = |label, rows: [&'static str; 5], enabled, command: fn(usize) -> H| {
        let colors = palette(scheme).highlights.tokens;
        let items = rows.into_iter().zip(colors).enumerate();
        let items = items.map(|(style, (label, color))| EditorMenuItem::Command {
            label,
            command: command(style),
            enabled,
            swatch: Some(rgb(color)),
        });
        EditorMenuItem::Submenu {
            label,
            enabled,
            items: items.collect(),
        }
    };
    let (style_all, rows) = STYLE_TOKEN_MENU;
    let (clear, clear_rows) = CLEAR_STYLE_MENU;
    let mut clear = styles(clear, clear_rows, true, |style| {
        H::ClearTokenStyle(Some(style))
    });
    if let EditorMenuItem::Submenu { items, .. } = &mut clear {
        items.push(entry(CLEAR_STYLES_ROW, H::ClearTokenStyle(None), true));
    }
    vec![
        entry("Undo", H::Undo, can.undo),
        entry("Redo", H::Redo, can.redo),
        Separator,
        entry("Cut", H::Cut, can.cut),
        entry("Copy", H::Copy, can.copy),
        entry("Paste", H::Paste, can.paste),
        entry("Delete", H::Delete, can.delete),
        Separator,
        entry("Select All", H::SelectAll, true),
        Separator,
        styles(style_all, rows, can.style_token, H::StyleToken),
        styles(
            STYLE_ONE_TOKEN_TITLE,
            rows,
            can.style_one_token,
            H::StyleOneToken,
        ),
        clear,
    ]
}

/// Scintilla's `0xBBGGRR` as `0xRRGGBB`.
fn rgb(colour: u32) -> u32 {
    let [_, blue, green, red] = colour.to_be_bytes();
    u32::from_be_bytes([0, red, green, blue])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The menu as text, an entry a line: greyed ones in brackets, the ones
    /// of a submenu indented, with the color of the square.
    fn outline(items: &[EditorMenuItem], indent: &str) -> Vec<String> {
        let grey = |label: &str, enabled| {
            if enabled {
                format!("{indent}{label}")
            } else {
                format!("{indent}[{label}]")
            }
        };
        let mut lines = Vec::new();
        for item in items {
            match item {
                EditorMenuItem::Separator => lines.push("-".to_owned()),
                EditorMenuItem::Command {
                    label,
                    enabled,
                    swatch,
                    ..
                } => {
                    let color = swatch.map_or(String::new(), |rgb| format!(" #{rgb:06X}"));
                    lines.push(grey(label, *enabled) + &color);
                }
                EditorMenuItem::Submenu {
                    label,
                    enabled,
                    items,
                } => {
                    lines.push(grey(label, *enabled) + " >");
                    lines.extend(outline(items, "  "));
                }
            }
        }
        lines
    }

    /// The commands of the entries, in order.
    fn commands(items: &[EditorMenuItem]) -> Vec<HostCommand> {
        items
            .iter()
            .flat_map(|item| match item {
                EditorMenuItem::Separator => Vec::new(),
                EditorMenuItem::Command { command, .. } => vec![command.clone()],
                EditorMenuItem::Submenu { items, .. } => commands(items),
            })
            .collect()
    }

    #[test]
    fn the_styles_follow_the_edit_commands() {
        let can = CanDo {
            undo: true,
            cut: true,
            copy: true,
            style_token: true,
            style_one_token: true,
            ..CanDo::default()
        };
        let expected = "\
Undo
[Redo]
-
Cut
Copy
[Paste]
[Delete]
-
Select All
-
Style All Occurrences of Token >
  Using 1st Style #80FFFF
  Using 2nd Style #FFB870
  Using 3rd Style #FFF050
  Using 4th Style #C080FF
  Using 5th Style #009600
Style One Token >
  Using 1st Style #80FFFF
  Using 2nd Style #FFB870
  Using 3rd Style #FFF050
  Using 4th Style #C080FF
  Using 5th Style #009600
Clear Style >
  Clear 1st Style #80FFFF
  Clear 2nd Style #FFB870
  Clear 3rd Style #FFF050
  Clear 4th Style #C080FF
  Clear 5th Style #009600
  Clear all Styles";
        let menu = editor_menu(can, ColourScheme::Light);
        assert_eq!(outline(&menu, "").join("\n"), expected);

        use HostCommand as H;
        let mut runs = vec![
            H::Undo,
            H::Redo,
            H::Cut,
            H::Copy,
            H::Paste,
            H::Delete,
            H::SelectAll,
        ];
        runs.extend((0..5).map(H::StyleToken));
        runs.extend((0..5).map(H::StyleOneToken));
        runs.extend((0..5).map(|style| H::ClearTokenStyle(Some(style))));
        runs.push(H::ClearTokenStyle(None));
        assert_eq!(commands(&menu), runs);
    }

    /// With nothing to style only the styles that are there can be cleared,
    /// and the squares have the colors the text gets.
    #[test]
    fn what_cannot_be_done_is_greyed() {
        let menu = editor_menu(CanDo::default(), ColourScheme::Dark);
        let lines = outline(&menu, "");
        assert!(lines.contains(&"[Undo]".to_owned()));
        assert!(lines.contains(&"[Style All Occurrences of Token] >".to_owned()));
        assert!(lines.contains(&"[Style One Token] >".to_owned()));
        assert!(lines.contains(&"Clear Style >".to_owned()));
        assert!(lines.contains(&"  Clear 5th Style #245E24".to_owned()));
    }
}
