#![no_std]
// A test missing from its list of tests.
#![cfg_attr(feature = "selftest", deny(dead_code))]

#[cfg(feature = "selftest")]
extern crate alloc;

pub mod agent;
mod agents;
pub mod apart;
pub mod app;
mod backend;
pub mod config;
pub mod events;
pub mod file_map;
pub mod fixed;
pub mod font;
pub mod herdr;
pub mod http;
pub mod i18n;
pub mod ime;
pub mod inbox;
pub mod json;
pub mod key;
mod names;
mod open_pane;
pub mod pages;
mod panes;
pub mod prediction;
pub mod protocol;
pub mod psram;
mod reading;
pub mod renderer;
mod rex;
pub mod rex_output;
pub mod room;
mod scrollback;
#[cfg(feature = "selftest")]
pub mod selftest;
pub mod snapshot_fit;
pub mod snapshot_stream;
mod spaces;
pub mod splash;
pub mod stage;
pub mod tailscale;
pub mod text;
pub mod theme;
pub mod tree;
pub mod ui;
pub mod update;
mod work;
pub mod ws;
