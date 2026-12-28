//! Tailscale in the emulator on the web page, whose browser has neither TCP nor UDP for the one in
//! here. [`PicoConfig::web`](pico_term_core::config::PicoConfig::web) tells.
//!
//! The page itself is in the user's network, and carries all connections of the emulator there. So
//! servers are dialed over Wi-Fi, and only the login and the list of devices are left to do. For
//! those the page answers at an address of Tailscale's own that no device has: it accepts once the
//! user is logged in, and then sends a line of JSON whenever something changes. See `web/main.js`.

use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::net::Ipv4Addr;

use embassy_futures::select::{Either, select};
use embassy_net::Stack;
use embassy_net::tcp::TcpSocket;
use embedded_io_async::Write;

use pico_term_core::json::Json;
use pico_term_core::tailscale::{TailscaleDevice, TailscaleRequest, TailscaleState, TailscaleView};
use pico_term_core::text;

use super::Tailscale;

const PAGE: (Ipv4Addr, u16) = (Ipv4Addr::new(100, 100, 100, 100), 80);

/// Follows the page until that forgets the login.
pub async fn session(this: &Tailscale, stack: Stack<'static>) -> Result<(), String> {
    this.show(TailscaleState::Starting(text::TS_WAITING_FOR_WIFI.into()));
    stack.wait_config_up().await;
    this.show(TailscaleState::Starting(text::TS_CONNECTING.into()));
    let (mut rx, mut tx) = (vec![0; 2048], vec![0; 64]);
    let mut page = TcpSocket::new(stack, &mut rx, &mut tx);
    page.connect(PAGE).await.map_err(|_| text::TS_NOT_LOGGED_IN.get())?;
    let mut line = Vec::new();
    loop {
        let mut buf = [0; 256];
        match select(page.read(&mut buf), this.changed.wait()).await {
            Either::First(Ok(0) | Err(_)) => return Ok(()),
            Either::First(Ok(len)) => {
                for &byte in &buf[..len] {
                    if byte == b'\n' {
                        if let Some(network) = Json::parse(&line) {
                            show(this, network);
                        }
                        line.clear();
                    } else {
                        line.push(byte);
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
    let text = |json: Json<'_>, key| Some(json.get(key)?.as_str()?.to_string());
    let device = |device: Json<'_>| {
        Some(TailscaleDevice {
            name: text(device, "name")?,
            address: text(device, "address")?.parse().ok()?,
            online: device.get("online")?.is_true(),
        })
    };
    let Some(address) = text(network, "address") else {
        return;
    };
    let devices = network.get("devices").unwrap_or(Json::NULL).items().filter_map(device);
    this.change(|view| {
        *view = TailscaleView {
            state: TailscaleState::Ready(address),
            devices: devices.collect(),
            note: String::new(),
        };
    });
}
