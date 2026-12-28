//! What the app needs of the device: implemented by the firmware, and by the tests.

use alloc::string::String;
use alloc::vec::Vec;

use serde_json::Value;

use crate::config::{PicoConfig, WifiAp};
use crate::events::{RexNotification, SizeChange, StatusChange};
use crate::i18n::Text;
use crate::key::Key;
use crate::psram::PsramStore;
use crate::renderer::DisplaySink;
use crate::tailscale::{TailscaleRequest, TailscaleView};
use crate::text;
use crate::tree::ServerConnState;
use crate::ui::Battery;

/// Result of a non-blocking (or short-timeout) poll on `/api/data`.
pub enum DataPoll {
    None,
    Chunk(Vec<u8>),
    /// There was no room for some output, so nothing more comes until the stream is opened again.
    Lost,
    Closed,
}

/// Snapshot of one managed Rex server slot reported by the HAL to `PicoTermApp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HalServerInfo {
    pub server_id: String,
    pub label: String,
    pub config_idx: Option<usize>,
    pub state: ServerConnState,
}

/// Platform Hardware Abstraction Layer (implemented by the RP2350 Embassy HAL and by the tests).
#[expect(async_fn_in_trait, reason = "nothing here asks for `Send` futures")]
pub trait PlatformHal {
    type Display: DisplaySink;
    type Psram: PsramStore;

    fn display_mut(&mut self) -> &mut Self::Display;
    fn psram_mut(&mut self) -> &mut Self::Psram;

    /// Draws something that takes long, on another core if there is one. The network and the keyboard
    /// go on meanwhile, but nothing else of the app. That core has a small stack: `Terminal::vt_write`
    /// needs far more.
    async fn draw<R: Send>(&mut self, work: impl FnOnce(&mut Self::Display) -> R + Send) -> R {
        work(self.display_mut())
    }

    /// Ordered list of all managed / saved Rex servers and their live connection states.
    fn servers(&self) -> Vec<HalServerInfo>;

    /// Monotonic clock in microseconds.
    fn now_us(&self) -> u64;

    /// Polls the next keyboard input event (non-blocking).
    async fn poll_key(&mut self) -> Option<Key>;

    /// Lets the keyboard and the network work while there is nothing to do on a page that does
    /// not wait for anything else.
    async fn idle(&mut self) {}

    /// The battery, if there is one that can be read.
    async fn battery(&mut self) -> Option<Battery> {
        None
    }

    /// How strong the signal of the Wi-Fi network that we are in is, in dBm.
    async fn wifi_rssi(&mut self) -> Option<i16> {
        None
    }

    /// Whether Caps Lock is on.
    fn caps_lock(&self) -> bool {
        false
    }

    /// Whether the user turned the lights off: nobody sees the screen, but wants to hear the news.
    fn is_standby(&self) -> bool {
        false
    }

    /// Plays a short, non-blocking terminal BEL (`0x07`) audio beep (PicoCalc PWM speaker / host alert).
    fn beep(&mut self) {}

    /// Plays a distinct non-blocking chime for Rex server task/desktop notifications.
    fn notify_sound(&mut self) {}

    /// Drains any newly arrived Rex server notifications across all connected servers (non-blocking).
    fn poll_notifications(&mut self) -> Vec<RexNotification> {
        Vec::new()
    }

    /// Drains what programs said that they are doing since the last call, on all servers. Only the
    /// last of each pane matters.
    fn poll_statuses(&mut self) -> Vec<StatusChange> {
        Vec::new()
    }

    /// Drains the sizes that terminals got since the last call, on all servers. Only the last of each
    /// pane matters.
    fn poll_sizes(&mut self) -> Vec<SizeChange> {
        Vec::new()
    }

    /// Calls a `rex.control.v1` JSON RPC method on `server_id` and awaits its response payload.
    async fn control_rpc_raw(
        &mut self,
        server_id: &str,
        method: &str,
        payload: &Value,
    ) -> Result<Value, ()>;

    /// Polls all connected servers for incoming `rex.control.v1` events or connection state
    /// transitions (e.g. background server finished connecting or disconnected).
    /// Returns the list of `server_id`s that need tree/session refresh.
    async fn poll_control_events(&mut self) -> Vec<String>;

    /// Calls a JSON-RPC method of herdr-core and returns the message that answers it.
    async fn json_rpc(
        &mut self,
        _server_id: &str,
        _method: &str,
        _params: &Value,
    ) -> Result<Vec<u8>, ()> {
        Err(())
    }

    /// Opens the terminal stream on `server_id`. `request` is the single-use ticket for the
    /// `/api/data` stream of Rex, or the JSON parameters of herdr-core's `terminal.attach`.
    async fn open_data_stream(&mut self, server_id: &str, request: &str) -> Result<(), ()>;

    /// Bytes of history in the terminal stream that were dropped without giving them to the app.
    fn dropped_history(&mut self) -> usize {
        0
    }

    /// Sends input to the program on the terminal stream (herdr-core only).
    async fn write_data_stream(&mut self, _input: &[u8]) -> Result<(), ()> {
        Err(())
    }

    /// Immediately closes the active `/api/data` stream (WS Close + socket/channel teardown).
    async fn close_data_stream(&mut self);

    /// Polls the next binary chunk (or close notification) from `/api/data`.
    /// When `wait` is `false`, returns immediately if no chunk is already buffered
    /// (avoiding artificial trailing timeouts after a burst before rendering).
    async fn poll_data_chunk(&mut self, wait: bool) -> Result<DataPoll, ()>;

    /// Requests connecting an additional (or disconnected) saved server `config_idx` into the
    /// multi-server pool without tearing down already-connected servers.
    async fn connect_server(&mut self, _config_idx: usize) -> Result<(), String> {
        Err(text::NOT_CONNECTED.into())
    }

    /// Persists updated `UserDb` binary bytes to SD card / host storage.
    fn save_userdb(&mut self, bytes: &[u8]) -> bool;

    /// Loads saved Wi-Fi & Rex connection configuration from SD card / host disk.
    fn load_config(&mut self) -> PicoConfig {
        PicoConfig::default()
    }

    /// Saves Wi-Fi & Rex connection configuration to SD card / host disk.
    fn save_config(&mut self, _cfg: &PicoConfig) -> bool {
        false
    }

    /// The Wi-Fi network that we are in.
    fn joined_wifi(&self) -> Option<String> {
        None
    }

    /// Facts about the device for the settings page.
    fn about(&self) -> Vec<(Text, String)> {
        Vec::new()
    }

    /// Sets the brightness of the screen and the keys, in percent. `save_config` does, too.
    fn set_lights(&mut self, _screen: u8, _keys: u8) {}

    /// Scans nearby Wi-Fi networks (CYW43439 on RP2350).
    async fn scan_wifi(&mut self) -> Vec<WifiAp> {
        Vec::new()
    }

    /// Returns `true` if the underlying Wi-Fi / network link has dropped and the
    /// outer firmware loop should automatically rejoin Wi-Fi and reconnect servers.
    fn is_network_lost(&mut self) -> bool {
        false
    }

    /// Notes that the network in `cfg` is the one to join, once the app stops for it. It is worth
    /// saving only after that worked.
    fn join_wifi(&mut self, _cfg: &PicoConfig) {}

    /// Changes whenever [`Self::tailscale_view`] does. `save_config` turns Tailscale on and off.
    fn tailscale_revision(&self) -> u32 {
        0
    }

    fn tailscale_view(&self) -> TailscaleView {
        TailscaleView::default()
    }

    fn tailscale_request(&mut self, _request: TailscaleRequest) {}

    /// Notes to get the newest firmware, once the app stops for it.
    fn update_firmware(&mut self) {}
}
