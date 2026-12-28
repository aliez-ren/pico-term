//! The list of panes and that of agents.

use alloc::borrow::Cow;
use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::agents::{AgentList, pane_tone};
use crate::config::ServerKind;
use crate::events::RexNotification;
use crate::ime::{DictSource, ImeAction};
use crate::key::Key;
use crate::pages::{HelpPage, SettingsPage, WifiPage, server_look};
use crate::tree::{New, PaneEntry, PickerRow, PickerRowKind, ServerConnState, TreePickerState};
use crate::ui::{Battery, Hint, Logo, Row, Tone, View, view_rows};
use crate::{backend, text};

use super::pages::Page;
use super::{AppMode, PicoTermApp, PlatformHal, notice_text};

/// The list is read again only when no key was pressed for this long, as that takes a while, and
/// not more often than that.
const REFRESH_IDLE_US: u64 = 400_000;

/// What to close if this is confirmed.
pub(super) enum Closing {
    Pane(PaneEntry),
    Session { server_id: String, session_id: String, label: String },
}

/// What the list of panes shows.
pub(super) struct Picker<'a> {
    tree: &'a TreePickerState,
    /// Shown instead of the tree, if any.
    agents: Option<&'a AgentList>,
    /// Servers whose sessions were read.
    known: &'a [String],
    notice: Option<&'a RexNotification>,
    closing: Option<&'a Closing>,
    toast: Option<&'a (String, Tone, u64)>,
}

impl<'a> Picker<'a> {
    pub(super) fn row(&self, row: &'a PickerRow) -> Row<'a> {
        let mut out = Row::new(row.label.as_str()).detail(row.detail.as_str());
        out.tree = (row.depth > 0).then_some((row.ancestor_cont.as_slice(), row.is_last));
        out.goes_on =
            (row.kind == PickerRowKind::Session).then_some(row.has_children && !row.collapsed);
        if let Some(tab) = &row.tab {
            out.goes_on = Some(tab.goes_on);
            out.note = tab.label.as_str().into();
        }
        match &row.kind {
            PickerRowKind::Server { state, .. } => {
                let (_, tone) = server_look(state);
                out.logo = Some(Logo::Server(ServerKind::of_server_id(&row.server_id), tone));
                let is_connected = *state == ServerConnState::Connected;
                let is_known = self.known.contains(&row.server_id);
                let badge =
                    if is_connected && !is_known { text::LOADING.get() } else { &row.badge };
                out.tone(Tone::Group).badge(badge, if is_connected { Tone::Dim } else { tone })
            }
            PickerRowKind::Session => out.tone(Tone::Group).badge(row.badge.as_str(), Tone::Dim),
            PickerRowKind::Pane(pane) => {
                out.logo = Some(Logo::of_pane(pane.agent));
                out.tone(pane_tone(pane)).badge(row.badge.as_str(), Tone::Good)
            }
            PickerRowKind::AddServer => out.icon('＋', Tone::Good).tone(Tone::Good),
            PickerRowKind::Block(_) => out.tone(Tone::Dim).badge(row.badge.as_str(), Tone::Dim),
        }
    }

    pub(super) fn hints(&self) -> Vec<Hint<'static>> {
        const MORE: [Hint<'_>; 3] = [("/", text::FIND), ("S", text::SETTINGS), ("?", text::HELP)];
        if self.closing.is_some() {
            return alloc::vec![("↲", text::CLOSE_IT), ("Esc", text::KEEP)];
        }
        if let Some(agents) = self.agents {
            let mut hints = Vec::with_capacity(4);
            if agents.selected(&self.tree.ordered_panes).is_some() {
                hints.extend([("↲", text::OPEN), ("X", text::CLOSE)]);
            }
            hints.extend([("S", text::SETTINGS), ("?", text::HELP)]);
            return hints;
        }
        if self.tree.filter.is_some() {
            return alloc::vec![("↲", text::OPEN), ("↑↓", text::MOVE), ("Esc", text::SHOW_ALL)];
        }
        let Some(row) = self.tree.selected_row() else {
            return MORE.to_vec();
        };
        let is_session = |id: &String| {
            row.kind == PickerRowKind::Session && backend::is_session(&row.server_id, id)
        };
        let can_close = matches!(row.kind, PickerRowKind::Pane(_))
            || row.session_id.as_ref().is_some_and(is_session);
        let enter = match &row.kind {
            PickerRowKind::Pane(_) => Some(text::OPEN),
            // The server connects to its machines by itself.
            PickerRowKind::Server {
                state: ServerConnState::Disconnected | ServerConnState::Error(_),
                config_idx: Some(_),
            } => Some(text::CONNECT),
            PickerRowKind::Server { state: ServerConnState::NewKey(_), config_idx: Some(_) } => {
                Some(text::CHECK_KEY)
            }
            _ if row.has_children => Some(if row.collapsed { text::UNFOLD } else { text::FOLD }),
            PickerRowKind::AddServer => Some(text::NEW_SERVER),
            _ => None,
        };
        let mut hints = Vec::with_capacity(6);
        hints.extend(enter.map(|does| ("↲", does)));
        if row.kind != PickerRowKind::AddServer {
            hints.extend(self.tree.new_here().map(|new| ("N", new.label())));
        }
        hints.extend(can_close.then_some(("X", text::CLOSE)));
        hints.extend(MORE);
        hints
    }

    pub(super) fn info(&self) -> (Cow<'a, str>, Tone) {
        if let Some(closing) = self.closing {
            let text = match closing {
                Closing::Pane(pane) => text::ask_close_pane(&pane.title),
                Closing::Session { label, .. } => text::ask_close_session(label),
            };
            return (Cow::Owned(text), Tone::Warn);
        }
        if let Some(query) = self.tree.filter.as_ref().filter(|_| self.agents.is_none()) {
            return (Cow::Owned(text::find(query)), Tone::Text);
        }
        if let Some((text, tone, _)) = self.toast {
            return (Cow::Borrowed(text), *tone);
        }
        if let Some(PickerRowKind::Server { state: ServerConnState::Error(error), .. }) =
            self.tree.selected_row().filter(|_| self.agents.is_none()).map(|row| &row.kind)
        {
            return (Cow::Borrowed(error), Tone::Warn);
        }
        if let Some(notice) = self.notice {
            let text = notice_text(self.tree, notice);
            return (Cow::Owned(format!("F5  {text}")), Tone::Warn);
        }
        (Cow::Borrowed(""), Tone::Dim)
    }

    pub(super) fn view(
        &self,
        status: String,
        battery: Option<Battery>,
        hints: &'a [Hint<'a>],
    ) -> View<'a> {
        let tree = self.tree;
        let (title, (rows, selected)) = if let Some(agents) = self.agents {
            (text::AGENTS.into(), agents.rows(tree))
        } else if tree.rows.is_empty() {
            let nothing = Row::new(text::NO_PANE_FOUND).tone(Tone::Dim);
            (text::PANES.into(), (alloc::vec![nothing], None))
        } else {
            let rows = tree.rows.iter().map(|row| self.row(row)).collect();
            (text::PANES.into(), (rows, Some(tree.selected)))
        };
        let (info, info_tone) = self.info();
        View {
            title,
            status: Cow::Owned(status),
            status_tone: Tone::Dim,
            battery,
            rows,
            selected,
            info,
            info_tone,
            hints,
        }
    }
}

impl<D: DictSource> PicoTermApp<D> {
    pub(super) async fn step_picker<H: PlatformHal>(&mut self, hal: &mut H) {
        while let Some(key) = hal.poll_key().await {
            self.last_key_us = hal.now_us();
            self.resume = None;
            // On the heap, as the memory for these is only needed now and then.
            Box::pin(self.picker_key(hal, key)).await;
            if !matches!(self.mode, AppMode::Picker) {
                return;
            }
        }
        for server_id in hal.poll_control_events().await {
            self.mark_stale(&server_id);
        }
        self.need_full_redraw |= self.sync_servers(hal);
        if let Some(server_id) = self.new_key.take()
            && self.ask_about_key(&server_id)
        {
            return;
        }
        let bar_dirty = core::mem::take(&mut self.ime_bar_dirty);
        if self.need_full_redraw && !self.standby {
            self.draw_list(hal);
        } else if bar_dirty && !self.standby {
            self.draw_find_bar(hal);
        }
        if hal.now_us() >= self.next_refresh_us.max(self.last_key_us + REFRESH_IDLE_US) {
            Box::pin(self.refresh_one_server(hal)).await;
        }
        if let Some(pane) = self.resume.as_ref().and_then(|id| self.pane_by_id(id)) {
            Box::pin(self.enter_pane(hal, pane)).await;
        }
    }

    async fn picker_key<H: PlatformHal>(&mut self, hal: &mut H, key: Key) {
        self.need_full_redraw |= self.toast.take().is_some();
        if let Some(closing) = self.closing.take() {
            self.need_full_redraw = true;
            if matches!(key, Key::Enter | Key::Char('y' | 'Y')) {
                self.close(hal, &closing).await;
            }
            return;
        }
        if self.shows_agents {
            self.agents_key(hal, key).await;
            return;
        }
        if self.is_finding() && !matches!(key, Key::F(_)) {
            match self.ime.handle_key(key) {
                ImeAction::PassThrough => {}
                ImeAction::Consumed => {
                    self.ime_bar_dirty = true;
                    // The last line is as before, but for the input method.
                    self.need_full_redraw |= !self.ime.is_composing();
                    return;
                }
                ImeAction::Commit(text) => {
                    self.save_words(hal);
                    self.find_more(&text);
                    self.need_full_redraw = true;
                    return;
                }
            }
        }
        let page = view_rows(self.renderer.font()).cast_signed() - 1;
        let moved = match key {
            Key::Up => self.tree.move_around(false),
            Key::Down | Key::Tab => self.tree.move_around(true),
            Key::PageUp => self.tree.move_by(-page),
            Key::PageDown => self.tree.move_by(page),
            Key::Home => self.tree.move_by(isize::MIN),
            Key::End => self.tree.move_by(isize::MAX),
            Key::Left => self.tree.handle_left(),
            Key::Right => self.tree.handle_right(),
            Key::Enter => {
                self.open_selected(hal).await;
                false
            }
            Key::F(1) => {
                self.open_last(hal).await;
                false
            }
            Key::F(2) => {
                self.ime.clear();
                self.shows_agents = true;
                true
            }
            Key::F(key @ 6..=10) => {
                self.tag_selected(hal, key);
                false
            }
            Key::F(5) => {
                self.open_next(hal).await;
                false
            }
            _ if self.tree.filter.is_some() => self.filter_key(key),
            Key::Char(c) => {
                self.picker_command(hal, c.to_ascii_lowercase()).await;
                false
            }
            _ => false,
        };
        self.need_full_redraw |= moved;
    }

    async fn agents_key<H: PlatformHal>(&mut self, hal: &mut H, key: Key) {
        let visible = view_rows(self.renderer.font());
        match key {
            Key::Enter => {
                if let Some(pane) = self.agents.selected(&self.tree.ordered_panes).cloned() {
                    self.enter_pane(hal, pane).await;
                }
            }
            Key::F(1) | Key::Esc => {
                self.shows_agents = false;
                self.need_full_redraw = true;
            }
            Key::F(2) => self.open_last(hal).await,
            Key::F(key @ 6..=10) => self.tag_selected(hal, key),
            Key::F(5) => self.open_next(hal).await,
            // These are about the tree.
            Key::Char('/' | 'n' | 'N') => {}
            Key::Char(c) => self.picker_command(hal, c.to_ascii_lowercase()).await,
            _ => {
                let moved = self.agents.handle_key(key, &self.tree.ordered_panes, visible);
                self.need_full_redraw |= moved;
            }
        }
    }

    async fn picker_command<H: PlatformHal>(&mut self, hal: &mut H, command: char) {
        match command {
            '/' => {
                self.tree.set_filter(Some(String::new()));
                self.need_full_redraw = true;
            }
            'n' => match self.tree.new_here() {
                Some(new) => self.make(hal, new).await,
                None => self.say(hal, text::NOT_CONNECTED, Tone::Dim),
            },
            'x' => self.ask_to_close(hal),
            'r' => {
                self.read_all_again();
                self.say(hal, text::READING_AGAIN, Tone::Dim);
            }
            's' => {
                let page = SettingsPage::new(hal.load_config(), hal.about());
                self.open_page(Page::Settings(page));
            }
            'w' => self.open_page(Page::Wifi(WifiPage::new(hal.load_config(), "", false))),
            '?' | 'h' => self.open_page(Page::Help(HelpPage { top: 0 })),
            't' => self.toggle_theme_and_sync(hal).await,
            'f' => self.toggle_font(hal),
            _ => {}
        }
    }

    /// Changes what to find. Returns whether the key did.
    fn filter_key(&mut self, key: Key) -> bool {
        let mut query = self.tree.filter.clone().unwrap_or_default();
        let next = match key {
            Key::Esc => None,
            Key::Backspace if query.is_empty() => None,
            Key::Backspace => {
                query.pop();
                Some(query)
            }
            Key::Ctrl('u' | 'U') => Some(String::new()),
            Key::Char(c) => return self.find_more(c.encode_utf8(&mut [0; 4])),
            _ => return false,
        };
        self.tree.set_filter(next);
        true
    }

    /// Adds to what to find, if there is room for it. Returns whether there was.
    fn find_more(&mut self, text: &str) -> bool {
        const MAX_CELLS: usize = 32;
        let query = self.tree.filter.as_deref().unwrap_or_default();
        let query = [query, text].concat();
        let fits = self.renderer.font().text_cells(&query) <= MAX_CELLS;
        if fits {
            self.tree.set_filter(Some(query));
        }
        fits
    }

    /// Saves which words were chosen, as they come first the next time.
    pub(super) fn save_words<H: PlatformHal>(&mut self, hal: &mut H) {
        if self.ime.userdb().is_dirty() && hal.save_userdb(&self.ime.userdb().to_bytes()) {
            self.ime.userdb_mut().clear_dirty();
        }
    }

    async fn open_selected<H: PlatformHal>(&mut self, hal: &mut H) {
        let Some(row) = self.tree.selected_row() else {
            return;
        };
        match &row.kind {
            PickerRowKind::Pane(pane) => {
                let pane = pane.clone();
                self.enter_pane(hal, pane).await;
            }
            PickerRowKind::Server { state: ServerConnState::Connecting, .. } => {
                self.say(hal, text::STILL_CONNECTING, Tone::Dim);
            }
            PickerRowKind::Server {
                state: ServerConnState::Disconnected | ServerConnState::Error(_),
                config_idx: Some(idx),
            } => {
                let idx = *idx;
                self.connect(hal, idx).await;
            }
            PickerRowKind::Server { state: ServerConnState::NewKey(_), .. } => {
                let server_id = row.server_id.clone();
                self.ask_about_key(&server_id);
            }
            PickerRowKind::AddServer => self.make(hal, New::Server).await,
            _ => self.need_full_redraw |= self.tree.toggle_selected_fold(),
        }
    }

    /// Asks whether to close the selected pane or session.
    fn ask_to_close<H: PlatformHal>(&mut self, hal: &mut H) {
        let row = self.tree.selected_row();
        let agent = self.agents.selected(&self.tree.ordered_panes).filter(|_| self.shows_agents);
        let closing = match row.map(|row| (row, &row.kind, &row.session_id)) {
            _ if let Some(pane) = agent => Closing::Pane(pane.clone()),
            _ if self.shows_agents => return,
            Some((_, PickerRowKind::Pane(pane), _)) => Closing::Pane(pane.clone()),
            Some((row, PickerRowKind::Session, Some(session_id))) => {
                if !backend::is_session(&row.server_id, session_id) {
                    self.say(hal, text::CLOSE_ONE_BY_ONE, Tone::Dim);
                    return;
                }
                Closing::Session {
                    server_id: row.server_id.clone(),
                    session_id: session_id.clone(),
                    label: row.label.clone(),
                }
            }
            _ => {
                self.say(hal, text::SELECT_TO_CLOSE, Tone::Dim);
                return;
            }
        };
        self.closing = Some(Box::new(closing));
        self.need_full_redraw = true;
    }

    /// Gives the selected pane the key `F6` to `F10`, or takes it away if the pane has it.
    fn tag_selected<H: PlatformHal>(&mut self, hal: &mut H, key: u8) {
        let pane = match self.tree.selected_row().map(|row| &row.kind) {
            _ if self.shows_agents => self.agents.selected(&self.tree.ordered_panes),
            Some(PickerRowKind::Pane(pane)) => Some(pane),
            _ => None,
        };
        let Some(pane) = pane else {
            self.say(hal, text::SELECT_TO_TAG, Tone::Dim);
            return;
        };
        let mut cfg = hal.load_config();
        let is_tagged = cfg.toggle_tag(key, &pane.server_id, &pane.block_id);
        let text = if is_tagged { text::tagged(key, &pane.title) } else { text::untagged(key) };
        let _ = hal.save_config(&cfg);
        self.tree.set_tags(cfg.tags);
        self.say(hal, text, Tone::Dim);
    }

    pub(super) fn draw_picker<H: PlatformHal>(&mut self, hal: &mut H, joined: Option<String>) {
        let mut status = match (joined, self.wifi_icon) {
            (Some(joined), Some(icon)) => format!("{icon}  {joined}"),
            (joined, _) => joined.unwrap_or_default(),
        };
        if let Some(method) = self.ime.method().filter(|_| self.is_finding()) {
            status = format!("{}  {status}", method.mark());
        }
        self.agents.settle(&self.tree.ordered_panes);
        let picker = Picker {
            tree: &self.tree,
            agents: self.shows_agents.then_some(&self.agents),
            known: &self.bootstrapped_servers,
            notice: self.notice.as_ref().map(|(notice, _)| notice),
            closing: self.closing.as_deref(),
            toast: self.toast.as_ref(),
        };
        let hints = picker.hints();
        let view = picker.view(status, self.last_battery, &hints);
        let mut top = if self.shows_agents { self.agents.top } else { self.tree.top };
        self.renderer.draw_view(hal.display_mut(), &view, &mut top);
        drop(view);
        *(if self.shows_agents { &mut self.agents.top } else { &mut self.tree.top }) = top;
        self.draw_find_bar(hal);
    }

    /// Whether what is typed says which pane to find.
    fn is_finding(&self) -> bool {
        matches!(self.mode, AppMode::Picker) && self.tree.filter.is_some() && !self.shows_agents
    }

    /// Draws what is being written with an input method, if anything, over the last line.
    fn draw_find_bar<H: PlatformHal>(&mut self, hal: &mut H) {
        if self.is_finding()
            && let Some(view) = self.ime.bar_view()
        {
            self.renderer.draw_ime_status_bar(hal.display_mut(), &view);
        }
    }
}
