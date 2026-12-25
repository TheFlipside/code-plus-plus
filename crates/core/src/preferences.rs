//! Persisted user preferences. The Settings → Preferences dialog
//! reads from this at open time and writes back on Close; the
//! Shell holds one live instance and hands out references to
//! whichever feature needs the tuning knobs.
//!
//! Backed by `config.xml` next to `session.xml`. Missing file is
//! the first-launch case (returns defaults); corrupt file is
//! logged + replaced with defaults so a hand-edit that breaks
//! the schema can never lock the user out of the app.
//!
//! **Scope note.** Only the sections that back live UI are
//! populated: [`EditingConfig`], [`MarginsConfig`],
//! [`EdgeConfig`], [`RecentFilesHistoryConfig`],
//! [`HighlightingConfig`], [`SecurityConfig`], [`MiscConfig`] and
//! [`DarkModeConfig`].
//! Other Preferences panes land one by one and each adds a new
//! field with a `#[serde(default)]` attribute so downgrading a
//! config from a future version keeps working.
//!
//! Schema:
//!
//! ```xml
//! <?xml version="1.0" encoding="UTF-8"?>
//! <preferences>
//!   <editing>
//!     <current-line-indicator>highlight-background</current-line-indicator>
//!     <current-line-frame-width>1</current-line-frame-width>
//!     <caret-width>1</caret-width>
//!     <caret-blink-rate>600</caret-blink-rate>
//!     <line-wrap>aligned</line-wrap>
//!     <smooth-font>false</smooth-font>
//!     <virtual-space>false</virtual-space>
//!     <toggleable-fold-commands>false</toggleable-fold-commands>
//!     <right-click-keeps-selection>false</right-click-keeps-selection>
//!     <copy-line-without-selection>true</copy-line-without-selection>
//!     <selected-text-color>false</selected-text-color>
//!     <scroll-beyond-last-line>true</scroll-beyond-last-line>
//!     <disable-advanced-scrolling>false</disable-advanced-scrolling>
//!     <disable-selection-drag>false</disable-selection-drag>
//!   </editing>
//!   <margins>
//!     <fold-margin-style>box-tree</fold-margin-style>
//!   </margins>
//!   <edge>
//!     <columns>80 100</columns>
//!     <background-mode>false</background-mode>
//!   </edge>
//!   <recent-files-history>
//!     <enabled>true</enabled>
//!     <max-entries>10</max-entries>
//!     <in-submenu>false</in-submenu>
//!     <display-mode>full-path</display-mode>
//!     <custom-max-length>60</custom-max-length>
//!   </recent-files-history>
//!   <security>
//!     <verify-panel-commands>true</verify-panel-commands>
//!   </security>
//!   <misc>
//!     <auto-updater>true</auto-updater>
//!   </misc>
//!   <dark-mode>
//!     <appearance>follow-system</appearance>
//!   </dark-mode>
//! </preferences>
//! ```

use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Root of `config.xml`. Every future panel adds a
/// `#[serde(default)]` field here.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename = "preferences")]
pub struct Preferences {
    /// Preferences → Recent Files History panel.
    #[serde(rename = "recent-files-history", default)]
    pub recent_files_history: RecentFilesHistoryConfig,
    /// Preferences → Highlighting panel. A `config.xml` written before it
    /// existed gets Notepad++'s defaults.
    #[serde(default)]
    pub highlighting: HighlightingConfig,
    /// Preferences → Security panel. A `config.xml` written before it
    /// existed has no `<security>` element and gets the defaults — the
    /// guard on, which is the point of defaulting it on.
    #[serde(default)]
    pub security: SecurityConfig,
    /// Preferences → MISC. panel. A `config.xml` written before it
    /// existed gets the defaults: the auto-updater enabled.
    #[serde(default)]
    pub misc: MiscConfig,
    /// Preferences → Dark Mode panel. A `config.xml` written before it
    /// existed gets the default: follow the system.
    #[serde(rename = "dark-mode", default)]
    pub dark_mode: DarkModeConfig,
    /// The margins' half of the Preferences → Margins/Border/Edge panel. A
    /// `config.xml` written before it existed gets the default: folds as a
    /// tree of boxes.
    #[serde(default)]
    pub margins: MarginsConfig,
    /// Preferences → Margins/Border/Edge panel. A `config.xml` written
    /// before it existed gets the default: no vertical edge.
    #[serde(default)]
    pub edge: EdgeConfig,
    /// Preferences → Editing 1 panel. A `config.xml` written before it
    /// existed gets the defaults: the current line's background
    /// highlighted, a blinking line caret one pixel wide, wrapped lines
    /// aligned, and of the checkboxes the two Notepad++ has on.
    #[serde(default)]
    pub editing: EditingConfig,
}

/// The Preferences → Editing 1 panel: its "Current Line Indicator", how the
/// line the caret is in is marked, its "Caret Settings", its "Line Wrap", and
/// the checkboxes beside them ([`EDITING_CHECKS`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[allow(clippy::struct_excessive_bools)] // one for each checkbox
pub struct EditingConfig {
    /// How the caret's line is marked.
    #[serde(rename = "current-line-indicator")]
    pub current_line: CurrentLineIndicator,
    /// The frame's width in pixels, [`MIN_CURRENT_LINE_FRAME_WIDTH`] to
    /// [`MAX_CURRENT_LINE_FRAME_WIDTH`]. Kept whatever the indicator is, so
    /// it comes back with [`CurrentLineIndicator::Frame`]. A whole number
    /// outside the range is read as the nearest in it, and any other text
    /// as the default, so a mistyped value costs only this field.
    #[serde(
        rename = "current-line-frame-width",
        deserialize_with = "frame_width_from_text"
    )]
    pub frame_width: u32,
    /// What the caret looks like.
    #[serde(rename = "caret-width")]
    pub caret: CaretShape,
    /// How long the caret is shown and then hidden, in milliseconds,
    /// [`FASTEST_CARET_BLINK_MS`] up to, but not including,
    /// [`SLOWEST_CARET_BLINK_MS`], or 0 for a caret that does not blink.
    /// Read as [`Self::frame_width`] is, a number from the slowest up as 0.
    #[serde(rename = "caret-blink-rate", deserialize_with = "blink_from_text")]
    pub caret_blink_ms: u32,
    /// Where the further rows of a wrapped line start.
    #[serde(rename = "line-wrap")]
    pub line_wrap: LineWrap,
    /// Smooth the text's edges as for an LCD screen, and not as the system
    /// does by default.
    #[serde(rename = "smooth-font", deserialize_with = "off_unless_true")]
    pub smooth_font: bool,
    /// Let the caret go past the end of a line. What is typed there fills
    /// the gap with spaces.
    #[serde(rename = "virtual-space", deserialize_with = "off_unless_true")]
    pub virtual_space: bool,
    /// Have View → Fold Current Level and Unfold Current Level each do
    /// whichever of the two the level needs, so that one key folds it and
    /// unfolds it again.
    #[serde(
        rename = "toggleable-fold-commands",
        deserialize_with = "off_unless_true"
    )]
    pub toggleable_fold_commands: bool,
    /// Leave the caret and the selection where they are on a right click in
    /// the text.
    #[serde(
        rename = "right-click-keeps-selection",
        deserialize_with = "off_unless_true"
    )]
    pub right_click_keeps_selection: bool,
    /// Copy and cut the caret's whole line while nothing is selected.
    #[serde(
        rename = "copy-line-without-selection",
        deserialize_with = "on_unless_false"
    )]
    pub copy_line: bool,
    /// Give all selected text one color, in place of the syntax's.
    #[serde(rename = "selected-text-color", deserialize_with = "off_unless_true")]
    pub selected_text_color: bool,
    /// Let the view scroll until the last line is its first.
    #[serde(
        rename = "scroll-beyond-last-line",
        deserialize_with = "on_unless_false"
    )]
    pub scroll_beyond_last_line: bool,
    /// Leave the mouse wheel to the window Windows gives it to, and not to
    /// the one under the pointer.
    #[serde(
        rename = "disable-advanced-scrolling",
        deserialize_with = "off_unless_true"
    )]
    pub disable_advanced_scrolling: bool,
    /// Keep the mouse from dragging selected text elsewhere.
    #[serde(
        rename = "disable-selection-drag",
        deserialize_with = "off_unless_true"
    )]
    pub disable_selection_drag: bool,
}

/// A platform with a Code++ of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Windows,
    Linux,
    MacOs,
}

/// One of the Editing 1 page's checkboxes.
pub struct EditingCheck {
    pub label: &'static str,
    /// The setting it shows and changes.
    pub field: fn(&mut EditingConfig) -> &mut bool,
    /// Where the setting has an effect. It is greyed elsewhere.
    pub works_on: &'static [Platform],
}

/// How many checkboxes the Editing 1 page has.
pub const EDITING_CHECK_COUNT: usize = 9;

/// The Editing 1 page's checkboxes, from the top, with Notepad++'s words.
/// Every backend builds its page from these.
pub const EDITING_CHECKS: [EditingCheck; EDITING_CHECK_COUNT] = {
    use Platform::{Linux, MacOs, Windows};
    const fn check(
        label: &'static str,
        works_on: &'static [Platform],
        field: fn(&mut EditingConfig) -> &mut bool,
    ) -> EditingCheck {
        EditingCheck {
            label,
            field,
            works_on,
        }
    }
    const ALL: &[Platform] = &[Windows, Linux, MacOs];
    [
        // GTK draws text as the desktop is set to.
        check("Enable smooth font", &[Windows, MacOs], |c| {
            &mut c.smooth_font
        }),
        check("Enable virtual space", ALL, |c| &mut c.virtual_space),
        check(
            "Make current level folding/unfolding commands toggleable",
            ALL,
            |c| &mut c.toggleable_fold_commands,
        ),
        check(
            "Keep selection when right-click outside of selection",
            ALL,
            |c| &mut c.right_click_keeps_selection,
        ),
        check("Enable Copy/Cut Line without selection", ALL, |c| {
            &mut c.copy_line
        }),
        check("Apply custom color to selected text foreground", ALL, |c| {
            &mut c.selected_text_color
        }),
        check("Enable scrolling beyond last line", ALL, |c| {
            &mut c.scroll_beyond_last_line
        }),
        // Elsewhere the wheel is always the pointer's window's.
        check(
            "Disable advanced scrolling feature due to touchpad issue",
            &[Windows],
            |c| &mut c.disable_advanced_scrolling,
        ),
        check("Disable selected text drag-and-drop", ALL, |c| {
            &mut c.disable_selection_drag
        }),
    ]
};

/// Where the rows after the first of a wrapped line start, as
/// [`LINE_WRAP_CHOICES`] offers it. The space ahead of them is only drawn:
/// nothing of it is in the text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LineWrap {
    /// At the left edge, however far the line is indented.
    #[serde(rename = "default")]
    LeftEdge,
    /// One indentation further in than the line.
    Indent,
    /// Under the line's own indentation, so that on a line without one this
    /// looks like [`Self::LeftEdge`]. Also what a value no choice has reads
    /// as.
    #[default]
    #[serde(other)]
    Aligned,
}

/// The caret in the editor, as [`CARET_CHOICES`] offers it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CaretShape {
    /// None is shown.
    #[serde(rename = "0")]
    Hidden,
    /// A line two pixels wide.
    #[serde(rename = "2")]
    Two,
    /// A line three pixels wide.
    #[serde(rename = "3")]
    Three,
    /// A block over a character. With a selection made forwards, over the
    /// last one selected.
    #[serde(rename = "block")]
    Block,
    /// A block that is always over the character after the caret.
    #[serde(rename = "block-after")]
    BlockAfter,
    /// A line one pixel wide. Also what a value no choice has reads as.
    #[default]
    #[serde(rename = "1", other)]
    One,
}

/// How the editor marks the line the caret is in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CurrentLineIndicator {
    /// Not at all.
    None,
    /// A frame around it, [`EditingConfig::frame_width`] wide.
    Frame,
    /// Its background in a colour of its own. Also what a value no choice
    /// has reads as.
    #[default]
    #[serde(other)]
    HighlightBackground,
}

/// The narrowest frame around the current line, and the default.
pub const MIN_CURRENT_LINE_FRAME_WIDTH: u32 = 1;

/// The widest frame around the current line. Scintilla draws none wider
/// than a third of the line's height, so a small font shows less.
pub const MAX_CURRENT_LINE_FRAME_WIDTH: u32 = 6;

/// The category's row in the Preferences category list.
pub const EDITING_CATEGORY: &str = "Editing 1";

/// The caption of the frame the current line's controls sit in.
pub const CURRENT_LINE_FRAME_TITLE: &str = "Current Line Indicator";

/// The radio buttons of the "Current Line Indicator" frame, from its top.
pub const CURRENT_LINE_CHOICES: [(&str, CurrentLineIndicator); 3] = [
    ("None", CurrentLineIndicator::None),
    (
        "Highlight Background",
        CurrentLineIndicator::HighlightBackground,
    ),
    ("Frame", CurrentLineIndicator::Frame),
];

/// The fastest the caret blinks: [`EditingConfig::caret_blink_ms`]'s least,
/// besides 0, and the left end of its slider.
pub const FASTEST_CARET_BLINK_MS: u32 = 50;

/// The right end of the blink rate's slider, where the caret does not blink.
pub const SLOWEST_CARET_BLINK_MS: u32 = 2500;

/// How far a click beside the blink rate's slider, or Page Up and Down,
/// moves it.
pub const CARET_BLINK_PAGE_MS: u32 = 50;

/// The caption of the frame the caret's controls sit in.
pub const CARET_FRAME_TITLE: &str = "Caret Settings";

/// The label ahead of the drop-down of [`CARET_CHOICES`].
pub const CARET_WIDTH_LABEL: &str = "Width:";

/// The drop-down's rows: a line's width in pixels, or a block.
pub const CARET_CHOICES: [(&str, CaretShape); 6] = [
    ("0", CaretShape::Hidden),
    ("1", CaretShape::One),
    ("2", CaretShape::Two),
    ("3", CaretShape::Three),
    ("Block", CaretShape::Block),
    ("Block After", CaretShape::BlockAfter),
];

/// The label ahead of the blink rate's slider.
pub const CARET_BLINK_LABEL: &str = "Blink rate:";

/// The label at the slider's fast end.
pub const CARET_BLINK_FAST_LABEL: &str = "F";

/// The label at the slider's slow end.
pub const CARET_BLINK_SLOW_LABEL: &str = "S";

/// The caption of the frame the line wrap's choices sit in.
pub const LINE_WRAP_FRAME_TITLE: &str = "Line Wrap";

/// The radio buttons of the "Line Wrap" frame, from its top. "Default" is
/// Notepad++'s name for the first, though a new installation of it, as of
/// Code++, has the second.
pub const LINE_WRAP_CHOICES: [(&str, LineWrap); 3] = [
    ("Default", LineWrap::LeftEdge),
    ("Aligned", LineWrap::Aligned),
    ("Indent", LineWrap::Indent),
];

/// The label ahead of the frame width's slider.
pub const CURRENT_LINE_WIDTH_LABEL: &str = "Width:";

impl Default for EditingConfig {
    fn default() -> Self {
        Self {
            current_line: CurrentLineIndicator::default(),
            frame_width: MIN_CURRENT_LINE_FRAME_WIDTH,
            caret: CaretShape::default(),
            // Notepad++'s.
            caret_blink_ms: 600,
            line_wrap: LineWrap::default(),
            smooth_font: false,
            virtual_space: false,
            toggleable_fold_commands: false,
            right_click_keeps_selection: false,
            copy_line: true,
            selected_text_color: false,
            scroll_beyond_last_line: true,
            disable_advanced_scrolling: false,
            disable_selection_drag: false,
        }
    }
}

impl EditingConfig {
    /// The checkboxes' states, in [`EDITING_CHECKS`]' order.
    #[must_use]
    pub fn checks(mut self) -> [bool; EDITING_CHECK_COUNT] {
        std::array::from_fn(|i| *(EDITING_CHECKS[i].field)(&mut self))
    }

    /// Take the checkboxes' states, in [`EDITING_CHECKS`]' order.
    pub fn set_checks(&mut self, checks: [bool; EDITING_CHECK_COUNT]) {
        for (check, on) in EDITING_CHECKS.iter().zip(checks) {
            *(check.field)(self) = on;
        }
    }

    /// The row of [`CURRENT_LINE_CHOICES`] that stands for these settings.
    #[must_use]
    pub fn current_line_row(self) -> usize {
        CURRENT_LINE_CHOICES
            .iter()
            .position(|&(_, choice)| choice == self.current_line)
            .unwrap_or(0)
    }

    /// Take the choice of row `row` of [`CURRENT_LINE_CHOICES`]. A row the
    /// table does not have changes nothing.
    pub fn set_current_line_row(&mut self, row: usize) {
        if let Some(&(_, choice)) = CURRENT_LINE_CHOICES.get(row) {
            self.current_line = choice;
        }
    }

    /// Whether the frame's width takes effect, and so can be changed.
    #[must_use]
    pub fn frame_width_applies(self) -> bool {
        self.current_line == CurrentLineIndicator::Frame
    }

    /// The row of [`CARET_CHOICES`] that stands for these settings.
    #[must_use]
    pub fn caret_row(self) -> usize {
        CARET_CHOICES
            .iter()
            .position(|&(_, choice)| choice == self.caret)
            .unwrap_or(0)
    }

    /// Take the choice of row `row` of [`CARET_CHOICES`]. A row the table
    /// does not have changes nothing.
    pub fn set_caret_row(&mut self, row: usize) {
        if let Some(&(_, choice)) = CARET_CHOICES.get(row) {
            self.caret = choice;
        }
    }

    /// Where the blink rate's slider stands, from
    /// [`FASTEST_CARET_BLINK_MS`] to [`SLOWEST_CARET_BLINK_MS`].
    #[must_use]
    pub fn caret_blink_slider(self) -> u32 {
        match self.caret_blink_ms {
            0 => SLOWEST_CARET_BLINK_MS,
            ms => ms.clamp(FASTEST_CARET_BLINK_MS, SLOWEST_CARET_BLINK_MS),
        }
    }

    /// Take the blink rate the slider shows. Its slow end stops the blink.
    pub fn set_caret_blink_slider(&mut self, position: u32) {
        self.caret_blink_ms = if position >= SLOWEST_CARET_BLINK_MS {
            0
        } else {
            position.max(FASTEST_CARET_BLINK_MS)
        };
    }

    /// The row of [`LINE_WRAP_CHOICES`] that stands for these settings.
    #[must_use]
    pub fn line_wrap_row(self) -> usize {
        LINE_WRAP_CHOICES
            .iter()
            .position(|&(_, choice)| choice == self.line_wrap)
            .unwrap_or(0)
    }

    /// Take the choice of row `row` of [`LINE_WRAP_CHOICES`]. A row the
    /// table does not have changes nothing.
    pub fn set_line_wrap_row(&mut self, row: usize) {
        if let Some(&(_, choice)) = LINE_WRAP_CHOICES.get(row) {
            self.line_wrap = choice;
        }
    }

    /// Hold the frame's width and the blink rate to their bounds.
    pub fn clamp(&mut self) {
        self.frame_width = self
            .frame_width
            .clamp(MIN_CURRENT_LINE_FRAME_WIDTH, MAX_CURRENT_LINE_FRAME_WIDTH);
        self.set_caret_blink_slider(self.caret_blink_slider());
    }
}

/// [`EditingConfig::frame_width`] as `config.xml` has it.
fn frame_width_from_text<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    let mut config = EditingConfig::default();
    if let Some(width) = whole_number(&String::deserialize(d)?) {
        config.frame_width = u32::try_from(width.max(0)).unwrap_or(u32::MAX);
        config.clamp();
    }
    Ok(config.frame_width)
}

/// [`EditingConfig::caret_blink_ms`] as `config.xml` has it.
fn blink_from_text<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    let mut config = EditingConfig::default();
    match whole_number(&String::deserialize(d)?) {
        Some(0) => config.caret_blink_ms = 0,
        Some(ms) => {
            config.set_caret_blink_slider(u32::try_from(ms.max(0)).unwrap_or(u32::MAX));
        }
        None => {}
    }
    Ok(config.caret_blink_ms)
}

/// A checkbox that is off by default, as `config.xml` has it. Any other text
/// than `true` is off, so a mistyped value costs only this field.
fn off_unless_true<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(String::deserialize(d)?.trim() == "true")
}

/// As [`off_unless_true`], for one that is on by default.
fn on_unless_false<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(String::deserialize(d)?.trim() != "false")
}

/// The whole number `text` is, if it is one.
fn whole_number(text: &str) -> Option<i64> {
    text.trim().parse().ok()
}

/// The Preferences → Highlighting panel, with Notepad++'s fields and
/// defaults.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighlightingConfig {
    /// "Style All Occurrences of Token": how Search → Style All Occurrences
    /// of Token looks for the token.
    #[serde(rename = "style-all", default)]
    pub style_all: StyleAllConfig,
    /// "Highlight Matching Tags": the HTML or XML tag the caret is in, and
    /// the one it goes with.
    #[serde(rename = "matching-tags", default)]
    pub tags: MatchingTagsConfig,
    /// "Smart Highlighting": the other occurrences of what is selected.
    #[serde(default)]
    pub smart: SmartHighlightingConfig,
}

/// See [`HighlightingConfig::style_all`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StyleAllConfig {
    /// Tell upper from lower case.
    #[serde(rename = "match-case")]
    pub match_case: bool,
    /// Whole words only.
    #[serde(rename = "whole-word")]
    pub whole_word: bool,
}

impl Default for StyleAllConfig {
    fn default() -> Self {
        Self {
            match_case: false,
            whole_word: true,
        }
    }
}

/// See [`HighlightingConfig::tags`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MatchingTagsConfig {
    /// Highlight matching tags at all.
    pub enabled: bool,
    /// The attributes of the tag as well.
    pub attributes: bool,
    /// Tags inside comments and PHP or ASP code as well.
    #[serde(rename = "comment-php-asp")]
    pub other_zones: bool,
}

impl Default for MatchingTagsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            attributes: true,
            other_zones: false,
        }
    }
}

/// See [`HighlightingConfig::smart`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[allow(clippy::struct_excessive_bools)] // one for each checkbox
pub struct SmartHighlightingConfig {
    /// Highlight what is selected at all.
    pub enabled: bool,
    /// In the document the other view shows as well.
    #[serde(rename = "another-view")]
    pub another_view: bool,
    /// Tell upper from lower case.
    #[serde(rename = "match-case")]
    pub match_case: bool,
    /// Whole words only.
    #[serde(rename = "whole-word")]
    pub whole_word: bool,
    /// Take the two above from the Find dialog's checkboxes instead.
    #[serde(rename = "find-settings")]
    pub find_settings: bool,
}

impl Default for SmartHighlightingConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            another_view: false,
            match_case: false,
            whole_word: true,
            find_settings: false,
        }
    }
}

/// The category's row in the Preferences category list.
pub const HIGHLIGHTING_CATEGORY: &str = "Highlighting";

/// A frame of the Highlighting page. "Matching" sits inside "Smart
/// Highlighting".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HighlightingFrame {
    StyleAll,
    Tags,
    Smart,
    Matching,
}

impl HighlightingFrame {
    /// The frame's caption.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::StyleAll => "Style All Occurrences of Token",
            Self::Tags => "Highlight Matching Tags",
            Self::Smart => "Smart Highlighting",
            Self::Matching => "Matching",
        }
    }
}

/// A checkbox of the Highlighting page: its frame, its label and its
/// setting.
pub struct HighlightingCheck {
    pub frame: HighlightingFrame,
    pub label: &'static str,
    /// The setting it shows and changes.
    pub field: fn(&mut HighlightingConfig) -> &mut bool,
}

/// How many checkboxes the Highlighting page has.
pub const HIGHLIGHTING_CHECK_COUNT: usize = 10;

/// The Highlighting page's checkboxes, each frame's in order from its top.
/// Every backend builds its page from these.
pub const HIGHLIGHTING_CHECKS: [HighlightingCheck; HIGHLIGHTING_CHECK_COUNT] = {
    use HighlightingFrame::{Matching, Smart, StyleAll, Tags};
    const fn check(
        frame: HighlightingFrame,
        label: &'static str,
        field: fn(&mut HighlightingConfig) -> &mut bool,
    ) -> HighlightingCheck {
        HighlightingCheck {
            frame,
            label,
            field,
        }
    }
    [
        check(StyleAll, "Match case", |c| &mut c.style_all.match_case),
        check(StyleAll, "Match whole word only", |c| {
            &mut c.style_all.whole_word
        }),
        check(Tags, "Enable", |c| &mut c.tags.enabled),
        check(Tags, "Highlight tag attributes", |c| &mut c.tags.attributes),
        check(Tags, "Highlight comment/php/asp zone", |c| {
            &mut c.tags.other_zones
        }),
        check(Smart, "Enable", |c| &mut c.smart.enabled),
        check(Smart, "Highlight another view", |c| {
            &mut c.smart.another_view
        }),
        check(Matching, "Match case", |c| &mut c.smart.match_case),
        check(Matching, "Match whole word only", |c| {
            &mut c.smart.whole_word
        }),
        check(Matching, "Use Find dialog settings", |c| {
            &mut c.smart.find_settings
        }),
    ]
};

impl HighlightingConfig {
    /// The checkboxes' states, in [`HIGHLIGHTING_CHECKS`]' order.
    #[must_use]
    pub fn checks(mut self) -> [bool; HIGHLIGHTING_CHECK_COUNT] {
        std::array::from_fn(|i| *(HIGHLIGHTING_CHECKS[i].field)(&mut self))
    }

    /// The settings the checkboxes' states stand for.
    #[must_use]
    pub fn from_checks(checks: [bool; HIGHLIGHTING_CHECK_COUNT]) -> Self {
        let mut config = Self::default();
        for (check, on) in HIGHLIGHTING_CHECKS.iter().zip(checks) {
            *(check.field)(&mut config) = on;
        }
        config
    }

    /// Which checkboxes take effect with these settings, and so are
    /// enabled: a frame's "Enable" switches the others off with it, and
    /// "Use Find dialog settings" the two it replaces.
    #[must_use]
    pub fn checks_enabled(self) -> [bool; HIGHLIGHTING_CHECK_COUNT] {
        let (tags, smart) = (self.tags.enabled, self.smart.enabled);
        let own = smart && !self.smart.find_settings;
        [true, true, true, tags, tags, true, smart, own, own, smart]
    }
}

/// The Preferences → Margins/Border/Edge panel's settings of the margins
/// beside the text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MarginsConfig {
    /// What the fold margin draws beside a part of the text that can be
    /// hidden.
    #[serde(rename = "fold-margin-style")]
    pub fold_style: FoldMarginStyle,
}

/// How the fold margin marks where a part of the text that can be hidden
/// starts and ends, as [`FOLD_MARGIN_CHOICES`] offers it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FoldMarginStyle {
    /// A minus where it starts, a plus while it is hidden.
    Simple,
    /// A triangle pointing down, or right while it is hidden.
    Arrow,
    /// As [`Self::BoxTree`], with circles and rounded corners.
    CircleTree,
    /// There is no fold margin. The commands in the View menu still fold.
    None,
    /// A box with the minus or plus, and a line down to where it ends. Also
    /// what a value no choice has reads as.
    #[default]
    #[serde(other)]
    BoxTree,
}

/// The caption of the panel's frame at its left.
pub const FOLD_MARGIN_FRAME_TITLE: &str = "Fold Margin Style";

/// The panel's radio buttons, top-down, with the style each stands for:
/// Notepad++'s, in its order.
pub const FOLD_MARGIN_CHOICES: [(&str, FoldMarginStyle); 5] = [
    ("Simple", FoldMarginStyle::Simple),
    ("Arrow", FoldMarginStyle::Arrow),
    ("Circle tree", FoldMarginStyle::CircleTree),
    ("Box tree", FoldMarginStyle::BoxTree),
    ("None", FoldMarginStyle::None),
];

impl MarginsConfig {
    /// The row of [`FOLD_MARGIN_CHOICES`] that stands for these settings.
    #[must_use]
    pub fn fold_style_row(self) -> usize {
        FOLD_MARGIN_CHOICES
            .iter()
            .position(|&(_, choice)| choice == self.fold_style)
            .unwrap_or(0)
    }

    /// Take the choice of row `row` of [`FOLD_MARGIN_CHOICES`]. A row the
    /// table does not have changes nothing.
    pub fn set_fold_style_row(&mut self, row: usize) {
        if let Some(&(_, choice)) = FOLD_MARGIN_CHOICES.get(row) {
            self.fold_style = choice;
        }
    }
}

/// The Preferences → Margins/Border/Edge panel's "Vertical Edge
/// Settings": the columns the editor marks, and how it marks them.
///
/// No column, the default, marks nothing. Each column is drawn as a
/// vertical line at that column; with exactly one column and
/// [`Self::background_mode`] on, the text past it is drawn on a coloured
/// background instead (Scintilla's `EDGE_BACKGROUND`, which takes one
/// column only). See [`Self::mode`].
///
/// A column is counted in characters of the default style's width, as
/// Scintilla counts an edge, from 0 at the start of the text.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EdgeConfig {
    /// The columns, in the order the user wrote them, without
    /// repeats, each at most [`MAX_EDGE_COLUMN`] and at most
    /// [`MAX_EDGE_COLUMNS`] of them. Stored as the text the field shows,
    /// the numbers separated by one space; a token that is not such a
    /// number is dropped as the file is read, so a hand edit costs only
    /// that token.
    #[serde(
        default,
        serialize_with = "edge_columns::serialize",
        deserialize_with = "edge_columns::deserialize"
    )]
    pub columns: Vec<u32>,
    /// The panel's "Background mode" checkbox. Kept as set whatever the
    /// columns are, so it comes back when the user returns to a single
    /// column, but it takes effect only with exactly one.
    #[serde(rename = "background-mode", default)]
    pub background_mode: bool,
}

/// The largest column the edge field takes. Scintilla takes any `int`;
/// this only keeps a typo of extra digits from meaning a column nobody
/// scrolls to.
pub const MAX_EDGE_COLUMN: u32 = 99_999;

/// The most columns the edge field keeps. The rest are dropped.
pub const MAX_EDGE_COLUMNS: usize = 32;

/// The most characters the edge field holds: room for
/// [`MAX_EDGE_COLUMNS`] numbers of [`MAX_EDGE_COLUMN`]'s width, each on a
/// line of its own with a CRLF between them (32 × 5 + 31 × 2 = 222).
/// Text past it is cut, mid-number if need be.
pub const MAX_EDGE_TEXT_CHARS: usize = 222;

/// The category's row in the Preferences category list.
pub const EDGE_CATEGORY: &str = "Margins/Border/Edge";

/// The caption of the frame the edge controls sit in.
pub const EDGE_FRAME_TITLE: &str = "Vertical Edge Settings";

/// The "Background mode" checkbox's label.
pub const EDGE_BACKGROUND_MODE_LABEL: &str = "Background mode";

/// How many lines of text the edge field shows.
pub const EDGE_FIELD_LINES: usize = 4;

/// The line under the edge field while it has the keyboard focus, as
/// `0xRRGGBB`: Windows' default accent blue.
pub const EDGE_FIELD_FOCUS_RGB: u32 = 0x00_78_D4;

/// What the edge field takes, shown when the pointer rests on the "?"
/// beside it.
pub const EDGE_HELP: &str = "\
Add your column marker by indicating its position with a decimal \
number. You can define several column markers by using white space to \
separate the different numbers.";

/// How the editor marks the edge, as [`EdgeConfig::mode`] decides it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EdgeMode<'a> {
    /// No column: nothing is drawn.
    Off,
    /// A vertical line at each column (Scintilla's `EDGE_MULTILINE`).
    Lines(&'a [u32]),
    /// The text past the column on a coloured background (Scintilla's
    /// `EDGE_BACKGROUND`).
    Background(u32),
}

impl EdgeConfig {
    /// How the editor marks these settings: nothing without a column, a
    /// coloured background past the column when there is exactly one and
    /// [`Self::background_mode`] is on, and a line at every column
    /// otherwise.
    #[must_use]
    pub fn mode(&self) -> EdgeMode<'_> {
        match self.columns.as_slice() {
            [] => EdgeMode::Off,
            [column] if self.background_mode => EdgeMode::Background(*column),
            columns => EdgeMode::Lines(columns),
        }
    }

    /// The field's text for these columns: the numbers, one space
    /// between them.
    #[must_use]
    pub fn columns_text(&self) -> String {
        format_edge_columns(&self.columns)
    }

    /// Take the columns the field's `text` names; see
    /// [`parse_edge_columns`].
    pub fn set_columns_text(&mut self, text: &str) {
        self.columns = parse_edge_columns(text);
    }

    /// Hold the columns to the bounds [`Self::columns`] states.
    pub fn clamp(&mut self) {
        self.columns = clamp_edge_columns(self.columns.iter().copied());
    }
}

/// The columns `text` names: each run of ASCII digits separated by white
/// space, read as a decimal number. A token that is not one, or is over
/// [`MAX_EDGE_COLUMN`], is dropped, and so is a repeat; past
/// [`MAX_EDGE_COLUMNS`] the rest are dropped.
#[must_use]
pub fn parse_edge_columns(text: &str) -> Vec<u32> {
    clamp_edge_columns(text.split_whitespace().filter_map(|token| {
        if token.bytes().all(|b| b.is_ascii_digit()) {
            token.parse::<u32>().ok()
        } else {
            None
        }
    }))
}

/// `columns` without repeats, each at most [`MAX_EDGE_COLUMN`], at most
/// [`MAX_EDGE_COLUMNS`] of them, in their order.
fn clamp_edge_columns(columns: impl Iterator<Item = u32>) -> Vec<u32> {
    let mut kept = Vec::new();
    for column in columns {
        if kept.len() == MAX_EDGE_COLUMNS {
            break;
        }
        if column <= MAX_EDGE_COLUMN && !kept.contains(&column) {
            kept.push(column);
        }
    }
    kept
}

/// `columns` as the field shows them: the numbers, one space between.
#[must_use]
pub fn format_edge_columns(columns: &[u32]) -> String {
    columns
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(" ")
}

/// `text` with every character the edge field does not take removed:
/// what is left is ASCII digits, spaces and line breaks (`\n` and `\r`,
/// kept as they are, since the field has several lines and a line break
/// separates numbers as a space does), a tab or other white space
/// becoming a space, cut to [`MAX_EDGE_TEXT_CHARS`]. Each backend runs
/// what is typed or pasted into the field through this, so the field holds
/// nothing but decimal numbers and what separates them.
#[must_use]
pub fn filter_edge_text(text: &str) -> String {
    text.chars()
        .filter_map(|c| {
            if c.is_ascii_digit() || c == '\n' || c == '\r' {
                Some(c)
            } else if c.is_whitespace() {
                Some(' ')
            } else {
                None
            }
        })
        .take(MAX_EDGE_TEXT_CHARS)
        .collect()
}

/// Whether the "Background mode" checkbox takes effect for the field's
/// `text`, and so is enabled: when it names exactly one column.
#[must_use]
pub fn edge_background_mode_applies(text: &str) -> bool {
    parse_edge_columns(text).len() == 1
}

/// `EdgeConfig::columns` in `config.xml`: the field's text.
mod edge_columns {
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(columns: &[u32], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&super::format_edge_columns(columns))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u32>, D::Error> {
        let text = String::deserialize(d)?;
        Ok(super::parse_edge_columns(&text))
    }
}

/// The Preferences → Dark Mode panel's persisted controls (DESIGN.md
/// §7.4, the dark-mode entry). Offered only where the platform can honour
/// all three choices: macOS today. GTK follows its theme and shows no
/// such panel, so there the field is kept and changes nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DarkModeConfig {
    /// Light, dark, or whatever the system's appearance is.
    #[serde(default)]
    pub appearance: Appearance,
}

/// The appearance the user chose for Code++.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Appearance {
    /// Always light, whatever the system's appearance.
    Light,
    /// Always dark, whatever the system's appearance.
    Dark,
    /// Light or dark as the system is, and changing with it. Also what a
    /// value no choice has reads as, so a hand edit costs only this field.
    #[default]
    #[serde(other)]
    FollowSystem,
}

/// The rows of the Dark Mode panel's "Appearance" pop-up, in order: each
/// row's label and the [`Appearance`] it stands for. Notepad++ words its
/// three the same way, with "Windows" where this says "system".
pub const APPEARANCE_CHOICES: [(&str, Appearance); 3] = [
    ("Light mode", Appearance::Light),
    ("Dark mode", Appearance::Dark),
    ("Follow system", Appearance::FollowSystem),
];

/// What the "Appearance" field means, shown beside it.
pub const APPEARANCE_HELP: &str = "\
Light mode and Dark mode keep Code++ in that mode whatever the system's \
appearance. Follow system switches with the system's own setting.";

impl DarkModeConfig {
    /// The row of [`APPEARANCE_CHOICES`] that stands for this
    /// configuration.
    #[must_use]
    pub fn appearance_row(&self) -> usize {
        APPEARANCE_CHOICES
            .iter()
            .position(|&(_, a)| a == self.appearance)
            .unwrap_or(0)
    }

    /// Take the choice of row `row` of [`APPEARANCE_CHOICES`]. A row the
    /// table does not have, as a pop-up with nothing selected reports,
    /// changes nothing.
    pub fn set_appearance_row(&mut self, row: usize) {
        if let Some(&(_, a)) = APPEARANCE_CHOICES.get(row) {
            self.appearance = a;
        }
    }
}

/// The Preferences → MISC. panel's persisted controls.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiscConfig {
    /// The panel's "Auto-updater" field: "Enable" or "Disable"
    /// (DESIGN.md §11.5).
    ///
    /// Enabled, Code++ checks for a new version at most once a day, after
    /// its first paint and off the UI thread, and shows a window only
    /// when there is one; see [`crate::update::check_is_due`]. Disabled,
    /// it loads no updater library and makes no request unless the user
    /// asks from the "?" menu, which works either way. On a copy that
    /// cannot update itself (Linux, the Windows zip) the field changes
    /// nothing.
    #[serde(rename = "auto-updater", default = "defaults::auto_updater")]
    pub auto_updater: bool,
}

/// The rows of the "Auto-updater" drop-down, in order: each row's label
/// and the [`MiscConfig::auto_updater`] it stands for. Every backend
/// builds its control from this, so the three cannot drift on a label
/// or the order.
pub const AUTO_UPDATER_CHOICES: [(&str, bool); 2] = [("Disable", false), ("Enable", true)];

/// What the "Auto-updater" field means, shown beside it.
pub const AUTO_UPDATER_HELP: &str = "\
Enabled, Code++ looks for a new version at most once a day, in the \
background, and asks before it downloads or installs anything. \
Disabled, it looks only when you choose \"Update Code++\" in the \"?\" \
menu, which works either way.";

/// Shown in place of [`AUTO_UPDATER_HELP`] by a copy of Code++ that
/// cannot update itself, whose field is greyed.
pub const AUTO_UPDATER_UNAVAILABLE: &str = "This copy of Code++ does not update itself.";

impl MiscConfig {
    /// The row of [`AUTO_UPDATER_CHOICES`] that stands for this
    /// configuration.
    #[must_use]
    pub fn auto_updater_row(&self) -> usize {
        AUTO_UPDATER_CHOICES
            .iter()
            .position(|&(_, enabled)| enabled == self.auto_updater)
            .unwrap_or(0)
    }

    /// Take the choice of row `row` of [`AUTO_UPDATER_CHOICES`]. A row
    /// the table does not have, as a drop-down with nothing selected
    /// reports, changes nothing.
    pub fn set_auto_updater_row(&mut self, row: usize) {
        if let Some(&(_, enabled)) = AUTO_UPDATER_CHOICES.get(row) {
            self.auto_updater = enabled;
        }
    }
}

impl Default for MiscConfig {
    fn default() -> Self {
        Self {
            auto_updater: defaults::auto_updater(),
        }
    }
}

/// The Preferences → Security panel's persisted controls.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecurityConfig {
    /// Run a plugin dock panel's startup command only when Code++
    /// signed it — see `codepp_core::dock::CommandSeal`.
    ///
    /// Code++ reopens a plugin's panel at startup the way Notepad++
    /// does, by running the plugin's own command for it, and the
    /// command is named in `session.xml`. With this on, Code++ runs a
    /// command only when it recorded it from the panel's own plugin and
    /// signed it with a key only the user's account can read, so an
    /// edited or copied session file, or a plugin registering a panel
    /// under another plugin's name, cannot choose what runs. Nor does a
    /// record that fails the check make Code++ load its plugin at
    /// startup. Off is Notepad++'s behaviour: every saved command runs.
    #[serde(
        rename = "verify-panel-commands",
        default = "defaults::verify_panel_commands"
    )]
    pub verify_panel_commands: bool,
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            verify_panel_commands: defaults::verify_panel_commands(),
        }
    }
}

/// The Preferences → Recent Files History panel's persisted
/// controls. Field semantics mirror N++ (Code++ is a 1:1
/// clone) so the two apps agree pane-by-pane.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentFilesHistoryConfig {
    /// "Don't check at launch time" in N++'s pane, expressed
    /// here as the positive-sense `enabled` because the storage
    /// XML reads more naturally that way. When `false` the
    /// Shell never pushes to the recent-files list on close and
    /// the menu never shows the recent-files section.
    ///
    /// The redundancy with `max_entries == 0` is inherited from
    /// N++ — the two controls historically governed different
    /// things ("skip missing-file check on startup" vs "track
    /// nothing"). Kept independent so the two configurations
    /// round-trip losslessly across the N++ ↔ Code++ boundary.
    #[serde(default = "defaults::enabled")]
    pub enabled: bool,
    /// Hard cap on the retained recent-files list. Valid range
    /// 0..=30 (matches N++'s spinner); values outside are
    /// clamped on load. Matches N++ behaviour exactly:
    /// lowering `max_entries` from 20 to 5 shrinks the on-disk
    /// list to 5 (entries 6..20 are dropped, not just hidden),
    /// and raising it back to 20 does not resurrect them.
    /// `MAX_ENTRIES = 30` in [`crate::recent_files::MAX_ENTRIES`]
    /// is a defense ceiling the core enforces regardless of
    /// this preference — it caps hand-edited XML at read time.
    #[serde(default = "defaults::max_entries")]
    pub max_entries: u32,
    /// If `true`, the File menu wraps the recent-files region
    /// in a single "Recent Files" submenu — the file list, an
    /// inner separator, and the three action entries (Restore /
    /// Open All / Empty) all nest inside that popup. If `false`
    /// (the default), the region is inlined flat on the File
    /// menu itself.
    #[serde(default)]
    pub in_submenu: bool,
    /// Controls how each entry's label renders in the menu.
    #[serde(default = "defaults::display_mode")]
    pub display_mode: RecentFileDisplayMode,
    /// Only consulted when `display_mode == CustomMaxLength`.
    /// Truncates the full path to this many characters, then
    /// inserts a leading `...` to signal truncation. Valid
    /// range 1..=259 (matches N++'s spinner, whose 259 ceiling
    /// is `MAX_PATH - 1`); clamped on load.
    #[serde(default = "defaults::custom_max_length")]
    pub custom_max_length: u32,
}

impl Default for RecentFilesHistoryConfig {
    fn default() -> Self {
        Self {
            enabled: defaults::enabled(),
            max_entries: defaults::max_entries(),
            in_submenu: false,
            display_mode: defaults::display_mode(),
            custom_max_length: defaults::custom_max_length(),
        }
    }
}

impl RecentFilesHistoryConfig {
    /// Coerce out-of-range values into their nearest valid
    /// neighbour so the rest of the UI can trust these fields
    /// without re-validating. Called by both the loader (to
    /// tolerate hand-edits) and the Preferences dialog's Close
    /// path (to tolerate paste-into-spinner edge cases).
    pub fn clamp(&mut self) {
        if self.max_entries > MAX_ENTRIES_LIMIT {
            self.max_entries = MAX_ENTRIES_LIMIT;
        }
        if self.custom_max_length == 0 {
            self.custom_max_length = 1;
        } else if self.custom_max_length > CUSTOM_MAX_LENGTH_LIMIT {
            self.custom_max_length = CUSTOM_MAX_LENGTH_LIMIT;
        }
    }

    /// Single source of truth for "is the recent-files feature
    /// live?" — every push / pop / drain / render path funnels
    /// through this so a user-facing toggle change lands
    /// atomically everywhere. Two conditions must hold: the
    /// user hasn't cleared "Don't check at launch time" and the
    /// visible cap is above zero (a cap of 0 shows nothing, so
    /// tracking entries no one will see just wastes disk).
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.enabled && self.max_entries > 0
    }

    /// The visible string for `path` under this config's [`display_mode`]
    /// — the part that follows a recent-files menu entry's number, before
    /// any platform mnemonic escaping or sanitisation. Shared by both UI
    /// backends so the three modes render identically:
    ///
    /// * [`RecentFileDisplayMode::OnlyFileName`] — the last path component.
    /// * [`RecentFileDisplayMode::FullPath`] — the path verbatim.
    /// * [`RecentFileDisplayMode::CustomMaxLength`] — the full path
    ///   truncated to [`custom_max_length`] characters, keeping the tail
    ///   (usually the filename) and prepending `...` when it doesn't fit.
    ///
    /// [`display_mode`]: Self::display_mode
    /// [`custom_max_length`]: Self::custom_max_length
    #[must_use]
    pub fn display_path(&self, path: &std::path::Path) -> String {
        match self.display_mode {
            RecentFileDisplayMode::OnlyFileName => path.file_name().map_or_else(
                || path.to_string_lossy().into_owned(),
                |s| s.to_string_lossy().into_owned(),
            ),
            RecentFileDisplayMode::FullPath => path.to_string_lossy().into_owned(),
            RecentFileDisplayMode::CustomMaxLength => {
                let full = path.to_string_lossy();
                let cap = self.custom_max_length as usize;
                if full.chars().count() <= cap {
                    full.into_owned()
                } else {
                    // Keep the last `cap - 3` characters and prepend "..."
                    // so the meaningful tail stays visible. Char-aware so a
                    // multibyte sequence is never sliced mid-codepoint.
                    let keep = cap.saturating_sub(3);
                    let start = full.chars().count().saturating_sub(keep);
                    let tail: String = full.chars().skip(start).collect();
                    format!("...{tail}")
                }
            }
        }
    }
}

/// Upper bound on `RecentFilesHistoryConfig::max_entries`.
/// Matches N++'s spinner and [`crate::recent_files::MAX_ENTRIES`].
pub const MAX_ENTRIES_LIMIT: u32 = 30;

/// Upper bound on `RecentFilesHistoryConfig::custom_max_length`.
/// `MAX_PATH - 1` on Windows — the same value N++ hard-codes
/// into the spinner.
pub const CUSTOM_MAX_LENGTH_LIMIT: u32 = 259;

/// How to render each recent-files menu label. Mirrors the
/// three radio options in the N++ pane.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RecentFileDisplayMode {
    /// Just the last path component.
    OnlyFileName,
    /// The full path verbatim (N++ default).
    #[default]
    FullPath,
    /// Full path, truncated to `custom_max_length` characters
    /// with a leading ellipsis when it doesn't fit.
    CustomMaxLength,
}

mod defaults {
    pub(super) fn enabled() -> bool {
        true
    }
    pub(super) fn max_entries() -> u32 {
        10
    }
    pub(super) fn display_mode() -> super::RecentFileDisplayMode {
        super::RecentFileDisplayMode::FullPath
    }
    pub(super) fn custom_max_length() -> u32 {
        60
    }
    pub(super) fn verify_panel_commands() -> bool {
        true
    }
    pub(super) fn auto_updater() -> bool {
        true
    }
}

/// Errors from reading or writing `config.xml`. Mirrors the
/// shape of [`crate::find_history::FindHistoryError`].
#[derive(Debug)]
pub enum PreferencesError {
    /// I/O error reading or writing the file.
    Io(std::io::Error),
    /// The file existed but didn't parse — corrupt or wrong
    /// schema. Callers log + start from `Preferences::default`.
    Parse(quick_xml::DeError),
    /// Serialization failure. Effectively impossible.
    Serialize(quick_xml::SeError),
}

impl std::fmt::Display for PreferencesError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PreferencesError::Io(e) => write!(f, "config.xml I/O: {e}"),
            PreferencesError::Parse(e) => write!(f, "config.xml parse: {e}"),
            PreferencesError::Serialize(e) => write!(f, "config.xml serialize: {e}"),
        }
    }
}

impl std::error::Error for PreferencesError {}

impl Preferences {
    /// Read `config.xml` at `path`. Missing file → default
    /// preferences (first-launch case). Every loaded pane is
    /// clamped so downstream code can trust the ranges.
    ///
    /// # Errors
    ///
    /// Returns [`PreferencesError::Io`] for any filesystem
    /// failure other than "not found", and
    /// [`PreferencesError::Parse`] when the file exists but
    /// doesn't deserialise.
    pub fn load(path: &Path) -> Result<Self, PreferencesError> {
        let raw = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(PreferencesError::Io(e)),
        };
        if raw.trim().is_empty() {
            return Ok(Self::default());
        }
        let mut me: Self = quick_xml::de::from_str(&raw).map_err(PreferencesError::Parse)?;
        me.recent_files_history.clamp();
        // `edge` needs no clamp: its reader bounds the columns as it parses.
        Ok(me)
    }

    /// Atomic write to `path`, same shape used by
    /// [`crate::find_history::FindHistory::save`] and
    /// [`crate::recent_files::RecentFiles::save`].
    ///
    /// # Errors
    ///
    /// Returns [`PreferencesError::Serialize`] for a quick-xml
    /// emit failure (effectively impossible with these types),
    /// and [`PreferencesError::Io`] for any filesystem failure
    /// during the create-dirs / tempfile / write / sync / rename
    /// pipeline.
    pub fn save(&self, path: &Path) -> Result<(), PreferencesError> {
        let xml = crate::xml::to_document(self).map_err(PreferencesError::Serialize)?;
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
        if let Some(parent) = parent {
            std::fs::create_dir_all(parent).map_err(PreferencesError::Io)?;
        }
        let parent_dir = parent.unwrap_or_else(|| Path::new("."));
        let mut tmp = tempfile::Builder::new()
            .prefix(".preferences-")
            .suffix(".xml.tmp")
            .tempfile_in(parent_dir)
            .map_err(PreferencesError::Io)?;
        tmp.write_all(xml.as_bytes())
            .map_err(PreferencesError::Io)?;
        tmp.as_file_mut().sync_all().map_err(PreferencesError::Io)?;
        tmp.persist(path)
            .map_err(|e| PreferencesError::Io(e.error))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_highlighting_page_has_notepad_plus_plus_defaults() {
        let config = HighlightingConfig::default();
        assert_eq!(
            config.checks(),
            [false, true, true, true, false, true, false, false, true, false]
        );
        // Every checkbox has a setting of its own, and is read back.
        for i in 0..HIGHLIGHTING_CHECK_COUNT {
            let mut checks = config.checks();
            checks[i] = !checks[i];
            let changed = HighlightingConfig::from_checks(checks);
            assert_ne!(changed, config, "{i}");
            assert_eq!(changed.checks(), checks, "{i}");
        }
    }

    #[test]
    fn highlighting_checkboxes_without_effect_are_greyed() {
        let enabled = |i: usize| {
            let mut checks = HighlightingConfig::default().checks();
            checks[i] = !checks[i];
            HighlightingConfig::from_checks(checks).checks_enabled()
        };
        assert_eq!(HighlightingConfig::default().checks_enabled(), [true; 10]);
        let off = |greyed: &[usize]| std::array::from_fn::<bool, 10, _>(|i| !greyed.contains(&i));
        assert_eq!(enabled(2), off(&[3, 4]));
        assert_eq!(enabled(5), off(&[6, 7, 8, 9]));
        assert_eq!(enabled(9), off(&[7, 8]));
    }

    #[test]
    fn highlighting_is_kept_in_config_xml() {
        let mut checks = HighlightingConfig::default().checks();
        for on in &mut checks {
            *on = !*on;
        }
        let prefs = Preferences {
            highlighting: HighlightingConfig::from_checks(checks),
            ..Preferences::default()
        };
        let xml = crate::xml::to_document(&prefs).unwrap();
        assert_eq!(quick_xml::de::from_str::<Preferences>(&xml).unwrap(), prefs);
        // An older file, and one with a field missing.
        let old: Preferences = quick_xml::de::from_str("<preferences/>").unwrap();
        assert_eq!(old.highlighting, HighlightingConfig::default());
        let part: Preferences = quick_xml::de::from_str(
            "<preferences><highlighting><smart><match-case>true</match-case></smart>\
             </highlighting></preferences>",
        )
        .unwrap();
        assert!(part.highlighting.smart.match_case && part.highlighting.smart.whole_word);
    }

    #[test]
    fn defaults_match_notepadpp_first_launch() {
        let p = Preferences::default();
        assert!(p.recent_files_history.enabled);
        assert_eq!(p.recent_files_history.max_entries, 10);
        assert!(!p.recent_files_history.in_submenu);
        assert_eq!(
            p.recent_files_history.display_mode,
            RecentFileDisplayMode::FullPath
        );
        assert_eq!(p.recent_files_history.custom_max_length, 60);
        assert!(
            p.security.verify_panel_commands,
            "the startup-command guard is on out of the box"
        );
        assert!(
            p.misc.auto_updater,
            "the auto-updater is enabled by default"
        );
    }

    /// A `config.xml` from before the MISC. pane existed, or one whose
    /// pane lacks the field, reads with the auto-updater enabled, and an
    /// explicit "Disable" is kept.
    #[test]
    fn a_config_without_the_misc_pane_has_the_auto_updater_enabled() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.xml");
        for xml in [
            "<?xml version=\"1.0\"?><preferences><security/></preferences>",
            "<?xml version=\"1.0\"?><preferences><misc/></preferences>",
            "<?xml version=\"1.0\"?><preferences></preferences>",
        ] {
            std::fs::write(&path, xml).expect("write");
            let p = Preferences::load(&path).expect("load");
            assert!(p.misc.auto_updater, "{xml}");
        }
        std::fs::write(
            &path,
            "<?xml version=\"1.0\"?><preferences><misc><auto-updater>false</auto-updater></misc></preferences>",
        )
        .expect("write");
        assert!(
            !Preferences::load(&path).expect("load").misc.auto_updater,
            "an explicit Disable is kept"
        );
    }

    /// A `config.xml` from before the Security pane existed — no
    /// `<security>` element, or one without the field — reads with the
    /// guard on, so an upgrade does not quietly leave it off.
    #[test]
    fn a_config_without_the_security_pane_has_the_guard_on() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.xml");
        for xml in [
            "<?xml version=\"1.0\"?><preferences><recent-files-history/></preferences>",
            "<?xml version=\"1.0\"?><preferences><security/></preferences>",
            "<?xml version=\"1.0\"?><preferences></preferences>",
        ] {
            std::fs::write(&path, xml).expect("write");
            let p = Preferences::load(&path).expect("load");
            assert!(p.security.verify_panel_commands, "{xml}");
        }
        std::fs::write(
            &path,
            "<?xml version=\"1.0\"?><preferences><security>             <verify-panel-commands>false</verify-panel-commands></security></preferences>",
        )
        .expect("write");
        assert!(
            !Preferences::load(&path)
                .expect("load")
                .security
                .verify_panel_commands,
            "an explicit off is kept"
        );
    }

    /// Each row of the drop-down stands for its own choice, both ways,
    /// and a row the table lacks changes nothing.
    #[test]
    fn the_auto_updater_rows_map_both_ways() {
        assert_eq!(
            AUTO_UPDATER_CHOICES,
            [("Disable", false), ("Enable", true)],
            "the labels and their order are the maintainer's"
        );
        for (row, &(_, enabled)) in AUTO_UPDATER_CHOICES.iter().enumerate() {
            let mut m = MiscConfig {
                auto_updater: !enabled,
            };
            m.set_auto_updater_row(row);
            assert_eq!(m.auto_updater, enabled);
            assert_eq!(m.auto_updater_row(), row);
        }
        for enabled in [false, true] {
            let mut m = MiscConfig {
                auto_updater: enabled,
            };
            m.set_auto_updater_row(AUTO_UPDATER_CHOICES.len());
            m.set_auto_updater_row(usize::MAX);
            assert_eq!(m.auto_updater, enabled);
        }
    }

    /// The current line's background is highlighted by default, also with a
    /// `config.xml` from before the pane existed; the settings round-trip;
    /// and a hand edit costs only the field it breaks.
    #[test]
    fn the_current_line_indicator_is_kept_in_config_xml() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.xml");
        let load = |inside: &str| {
            let xml = format!("<?xml version=\"1.0\"?><preferences>{inside}</preferences>");
            std::fs::write(&path, xml).expect("write");
            Preferences::load(&path).expect("load").editing
        };
        let default = EditingConfig::default();
        assert_eq!(
            (default.current_line, default.frame_width),
            (CurrentLineIndicator::HighlightBackground, 1)
        );
        assert_eq!(load("<misc/>"), default);
        assert_eq!(load("<editing/>"), default);

        for (indicator, word) in [
            (CurrentLineIndicator::None, "none"),
            (CurrentLineIndicator::Frame, "frame"),
            (
                CurrentLineIndicator::HighlightBackground,
                "highlight-background",
            ),
        ] {
            let p = Preferences {
                editing: EditingConfig {
                    current_line: indicator,
                    frame_width: 4,
                    ..EditingConfig::default()
                },
                ..Preferences::default()
            };
            p.save(&path).expect("save");
            let xml = std::fs::read_to_string(&path).expect("read");
            assert!(xml.contains(&format!(">{word}</current-line-indicator>")));
            assert_eq!(Preferences::load(&path).expect("load"), p);
        }

        let edited = |indicator: &str, width: &str| {
            load(&format!(
                "<editing><current-line-indicator>{indicator}</current-line-indicator>\
                 <current-line-frame-width>{width}</current-line-frame-width></editing>"
            ))
        };
        assert_eq!(
            edited("sparkles", "3").current_line,
            CurrentLineIndicator::HighlightBackground
        );
        for (width, read) in [
            (" 5 ", 5),
            ("0", 1),
            ("7", 6),
            ("4294967296", 6),
            ("-2", 1),
            ("wide", 1),
            ("", 1),
        ] {
            let got = edited("frame", width);
            assert_eq!(got.current_line, CurrentLineIndicator::Frame);
            assert_eq!(got.frame_width, read, "{width:?}");
        }
    }

    /// Each radio button stands for its choice, and the width applies to
    /// the frame alone.
    #[test]
    fn the_current_line_choices_map_both_ways() {
        let mut config = EditingConfig::default();
        for (row, &(label, choice)) in CURRENT_LINE_CHOICES.iter().enumerate() {
            config.set_current_line_row(row);
            assert_eq!(config.current_line, choice);
            assert_eq!(config.current_line_row(), row);
            assert_eq!(config.frame_width_applies(), label == "Frame");
        }
        let before = config;
        config.set_current_line_row(CURRENT_LINE_CHOICES.len());
        assert_eq!(config, before, "no such row");
    }

    /// A line one pixel wide that blinks as Notepad++'s does by default,
    /// also with a `config.xml` from before the settings existed; each choice
    /// round-trips; and a hand edit costs only the field it breaks.
    #[test]
    fn the_caret_settings_are_kept_in_config_xml() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.xml");
        let load = |inside: &str| {
            let xml = format!(
                "<?xml version=\"1.0\"?><preferences><editing>{inside}</editing></preferences>"
            );
            std::fs::write(&path, xml).expect("write");
            let got = Preferences::load(&path).expect("load").editing;
            (got.caret, got.caret_blink_ms)
        };
        let before = "<current-line-indicator>none</current-line-indicator>";
        assert_eq!(load(before), (CaretShape::One, 600));

        for (&(_, caret), word) in
            CARET_CHOICES
                .iter()
                .zip(["0", "1", "2", "3", "block", "block-after"])
        {
            let p = Preferences {
                editing: EditingConfig {
                    caret,
                    caret_blink_ms: 51,
                    ..EditingConfig::default()
                },
                ..Preferences::default()
            };
            p.save(&path).expect("save");
            let xml = std::fs::read_to_string(&path).expect("read");
            assert!(xml.contains(&format!("<caret-width>{word}</caret-width>")));
            assert_eq!(Preferences::load(&path).expect("load"), p);
        }

        for (shape, read) in [
            ("4", CaretShape::One),
            ("sparkles", CaretShape::One),
            ("", CaretShape::One),
            ("block", CaretShape::Block),
        ] {
            let xml = format!(
                "<caret-width>{shape}</caret-width><caret-blink-rate>70</caret-blink-rate>"
            );
            assert_eq!(load(&xml), (read, 70), "{shape:?}");
        }
        for (rate, read) in [
            ("0", 0),
            (" 700 ", 700),
            ("1", 50),
            ("-3", 50),
            ("2499", 2499),
            ("2500", 0),
            ("99999999999", 0),
            ("slow", 600),
            ("", 600),
        ] {
            let xml =
                format!("<caret-width>3</caret-width><caret-blink-rate>{rate}</caret-blink-rate>");
            assert_eq!(load(&xml), (CaretShape::Three, read), "{rate:?}");
        }
    }

    /// Each row of the drop-down stands for its choice, and the slider's slow
    /// end for a caret that does not blink.
    #[test]
    fn the_caret_controls_map_both_ways() {
        let mut config = EditingConfig::default();
        for (row, &(_, choice)) in CARET_CHOICES.iter().enumerate() {
            config.set_caret_row(row);
            assert_eq!((config.caret, config.caret_row()), (choice, row));
        }
        config.set_caret_row(CARET_CHOICES.len());
        assert_eq!(config.caret, CaretShape::BlockAfter, "no such row");

        for (position, ms, shown) in [(50, 50, 50), (2499, 2499, 2499), (2500, 0, 2500)] {
            config.set_caret_blink_slider(position);
            assert_eq!(config.caret_blink_ms, ms);
            assert_eq!(config.caret_blink_slider(), shown);
            config.clamp();
            assert_eq!(config.caret_blink_ms, ms, "within its bounds");
        }
        config.caret_blink_ms = 7;
        config.clamp();
        assert_eq!(config.caret_blink_ms, 50);
    }

    /// Notepad++'s defaults, also with a `config.xml` from before the
    /// checkboxes existed; each is kept under its own name and changes no
    /// other setting; and a hand edit costs only the field it breaks.
    #[test]
    fn the_editing_checks_are_kept_in_config_xml() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.xml");
        let load = |inside: &str| {
            let xml = format!(
                "<?xml version=\"1.0\"?><preferences><editing>{inside}</editing></preferences>"
            );
            std::fs::write(&path, xml).expect("write");
            Preferences::load(&path).expect("load").editing
        };
        let defaults = [false, false, false, false, true, false, true, false, false];
        assert_eq!(load("<line-wrap>indent</line-wrap>").checks(), defaults);

        let names = [
            "smooth-font",
            "virtual-space",
            "toggleable-fold-commands",
            "right-click-keeps-selection",
            "copy-line-without-selection",
            "selected-text-color",
            "scroll-beyond-last-line",
            "disable-advanced-scrolling",
            "disable-selection-drag",
        ];
        for (i, name) in names.into_iter().enumerate() {
            let mut flipped = defaults;
            flipped[i] = !flipped[i];
            let mut p = Preferences::default();
            p.editing.set_checks(flipped);
            assert_eq!(p.editing.checks(), flipped);
            p.save(&path).expect("save");
            let xml = std::fs::read_to_string(&path).expect("read");
            let element = format!("<{name}>{}</{name}>", flipped[i]);
            assert!(xml.contains(&element), "{element}");
            assert_eq!(Preferences::load(&path).expect("load"), p);

            let odd = load(&format!(
                "<{name}>maybe</{name}><caret-width>3</caret-width>"
            ));
            assert_eq!((odd.checks(), odd.caret), (defaults, CaretShape::Three));
        }
    }

    /// The fold margin is a box tree by default, also with a `config.xml` from
    /// before the setting existed or with a value no choice has; each radio
    /// button stands for its choice; and each choice round-trips.
    #[test]
    fn the_fold_margin_style_is_kept_in_config_xml() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.xml");
        let load = |inside: &str| {
            let xml = format!("<?xml version=\"1.0\"?><preferences>{inside}</preferences>");
            std::fs::write(&path, xml).expect("write");
            Preferences::load(&path).expect("load")
        };
        // A file from before the setting, an empty element, and one that was
        // edited into nonsense, which costs no other setting.
        for inside in [
            "<edge><columns>72</columns></edge>",
            "<margins/><edge><columns>72</columns></edge>",
            "<margins><fold-margin-style>stars</fold-margin-style></margins>\
             <edge><columns>72</columns></edge>",
        ] {
            let read = load(inside);
            assert_eq!(
                read.margins.fold_style,
                FoldMarginStyle::BoxTree,
                "{inside}"
            );
            assert_eq!(read.edge.columns, [72], "{inside}");
        }
        for (row, (label, word)) in [
            ("Simple", "simple"),
            ("Arrow", "arrow"),
            ("Circle tree", "circle-tree"),
            ("Box tree", "box-tree"),
            ("None", "none"),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(FOLD_MARGIN_CHOICES[row].0, label);
            let mut p = Preferences::default();
            p.margins.set_fold_style_row(row);
            p.margins.set_fold_style_row(FOLD_MARGIN_CHOICES.len());
            assert_eq!(p.margins.fold_style_row(), row);
            p.save(&path).expect("save");
            let xml = std::fs::read_to_string(&path).expect("read");
            let element = format!("<fold-margin-style>{word}</fold-margin-style>");
            assert!(xml.contains(&element), "{xml}");
            assert_eq!(Preferences::load(&path).expect("load"), p);
        }
        assert_eq!(
            Preferences::default().margins.fold_style_row(),
            3,
            "the default is Box tree"
        );
    }

    /// Wrapped lines are aligned by default, also with a `config.xml` from
    /// before the setting existed or with a value no choice has; each radio
    /// button stands for its choice; and each choice round-trips.
    #[test]
    fn the_line_wrap_is_kept_in_config_xml() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.xml");
        let load = |inside: &str| {
            let xml = format!(
                "<?xml version=\"1.0\"?><preferences><editing>{inside}</editing></preferences>"
            );
            std::fs::write(&path, xml).expect("write");
            Preferences::load(&path).expect("load").editing
        };
        assert_eq!(
            load("<caret-width>2</caret-width>").line_wrap,
            LineWrap::Aligned
        );
        let edited = load("<line-wrap>sparkles</line-wrap><caret-width>2</caret-width>");
        assert_eq!(
            (edited.line_wrap, edited.caret),
            (LineWrap::Aligned, CaretShape::Two)
        );

        for (row, (word, choice)) in [
            ("default", LineWrap::LeftEdge),
            ("aligned", LineWrap::Aligned),
            ("indent", LineWrap::Indent),
        ]
        .into_iter()
        .enumerate()
        {
            let mut p = Preferences::default();
            p.editing.set_line_wrap_row(row);
            assert_eq!(p.editing.line_wrap, choice);
            assert_eq!(p.editing.line_wrap_row(), row);
            assert_eq!(LINE_WRAP_CHOICES[row].0.to_ascii_lowercase(), word);
            p.editing.set_line_wrap_row(LINE_WRAP_CHOICES.len());
            assert_eq!(p.editing.line_wrap, choice, "no such row");
            p.save(&path).expect("save");
            let xml = std::fs::read_to_string(&path).expect("read");
            assert!(xml.contains(&format!("<line-wrap>{word}</line-wrap>")));
            assert_eq!(Preferences::load(&path).expect("load"), p);
        }
    }

    /// No vertical edge by default, and a `config.xml` from before the
    /// pane existed reads the same.
    #[test]
    fn the_vertical_edge_is_off_by_default() {
        let p = Preferences::default();
        assert!(p.edge.columns.is_empty());
        assert!(!p.edge.background_mode);
        assert_eq!(p.edge.mode(), EdgeMode::Off);
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.xml");
        std::fs::write(
            &path,
            "<?xml version=\"1.0\"?><preferences><misc/></preferences>",
        )
        .expect("write");
        assert_eq!(
            Preferences::load(&path).expect("load").edge,
            EdgeConfig::default()
        );
    }

    /// The field's text reads as the numbers it holds, in order, without
    /// repeats or anything that is not a decimal number, within bounds.
    #[test]
    fn edge_columns_are_read_from_the_field_text() {
        assert_eq!(parse_edge_columns(""), Vec::<u32>::new());
        assert_eq!(parse_edge_columns("   "), Vec::<u32>::new());
        assert_eq!(parse_edge_columns("80"), vec![80]);
        assert_eq!(parse_edge_columns(" 80  85\t90\n"), vec![80, 85, 90]);
        assert_eq!(parse_edge_columns("90 80 90 80"), vec![90, 80]);
        assert_eq!(parse_edge_columns("0 007"), vec![0, 7]);
        // Not a decimal number: dropped, and so is one over the cap.
        assert_eq!(parse_edge_columns("80 -5 +3 1e2 x 85"), vec![80, 85]);
        assert_eq!(
            parse_edge_columns(&format!("{MAX_EDGE_COLUMN} {}", MAX_EDGE_COLUMN + 1)),
            vec![MAX_EDGE_COLUMN]
        );
        assert_eq!(parse_edge_columns("99999999999999999999 4"), vec![4]);
        // Past the count cap the rest go.
        let many: Vec<String> = (1..=100).map(|n| n.to_string()).collect();
        let parsed = parse_edge_columns(&many.join(" "));
        assert_eq!(parsed.len(), MAX_EDGE_COLUMNS);
        assert_eq!(parsed.first(), Some(&1));
        assert_eq!(format_edge_columns(&[80, 85, 90]), "80 85 90");
        assert_eq!(format_edge_columns(&[]), "");
    }

    /// The field keeps digits and spaces only, other white space becoming
    /// a space, and no more than its cap.
    #[test]
    fn the_edge_field_takes_only_digits_and_spaces() {
        assert_eq!(filter_edge_text("80 85"), "80 85");
        assert_eq!(filter_edge_text("8a0,\t85;-9\u{00A0}1"), "80 859 1");
        // Line breaks stay: the field has several lines.
        assert_eq!(filter_edge_text("80\r\n85\n9x0"), "80\r\n85\n90");
        assert_eq!(parse_edge_columns("80\r\n85\n90"), vec![80, 85, 90]);
        assert_eq!(filter_edge_text("٣٤ ８０"), " ");
        let long = "1".repeat(MAX_EDGE_TEXT_CHARS + 10);
        assert_eq!(filter_edge_text(&long).len(), MAX_EDGE_TEXT_CHARS);
        assert!(
            MAX_EDGE_TEXT_CHARS >= MAX_EDGE_COLUMNS * (MAX_EDGE_COLUMN.to_string().len() + 2) - 2,
            "the field holds the most columns it keeps, one to a CRLF line"
        );
        let widest: Vec<String> = (0..MAX_EDGE_COLUMNS)
            .map(|i| (MAX_EDGE_COLUMN - u32::try_from(i).unwrap()).to_string())
            .collect();
        let crlf_lines = widest.join("\r\n");
        assert_eq!(filter_edge_text(&crlf_lines), crlf_lines);
        assert_eq!(parse_edge_columns(&crlf_lines).len(), MAX_EDGE_COLUMNS);
    }

    /// One column with the checkbox on is a background; anything else
    /// with a column is lines, and the checkbox applies to one column
    /// only.
    #[test]
    fn the_edge_mode_follows_the_columns_and_the_checkbox() {
        let mut e = EdgeConfig {
            columns: vec![80],
            background_mode: false,
        };
        assert_eq!(e.mode(), EdgeMode::Lines(&[80]));
        e.background_mode = true;
        assert_eq!(e.mode(), EdgeMode::Background(80));
        e.set_columns_text("80 85 90");
        assert_eq!(e.mode(), EdgeMode::Lines(&[80, 85, 90]));
        assert!(e.background_mode, "the choice is kept for one column later");
        e.set_columns_text("");
        assert_eq!(e.mode(), EdgeMode::Off);
        assert!(edge_background_mode_applies(" 80 "));
        assert!(edge_background_mode_applies("80 80"));
        assert!(!edge_background_mode_applies(""));
        assert!(!edge_background_mode_applies("80 85"));
    }

    /// The settings round-trip through `config.xml`, and a hand-edited
    /// column list keeps what it can.
    #[test]
    fn edge_settings_round_trip_and_survive_a_hand_edit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.xml");
        let mut p = Preferences::default();
        p.edge.set_columns_text("80 85 90");
        p.edge.background_mode = true;
        p.save(&path).expect("save");
        let xml = std::fs::read_to_string(&path).expect("read");
        assert!(xml.contains("<columns>80 85 90</columns>"), "{xml}");
        assert_eq!(Preferences::load(&path).expect("load"), p);

        std::fs::write(
            &path,
            "<?xml version=\"1.0\"?><preferences><edge>\
             <columns> 120 abc 80 120 -1 </columns>\
             <background-mode>true</background-mode></edge></preferences>",
        )
        .expect("write");
        let edge = Preferences::load(&path).expect("load").edge;
        assert_eq!(edge.columns, vec![120, 80]);
        assert!(edge.background_mode);

        std::fs::write(
            &path,
            "<?xml version=\"1.0\"?><preferences><edge><columns/></edge></preferences>",
        )
        .expect("write");
        assert_eq!(
            Preferences::load(&path).expect("load").edge,
            EdgeConfig::default()
        );
    }

    #[test]
    fn display_path_only_file_name_keeps_last_component() {
        let cfg = RecentFilesHistoryConfig {
            display_mode: RecentFileDisplayMode::OnlyFileName,
            ..Default::default()
        };
        assert_eq!(
            cfg.display_path(std::path::Path::new("/home/max/notes/todo.md")),
            "todo.md"
        );
    }

    #[test]
    fn display_path_full_path_is_verbatim() {
        let cfg = RecentFilesHistoryConfig {
            display_mode: RecentFileDisplayMode::FullPath,
            ..Default::default()
        };
        assert_eq!(
            cfg.display_path(std::path::Path::new("/a/b/c.txt")),
            "/a/b/c.txt"
        );
    }

    #[test]
    fn display_path_custom_length_truncates_keeping_the_tail() {
        let cfg = RecentFilesHistoryConfig {
            display_mode: RecentFileDisplayMode::CustomMaxLength,
            custom_max_length: 12,
            ..Default::default()
        };
        // 19-char path, cap 12 → "..." + the last 9 chars ("/path.txt").
        assert_eq!(
            cfg.display_path(std::path::Path::new("/very/long/path.txt")),
            ".../path.txt"
        );
        // A path within the cap is returned verbatim (no ellipsis).
        assert_eq!(
            cfg.display_path(std::path::Path::new("/a/b.txt")),
            "/a/b.txt"
        );
    }

    #[test]
    fn clamp_pushes_out_of_range_values_into_bounds() {
        let mut c = RecentFilesHistoryConfig {
            max_entries: 999,
            custom_max_length: 999,
            ..Default::default()
        };
        c.clamp();
        assert_eq!(c.max_entries, MAX_ENTRIES_LIMIT);
        assert_eq!(c.custom_max_length, CUSTOM_MAX_LENGTH_LIMIT);
    }

    #[test]
    fn clamp_zero_custom_length_becomes_one() {
        let mut c = RecentFilesHistoryConfig {
            custom_max_length: 0,
            ..Default::default()
        };
        c.clamp();
        assert_eq!(c.custom_max_length, 1);
    }

    #[test]
    fn round_trip_preserves_every_field() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.xml");
        let p = Preferences {
            recent_files_history: RecentFilesHistoryConfig {
                enabled: false,
                max_entries: 25,
                in_submenu: true,
                display_mode: RecentFileDisplayMode::CustomMaxLength,
                custom_max_length: 120,
            },
            highlighting: HighlightingConfig::from_checks([true; HIGHLIGHTING_CHECK_COUNT]),
            security: SecurityConfig {
                verify_panel_commands: false,
            },
            misc: MiscConfig {
                auto_updater: false,
            },
            dark_mode: DarkModeConfig {
                appearance: Appearance::Dark,
            },
            editing: EditingConfig {
                current_line: CurrentLineIndicator::Frame,
                frame_width: 6,
                caret: CaretShape::BlockAfter,
                caret_blink_ms: 0,
                line_wrap: LineWrap::Indent,
                ..EditingConfig::default()
            },
            margins: MarginsConfig {
                fold_style: FoldMarginStyle::Arrow,
            },
            edge: EdgeConfig {
                columns: vec![72, 80],
                background_mode: true,
            },
        };
        p.save(&path).expect("save");
        let back = Preferences::load(&path).expect("load");
        assert_eq!(back, p);
    }

    #[test]
    fn missing_file_returns_default() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nope.xml");
        assert_eq!(
            Preferences::load(&path).expect("load"),
            Preferences::default()
        );
    }

    #[test]
    fn load_clamps_out_of_range_hand_edits() {
        // Round-trip through save to get the exact shape the
        // deserializer accepts (quick-xml is whitespace-sensitive
        // at container boundaries), then verify the clamp path on
        // the two out-of-range values.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.xml");
        let bad = Preferences {
            recent_files_history: RecentFilesHistoryConfig {
                max_entries: 500,
                custom_max_length: 0,
                ..Default::default()
            },
            ..Default::default()
        };
        bad.save(&path).expect("save");
        let raw = std::fs::read_to_string(&path).expect("read");
        // quick-xml chooses per-field layout (some elements as
        // attributes, some as children) so just verify the two
        // out-of-range digits made it into the file — the load
        // → clamp path is what actually matters.
        assert!(raw.contains("500"));
        let p = Preferences::load(&path).expect("load");
        assert_eq!(p.recent_files_history.max_entries, MAX_ENTRIES_LIMIT);
        assert_eq!(p.recent_files_history.custom_max_length, 1);
    }

    /// A `config.xml` from before the Dark Mode pane follows the system,
    /// each choice is read back, and a value no choice has keeps the
    /// rest of the file rather than costing it.
    #[test]
    fn the_appearance_is_read_and_defaults_to_the_system() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.xml");
        for xml in [
            "<?xml version=\"1.0\"?><preferences></preferences>",
            "<?xml version=\"1.0\"?><preferences><dark-mode/></preferences>",
            "<?xml version=\"1.0\"?><preferences><dark-mode><appearance/></dark-mode></preferences>",
            "<?xml version=\"1.0\"?><preferences><dark-mode><appearance></appearance></dark-mode></preferences>",
        ] {
            std::fs::write(&path, xml).expect("write");
            let p = Preferences::load(&path).expect("load");
            assert_eq!(p.dark_mode.appearance, Appearance::FollowSystem, "{xml}");
        }
        for (name, want) in [
            ("light", Appearance::Light),
            ("dark", Appearance::Dark),
            ("follow-system", Appearance::FollowSystem),
            ("purple", Appearance::FollowSystem),
        ] {
            std::fs::write(
                &path,
                format!(
                    "<?xml version=\"1.0\"?><preferences><misc>\
                     <auto-updater>false</auto-updater></misc><dark-mode>\
                     <appearance>{name}</appearance></dark-mode></preferences>"
                ),
            )
            .expect("write");
            let p = Preferences::load(&path).expect("load");
            assert_eq!(p.dark_mode.appearance, want, "{name}");
            assert!(!p.misc.auto_updater, "{name}: the rest of the file kept");
        }
        for (appearance, name) in [
            (Appearance::Light, "light"),
            (Appearance::Dark, "dark"),
            (Appearance::FollowSystem, "follow-system"),
        ] {
            let p = Preferences {
                dark_mode: DarkModeConfig { appearance },
                ..Default::default()
            };
            p.save(&path).expect("save");
            let raw = std::fs::read_to_string(&path).expect("read");
            assert!(
                raw.contains(&format!("<appearance>{name}</appearance>")),
                "{raw}"
            );
            assert_eq!(Preferences::load(&path).expect("load"), p);
        }
    }

    /// Each row of the pop-up stands for its own choice, both ways, and a
    /// row the table lacks changes nothing.
    #[test]
    fn the_appearance_rows_map_both_ways() {
        for (row, &(_, appearance)) in APPEARANCE_CHOICES.iter().enumerate() {
            let mut d = DarkModeConfig::default();
            d.set_appearance_row(row);
            assert_eq!(d.appearance, appearance);
            assert_eq!(d.appearance_row(), row);
            d.set_appearance_row(APPEARANCE_CHOICES.len());
            d.set_appearance_row(usize::MAX);
            assert_eq!(d.appearance, appearance);
        }
    }
}
