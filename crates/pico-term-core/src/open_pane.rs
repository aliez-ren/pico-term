//! The open pane: its terminal, what feeds that, and the history that the user browses. Servers
//! differ in all of this, and none of it gets to the app:
//!
//! - Rex sends a snapshot, then the history, which is dropped on the way, and then the output. It
//!   has the history as text ([`Scrollback::Text`]).
//! - herdr-core paints some of the history and the screen like a program would, and the terminal
//!   keeps the history ([`Scrollback::Lines`]).

use core::ops::Range;

use pico_term_vt::{Rgb, Terminal, VtError};

use crate::app::PlatformHal;
use crate::backend;
use crate::config::ThemeMode;
use crate::events::SizeChange;
use crate::fixed::{Line, Short, cut};
use crate::font::FontSize;
use crate::herdr::FirstPaint;
use crate::psram::{PARKED_PSRAM_AREA, SNAPSHOT_PSRAM_AREA};
use crate::renderer::{StripRenderer, TextHistory, scroll_thumb};
use crate::scrollback::{
    LineView, MAX_LINE, PsramScrollback, SCROLLBACK_CONTEXT_LINES, Scroll, Scrollback,
    position_label,
};
use crate::snapshot_stream::{SnapshotAssembler, SnapshotError, SnapshotEvent};
use crate::tree::PaneEntry;
use crate::work::WORK;
use crate::{text, words};

/// How often [`Preview`] is read again.
pub(crate) const PREVIEW_PAUSE_US: u64 = 1_000_000;
/// Time for the program to answer what was typed.
pub(crate) const PREVIEW_ECHO_US: u64 = 50_000;
/// How often nothing came before a server that sends no snapshot is given up.
const MAX_IDLE_POLLS: u16 = 2500;

pub(crate) struct OpenPane {
    pane: PaneEntry,
    theme: ThemeMode,
    font: FontSize,
    /// The live screen, once it is there.
    term: Option<Terminal>,
    source: Source,
    scrollback: Option<Scrollback>,
    size: Size,
}

/// What the output starts with.
enum Source {
    /// A snapshot, until it and the history after it are over.
    Snapshot(Option<Loading>),
    /// For a terminal that keeps its history.
    Paint(FirstPaint),
}

struct Loading {
    assembler: SnapshotAssembler,
    idle_polls: u16,
    /// How much came, for the user.
    bytes: usize,
    preview: Preview,
}

impl Loading {
    fn new(font: FontSize) -> Self {
        Self {
            assembler: SnapshotAssembler::new((font.cols(), font.rows()), SNAPSHOT_PSRAM_AREA),
            idle_polls: 0,
            bytes: 0,
            preview: Preview::default(),
        }
    }
}

/// While the pane's history is still arriving, its output has to wait, and the user would not see
/// what they type. So what is on its screen is read now and then.
#[derive(Default)]
struct Preview {
    /// Whether the terminal shows that instead of the snapshot, which the output needs. There is no
    /// memory for both.
    shown: bool,
    /// When to read it again.
    next_us: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Size {
    Ours,
    /// Another client gave the terminal its own size, so the output does not fit our screen.
    Foreign,
    /// The output fits again, but the screen that it goes on from does not.
    Returned,
}

/// What the app has to do after something happened.
#[derive(Default)]
#[expect(clippy::struct_excessive_bools, reason = "independent of each other")]
pub(crate) struct News {
    pub(crate) redraw: bool,
    pub(crate) redraw_bar: bool,
    pub(crate) bell: bool,
    /// The program finished a frame, which should be drawn before the next one begins.
    pub(crate) frame_ended: bool,
}

/// What came of [`OpenPane::load_older_history`].
pub(crate) enum Older {
    Nothing,
    /// Only the position changed, to this.
    Position(Short),
    Redraw,
    Closed,
}

impl OpenPane {
    /// Nothing comes before [`Self::start`].
    pub(crate) fn new(pane: PaneEntry, theme: ThemeMode, font: FontSize) -> Self {
        Self {
            pane,
            theme,
            font,
            term: None,
            source: Source::Snapshot(None),
            scrollback: None,
            size: Size::Ours,
        }
    }

    pub(crate) fn pane(&self) -> &PaneEntry {
        &self.pane
    }

    /// Opens the output, which starts with what is on the screen. Also to get that again.
    pub(crate) async fn start<H: PlatformHal>(&mut self, hal: &mut H) -> Result<(), ()> {
        self.start_with(hal, FirstPaint::FIRST_LINES).await
    }

    /// `history` is how many lines from before the screen the terminal should get, if it keeps them.
    async fn start_with<H: PlatformHal>(&mut self, hal: &mut H, history: usize) -> Result<(), ()> {
        // Their memory is needed for the new ones.
        self.term = None;
        self.scrollback = None;
        self.source = Source::Snapshot(None);
        let opened = backend::open_stream(hal, &self.pane, self.theme, self.font, history).await?;
        if let Some((term, paint)) = opened {
            self.term = Some(term);
            self.source = Source::Paint(paint);
            // That took the size, too. What came until now is from before that: once the last stream is
            // closed, the pane has another size for a moment.
            self.size = Size::Ours;
            while hal.next_size().is_some() {}
        } else {
            self.source = Source::Snapshot(Some(Loading::new(self.font)));
            if self.size == Size::Returned {
                self.size = Size::Ours;
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------------
    // The size
    // ------------------------------------------------------------------------

    /// Returns whether that is news.
    pub(crate) fn note_size(&mut self, change: &SizeChange) -> bool {
        if change.pane != self.pane.id() {
            return false;
        }
        let is_foreign = (change.cols, change.rows) != (self.font.cols(), self.font.rows());
        if self.has_foreign_size() == is_foreign {
            return false;
        }
        self.size = if is_foreign { Size::Foreign } else { Size::Returned };
        true
    }

    pub(crate) fn has_foreign_size(&self) -> bool {
        self.size == Size::Foreign
    }

    /// Whether to [`Self::start`] again, as the size came back by itself.
    pub(crate) fn is_outdated(&self) -> bool {
        self.size == Size::Returned
    }

    // ------------------------------------------------------------------------
    // The live screen
    // ------------------------------------------------------------------------

    pub(crate) fn term(&self) -> Option<&Terminal> {
        self.term.as_ref()
    }

    /// The terminal to draw, if there is something to see, and whether the program is in the middle
    /// of a frame.
    pub(crate) fn live(&mut self) -> Option<(&mut Terminal, bool)> {
        if self.is_painting() {
            return None;
        }
        // While the history arrives, the terminal does not follow the output.
        let follows = !self.is_loading();
        self.term.as_mut().map(|term| {
            let is_mid_frame = follows && term.is_mid_frame();
            (term, is_mid_frame)
        })
    }

    /// The history and the screen are just being painted, which is not worth seeing.
    pub(crate) fn is_painting(&self) -> bool {
        matches!(&self.source, Source::Paint(paint) if paint.is_arriving())
    }

    /// The output has to wait for the snapshot, or for the history after it.
    pub(crate) fn is_loading(&self) -> bool {
        matches!(self.source, Source::Snapshot(Some(_)))
    }

    /// How much came while [`Self::is_loading`].
    pub(crate) fn loaded_bytes(&self) -> Option<usize> {
        match &self.source {
            Source::Snapshot(loading) => loading.as_ref().map(|loading| loading.bytes),
            Source::Paint(_) => None,
        }
    }

    /// Like [`Self::live`], if all output goes straight to that terminal.
    pub(crate) fn following(&mut self) -> Option<&mut Terminal> {
        let follows = match &self.source {
            Source::Snapshot(loading) => loading.is_none(),
            Source::Paint(paint) => !paint.is_arriving(),
        };
        self.term.as_mut().filter(|_| follows)
    }

    /// Takes some output. Fails with the reason if the pane cannot be shown.
    pub(crate) fn take_output<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        bytes: &[u8],
    ) -> Result<News, Line> {
        if self.is_loading() {
            return self.take_snapshot(hal, bytes).map_err(problem);
        }
        let mut news = News::default();
        let Some(term) = &mut self.term else {
            return Ok(news);
        };
        let was_mid_frame = term.is_mid_frame();
        term.vt_write_with(hal.psram_mut(), PARKED_PSRAM_AREA, bytes);
        news.bell = term.take_bell();
        if let Source::Paint(paint) = &mut self.source {
            // Those rang long ago.
            news.bell &= !paint.is_arriving();
            news.redraw = paint.ends_with(bytes, term, hal.now_us());
        }
        news.frame_ended = was_mid_frame && !term.is_mid_frame();
        Ok(news)
    }

    fn take_snapshot<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        bytes: &[u8],
    ) -> Result<News, SnapshotError> {
        let mut news = News::default();
        let Source::Snapshot(source) = &mut self.source else {
            return Ok(news);
        };
        let Some(loading) = source else {
            return Ok(news);
        };
        loading.idle_polls = 0;
        match loading.assembler.push(hal.psram_mut(), bytes)? {
            Some(SnapshotEvent::Ready { mut terminal, tail, history_pending }) => {
                if !tail.is_empty() {
                    terminal.vt_write_with(hal.psram_mut(), PARKED_PSRAM_AREA, tail);
                }
                // Not before, so that opening a pane does not ring old bells.
                terminal.enable_bell();
                self.term = Some(terminal);
                loading.bytes = loading.assembler.total_bytes();
                loading.preview.next_us = hal.now_us() + PREVIEW_PAUSE_US;
                if !history_pending {
                    *source = None;
                }
                news.redraw = self.scrollback.is_none();
            }
            Some(SnapshotEvent::Finished { tail }) => {
                if loading.preview.shown {
                    restore_snapshot(hal, &loading.assembler, &mut self.term)?;
                    news.redraw = true;
                }
                if let Some(term) = &mut self.term
                    && !tail.is_empty()
                {
                    term.vt_write_with(hal.psram_mut(), PARKED_PSRAM_AREA, tail);
                    news.bell = term.take_bell();
                }
                *source = None;
                news.redraw_bar = true;
            }
            None => {}
        }
        Ok(news)
    }

    /// Follows up on the output that came since the last call, if any `came`. Fails with the reason
    /// if the server is to be given up.
    pub(crate) fn after_output<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        came: bool,
    ) -> Result<News, Line> {
        let mut news = News::default();
        // Most of the history does not even get here.
        let dropped = hal.dropped_history();
        match &mut self.source {
            Source::Paint(paint) => {
                let Some(term) = &self.term else {
                    return Ok(news);
                };
                news.redraw = paint.ends_with(b"", term, hal.now_us());
                if paint.is_arriving() {
                    // The bar says how much there is.
                    news.redraw |= came && self.scrollback.is_some();
                    return Ok(news);
                }
                if let Some(Scrollback::Lines(view)) = &mut self.scrollback {
                    view.settle(&term.lines(), self.font);
                }
            }
            Source::Snapshot(Some(loading)) => {
                if self.term.is_some() {
                    let bytes = loading.assembler.total_bytes() + dropped;
                    if bytes / (32 * 1024) != loading.bytes / (32 * 1024) {
                        loading.bytes = bytes;
                        news.redraw_bar = true;
                    }
                } else if !came {
                    loading.idle_polls = loading.idle_polls.saturating_add(1);
                    if loading.idle_polls >= MAX_IDLE_POLLS {
                        return Err(text::NO_ANSWER.into());
                    }
                }
                return Ok(news);
            }
            Source::Snapshot(None) => {}
        }
        // The program has the whole screen now, and no history.
        if self.term.as_ref().is_some_and(Terminal::on_alternate_screen) {
            news.redraw |= self.leave_history();
        }
        Ok(news)
    }

    /// Reads the screen again if it is time to, while its output has to wait for the history.
    /// Returns whether to draw all of it, or fails with the reason if it cannot be shown any more.
    pub(crate) async fn read_preview<H: PlatformHal>(&mut self, hal: &mut H) -> Result<bool, Line> {
        let Source::Snapshot(Some(Loading { assembler, preview, .. })) = &mut self.source else {
            return Ok(false);
        };
        if self.term.is_none() || hal.now_us() < preview.next_us {
            return Ok(false);
        }
        let term = &mut self.term;
        let read = backend::read_screen(hal, &self.pane, self.theme, self.font, term).await;
        preview.shown |= read == Ok(true);
        preview.next_us = match read {
            Ok(false) => u64::MAX,
            Ok(true) | Err(()) => hal.now_us() + PREVIEW_PAUSE_US,
        };
        if term.is_some() {
            return Ok(false);
        }
        restore_snapshot(hal, assembler, term).map_err(problem)?;
        preview.shown = false;
        Ok(true)
    }

    /// The program will soon answer what was typed.
    pub(crate) fn expect_echo(&mut self, now_us: u64) {
        if let Source::Snapshot(Some(Loading { preview, .. })) = &mut self.source
            // Not if the server cannot do it.
            && preview.next_us != u64::MAX
        {
            preview.next_us = preview.next_us.min(now_us + PREVIEW_ECHO_US);
        }
    }

    // ------------------------------------------------------------------------
    // The history
    // ------------------------------------------------------------------------

    pub(crate) fn is_browsing(&self) -> bool {
        self.scrollback.is_some()
    }

    /// Goes back to the live screen. Returns whether it was not there.
    pub(crate) fn leave_history(&mut self) -> bool {
        self.scrollback.take().is_some()
    }

    /// Opens the history above the screen. Returns false if the program should get `PageUp` instead:
    /// there is no history, or the program has the whole screen and scrolls by itself.
    pub(crate) async fn open_history<H: PlatformHal>(&mut self, hal: &mut H) -> Result<bool, ()> {
        self.scrollback = match (&self.source, &self.term) {
            (Source::Paint(paint), Some(term)) => {
                let has_history = term.lines().len() > usize::from(self.font.rows());
                let can_scroll = !term.on_alternate_screen() && has_history;
                (paint.is_arriving() || can_scroll)
                    .then(|| Scrollback::Lines(LineView::above_live(self.font)))
            }
            (_, term) => {
                let colors =
                    term.as_ref().map_or((Rgb::WHITE, Rgb::BLACK), Terminal::default_colors);
                let mut text = backend::open_scrollback(hal, &self.pane, colors, self.font).await?;
                if let Some(text) = &mut text {
                    text.joins_characters = term.as_ref().is_some_and(Terminal::joins_characters);
                }
                text.map(Scrollback::Text)
            }
        };
        Ok(self.is_browsing())
    }

    /// Scrolling below the end leaves the history.
    pub(crate) fn scroll(&mut self, scroll: Scroll) {
        let is_painting = self.is_painting();
        let goes_on = match &mut self.scrollback {
            Some(Scrollback::Text(sb)) => sb.scroll(scroll),
            Some(Scrollback::Lines(view)) => {
                let lines = self.term.as_ref().filter(|_| !is_painting).map(Terminal::lines);
                view.scroll(scroll, lines, self.font)
            }
            None => return,
        };
        if !goes_on {
            self.scrollback = None;
        }
    }

    /// Fetches older history if the user is getting close to it.
    pub(crate) async fn load_older_history<H: PlatformHal>(&mut self, hal: &mut H) -> Older {
        let sb = match &mut self.scrollback {
            Some(Scrollback::Text(sb)) => sb,
            Some(Scrollback::Lines(view)) => {
                let (Some(term), Source::Paint(paint)) = (&self.term, &self.source) else {
                    return Older::Nothing;
                };
                let lines = term.lines();
                let top = view.top(&lines, self.font);
                if paint.is_arriving() || paint.has_oldest() || top > lines.start {
                    return Older::Nothing;
                }
                let to_oldest = *view == LineView::OLDEST;
                let view = if to_oldest { *view } else { LineView::FromEnd(lines.end - top) };
                let history = paint.more_lines(to_oldest);
                if self.start_with(hal, history).await.is_err() {
                    return Older::Closed;
                }
                self.scrollback = Some(Scrollback::Lines(view));
                return Older::Redraw;
            }
            None => return Older::Nothing,
        };
        if !sb.wants_older() {
            return Older::Nothing;
        }
        if backend::load_older_scrollback(hal, &self.pane, sb).await.is_err() {
            sb.stalled = true;
        }
        if sb.to_oldest {
            sb.top_line = 0;
            sb.to_oldest = !sb.complete && !sb.stalled;
        }
        // The scroll bar and line numbers change for good once everything is loaded.
        if sb.wants_older() { Older::Position(sb.position_label()) } else { Older::Redraw }
    }

    /// Draws the history, and returns the position in it.
    pub(crate) async fn draw_history<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        renderer: &mut StripRenderer,
    ) -> Line {
        match (&self.scrollback, &self.source, &mut self.term) {
            (Some(Scrollback::Text(sb)), ..) => {
                draw_text(hal, renderer, sb).await;
                cut(sb.position_label())
            }
            // What was there before stays on the screen.
            (Some(Scrollback::Lines(_)), Source::Paint(paint), Some(term))
                if paint.is_arriving() =>
            {
                text::history_loading(paint.percent(term))
            }
            (Some(Scrollback::Lines(view)), Source::Paint(paint), Some(term)) => {
                match draw_lines(hal, renderer, term, *view).await {
                    Ok((shown, count)) => cut(position_label(shown, count, paint.has_oldest())),
                    Err(err) => text::cannot_show(&words!("{err:?}")),
                }
            }
            _ => Line::new(),
        }
    }
}

/// Decodes the snapshot that [`Preview`] took the place of. `term` is what shows that.
fn restore_snapshot<H: PlatformHal>(
    hal: &mut H,
    asm: &SnapshotAssembler,
    term: &mut Option<Terminal>,
) -> Result<(), SnapshotError> {
    *term = None;
    let mut terminal = asm.decode_again(hal.psram_mut())?;
    terminal.enable_bell();
    *term = Some(terminal);
    Ok(())
}

/// Draws the history of a Rex pane.
async fn draw_text<H: PlatformHal>(
    hal: &mut H,
    renderer: &mut StripRenderer,
    sb: &PsramScrollback,
) {
    let Some(mut space) = WORK.any() else {
        return;
    };
    let (mut buf, _) = space.place(|| [0; MAX_LINE]);
    let mut history = TextHistory::new(sb.default_colors, sb.joins_characters);
    for line in sb.top_line.saturating_sub(SCROLLBACK_CONTEXT_LINES)..sb.top_line {
        history.skip(sb.read_line(hal.psram_mut(), line, &mut buf));
    }
    let rows = usize::from(renderer.font().rows());
    // Older lines still to come push the visible ones down the scroll bar.
    let total = sb.estimated_line_count();
    let thumb = scroll_thumb(sb.top_line + (total - sb.line_count()), total, rows);
    for row in 0..rows {
        let line = sb.read_line(hal.psram_mut(), sb.top_line + row, &mut buf);
        let (renderer, history, thumb) = (&mut *renderer, &mut history, &thumb);
        hal.draw(move |display| renderer.draw_text_history(display, history, line, row, thumb))
            .await;
    }
}

/// Draws a part of the terminal's history. Returns which lines, and how many there are.
async fn draw_lines<H: PlatformHal>(
    hal: &mut H,
    renderer: &mut StripRenderer,
    term: &mut Terminal,
    view: LineView,
) -> Result<(Range<usize>, usize), VtError> {
    let font = renderer.font();
    let lines = term.lines();
    let top = view.top(&lines, font);
    let end = lines.end.min(top + u32::from(font.rows()));
    let first = (top - lines.start) as usize;
    let thumb = scroll_thumb(first, lines.len(), font.rows().into());
    let mut line = top;
    while line < end {
        let page = term.load_history(hal.psram_mut(), line)?;
        let part = line..page.as_ref().map_or(end, |page| page.rows().end.min(end));
        let row = (line - top) as usize;
        line = part.end;
        let (renderer, term, thumb) = (&mut *renderer, &mut *term, &thumb);
        hal.draw(move |display| {
            renderer.draw_lines(display, term, page.as_ref(), part, row, thumb)
        })
        .await?;
    }
    Ok((first..(end - lines.start) as usize, lines.len()))
}

/// Why the pane cannot be shown.
fn problem(err: SnapshotError) -> Line {
    match err {
        SnapshotError::TooLarge => text::SCREEN_TOO_LARGE.into(),
        SnapshotError::Damaged => text::SCREEN_DAMAGED.into(),
        SnapshotError::Vt(other) => text::cannot_show(&words!("{other:?}")),
    }
}

/// For the tests of the app, which look at what is behind a screen.
#[cfg(feature = "selftest")]
impl OpenPane {
    /// A pane whose snapshot is still to come.
    pub(crate) fn loading(pane: PaneEntry, font: FontSize) -> Self {
        Self {
            source: Source::Snapshot(Some(Loading::new(font))),
            ..Self::new(pane, ThemeMode::Dark, font)
        }
    }

    /// A pane that shows `term`, or the history.
    pub(crate) fn showing(term: Terminal, pane: PaneEntry, history: Option<Scrollback>) -> Self {
        let new = Self::new(pane, ThemeMode::Dark, FontSize::Px8);
        Self { term: Some(term), scrollback: history, ..new }
    }

    pub(crate) fn scrollback(&self) -> Option<&Scrollback> {
        self.scrollback.as_ref()
    }

    /// When the preview is read again, and whether it is on the screen.
    pub(crate) fn preview(&self) -> Option<(u64, bool)> {
        match &self.source {
            Source::Snapshot(Some(Loading { preview, .. })) => {
                Some((preview.next_us, preview.shown))
            }
            _ => None,
        }
    }
}
