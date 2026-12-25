//! Unified `#![no_std]` PicoCalc Rex application state machine (`PicoRexApp`).
//!
//! Both the RP2350 hardware firmware (`firmware/`) and the macOS PicoCalc simulator
//! (`crates/pico-rex-sim/`) are thin HAL adapters implementing [`PlatformHal`] over
//! this single application core — guaranteeing 1:1 identical features, keybindings,
//! tree picker, Chinese IME, status bar, and terminal lifecycle on both targets.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use pico_rex_vt::{DirtyState, RenderState, Terminal, memory_stats};
use serde_json::Value;

use crate::ime::{DictSource, ImeAction, PinyinIme};
use crate::key::Key;
use crate::protocol::{
    BootstrapPayload, DATA_SUBPROTOCOL, DataConnectPayload, DataConnectResponse, EmptyPayload,
    PaneEntry, PickerRowKind, SessionAttachPayload, SessionDisownBlockPayload, SessionNode,
    SessionOwnBlockPayload, TERMINAL_DATA_REF, TerminalResizeArgs, TerminalResizePayload,
    TerminalWriteArgs, TerminalWritePayload, TreePickerState, extract_panes_from_view,
    parse_session_list, parse_session_view, session_create_shell_payload,
};
use crate::psram::{PsramSnapshotCache, PsramStore};
use crate::renderer::{CELL_H, CELL_W, DisplaySink, StripRenderer, TERM_COLS, TERM_ROWS};
use crate::snapshot_stream::SnapshotAssembler;

/// Result of a non-blocking (or short-timeout) poll on `/api/data`.
pub enum DataPoll {
    None,
    Chunk(Vec<u8>),
    Closed,
}

/// Platform Hardware Abstraction Layer (implemented by RP2350 Embassy HAL and macOS simulator HAL).
#[allow(async_fn_in_trait)]
pub trait PlatformHal {
    type Display: DisplaySink;
    type Psram: PsramStore;

    fn display_mut(&mut self) -> &mut Self::Display;
    fn psram_mut(&mut self) -> &mut Self::Psram;

    /// Label shown in the picker header (e.g. `"SSH user@host"` or `"local (dial-stdio)"`).
    fn header_label(&self) -> &str;

    /// Polls the next keyboard input event (non-blocking).
    async fn poll_key(&mut self) -> Option<Key>;

    /// Optional hardware battery percentage (RP2350 I2C returns `Some(pct)`).
    async fn battery_pct(&mut self) -> Option<u8> {
        None
    }

    /// Calls a `rex.control.v1` JSON RPC method and awaits its response payload.
    async fn control_rpc_raw(&mut self, method: &str, payload: &Value) -> Result<Value, ()>;

    /// Polls for any incoming `rex.control.v1` server event (e.g. pane exited / layout changed).
    async fn poll_control_event(&mut self) -> Result<bool, ()>;

    /// Opens the `/api/data` binary stream using a single-use ticket and completes HELLO/WELCOME.
    async fn open_data_stream(&mut self, ticket: &str) -> Result<(), ()>;

    /// Immediately closes the active `/api/data` stream (WS Close + socket/channel teardown).
    async fn close_data_stream(&mut self);

    /// Polls the next binary chunk (or close notification) from `/api/data`.
    async fn poll_data_chunk(&mut self) -> Result<DataPoll, ()>;

    /// Persists updated `UserDb` binary bytes to TF card / host storage.
    fn save_userdb(&mut self, bytes: &[u8]) -> bool;
}

/// Platform memory limits for `PicoRexApp` (defaults match PicoCalc hardware constraints).
#[derive(Debug, Clone, Copy)]
pub struct AppConfig {
    /// Maximum snapshot buffer size accepted by `SnapshotAssembler`.
    pub max_snapshot_bytes: usize,
    /// Number of scrollback history pages decoded by `libghostty-vt` (`Some(0)` = viewport only).
    pub max_history_pages: Option<usize>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            max_snapshot_bytes: 4 * 1024 * 1024,
            max_history_pages: Some(0),
        }
    }
}

impl AppConfig {
    pub const fn rp2350() -> Self {
        Self {
            max_snapshot_bytes: 96 * 1024,
            max_history_pages: Some(0),
        }
    }
}

enum AppMode {
    Picker {
        status: String,
    },
    Terminal {
        pane: PaneEntry,
        assembler: Option<SnapshotAssembler>,
        term: Option<Terminal>,
    },
}

/// Single shared `#![no_std]` application core for PicoCalc `pico-rex`.
pub struct PicoRexApp<D: DictSource> {
    renderer: StripRenderer,
    rs: RenderState,
    snap_cache: PsramSnapshotCache,
    ime: PinyinIme<D>,
    tree: TreePickerState,
    mode: AppMode,
    cfg: AppConfig,
    need_full_redraw: bool,
    ime_bar_dirty: bool,
    last_battery: Option<u8>,
}

impl<D: DictSource> PicoRexApp<D> {
    pub fn new(ime: PinyinIme<D>, cfg: AppConfig) -> Result<Self, ()> {
        let rs = RenderState::new().map_err(|_| ())?;
        Ok(Self {
            renderer: StripRenderer::new(),
            rs,
            // Lower 4 MiB of 8 MiB PSRAM (`0..4 MiB`) reserved for terminal snapshots/scrollback;
            // upper 4 MiB (`4 MiB..8 MiB`) is reserved for TF-card Rime dictionary cache.
            snap_cache: PsramSnapshotCache::new(0, 256 * 1024, 16),
            ime,
            tree: TreePickerState::new(),
            mode: AppMode::Picker {
                status: String::from("Press Enter to create shell"),
            },
            cfg,
            need_full_redraw: true,
            ime_bar_dirty: false,
            last_battery: None,
        })
    }

    pub fn into_ime(self) -> PinyinIme<D> {
        self.ime
    }

    pub fn ime(&self) -> &PinyinIme<D> {
        &self.ime
    }

    pub fn is_ime_enabled(&self) -> bool {
        self.ime.is_enabled()
    }

    async fn rpc<H: PlatformHal, P: serde::Serialize>(
        hal: &mut H,
        method: &str,
        payload: &P,
    ) -> Result<Value, ()> {
        let val = serde_json::to_value(payload).map_err(|_| ())?;
        hal.control_rpc_raw(method, &val).await
    }

    async fn fetch_sessions<H: PlatformHal>(hal: &mut H) -> Result<Vec<SessionNode>, ()> {
        let resp = Self::rpc(hal, "session.list", &EmptyPayload {}).await?;
        let summaries = parse_session_list(&resp);
        let mut nodes = Vec::new();
        for s in summaries {
            if let Ok(view) = Self::rpc(
                hal,
                "session.attach",
                &SessionAttachPayload {
                    session_id: &s.session_id,
                },
            )
            .await
            {
                if let Some(node) = parse_session_view(&view) {
                    nodes.push(node);
                }
            }
        }
        Ok(nodes)
    }

    async fn create_shell_pane<H: PlatformHal>(hal: &mut H) -> Result<PaneEntry, ()> {
        let created = Self::rpc(hal, "session.create", &session_create_shell_payload()).await?;
        let session_id = created
            .get("session_id")
            .and_then(|v| v.as_str())
            .ok_or(())?;
        let view = Self::rpc(
            hal,
            "session.attach",
            &SessionAttachPayload { session_id },
        )
        .await?;
        let mut new_panes = Vec::new();
        extract_panes_from_view(&view, &mut new_panes);
        new_panes.into_iter().next().ok_or(())
    }

    /// Runs `session.bootstrap` once per control connection and loads the initial session tree.
    pub async fn init<H: PlatformHal>(&mut self, hal: &mut H) -> Result<(), ()> {
        self.ime.clear();
        self.ime_bar_dirty = false;
        self.mode = AppMode::Picker {
            status: String::from("Press Enter to create shell"),
        };
        let _ = Self::rpc(
            hal,
            "session.bootstrap",
            &BootstrapPayload {
                event_scope: "session",
                attach_session_ids: None,
            },
        )
        .await?;
        let sessions = Self::fetch_sessions(hal).await?;
        self.tree.set_sessions(sessions, None);
        self.last_battery = hal.battery_pct().await;
        self.need_full_redraw = true;
        Ok(())
    }

    /// Cleanly closes any open data stream and returns block ownership to Rex before exit.
    pub async fn shutdown<H: PlatformHal>(&mut self, hal: &mut H) {
        if let AppMode::Terminal { pane, .. } = &self.mode {
            let leaving = pane.clone();
            hal.close_data_stream().await;
            let _ = Self::rpc(
                hal,
                "session.disown_block",
                &SessionDisownBlockPayload {
                    session_id: &leaving.session_id,
                    block_ids: [&leaving.block_id],
                },
            )
            .await;
        }
    }

    async fn open_pane<H: PlatformHal>(&mut self, hal: &mut H, pane: PaneEntry) -> Result<(), ()> {
        // 1. Claim ownership first so Rex applies our 80x39 resize immediately on the PTY.
        let _ = Self::rpc(
            hal,
            "session.own_block",
            &SessionOwnBlockPayload {
                session_id: &pane.session_id,
                block_ids: [&pane.block_id],
                mode: "take",
            },
        )
        .await;

        let _ = Self::rpc(
            hal,
            "com.superlogical.terminal.resize",
            &TerminalResizePayload {
                session_id: &pane.session_id,
                block_id: &pane.block_id,
                args: TerminalResizeArgs {
                    columns: TERM_COLS,
                    rows: TERM_ROWS,
                    cell_width_px: CELL_W as u16,
                    cell_height_px: CELL_H as u16,
                },
            },
        )
        .await;

        // 2. Request a one-time `/api/data` ticket and open the binary stream.
        let ticket_resp = Self::rpc(
            hal,
            "data.connect",
            &DataConnectPayload {
                session_id: &pane.session_id,
                block_id: &pane.block_id,
                data_ref_id: TERMINAL_DATA_REF,
                subprotocol: DATA_SUBPROTOCOL,
            },
        )
        .await?;
        let parsed: DataConnectResponse = serde_json::from_value(ticket_resp).map_err(|_| ())?;
        hal.open_data_stream(&parsed.ticket).await?;

        self.ime.clear();
        self.ime_bar_dirty = false;
        self.mode = AppMode::Terminal {
            pane,
            assembler: Some(SnapshotAssembler::new(
                self.cfg.max_snapshot_bytes,
                self.cfg.max_history_pages,
            )),
            term: None,
        };
        self.need_full_redraw = true;
        Ok(())
    }

    async fn leave_pane<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        leaving_pane: PaneEntry,
        status: &str,
        restore_selection: bool,
    ) -> bool {
        self.ime.clear();
        self.ime_bar_dirty = false;
        hal.close_data_stream().await;
        let _ = Self::rpc(
            hal,
            "session.disown_block",
            &SessionDisownBlockPayload {
                session_id: &leaving_pane.session_id,
                block_ids: [&leaving_pane.block_id],
            },
        )
        .await;

        self.mode = AppMode::Picker {
            status: status.to_string(),
        };
        match Self::fetch_sessions(hal).await {
            Ok(sessions) => {
                let prefer = if restore_selection {
                    Some(leaving_pane.block_id.as_str())
                } else {
                    None
                };
                self.tree.set_sessions(sessions, prefer);
                self.last_battery = hal.battery_pct().await;
                self.need_full_redraw = true;
                true
            }
            Err(()) => false,
        }
    }

    fn draw_picker_screen<H: PlatformHal>(&mut self, hal: &mut H, status: &str) {
        let header = format!("PICO-REX  {}", hal.header_label());
        let right = match self.last_battery {
            Some(bat) => format!(
                "{}s {}p {}%",
                self.tree.sessions.len(),
                self.tree.total_panes(),
                bat
            ),
            None => format!("{}s {}p", self.tree.sessions.len(), self.tree.total_panes()),
        };
        self.renderer.draw_tree_picker(
            hal.display_mut(),
            &header,
            status,
            &self.tree.rows,
            self.tree.selected,
        );
        self.renderer.draw_status_bar(
            hal.display_mut(),
            "Ent:Open/Fold ←→:Tree N:New R:Ref",
            &right,
        );
    }

    fn draw_term_status_bar<H: PlatformHal>(&mut self, hal: &mut H, pane: &PaneEntry) {
        let (live, _) = memory_stats();
        if let Some(view) = self.ime.bar_view() {
            self.renderer.draw_ime_status_bar(hal.display_mut(), &view);
        } else if self.ime.is_enabled() {
            self.renderer.draw_status_bar(
                hal.display_mut(),
                &format!("F1:List | {}/{}", pane.session_label, pane.title),
                &format!("中[{}] {}K", self.ime.dict_tag(), live / 1024),
            );
        } else {
            self.renderer.draw_status_bar(
                hal.display_mut(),
                &format!("F1:List | {}/{}", pane.session_label, pane.title),
                &format!("VT {}KB", live / 1024),
            );
        }
    }

    /// Executes one frame/tick of the application loop.
    /// Returns `true` to continue running, or `false` if the control connection dropped.
    pub async fn step<H: PlatformHal>(&mut self, hal: &mut H) -> bool {
        match &self.mode {
            AppMode::Picker { .. } => self.step_picker(hal).await,
            AppMode::Terminal { .. } => self.step_terminal(hal).await,
        }
    }

    async fn step_picker<H: PlatformHal>(&mut self, hal: &mut H) -> bool {
        // 1. Drain all currently queued keys
        while let Some(key) = hal.poll_key().await {
            match key {
                Key::Up => {
                    if self.tree.move_up() {
                        self.need_full_redraw = true;
                    }
                }
                Key::Down => {
                    if self.tree.move_down() {
                        self.need_full_redraw = true;
                    }
                }
                Key::Left => {
                    if self.tree.handle_left() {
                        self.need_full_redraw = true;
                    }
                }
                Key::Right => {
                    if self.tree.handle_right() {
                        self.need_full_redraw = true;
                    }
                }
                Key::Char('r') | Key::Char('R') => match Self::fetch_sessions(hal).await {
                    Ok(sessions) => {
                        self.tree.set_sessions(sessions, None);
                        self.last_battery = hal.battery_pct().await;
                        self.need_full_redraw = true;
                    }
                    Err(()) => return false,
                },
                Key::Char('n') | Key::Char('N') => match Self::create_shell_pane(hal).await {
                    Ok(pane) => {
                        if let Ok(sessions) = Self::fetch_sessions(hal).await {
                            self.tree.set_sessions(sessions, Some(&pane.block_id));
                        }
                        if self.open_pane(hal, pane).await.is_ok() {
                            return true;
                        }
                        if let AppMode::Picker { status } = &mut self.mode {
                            *status = String::from("Open pane failed");
                        }
                        self.need_full_redraw = true;
                    }
                    Err(()) => return false,
                },
                Key::Enter => match self.tree.selected_row().map(|r| r.kind.clone()) {
                    Some(PickerRowKind::Pane(pane)) => {
                        if self.open_pane(hal, pane).await.is_ok() {
                            return true;
                        }
                        if let AppMode::Picker { status } = &mut self.mode {
                            *status = String::from("Open pane failed");
                        }
                        self.need_full_redraw = true;
                    }
                    Some(PickerRowKind::NewShell) => match Self::create_shell_pane(hal).await {
                        Ok(pane) => {
                            if let Ok(sessions) = Self::fetch_sessions(hal).await {
                                self.tree.set_sessions(sessions, Some(&pane.block_id));
                            }
                            if self.open_pane(hal, pane).await.is_ok() {
                                return true;
                            }
                            if let AppMode::Picker { status } = &mut self.mode {
                                *status = String::from("Open pane failed");
                            }
                            self.need_full_redraw = true;
                        }
                        Err(()) => return false,
                    },
                    Some(
                        PickerRowKind::Session { .. }
                        | PickerRowKind::Tab { .. }
                        | PickerRowKind::Layer { .. }
                        | PickerRowKind::Split { .. },
                    ) => {
                        if self.tree.toggle_selected_fold() {
                            self.need_full_redraw = true;
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }

        // 2. Poll live control events (so exited or newly split panes update automatically)
        match hal.poll_control_event().await {
            Ok(true) => match Self::fetch_sessions(hal).await {
                Ok(sessions) => {
                    self.tree.set_sessions(sessions, None);
                    self.last_battery = hal.battery_pct().await;
                    self.need_full_redraw = true;
                }
                Err(()) => return false,
            },
            Ok(false) => {}
            Err(()) => return false,
        }

        // 3. Render tree picker if dirty
        if self.need_full_redraw {
            let status = match &self.mode {
                AppMode::Picker { status } => status.clone(),
                _ => String::new(),
            };
            self.draw_picker_screen(hal, &status);
            self.need_full_redraw = false;
        }
        true
    }

    async fn step_terminal<H: PlatformHal>(&mut self, hal: &mut H) -> bool {
        let pane_clone = match &self.mode {
            AppMode::Terminal { pane, .. } => pane.clone(),
            _ => return true,
        };

        // 1. Drain keyboard events (F1 returns to picker; CapsLock toggles Chinese IME)
        while let Some(key) = hal.poll_key().await {
            if key == Key::F(1) {
                return self.leave_pane(hal, pane_clone, "Returned to picker", true).await;
            }
            let to_send: Option<String> = match self.ime.handle_key(key) {
                ImeAction::PassThrough => key.to_vt_string(),
                ImeAction::Consumed => {
                    self.ime_bar_dirty = true;
                    None
                }
                ImeAction::Commit(text) => {
                    self.ime_bar_dirty = true;
                    if self.ime.userdb().is_dirty() {
                        let bytes = self.ime.userdb().to_bytes();
                        if hal.save_userdb(&bytes) {
                            self.ime.userdb_mut().clear_dirty();
                        }
                    }
                    Some(text)
                }
            };
            if let Some(seq) = to_send {
                if Self::rpc(
                    hal,
                    "com.superlogical.terminal.write",
                    &TerminalWritePayload {
                        session_id: &pane_clone.session_id,
                        block_id: &pane_clone.block_id,
                        args: TerminalWriteArgs { data: &seq },
                    },
                )
                .await
                .is_err()
                {
                    hal.close_data_stream().await;
                    return false;
                }
            }
        }

        // 2. Drain available `/api/data` binary chunks (bounded per tick so UI stays responsive)
        let mut closed = false;
        for _ in 0..32 {
            match hal.poll_data_chunk().await {
                Ok(DataPoll::None) => break,
                Ok(DataPoll::Closed) | Err(()) => {
                    closed = true;
                    break;
                }
                Ok(DataPoll::Chunk(bytes)) => {
                    if let AppMode::Terminal {
                        assembler, term, ..
                    } = &mut self.mode
                    {
                        if let Some(asm) = assembler.as_mut() {
                            match asm.push(&bytes) {
                                Ok(Some(res)) => {
                                    if hal.psram_mut().capacity() > 0 {
                                        let _ = self.snap_cache.put(
                                            hal.psram_mut(),
                                            &pane_clone.block_id,
                                            &res.snapshot_bytes,
                                        );
                                    }
                                    let mut t = res.terminal;
                                    if !res.tail_vt.is_empty() {
                                        t.vt_write(&res.tail_vt);
                                    }
                                    *term = Some(t);
                                    *assembler = None;
                                    self.need_full_redraw = true;
                                }
                                Ok(None) => {}
                                Err(_) => {
                                    closed = true;
                                    break;
                                }
                            }
                        } else if let Some(t) = term.as_mut() {
                            t.vt_write(&bytes);
                        }
                    }
                }
            }
        }

        if closed {
            return self.leave_pane(hal, pane_clone, "Pane closed", false).await;
        }

        // 3. Render terminal rows + shared 8px status bar (or IME candidate bar)
        let mut redrew_bar = false;
        let dirty_opt = if let AppMode::Terminal { term: Some(t), .. } = &self.mode {
            self.rs.update(t).ok()
        } else {
            None
        };
        if let Some(dirty) = dirty_opt {
            if self.need_full_redraw || dirty != DirtyState::Clean {
                let full = self.need_full_redraw || dirty == DirtyState::Full;
                let _ = self
                    .renderer
                    .draw_terminal(hal.display_mut(), &mut self.rs, full);
                self.draw_term_status_bar(hal, &pane_clone);
                self.need_full_redraw = false;
                self.ime_bar_dirty = false;
                redrew_bar = true;
            }
        }
        if self.ime_bar_dirty && !redrew_bar {
            self.draw_term_status_bar(hal, &pane_clone);
            self.ime_bar_dirty = false;
        }

        true
    }
}
