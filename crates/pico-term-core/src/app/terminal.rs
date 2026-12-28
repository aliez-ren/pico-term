//! The open pane: its keys, its output, and its screen.

use crate::config::ServerId;
use crate::fixed::{LINE, Line, Short, cut};
use crate::ime::{DictSource, ImeAction, InputMethod};
use crate::key::Key;
use crate::open_pane::Older;
use crate::scrollback::Scroll;
use crate::tree::PaneEntry;
use crate::ui::{Bar, Battery, Logo, Tone};
use crate::{backend, text, words};

use super::{AppMode, DataPoll, PicoTermApp, PlatformHal, notice_text};

/// Longest pause between two frames of the live screen (usually as long as drawing took).
pub(super) const LIVE_DRAW_PAUSE_MAX_US: u64 = 100_000;

/// How long to wait for the end of a frame ([`Terminal::is_mid_frame`]) without any output, in case
/// the program does not get there.
pub(super) const FRAME_SILENCE_US: u64 = 1_000_000;

/// And how long with output. To change what is no longer on the screen, some programs, such as pi,
/// print all of a long conversation again in one frame.
pub(super) const FRAME_MAX_US: u64 = 10_000_000;

/// The most output to take at a time.
const MAX_CHUNK: usize = 2048;

/// What was typed since the last request, which has room for some keys.
type Input = heapless::String<{ 4 * LINE }>;

impl<D: DictSource> PicoTermApp<D> {
    pub(super) async fn step_terminal<H: PlatformHal>(&mut self, hal: &mut H) {
        let AppMode::Terminal(open) = &self.mode else {
            return;
        };
        let pane = open.pane().clone();
        if self.terminal_keys(hal, &pane).await
            && self.terminal_output(hal, &pane).await
            // What changed is drawn after standby.
            && !self.standby
        {
            self.draw_open_pane(hal, &pane).await;
        }
    }

    /// Takes the keys that were pressed. Returns whether the pane is still open, and was not opened
    /// again.
    async fn terminal_keys<H: PlatformHal>(&mut self, hal: &mut H, pane: &PaneEntry) -> bool {
        let has_foreign_size =
            matches!(&self.mode, AppMode::Terminal(open) if open.has_foreign_size());
        let mut typed = Input::new();
        while let Some(key) = hal.poll_key().await {
            self.last_key_us = hal.now_us();
            if matches!(key, Key::F(_) | Key::PageUp)
                && !self.send_typed(hal, pane, &mut typed).await
            {
                return false;
            }
            match key {
                Key::F(key @ (1 | 2)) => {
                    self.shows_agents = key == 2;
                    self.leave_pane(hal, pane.clone(), None).await;
                    return false;
                }
                Key::F(key @ (3 | 4)) => {
                    self.open_beside(hal, pane, key == 4).await;
                    return false;
                }
                Key::F(5) => {
                    self.open_next(hal).await;
                    return false;
                }
                Key::F(key @ 6..=10) => {
                    self.open_hotkey(hal, key).await;
                    return false;
                }
                // Programs get it with Alt, as all of them.
                Key::F(_) => continue,
                _ if self.history_key(key) => continue,
                _ => {}
            }

            // The program does not get the key, as nobody can tell from this screen what it would do.
            if has_foreign_size && typed.is_empty() && !self.ime.is_composing() {
                self.take_size(hal, pane.clone()).await;
                return false;
            }

            if key == Key::PageUp
                && !self.ime.is_composing()
                && let AppMode::Terminal(open) = &mut self.mode
            {
                // On an error, stay on the live screen. If the server is gone, its data stream says so.
                if open.open_history(hal).await != Ok(false) {
                    self.need_full_redraw = true;
                    continue;
                }
            }
            if let Some(text) = self.text_of_key(hal, key) {
                if typed.capacity() - typed.len() < text.len()
                    && !self.send_typed(hal, pane, &mut typed).await
                {
                    return false;
                }
                let is_added = typed.push_str(&text).is_ok();
                debug_assert!(is_added);
            }
        }
        let was_composed = has_foreign_size && !typed.is_empty();
        if !self.send_typed(hal, pane, &mut typed).await {
            return false;
        }
        if was_composed {
            self.take_size(hal, pane.clone()).await;
        }
        !was_composed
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
                let mut app_cursor = false;
                if let AppMode::Terminal(open) = &self.mode
                    && let Some(term) = open.term()
                {
                    app_cursor = term.app_cursor_keys();
                    if let Key::Char(ch) = key {
                        let cols = self.renderer.font().cols();
                        self.prediction.type_char(term, cols, ch, hal.now_us());
                    } else {
                        self.prediction.reset();
                    }
                }
                key.to_vt_string(app_cursor).map(cut)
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
                self.save_words(hal);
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
        let mut bell_rang = false;
        let mut lost = open.is_outdated();
        let max_chunks = if open.is_loading() { 64 } else { 32 };
        let mut chunk = [0; MAX_CHUNK];
        for chunk_idx in 0..max_chunks {
            let bytes = match hal.poll_data_chunk(chunk_idx == 0, &mut chunk).await {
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
                    if news.frame_ended {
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
        if starts_again && self.restart(hal).await.is_err() {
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
                self.draw_opening_bar(hal, pane);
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
        // Output waits while a frame is drawn, so after each one leave as much time to it: otherwise
        // a burst of output is drawn a few KiB at a time.
        let mut redrew = false;
        let draw_start = hal.now_us();
        if let Some((term, is_mid_frame)) = open.live() {
            let full = self.need_full_redraw;
            self.frame_since_us = is_mid_frame.then(|| self.frame_since_us.unwrap_or(draw_start));
            let waits = self.frame_since_us.is_some_and(|since| {
                draw_start < (since + FRAME_MAX_US).min(self.last_output_us + FRAME_SILENCE_US)
            });
            if full
                || (!waits
                    && draw_start >= self.next_live_draw_us
                    && (term.take_changed() | self.prediction.take_changed()))
            {
                let (renderer, prediction) = (&mut self.renderer, &self.prediction);
                let rows = hal
                    .draw(move |display| renderer.draw_terminal(display, term, prediction, full))
                    .await
                    .map_err(|e| text::cannot_show(&words!("{e:?}")))?;
                redrew = full || rows > 0;
            }
        }
        if redrew || self.ime_bar_dirty {
            self.draw_term_bar(hal, pane);
            self.ime_bar_dirty = false;
        }
        if redrew {
            self.need_full_redraw = false;
            let now = hal.now_us();
            self.next_live_draw_us = now + (now - draw_start).min(LIVE_DRAW_PAUSE_MAX_US);
        }
        Ok(())
    }

    /// Sends what was typed, and leaves the pane and returns false if that fails. All of it is one
    /// request, and the next one waits for the answer: Rex does not keep the order of several.
    async fn send_typed<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        pane: &PaneEntry,
        typed: &mut Input,
    ) -> bool {
        if typed.is_empty() {
            return true;
        }
        if !self.need_full_redraw
            && self.prediction.take_changed()
            && let AppMode::Terminal(open) = &mut self.mode
            && let Some((term, _)) = open.live()
        {
            let (renderer, prediction) = (&mut self.renderer, &self.prediction);
            // The next frame tells if this fails.
            let _ = hal
                .draw(move |display| renderer.draw_terminal(display, term, prediction, false))
                .await;
        }
        if backend::write_input(hal, pane, &core::mem::take(typed)).await.is_err() {
            self.leave_pane(hal, pane.clone(), Some(text::LOST_CONNECTION.get())).await;
            return false;
        }
        if let AppMode::Terminal(open) = &mut self.mode {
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

    pub(super) fn draw_opening_bar<H: PlatformHal>(&mut self, hal: &mut H, pane: &PaneEntry) {
        let chip = self.pane_chip(pane.server_id, &pane.block_id);
        let text = text::opening(&pane.title);
        let bar = Bar { chip: &chip, chip_tone: Tone::Session, text: &text, right: &[] };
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
                self.draw_opening_bar(hal, pane);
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
