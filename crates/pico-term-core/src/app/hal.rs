//! What the app needs of the device: implemented by the firmware, and by the tests.

use core::fmt::Display;
use core::ops::Range;

use crate::config::{MAX_SERVERS, PicoConfig, ServerId, Typed, WifiAp};
use crate::events::{RexNotification, SizeChange, StatusChange};
use crate::fixed::Line;
use crate::i18n::Text;
use crate::ime::{DictFile, UserDb};
use crate::key::Key;
use crate::pages::About;
use crate::psram::PsramStore;
use crate::renderer::DisplaySink;
use crate::tailscale::{TailscaleRequest, TailscaleView};
use crate::text;
use crate::theme::{CardThemes, Colors};
use crate::tree::ServerConnState;
use crate::ui::Battery;

/// Result of a non-blocking (or short-timeout) poll on `/api/data`.
pub enum DataPoll {
    None,
    /// So many bytes.
    Chunk(usize),
    /// There was no room for some output, so nothing more comes until the stream is opened again.
    Lost,
    Closed,
}

/// When not to wait for a server any longer that does not answer.
#[derive(Clone, Copy)]
pub enum GiveUp {
    /// As soon as the user presses one of these keys.
    OnKey(fn(Key) -> bool),
    /// After so many microseconds from now on.
    AfterUs(u64),
}

/// Snapshot of one managed Rex server slot reported by the HAL to `PicoTermApp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HalServerInfo {
    pub server_id: ServerId,
    pub label: Line,
    pub config_idx: Option<usize>,
    pub state: ServerConnState,
}

/// The most Wi-Fi networks that a scan finds.
pub const MAX_SCANNED: usize = 32;

/// The way from the keyboard to the server, which stays open while a frame is drawn.
#[expect(async_fn_in_trait, reason = "nothing here asks for `Send` futures")]
pub trait InputPath {
    /// Like [`PlatformHal::rpc`], but does not wait for the answer: [`Self::posted`] has it once it
    /// came. Any other call waits for that first.
    async fn post(
        &mut self,
        server_id: ServerId,
        method: &'static str,
        params: &dyn Display,
    ) -> Result<(), ()>;

    /// The answer to the last [`Self::post`], as [`PlatformHal::rpc`] returns it. `None` as long as the
    /// server did not answer. Says so once, and that all is well if there was no post.
    fn posted(&mut self) -> Option<Result<Range<usize>, ()>>;

    /// Sends input to the program on the terminal stream (herdr-core only).
    async fn write_data_stream(&mut self, input: &[u8]) -> Result<(), ()>;

    /// The next key, if there is one and it is `wanted`. Otherwise it stays the next one.
    fn take_key(&mut self, wanted: impl FnOnce(Key) -> bool) -> Option<Key>;
}

/// The terminal while a frame of it is drawn.
#[expect(async_fn_in_trait, reason = "nothing here asks for `Send` futures")]
pub trait LiveFrame<P> {
    /// Prepares some of what is to be drawn. Returns whether there is more.
    fn prepare(&mut self) -> bool;

    /// Whether to [`Self::take`] output, once all is prepared.
    fn takes_output(&self) -> bool;

    /// Takes output of the program that came at this time.
    fn take(&mut self, psram: &mut P, output: &[u8], now_us: u64);

    /// Sends the keys that the program gets as they are, once all is prepared. The others wait.
    async fn send_keys(&mut self, path: &mut impl InputPath, now_us: u64);
}

/// Where the first frame ends that a program completes in this output (synchronized output). What follows has
/// to wait until the terminal is drawn: if the next frame begins right there, it is never complete.
#[must_use]
pub fn frame_end(output: &[u8]) -> Option<usize> {
    const BEFORE: &[u8] = b"\x1b[";
    const END: &[u8] = b"?2026l";
    // That is rare, while output with colors is full of ESC.
    memchr::memchr_iter(END[0], output)
        .find(|&at| output[..at].ends_with(BEFORE) && output[at..].starts_with(END))
        .map(|at| at + END.len())
}

/// Platform Hardware Abstraction Layer (implemented by the RP2350 Embassy HAL and by the tests).
#[expect(async_fn_in_trait, reason = "nothing here asks for `Send` futures")]
pub trait PlatformHal: InputPath {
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

    /// Has `draw` draw what `frame` prepares, and gives that the keys and the output of the terminal
    /// stream which arrive meanwhile. [`Self::poll_data_chunk`] has the rest, and says if the stream
    /// ended. `draw` is told whether to wait for the end of what is prepared, or else called again.
    async fn draw_while(
        &mut self,
        mut draw: impl FnMut(&mut Self::Display, bool) + Send,
        frame: &mut impl LiveFrame<Self::Psram>,
    ) {
        loop {
            let is_more = frame.prepare();
            self.draw(|display| draw(display, false)).await;
            if !is_more {
                break;
            }
        }
    }

    /// Ordered list of all managed / saved Rex servers and their live connection states.
    fn servers(&self) -> impl Iterator<Item = HalServerInfo>;

    /// Whether [`Self::servers`] may have changed since this was asked last. The app asks many times a
    /// second.
    fn servers_changed(&mut self) -> bool {
        true
    }

    /// Monotonic clock in microseconds.
    fn now_us(&self) -> u64;

    /// Polls the next keyboard input event (non-blocking).
    async fn poll_key(&mut self) -> Option<Key>;

    /// Lets the keyboard and the network work while there is nothing to do on a page that does
    /// not wait for anything else.
    async fn idle(&mut self) {}

    /// Says whether the app may decode the snapshot of a terminal next, which needs more of the stack than
    /// all else. Waits until there is enough.
    async fn decodes(&mut self, _on: bool) {}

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

    /// The next notification of any server that arrived, if there is one.
    fn next_notification(&mut self) -> Option<RexNotification> {
        None
    }

    /// The same for what a program said that it is doing. Only the last of each pane matters.
    fn next_status(&mut self) -> Option<StatusChange> {
        None
    }

    /// The same for the size that a terminal got.
    fn next_size(&mut self) -> Option<SizeChange> {
        None
    }

    /// Calls a method of the server, with JSON as the parameters. Returns where in the PSRAM the
    /// message is that answers it, until the next call, unless the server refuses.
    async fn rpc(
        &mut self,
        server_id: ServerId,
        method: &'static str,
        params: &dyn Display,
    ) -> Result<Range<usize>, ()>;

    /// Waits for [`InputPath::posted`].
    async fn answered(&mut self) -> Result<Range<usize>, ()>;

    /// Nobody needs the answer to the last [`InputPath::post`] any more.
    fn drop_post(&mut self);

    /// Like [`InputPath::post`], but nobody wants to know whether the server did it, so nothing waits
    /// for that for long.
    async fn tell(&mut self, server_id: ServerId, method: &'static str, params: &dyn Display);

    /// From now on, whatever waits for a server fails when it is time to give up, and so does all that
    /// follows. With `None`, servers have the time that they need again. Returns the key with which the
    /// user gave up since the last call, if any. It is gone, and those that were pressed before it are,
    /// too.
    fn give_up(&mut self, when: Option<GiveUp>) -> Option<Key>;

    /// Waits for what [`Self::tell`] and [`Self::close_data_stream`] left to do, before the end.
    async fn settle(&mut self) {}

    /// Polls all connected servers for incoming `rex.control.v1` events or connection state
    /// transitions (e.g. background server finished connecting or disconnected).
    /// Returns the list of `server_id`s that need tree/session refresh.
    async fn poll_control_events(&mut self) -> heapless::Vec<ServerId, MAX_SERVERS>;

    /// Opens the terminal stream on `server_id`. `request` is the single-use ticket for the
    /// `/api/data` stream of Rex, or the JSON parameters of herdr-core's `terminal.attach`.
    async fn open_data_stream(
        &mut self,
        server_id: ServerId,
        request: &dyn Display,
    ) -> Result<(), ()>;

    /// Bytes of history in the terminal stream that were dropped without giving them to the app.
    fn dropped_history(&mut self) -> usize {
        0
    }

    /// Closes the active `/api/data` stream (WS Close + socket/channel teardown). Does not wait for the
    /// server, as the next [`Self::open_data_stream`] does.
    async fn close_data_stream(&mut self);

    /// Polls for the next bytes of the stream, and puts them into `out`, but none behind a [`frame_end`].
    /// When `wait` is `false`, returns immediately if no chunk is already buffered
    /// (avoiding artificial trailing timeouts after a burst before rendering).
    async fn poll_data_chunk(&mut self, wait: bool, out: &mut [u8]) -> Result<DataPoll, ()>;

    /// Requests connecting an additional (or disconnected) saved server `config_idx` into the
    /// multi-server pool without tearing down already-connected servers.
    async fn connect_server(&mut self, _config_idx: usize) -> Result<(), Text> {
        Err(text::NOT_CONNECTED)
    }

    /// Persists the updated [`UserDb`] to the SD card.
    fn save_userdb(&mut self, userdb: &UserDb) -> bool;

    /// The configuration, which is in memory as long as the app runs.
    fn config(&self) -> &PicoConfig;

    /// To change it. [`Self::save_config`] has to follow, or [`Self::join_wifi`].
    fn config_mut(&mut self) -> &mut PicoConfig;

    /// Puts the changed configuration into effect, and saves it. Returns whether it will still be there
    /// after a restart.
    fn save_config(&mut self) -> bool {
        false
    }

    /// The Wi-Fi network that we are in.
    fn joined_wifi(&self) -> Option<Typed> {
        None
    }

    /// Whether there is an SD card, which has the dictionaries.
    fn has_card(&self) -> bool {
        false
    }

    /// The themes on the SD card.
    fn card_themes(&mut self) -> CardThemes {
        CardThemes::default()
    }

    /// The colors of the theme with this name on the SD card, if it is there.
    fn card_theme(&mut self, _name: &str) -> Option<Colors> {
        None
    }

    /// Notes to get that dictionary, once the app stops for it.
    fn download_dictionary(&mut self, _file: DictFile) {}

    /// Facts about the device for the settings page.
    fn about(&self) -> About {
        About::new()
    }

    /// Sets the brightness of the screen and the keys, in percent. `save_config` does, too.
    fn set_lights(&mut self, _screen: u8, _keys: u8) {}

    /// Sets after how many minutes without a key standby begins by itself. It never does with 0.
    /// `save_config` sets this, too.
    fn set_standby_after(&mut self, _minutes: u8) {}

    /// Scans nearby Wi-Fi networks (CYW43439 on RP2350).
    async fn scan_wifi(&mut self) -> heapless::Vec<WifiAp, MAX_SCANNED> {
        heapless::Vec::new()
    }

    /// Returns `true` if the underlying Wi-Fi / network link has dropped and the
    /// outer firmware loop should automatically rejoin Wi-Fi and reconnect servers.
    fn is_network_lost(&mut self) -> bool {
        false
    }

    /// Notes that the network in the configuration is another one to join, once the app stops for it. It is
    /// worth saving only after that worked.
    fn join_wifi(&mut self) {}

    /// Changes whenever what [`Self::with_tailscale`] shows does. `save_config` turns Tailscale on and off.
    fn tailscale_revision(&self) -> u32 {
        0
    }

    /// Calls `look` with what the page shows.
    fn with_tailscale<R>(&self, look: impl FnOnce(&TailscaleView) -> R) -> R {
        look(&TailscaleView::EMPTY)
    }

    /// The same as [`Self::draw`], with what the pages show on the screen.
    async fn show<R: Send>(
        &mut self,
        draw: impl FnOnce(&mut Self::Display, &PicoConfig, &TailscaleView) -> R + Send,
    ) -> R;

    fn tailscale_request(&mut self, _request: TailscaleRequest) {}

    /// Notes to get the newest firmware, once the app stops for it.
    fn update_firmware(&mut self) {}
}
