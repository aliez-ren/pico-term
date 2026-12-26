#![no_std]
// A test missing from its list of tests.
#![cfg_attr(feature = "selftest", deny(dead_code))]

extern crate alloc;

pub mod app;
pub mod config;
pub mod font;
pub mod ime;
pub mod key;
pub mod page_trim;
pub mod protocol;
pub mod psram;
pub mod renderer;
#[cfg(feature = "selftest")]
pub mod selftest;
pub mod snapshot_stream;
pub mod ws;
