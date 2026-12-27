# cyw43 for pico-term

[cyw43](https://crates.io/crates/cyw43) 0.7.0 (MIT or Apache-2.0), without its changelog.

Four changes, all but the last also in upstream's next version:

- `src/lib.rs`: 8 packets can wait for the network stack instead of 4. Those that find no place are lost.
- `src/runner.rs`: a command that the chip refuses is no panic. `leave()` after a failed `join()` could be one.
- `src/control.rs`, `src/events.rs` and `src/runner.rs`: `join()` hears of a wrong password, instead of waiting until
  its caller gives up ([upstream](https://github.com/embassy-rs/embassy/pull/7041)).
- `src/control.rs`: `get_rssi()` without an answer is no panic.
