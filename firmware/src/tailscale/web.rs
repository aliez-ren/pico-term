//! Tailscale in the emulator on the web page, whose browser has neither TCP nor UDP for the one in
//! here. [`PicoConfig::web`](pico_term_core::config::PicoConfig::web) tells.
//!
//! The page itself is in the user's network, and carries all connections of the emulator there. So
//! servers are dialed over Wi-Fi, and only the login and the list of devices are left to do. For
//! those the page answers at an address of Tailscale's own that no device has: it accepts once the
//! user is logged in, and then sends a line of JSON whenever something changes. See `web/main.js`.

use core::net::Ipv4Addr;

use embassy_futures::select::{Either, select};
use embassy_net::Stack;
use embassy_net::tcp::TcpSocket;
use embedded_io_async::Write;
use heapless::Vec;

use pico_term_core::fixed::{Line, cut};
use pico_term_core::json::Json;
use pico_term_core::tailscale::{
    MAX_DEVICES, TailscaleDevice, TailscaleRequest, TailscaleState, TailscaleView,
};
use pico_term_core::text;

use super::Tailscale;
use crate::room;

const PAGE: (Ipv4Addr, u16) = (Ipv4Addr::new(100, 100, 100, 100), 80);

/// All devices of a large network.
const MAX_LINE: usize = 32 * 1024;

/// Follows the page until that forgets the login.
pub async fn session(this: &Tailscale, stack: Stack<'static>) -> Result<(), Line> {
    this.show(TailscaleState::Starting(text::TS_WAITING_FOR_WIFI));
    stack.wait_config_up().await;
    this.show(TailscaleState::Starting(text::TS_CONNECTING));
    let space = room::alone().await;
    let mut rx = space.place(|| [0; 2048]).ok_or(text::TS_NO_MEMORY)?;
    let mut tx = [0; 64];
    let mut page = TcpSocket::new(stack, &mut *rx, &mut tx);
    page.connect(PAGE).await.map_err(|_| text::TS_NOT_LOGGED_IN)?;
    let mut line = space.place(Vec::<u8, MAX_LINE>::new).ok_or(text::TS_NO_MEMORY)?;
    loop {
        let mut buf = [0; 256];
        match select(page.read(&mut buf), this.changed.wait()).await {
            Either::First(Ok(0) | Err(_)) => return Ok(()),
            Either::First(Ok(len)) => {
                for &byte in &buf[..len] {
                    if byte == b'\n' {
                        // A full one is too long.
                        if let Some(network) = Json::parse(&line).filter(|_| !line.is_full()) {
                            show(this, network);
                        }
                        line.clear();
                    } else {
                        let _ = line.push(byte);
                    }
                }
            }
            Either::Second(()) => {
                let request: &[u8] = match this.request.take() {
                    Some(TailscaleRequest::Refresh) => b"devices\n",
                    Some(TailscaleRequest::NewLogin) => b"login\n",
                    None => continue,
                };
                if page.write_all(request).await.is_err() {
                    return Ok(());
                }
            }
        }
    }
}

/// It has the address of the page, and the devices.
fn show(this: &Tailscale, network: Json<'_>) {
    let address = |json: Json<'_>| {
        // Longer than any address.
        cut::<16>(json.get("address")?.as_str()?).parse().ok()
    };
    let device = |device: Json<'_>| {
        Some(TailscaleDevice {
            name: cut(device.get("name")?.as_str()?),
            address: address(device)?,
            online: device.get("online")?.is_true(),
        })
    };
    let Some(own) = address(network) else {
        return;
    };
    let devices = network.get("devices").unwrap_or(Json::NULL).items().filter_map(device);
    this.change(|view| {
        *view = TailscaleView {
            state: TailscaleState::Ready(own),
            devices: devices.take(MAX_DEVICES).collect(),
            note: Line::new(),
        };
    });
}
