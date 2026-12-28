//! Tailscale in the emulator on the web page, whose browser has neither TCP nor UDP for the one in
//! here. [`PicoConfig::web`](pico_term_core::config::PicoConfig::web) tells.
//!
//! The page itself is in the user's network, and carries all connections of the emulator there. So
//! servers are dialed over Wi-Fi, and only the login and the list of devices are left to do. For
//! those the page answers at an address of Tailscale's own that no device has: it accepts once the
//! user is logged in, and then sends a line of JSON whenever something changes. See `web/main.js`.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::net::Ipv4Addr;

use embassy_futures::select::{Either, select};
use embassy_net::Stack;
use embassy_net::tcp::TcpSocket;
use embedded_io_async::Write;
use serde::Deserialize;

use pico_term_core::tailscale::{TailscaleDevice, TailscaleRequest, TailscaleState, TailscaleView};
use pico_term_core::text;

use super::Tailscale;

const PAGE: (Ipv4Addr, u16) = (Ipv4Addr::new(100, 100, 100, 100), 80);

#[derive(Deserialize)]
struct Network {
    /// Of the page.
    address: String,
    devices: Vec<Device>,
}

#[derive(Deserialize)]
struct Device {
    name: String,
    address: Ipv4Addr,
    online: bool,
}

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
                    if byte != b'\n' {
                        line.push(byte);
                    } else if let Ok(network) = serde_json::from_slice(&core::mem::take(&mut line))
                    {
                        show(this, network);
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

fn show(this: &Tailscale, network: Network) {
    let devices = network.devices.into_iter();
    this.change(|view| {
        *view = TailscaleView {
            state: TailscaleState::Ready(network.address),
            devices: devices
                .map(|Device { name, address, online }| TailscaleDevice { name, address, online })
                .collect(),
            note: String::new(),
        };
    });
}
