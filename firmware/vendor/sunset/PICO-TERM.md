# sunset for pico-term

[sunset](https://github.com/mkj/sunset) at `a1e07b5f17852c67c3682232be151611677021df` (0BSD), without its
demos, tests and SFTP crates.

One change: `src/config.rs` raises the SSH channel window and packet size from 1000 bytes. Upstream has no
setting for them, and 1000 bytes per round trip made panes and scrollback slow to open.
