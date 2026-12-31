//! The open pane: its keys, its output, and its screen.

use pico_term_vt::{Terminal, VtError};

use crate::config::ServerId;
use crate::fixed::{LINE, Line, Short, cut};
use crate::ime::{DictSource, ImeAction, InputMethod};
use crate::key::Key;
use crate::open_pane::Older;
use crate::prediction::Prediction;
use crate::psram::{PARKED_PSRAM_AREA, PsramStore};
use crate::renderer::FrameWriter;
use crate::scrollback::Scroll;
use crate::tree::PaneEntry;
use crate::ui::{Bar, Battery, Logo, Tone};
use crate::{apart, backend, text, words};

use super::{
    AppMode, DataPoll, GiveUp, InputPath, LEAVE_US, LiveFrame, PicoTermApp, PlatformHal,
    leaves_pane, notice_text,
};

/// From one frame of the live screen to the next. The display shows about 65 per second itself, but takes
/// 21 ms for all of the terminal, so there are fewer if all rows change.
pub(super) const FRAME_US: u64 = 16_667;

/// From one look at whether the last line is still right to the next one, unless something says that it
/// changed.
const BAR_US: u64 = 250_000;

/// How long to wait for the end of a frame ([`Terminal::is_mid_frame`]) without any output, in case
/// the program does not get there.
pub(super) const FRAME_SILENCE_US: u64 = 1_000_000;

/// And how long with output. To change what is no longer on the screen, some programs, such as pi,
/// print all of a long conversation again in one frame.
pub(super) const FRAME_MAX_US: u64 = 10_000_000;

/// The most output to take at a time.
const MAX_CHUNK: usize = 2048;

/// The same while the terminal is drawn. That takes it 2 ms, and the next frame may be due.
const LIVE_CHUNK: usize = 256;

/// What was typed since the last request, which has room for some keys.
pub(super) type Input = heapless::String<{ 4 * LINE }>;

/// The live terminal while a frame of it is drawn.
struct Drawing<'a> {
    term: &'a mut Terminal,
    prediction: &'a mut Prediction,
    /// Until all rows are in the frame.
    writer: Option<FrameWriter<'a>>,
    problem: Option<VtError>,
    /// The terminal takes output now.
    follows: bool,
    bell_rang: &'a mut bool,
    last_output_us: &'a mut u64,
    keys: Keys<'a>,
}

/// What [`Drawing`] needs to send keys.
struct Keys<'a> {
    pane: &'a PaneEntry,
    /// The program gets them as they are.
    pass_through: bool,
    cols: u16,
    typed: &'a mut Input,
    last_key_us: &'a mut u64,
    lost: &'a mut bool,
}

/// The most bytes that [`Key::to_vt_string`] returns.
const MAX_KEY: usize = 8;

impl Drawing<'_> {
    /// Reads the terminal up to the end of the `rows`th row that changed. Returns whether there is
    /// more.
    fn prepare_rows(&mut self, rows: usize) -> bool {
        let Some(writer) = &mut self.writer else {
            return false;
        };
        let screen = self.term.screen();
        for _ in 0..rows {
            match writer.write_row(&screen, self.prediction) {
                Ok(true) if writer.has_room() => {}
                Ok(true) => return true,
                Ok(false) => return false,
                Err(problem) => {
                    self.problem = Some(problem);
                    return false;
                }
            }
        }
        true
    }
}

impl<P: PsramStore> LiveFrame<P> for Drawing<'_> {
    fn prepare(&mut self) -> bool {
        // They take less than a millisecond.
        let is_more = self.prepare_rows(8);
        if !is_more {
            self.writer = None;
        }
        is_more
    }

    fn takes_output(&self) -> bool {
        self.follows
    }

    fn take(&mut self, psram: &mut P, output: &[u8], now_us: u64) {
        let was_mid_frame = self.term.is_mid_frame();
        self.term.vt_write_with(psram, PARKED_PSRAM_AREA, output);
        *self.bell_rang |= self.term.take_bell();
        *self.last_output_us = now_us;
        // A frame of the program that is complete is drawn before the next one begins.
        self.follows = !was_mid_frame || self.term.is_mid_frame();
    }

    async fn send_keys(&mut self, path: &mut impl InputPath, now_us: u64) {
        let Keys { pane, pass_through, cols, typed, last_key_us, lost } = &mut self.keys;
        if !*pass_through || **lost {
            return;
        }
        // The app does something else with the others.
        let is_input = |key| !matches!(key, Key::F(_) | Key::PageUp | Key::Ctrl(' ' | '`'));
        while typed.capacity() - typed.len() >= MAX_KEY
            && let Some(key) = path.take_key(is_input)
        {
            **last_key_us = now_us;
            if let Some(text) = pass_key(key, self.term, self.prediction, *cols, now_us) {
                let is_added = typed.push_str(&text).is_ok();
                debug_assert!(is_added);
            }
        }
        if typed.is_empty() {
            return;
        }
        **lost = match path.posted() {
            None => return,
            Some(Ok(_)) => {
                backend::write_input(path, pane, &core::mem::take(*typed)).await.is_err()
            }
            Some(Err(())) => true,
        };
    }
}

/// What the program gets for a key that is not for the input method.
fn pass_key(
    key: Key,
    term: &Terminal,
    prediction: &mut Prediction,
    cols: u16,
    now_us: u64,
) -> Option<heapless::String<MAX_KEY>> {
    if let Key::Char(ch) = key {
        prediction.type_char(term, cols, ch, now_us);
    } else {
        prediction.reset();
    }
    key.to_vt_string(term.app_cursor_keys())
}

impl<D: DictSource> PicoTermApp<D> {
    pub(super) async fn step_terminal<H: PlatformHal>(&mut self, hal: &mut H) {
        let AppMode::Terminal(open) = &self.mode else {
            return;
        };
        let pane = open.pane().clone();
        hal.give_up(Some(GiveUp::OnKey(leaves_pane)));
        if apart!(self.terminal_keys(hal, &pane))
            && apart!(self.terminal_output(hal, &pane))
            // What changed is drawn after standby.
            && !self.standby
        {
            apart!(self.draw_open_pane(hal, &pane));
        }
        if let Some(key) = hal.give_up(None)
            && matches!(self.mode, AppMode::Terminal(_))
        {
            self.shows_agents = key == Key::F(2);
            self.leave_pane(hal, pane, Some(text::NO_ANSWER.get())).await;
        }
    }

    /// Takes the keys that were pressed. Returns whether the pane is still open, and was not opened
    /// again.
    async fn terminal_keys<H: PlatformHal>(&mut self, hal: &mut H, pane: &PaneEntry) -> bool {
        let has_foreign_size =
            matches!(&self.mode, AppMode::Terminal(open) if open.has_foreign_size());
        while let Some(key) = hal.poll_key().await {
            self.last_key_us = hal.now_us();
            if leaves_pane(key) {
                self.shows_agents = key == Key::F(2);
                hal.give_up(Some(GiveUp::AfterUs(LEAVE_US)));
            }
            if matches!(key, Key::F(_) | Key::PageUp) && !self.send_typed(hal, pane, true).await {
                return false;
            }
            match key {
                Key::F(key @ 1..=10) => {
                    apart!(self.go_elsewhere(hal, pane, key));
                    return false;
                }
                // Programs get it with Alt, as all of them.
                Key::F(_) => continue,
                _ if self.history_key(key) => continue,
                _ => {}
            }

            // The program does not get the key, as nobody can tell from this screen what it would do.
            if has_foreign_size && self.typed.is_empty() && !self.ime.is_composing() {
                apart!(self.take_size(hal, pane.clone()));
                return false;
            }

            if key == Key::PageUp
                && !self.ime.is_composing()
                && let AppMode::Terminal(open) = &mut self.mode
            {
                // On an error, stay on the live screen. If the server is gone, its data stream says so.
                if apart!(open.open_history(hal)) != Ok(false) {
                    self.need_full_redraw = true;
                    continue;
                }
            }
            if let Some(text) = self.text_of_key(hal, key) {
                if self.typed.capacity() - self.typed.len() < text.len()
                    && !self.send_typed(hal, pane, true).await
                {
                    return false;
                }
                let is_added = self.typed.push_str(&text).is_ok();
                debug_assert!(is_added);
            }
        }
        let was_composed = has_foreign_size && !self.typed.is_empty();
        if !self.send_typed(hal, pane, was_composed).await {
            return false;
        }
        if was_composed {
            apart!(self.take_size(hal, pane.clone()));
        }
        !was_composed
    }

    /// Leaves the pane, for the list or another pane, as the function key says.
    async fn go_elsewhere<H: PlatformHal>(&mut self, hal: &mut H, pane: &PaneEntry, key: u8) {
        match key {
            1 | 2 => self.leave_pane(hal, pane.clone(), None).await,
            3 | 4 => self.open_beside(hal, pane, key == 4).await,
            5 => self.open_next(hal).await,
            _ => self.open_hotkey(hal, key).await,
        }
    }

    /// Moves in the history if that is on the screen, or leaves it. Returns whether the key was for
    /// that, and not for the program.
    fn history_key(&mut self, key: Key) -> bool {
        let AppMode::Terminal(open) = &mut self.mode else {
            return false;
        };
        if !open.is_browsing() {
            return false;
        }
        self.need_full_redraw = true;
        let page = self.renderer.font().page_step();
        open.scroll(match key {
            Key::PageUp => Scroll::Up(page),
            Key::Up | Key::Char('k') => Scroll::Up(1),
            Key::PageDown => Scroll::Down(page),
            Key::Down | Key::Char('j') => Scroll::Down(1),
            Key::Home | Key::Char('g') => Scroll::ToOldest,
            _ => {
                open.leave_history();
                return matches!(key, Key::End | Key::Esc | Key::Char('q' | 'Q' | 'G'));
            }
        });
        true
    }

    /// What the program gets for the key, after the input method.
    fn text_of_key<H: PlatformHal>(&mut self, hal: &mut H, key: Key) -> Option<Line> {
        match self.ime.handle_key(key) {
            ImeAction::PassThrough => {
                let text = if let AppMode::Terminal(open) = &self.mode
                    && let Some(term) = open.term()
                {
                    let cols = self.renderer.font().cols();
                    pass_key(key, term, &mut self.prediction, cols, hal.now_us())
                } else {
                    key.to_vt_string(false)
                };
                text.map(cut)
            }
            ImeAction::Consumed => {
                self.ime_bar_dirty = true;
                None
            }
            ImeAction::NoDictionary => {
                self.say(hal, text::NO_DICTIONARY, Tone::Warn);
                None
            }
            ImeAction::Commit(text) => {
                self.ime_bar_dirty = true;
                self.prediction.reset();
                self.has_new_words |= self.ime.userdb().is_dirty();
                Some(text)
            }
        }
    }

    /// Takes the output that is there, also while the history is on the screen. Returns whether the
    /// pane is still open, and was not opened again.
    async fn terminal_output<H: PlatformHal>(&mut self, hal: &mut H, pane: &PaneEntry) -> bool {
        let AppMode::Terminal(open) = &mut self.mode else {
            return false;
        };
        let mut close_reason: Option<Line> = None;
        let mut got_chunk = false;
        let mut bell_rang = core::mem::take(&mut self.bell_rang);
        let mut lost = open.is_outdated();
        let follows = open.following().is_some() && !self.standby;
        let (max_chunks, max_chunk) = match follows {
            true => (256, LIVE_CHUNK),
            false if open.is_loading() => (64, MAX_CHUNK),
            false => (32, MAX_CHUNK),
        };
        let mut chunk = [0; MAX_CHUNK];
        // Whether there is something that is surely drawn then, for which this does not wait.
        let draws = open.is_browsing() && self.need_full_redraw && !self.standby;
        // There is one of the live screen, which takes the next output meanwhile. Now, that could begin
        // another frame of the program.
        let is_due = follows
            && !open.is_browsing()
            && hal.now_us() >= self.next_live_draw_us
            && open.live().is_some_and(|(term, is_mid_frame)| term.has_changed() && !is_mid_frame);
        for chunk_idx in 0..if is_due { 0 } else { max_chunks } {
            let waits = !draws && chunk_idx == 0;
            let bytes = match hal.poll_data_chunk(waits, &mut chunk[..max_chunk]).await {
                Ok(DataPoll::None) => break,
                Ok(DataPoll::Lost) => {
                    lost = true;
                    break;
                }
                Ok(DataPoll::Closed) | Err(()) => {
                    close_reason = Some(text::CLOSED.into());
                    self.tree.remove_pane(pane.server_id, &pane.block_id);
                    break;
                }
                Ok(DataPoll::Chunk(len)) => &chunk[..len],
            };
            got_chunk = true;
            match open.take_output(hal, bytes) {
                Ok(news) => {
                    self.need_full_redraw |= news.redraw;
                    self.ime_bar_dirty |= news.redraw_bar;
                    bell_rang |= news.bell;
                    // It is time to draw what came. While the history arrives, there is nothing new.
                    let is_due = !self.standby
                        && !open.is_loading()
                        && hal.now_us() >= self.next_live_draw_us
                        && open.live().is_some_and(|(_, is_mid_frame)| !is_mid_frame);
                    if news.frame_ended || is_due {
                        break;
                    }
                }
                Err(problem) => {
                    close_reason = Some(problem);
                    break;
                }
            }
        }

        if got_chunk {
            self.last_output_us = hal.now_us();
        }
        match open.after_output(hal, got_chunk) {
            Ok(news) => {
                self.need_full_redraw |= news.redraw;
                self.ime_bar_dirty |= news.redraw_bar;
            }
            Err(problem) => close_reason = close_reason.or(Some(problem)),
        }
        // Not before the user is done with the history.
        let starts_again = lost && (open.is_painting() || !open.is_browsing());

        if bell_rang && self.sound {
            hal.beep();
        }
        if let Some(reason) = close_reason {
            self.leave_pane(hal, pane.clone(), Some(&reason)).await;
            return false;
        }
        // From what is on the screen.
        if starts_again && apart!(self.restart(hal)).is_err() {
            self.leave_pane(hal, pane.clone(), Some(text::CLOSED.get())).await;
        }
        !starts_again
    }

    /// Draws what changed: the history if that is on the screen, or else the live terminal.
    async fn draw_open_pane<H: PlatformHal>(&mut self, hal: &mut H, pane: &PaneEntry) {
        let AppMode::Terminal(open) = &mut self.mode else {
            return;
        };
        if open.is_browsing() {
            if self.need_full_redraw {
                let position = open.draw_history(hal, &mut self.renderer).await;
                self.draw_history_bar(hal, &position);
                self.need_full_redraw = false;
            } else {
                self.load_older_history(hal, pane).await;
            }
            return;
        }
        if open.is_painting() {
            if core::mem::take(&mut self.need_full_redraw) {
                self.draw_opening_bar(hal, pane, false);
            }
            return;
        }

        let problem = match open.read_preview(hal).await {
            Ok(redraw) => {
                self.need_full_redraw |= redraw;
                self.draw_live(hal, pane).await.err()
            }
            Err(problem) => Some(problem),
        };
        if let Some(problem) = problem {
            self.leave_pane(hal, pane.clone(), Some(&problem)).await;
        }
    }

    /// Draws what changed on the live terminal and in the last line, if it is time for that, or says
    /// why it cannot.
    async fn draw_live<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        pane: &PaneEntry,
    ) -> Result<(), Line> {
        let AppMode::Terminal(open) = &mut self.mode else {
            return Ok(());
        };
        if let Some(term) = open.term() {
            self.prediction.check(term, hal.now_us());
        }
        let mut redrew = false;
        let draw_start = hal.now_us();
        if let Some((term, is_mid_frame)) = open.live() {
            let full = self.need_full_redraw;
            self.frame_since_us = is_mid_frame.then(|| self.frame_since_us.unwrap_or(draw_start));
            let waits = self.frame_since_us.is_some_and(|since| {
                draw_start < (since + FRAME_MAX_US).min(self.last_output_us + FRAME_SILENCE_US)
            });
            let is_due = full || (!waits && draw_start >= self.next_live_draw_us);
            if is_due && (term.take_changed() | self.prediction.take_changed() | full) {
                // One that is late does not delay the others.
                let next = self.next_live_draw_us + FRAME_US;
                self.next_live_draw_us =
                    if next > draw_start { next } else { draw_start + FRAME_US };
                redrew = self.draw_frame(hal, pane, full).await?;
            }
        }
        // Nearly always it stays as it was, and to find that out takes a part of the time for a frame.
        self.bar_may_differ |= redrew;
        let looks = self.bar_may_differ && draw_start >= self.next_bar_us;
        if self.need_full_redraw && redrew || self.ime_bar_dirty || looks {
            self.draw_term_bar(hal, pane);
            self.ime_bar_dirty = false;
            self.bar_may_differ = false;
            self.next_bar_us = draw_start + BAR_US;
        }
        if redrew {
            self.need_full_redraw = false;
        }
        Ok(())
    }

    /// Draws the rows of the live terminal that changed, or all of them, and has it take the output
    /// that comes meanwhile. Returns whether there were any.
    async fn draw_frame<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        pane: &PaneEntry,
        full: bool,
    ) -> Result<bool, Line> {
        let pass_through = self.ime.method().is_none() && !self.ime.is_composing();
        let Self { mode, renderer, frame, prediction, bell_rang, last_output_us, .. } = self;
        let AppMode::Terminal(open) = mode else {
            return Ok(false);
        };
        let follows = open.following().is_some();
        let keys = Keys {
            pane,
            pass_through: pass_through && follows && !open.has_foreign_size(),
            cols: renderer.font().cols(),
            typed: &mut self.typed,
            last_key_us: &mut self.last_key_us,
            lost: &mut self.lost_keys,
        };
        let Some((term, _)) = open.live() else {
            return Ok(false);
        };
        let (writer, mut reader) = frame.start(renderer.font(), term, prediction, full);
        let mut drawing = Drawing {
            term,
            prediction,
            writer: Some(writer),
            problem: None,
            follows,
            bell_rang,
            last_output_us,
            keys,
        };
        // Up to the first row that changed.
        drawing.prepare_rows(1);
        let is_any = drawing.writer.as_ref().is_some_and(FrameWriter::has_written);
        if is_any || full {
            let draw = |display: &mut H::Display, waits| {
                renderer.draw_frame(display, &mut reader, waits);
            };
            hal.draw_while(draw, &mut drawing).await;
        }
        match drawing.problem {
            Some(problem) => Err(text::cannot_show(&words!("{problem:?}"))),
            None => Ok(is_any || full),
        }
    }

    /// Sends what was typed, and leaves the pane and returns false if that fails. All of it is one
    /// request, and the next one waits for the answer: Rex does not keep the order of several. So
    /// this leaves it for later, unless it is sent `at_once`.
    async fn send_typed<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        pane: &PaneEntry,
        at_once: bool,
    ) -> bool {
        let mut sent = match hal.posted() {
            _ if core::mem::take(&mut self.lost_keys) => Err(()),
            Some(answer) => answer.map(|_| ()),
            None if at_once => Ok(()),
            None => return true,
        };
        let is_empty = self.typed.is_empty();
        if sent.is_ok() && !is_empty {
            sent = backend::write_input(hal, pane, &core::mem::take(&mut self.typed)).await;
        }
        if sent.is_err() {
            self.leave_pane(hal, pane.clone(), Some(text::LOST_CONNECTION.get())).await;
            return false;
        }
        if !is_empty && let AppMode::Terminal(open) = &mut self.mode {
            open.expect_echo(hal.now_us());
        }
        true
    }

    /// Fetches older history if the user is getting close to it.
    async fn load_older_history<H: PlatformHal>(&mut self, hal: &mut H, pane: &PaneEntry) {
        let AppMode::Terminal(open) = &mut self.mode else {
            return;
        };
        match open.load_older_history(hal).await {
            Older::Nothing => {}
            Older::Position(position) => self.draw_history_bar(hal, &position),
            Older::Redraw => {
                self.prediction.reset();
                self.need_full_redraw = true;
            }
            Older::Closed => {
                self.leave_pane(hal, pane.clone(), Some(text::CLOSED.get())).await;
            }
        }
    }

    fn draw_history_bar<H: PlatformHal>(&mut self, hal: &mut H, position: &str) {
        let bar = Bar {
            chip: text::HISTORY.get(),
            chip_tone: Tone::Session,
            text: text::HISTORY_KEYS.get(),
            right: &[(None, position, Tone::Dim)],
        };
        self.renderer.draw_bar(hal.display_mut(), &bar);
    }

    /// The key of the pane, if it has one.
    fn pane_chip(&self, server_id: ServerId, block_id: &str) -> Short {
        let hotkey = self.tree.hotkey_for_pane(server_id, block_id);
        hotkey.map_or_else(Short::new, |f| cut(format_args!("F{f}")))
    }

    /// With the key to go `back`, as long as the pane does not get the keys.
    pub(super) fn draw_opening_bar<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        pane: &PaneEntry,
        back: bool,
    ) {
        let chip = self.pane_chip(pane.server_id, &pane.block_id);
        let text = text::opening(&pane.title);
        let right: &[_] = if back { &[(None, text::BAR_BACK.get(), Tone::Dim)] } else { &[] };
        let bar = Bar { chip: &chip, chip_tone: Tone::Session, text: &text, right };
        self.renderer.draw_bar(hal.display_mut(), &bar);
    }

    fn draw_term_bar<H: PlatformHal>(&mut self, hal: &mut H, pane: &PaneEntry) {
        if let Some(view) = self.ime.bar_view() {
            self.renderer.draw_ime_status_bar(hal.display_mut(), &view);
            return;
        }
        let mut loading = Short::new();
        let mut has_foreign_size = false;
        if let AppMode::Terminal(open) = &self.mode {
            if open.term().is_none() {
                self.draw_opening_bar(hal, pane, false);
                return;
            }
            if let Some(bytes) = open.loaded_bytes() {
                loading = cut(format_args!("{} KB", bytes / 1024));
            }
            has_foreign_size = open.has_foreign_size();
        }
        // The list of panes has the network and the percentage, too.
        let icon = |icon: Option<char>| -> Short {
            icon.map_or_else(Short::new, |icon| cut(format_args!("{icon} ")))
        };
        let (wifi, battery) = (icon(self.wifi_icon), icon(self.last_battery.map(Battery::icon)));
        let battery_tone = self.last_battery.map_or(Tone::Dim, Battery::tone);
        let (wifi, battery) =
            ((None, wifi.as_str(), Tone::Dim), (None, battery.as_str(), battery_tone));
        let caps_lock = (None, if self.caps_lock { "⇪" } else { "" }, Tone::Dim);
        let input = (None, self.ime.method().map_or("", InputMethod::mark), Tone::Dim);
        let own_chip = self.pane_chip(pane.server_id, &pane.block_id);
        if let Some((notice, _)) = &self.notice {
            let bar = Bar {
                chip: &words!("!{}", self.pane_chip(notice.server_id, &notice.block_id)),
                chip_tone: Tone::Warn,
                text: &notice_text(&self.tree, notice),
                right: &[(None, text::BAR_GO.get(), Tone::Dim), caps_lock, input],
            };
            self.renderer.draw_bar(hal.display_mut(), &bar);
            return;
        }
        if has_foreign_size {
            let bar = Bar {
                chip: &own_chip,
                chip_tone: Tone::Warn,
                text: text::FOREIGN_SIZE.get(),
                right: &[],
            };
            self.renderer.draw_bar(hal.display_mut(), &bar);
            return;
        }
        // Another pane waits for the user.
        let waiting = self.tree.next_waiting(Some(pane.id()));
        let key = waiting.map_or_else(Default::default, |pane| {
            self.pane_chip(pane.server_id(), pane.block_id())
        });
        let waiting = (waiting.map(|pane| Logo::of_pane(pane.agent())), key.as_str(), Tone::Warn);
        let bar = Bar {
            chip: &own_chip,
            chip_tone: Tone::Session,
            text: self.toast.as_ref().map_or(&pane.title, |toast| &toast.0),
            right: &[battery, wifi, caps_lock, input, waiting, (None, &loading, Tone::Dim)],
        };
        self.renderer.draw_bar(hal.display_mut(), &bar);
    }
}
