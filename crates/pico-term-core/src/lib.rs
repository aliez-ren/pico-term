#![no_std]
// A test missing from its list of tests.
#![cfg_attr(feature = "selftest", deny(dead_code))]

extern crate alloc;

pub mod agent;
pub mod app;
mod backend;
pub mod config;
pub mod font;
pub mod herdr;
pub mod images;
pub mod ime;
pub mod key;
pub mod page_trim;
pub mod pages;
pub mod prediction;
pub mod protocol;
pub mod psram;
pub mod renderer;
mod rex;
pub mod rex_output;
mod scrollback;
#[cfg(feature = "selftest")]
pub mod selftest;
pub mod snapshot_stream;
pub mod splash;
pub mod tailscale;
pub mod ui;
pub mod update;
pub mod ws;
