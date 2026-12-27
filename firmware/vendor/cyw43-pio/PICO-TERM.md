# cyw43-pio for pico-term

[cyw43-pio](https://crates.io/crates/cyw43-pio) 0.10.0 (MIT or Apache-2.0), without its changelog.

One change, from [upstream](https://github.com/embassy-rs/embassy/pull/6001): `src/lib.rs` sends and receives with a
DMA channel each, started together. With one for both, the answer of the chip could fill the FIFO of the PIO before
the channel was ready for it, and lose its last bit.
