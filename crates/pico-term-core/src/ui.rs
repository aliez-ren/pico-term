//! What all screens but the terminal are made of: the title and the keys in the first line, a list
//! of rows, and what there is to say in the last line, like the status bar of the terminal.
//! Everything keeps to the cells of the font.

use crate::agent::Agent;
use crate::config::{ServerKind, Typed};
use crate::fixed::{Line, Words, cut};
use crate::font::FontSize;
use crate::i18n::Text;
use crate::words;

/// What a text is, which decides its color.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tone {
    #[default]
    Text,
    Dim,
    /// Headings.
    Title,
    /// Servers, sessions, and panes whose program reports nothing: between `Text` and `Dim`.
    Group,
    Session,
    Good,
    Warn,
    Bad,
    /// The lines of a tree.
    Line,
}

/// A text that can be edited, or a value that can be changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Field<'a> {
    pub value: Words<'a>,
    /// Shown instead of an empty value.
    pub placeholder: &'a str,
    /// The character that the cursor is on, if this is a text being edited.
    pub cursor: Option<usize>,
    /// Whether the value can only be read here.
    pub fixed: bool,
}

/// A picture of two cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Logo {
    /// What runs in a pane.
    Agent(Agent),
    /// A shell or any other program in a pane.
    Shell,
    /// What a server runs, in the color of its state.
    Server(ServerKind, Tone),
}

impl Logo {
    #[must_use]
    pub fn of_pane(agent: Option<Agent>) -> Self {
        agent.map_or(Self::Shell, Self::Agent)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Row<'a> {
    /// For each level above the row, whether the tree goes on below it; then whether the row is the
    /// last one of its own level.
    pub tree: Option<(&'a [bool], bool)>,
    /// Whether the line of the tree goes down from the row to others, or ends there. `None` if there
    /// are never any.
    pub goes_on: Option<bool>,
    pub icon: Option<(char, Tone)>,
    /// Before the label.
    pub logo: Option<Logo>,
    pub label: Words<'a>,
    pub tone: Tone,
    /// Follows the label, if there is room.
    pub detail: Words<'a>,
    /// Before the badge, and less important than the label.
    pub note: Words<'a>,
    /// On the right.
    pub badge: Words<'a>,
    pub badge_tone: Tone,
    /// Whether the colors of the terminal are before the badge.
    pub palette: bool,
    pub field: Option<Field<'a>>,
    /// Whether it is the second line of the row above, and selected with it.
    pub continues: bool,
}

impl<'a> Row<'a> {
    pub fn new(label: impl Into<Words<'a>>) -> Self {
        Self { label: label.into(), ..Self::default() }
    }

    pub fn heading(label: impl Into<Words<'a>>) -> Self {
        Self::new(label).tone(Tone::Title)
    }

    #[must_use]
    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    #[must_use]
    pub fn icon(mut self, icon: char, tone: Tone) -> Self {
        self.icon = Some((icon, tone));
        self
    }

    #[must_use]
    pub fn detail(mut self, detail: impl Into<Words<'a>>) -> Self {
        self.detail = detail.into();
        self
    }

    #[must_use]
    pub fn badge(mut self, badge: impl Into<Words<'a>>, tone: Tone) -> Self {
        (self.badge, self.badge_tone) = (badge.into(), tone);
        self
    }

    /// A value that `←` and `→` change, or `Enter`.
    #[must_use]
    pub fn value(mut self, value: impl Into<Words<'a>>) -> Self {
        self.field = Some(Field { value: value.into(), ..Field::default() });
        self
    }

    /// A value in line with those that can be changed.
    #[must_use]
    pub fn fixed(mut self, value: impl Into<Words<'a>>) -> Self {
        self.field = Some(Field { value: value.into(), fixed: true, ..Field::default() });
        self
    }
}

/// A key and what it does.
pub type Hint<'a> = (&'a str, Text);

/// All of a screen but its rows, which go to a [`Rows`] one after another, as there is no room for all of
/// them.
#[derive(Clone)]
pub struct View<'a> {
    pub title: Words<'a>,
    /// At the right of the last line.
    pub status: Words<'a>,
    pub status_tone: Tone,
    /// After the status.
    pub battery: Option<Battery>,
    pub selected: Option<usize>,
    /// At the left of the last line, where it is more important than all else.
    pub info: Words<'a>,
    pub info_tone: Tone,
    /// After the title. The most important ones first: those that do not fit are left out.
    pub hints: &'a [Hint<'a>],
}

/// Takes the rows of a [`View`].
pub type Rows<'r, 'a> = &'r mut dyn FnMut(Row<'a>);

/// Tells the compiler that the closure makes a view of the rows that it gives away.
pub(crate) const fn with_rows<'a, F: Fn(Rows<'_, 'a>) -> View<'a>>(make: F) -> F {
    make
}

/// A logo, if any, and a text after it, both in the same color.
pub type BarItem<'a> = (Option<Logo>, &'a str, Tone);

/// The status bar under a terminal.
pub struct Bar<'a> {
    /// In front, on a background of its own.
    pub chip: &'a str,
    pub chip_tone: Tone,
    pub text: &'a str,
    /// From right to left, with a cell between them. Those that leave no room for the text are left
    /// out.
    pub right: &'a [BarItem<'a>],
}

/// How strong a Wi-Fi signal is, from 1 to 4, by its dBm.
#[must_use]
pub const fn signal_level(rssi: i16) -> usize {
    match rssi {
        -55.. => 4,
        -67..-55 => 3,
        -78..-67 => 2,
        _ => 1,
    }
}

/// The icon for a Wi-Fi signal. It needs a blank after it, which it takes.
#[must_use]
pub const fn wifi_icon(rssi: i16) -> char {
    ['\u{F091F}', '\u{F0922}', '\u{F0925}', '\u{F0928}'][signal_level(rssi) - 1]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Battery {
    pub percent: u8,
    pub charging: bool,
}

impl Battery {
    /// Whether it has to be plugged in soon.
    #[must_use]
    pub const fn is_low(self) -> bool {
        self.percent <= 10 && !self.charging
    }

    /// The icon for what is left. It needs a blank after it, which it takes.
    #[must_use]
    pub const fn icon(self) -> char {
        match self.percent {
            ..=10 => '\u{F244}',
            11..=37 => '\u{F243}',
            38..=62 => '\u{F242}',
            63..=87 => '\u{F241}',
            88.. => '\u{F240}',
        }
    }

    /// Of the icon.
    #[must_use]
    pub const fn tone(self) -> Tone {
        if self.charging {
            Tone::Good
        } else if self.is_low() {
            Tone::Warn
        } else {
            Tone::Dim
        }
    }
}

/// Rows of a [`View`]: all but the first line and the last.
#[must_use]
pub const fn view_rows(font: FontSize) -> usize {
    font.screen_rows() - 2
}

/// The row below `at`, or the one above it. The first one comes after the last.
#[must_use]
pub const fn row_after(at: usize, total: usize, down: bool) -> usize {
    let last = total.saturating_sub(1);
    match (down, at) {
        (true, at) if at < last => at + 1,
        (true, _) => 0,
        (false, 0) => last,
        (false, at) => at - 1,
    }
}

/// Moves the first visible row so that the selected one is visible, with one next to it.
pub fn scroll_to(top: &mut usize, selected: usize, visible: usize, total: usize) {
    let margin = usize::from(visible > 2);
    *top = (*top)
        .min(selected.saturating_sub(margin))
        .max((selected + margin + 1).saturating_sub(visible))
        .min(total.saturating_sub(visible));
}

/// As much of `text` as fits in `cells`, with `…` if that is not all.
#[must_use]
pub fn fit(text: &str, cells: usize, font: FontSize) -> Words<'_> {
    if font.text_cells(text) <= cells {
        return Words::Given(text);
    }
    let Some(room) = cells.checked_sub(font.char_cells('…')) else {
        return Words::Given("");
    };
    let mut taken = 0;
    let end = text.char_indices().find(|&(_, ch)| {
        taken += font.char_cells(ch);
        taken > room
    });
    let short = text[..end.map_or(text.len(), |(at, _)| at)].trim_end();
    Words::Made(words!("{short}…"))
}

/// A line of text with a cursor.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextInput {
    text: Typed,
    /// In bytes.
    cursor: usize,
}

impl TextInput {
    /// With the cursor at the end.
    #[must_use]
    pub fn new(text: &str) -> Self {
        let text: Typed = cut(text);
        Self { cursor: text.len(), text }
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    fn char_before(&self) -> Option<char> {
        self.text[..self.cursor].chars().next_back()
    }

    /// Edits the text. Returns whether it knows the key.
    pub fn handle_key(&mut self, key: crate::key::Key) -> bool {
        use crate::key::Key;
        match key {
            Key::Char(c) if !c.is_control() => self.insert(c),
            Key::Backspace => {
                if let Some(c) = self.char_before() {
                    self.cursor -= c.len_utf8();
                    self.text.remove(self.cursor);
                }
            }
            Key::Delete => {
                if self.cursor < self.text.len() {
                    self.text.remove(self.cursor);
                }
            }
            Key::Left => self.cursor -= self.char_before().map_or(0, char::len_utf8),
            Key::Right => {
                self.cursor += self.text[self.cursor..].chars().next().map_or(0, char::len_utf8);
            }
            Key::Home | Key::Ctrl('a') => self.cursor = 0,
            Key::End | Key::Ctrl('e') => self.cursor = self.text.len(),
            Key::Ctrl('u') => *self = Self::default(),
            _ => return false,
        }
        true
    }

    fn insert(&mut self, c: char) {
        // Unless it is full.
        if self.text.insert(self.cursor, c).is_ok() {
            self.cursor += c.len_utf8();
        }
    }

    /// The field, with the cursor if it is `selected`. A `secret` can only be read while it is.
    #[must_use]
    pub fn field<'a>(&'a self, placeholder: &'a str, selected: bool, secret: bool) -> Field<'a> {
        let value = if secret && !selected {
            // Half-width, so that each dot takes one cell.
            let mut dots = Line::new();
            for _ in self.text.chars().take(16) {
                let _ = dots.push('･');
            }
            Words::Made(dots)
        } else {
            Words::Given(&self.text)
        };
        let cursor = selected.then(|| self.text[..self.cursor].chars().count());
        Field { value, placeholder, cursor, fixed: false }
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use crate::key::Key;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        text_is_edited_at_the_cursor,
        lists_scroll_only_when_they_have_to,
        long_text_ends_with_an_ellipsis,
    ];

    fn text_is_edited_at_the_cursor() {
        let mut input = TextInput::new("10.0.5");
        for key in [Key::Left, Key::Left, Key::Char('0'), Key::Char('.'), Key::Backspace] {
            assert!(input.handle_key(key));
        }
        assert_eq!(input.text(), "10.00.5");
        assert_eq!(input.field("", true, false).cursor, Some(5));
        input.handle_key(Key::Home);
        input.handle_key(Key::Left);
        input.handle_key(Key::Backspace);
        input.handle_key(Key::Delete);
        input.handle_key(Key::Char('你'));
        assert_eq!(input.text(), "你0.00.5");
        input.handle_key(Key::Right);
        input.handle_key(Key::Left);
        input.handle_key(Key::Left);
        input.handle_key(Key::Delete);
        assert_eq!(input.text(), "0.00.5");
        assert!(!input.handle_key(Key::Up));

        assert_eq!(input.field("", false, true).value, "･･････");
        assert_eq!(input.field("", true, true).value, "0.00.5");
        for _ in 0..99 {
            input.handle_key(Key::Char('x'));
        }
        assert_eq!(input.text().len(), crate::config::MAX_TEXT);
        input.handle_key(Key::Ctrl('u'));
        assert_eq!(input, TextInput::default());
    }

    fn lists_scroll_only_when_they_have_to() {
        let mut top = 0;
        let mut select = |selected, total| {
            scroll_to(&mut top, selected, 10, total);
            top
        };
        assert_eq!(select(8, 30), 0);
        assert_eq!(select(9, 30), 1);
        // Going back up moves the selection first, not the list.
        assert_eq!(select(3, 30), 1);
        assert_eq!(select(1, 30), 0);
        assert_eq!(select(29, 30), 20);
        assert_eq!(select(4, 5), 0);
        assert_eq!(select(0, 0), 0);

        let around = |at, total| (row_after(at, total, false), row_after(at, total, true));
        assert_eq!([around(0, 3), around(1, 3), around(2, 3)], [(2, 1), (0, 2), (1, 0)]);
        assert_eq!([around(0, 1), around(0, 0)], [(0, 0), (0, 0)]);
    }

    fn long_text_ends_with_an_ellipsis() {
        for font in FontSize::ALL {
            assert_eq!(fit("0123456789", 10, font), "0123456789");
            let short = fit("0123456789", 9, font);
            assert!(short.ends_with('…') && font.text_cells(&short) <= 9);
            assert!(font.text_cells(&fit("测试测试测试", 9, font)) <= 9);
            assert_eq!(fit("0123", 0, font), "");
        }
    }
}
