//! As much of HTTP/1.1 as it takes to download a file: one `GET` for each connection, and redirects.

use heapless::{String, Vec};

use crate::fixed::whole;

/// Where GitHub redirects a download to has about 920 bytes. Longer lines are skipped.
pub const MAX_LINE: usize = 2048;
/// GitHub sends almost 6 KB.
const MAX_HEAD: usize = 32 * 1024;

/// An address that begins with `https://`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Url<'a> {
    pub host: &'a str,
    path: &'a str,
}

impl<'a> Url<'a> {
    /// `None` for all other addresses, also those with a user or a port.
    #[must_use]
    pub fn parse(url: &'a str) -> Option<Self> {
        let rest = url.strip_prefix("https://")?;
        let (host, path) = rest.split_at(rest.find('/')?);
        let is_name = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-');
        let is_good = !host.is_empty()
            && host.bytes().all(is_name)
            && path.bytes().all(|b| b.is_ascii_graphic());
        is_good.then_some(Self { host, path })
    }

    /// The parts of it. The server closes the connection after its answer.
    #[must_use]
    pub const fn request(&self) -> [&'a str; 5] {
        const REST: &str = "\r\nUser-Agent: pico-term\r\nAccept: */*\r\nConnection: close\r\n\r\n";
        ["GET ", self.path, " HTTP/1.1\r\nHost: ", self.host, REST]
    }
}

/// The tag of the release that a file on GitHub belongs to, by its address.
#[must_use]
pub fn release_tag(url: &str) -> Option<&str> {
    url.split_once("/releases/download/")?.1.split_once('/').map(|(tag, _)| tag)
}

/// What comes before the file.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Head {
    pub status: u16,
    /// Where the file is instead.
    pub location: Option<String<MAX_LINE>>,
    /// The bytes of the file.
    pub length: Option<usize>,
}

/// The server does not speak HTTP/1.1, or not as we can read it.
#[derive(Debug, PartialEq, Eq)]
pub struct BadAnswer;

/// Reads a [`Head`] as it arrives.
#[derive(Default)]
pub struct HeadReader {
    head: Head,
    /// Full if it is too long.
    line: Vec<u8, MAX_LINE>,
    len: usize,
}

impl HeadReader {
    /// Returns the head once it is complete, and what of `bytes` comes after it.
    ///
    /// # Errors
    /// If it is no HTTP answer, or its head is too long.
    pub fn push<'a>(&mut self, bytes: &'a [u8]) -> Result<Option<(Head, &'a [u8])>, BadAnswer> {
        for (at, &byte) in bytes.iter().enumerate() {
            self.len += 1;
            if self.len > MAX_HEAD {
                return Err(BadAnswer);
            }
            if byte != b'\n' {
                let _ = self.line.push(byte);
                continue;
            }
            let line = core::mem::take(&mut self.line);
            let is_full = line.is_full();
            let line = line.strip_suffix(b"\r").unwrap_or(&line);
            if self.head.status == 0 {
                self.head.status = status(line).ok_or(BadAnswer)?;
            } else if line.is_empty() {
                return Ok(Some((core::mem::take(&mut self.head), &bytes[at + 1..])));
            } else if !is_full {
                self.field(line)?;
            }
        }
        Ok(None)
    }

    fn field(&mut self, line: &[u8]) -> Result<(), BadAnswer> {
        // Others may have any bytes.
        let Some((name, value)) =
            core::str::from_utf8(line).ok().and_then(|line| line.split_once(':'))
        else {
            return Ok(());
        };
        if name.eq_ignore_ascii_case("location") {
            self.head.location = whole(value.trim());
        } else if name.eq_ignore_ascii_case("content-length") {
            self.head.length = value.trim().parse().ok();
        } else if name.eq_ignore_ascii_case("transfer-encoding") && self.head.status == 200 {
            // The file would come in chunks. Nobody does that with one that has a size.
            return Err(BadAnswer);
        }
        Ok(())
    }
}

fn status(line: &[u8]) -> Option<u16> {
    let rest = core::str::from_utf8(line).ok()?.strip_prefix("HTTP/1.")?;
    let status = rest.split(' ').nth(1)?.parse().ok()?;
    (100..600).contains(&status).then_some(status)
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use alloc::format;
    use alloc::vec::Vec;

    use super::*;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] =
        &test_list![addresses_are_taken_apart, heads_are_read_in_any_pieces, bad_heads_are_refused];

    fn addresses_are_taken_apart() {
        let url = Url::parse("https://github.com/a/b?c=d%20e").unwrap();
        assert_eq!(url.host, "github.com");
        assert!(
            url.request().concat().starts_with("GET /a/b?c=d%20e HTTP/1.1\r\nHost: github.com\r\n")
        );
        for bad in [
            "http://a.b/c",
            "https://a.b",
            "https:///c",
            "https://a.b:1/c",
            "https://a@b/c",
            "https://a.b/c d",
            "/c",
        ] {
            assert_eq!(Url::parse(bad), None, "{bad}");
        }
        assert_eq!(
            release_tag("https://github.com/a/b/releases/download/v1.2.3/c.uf2"),
            Some("v1.2.3")
        );
        assert_eq!(release_tag("https://github.com/a/b/releases/latest/download/c.uf2"), None);
    }

    fn heads_are_read_in_any_pieces() {
        let long = "x".repeat(3 * MAX_LINE);
        let text = format!(
            "HTTP/1.1 302 Found\r\nA: {long}\r\nLOCATION:  https://a.b/c \r\nContent-Length: 5\r\nB: d\r\n\r\nUF2\n\n"
        );
        for step in [1, 7, 1000, text.len()] {
            let (mut reader, mut found, mut rest) = (HeadReader::default(), None, Vec::new());
            for bytes in text.as_bytes().chunks(step) {
                if found.is_some() {
                    rest.extend_from_slice(bytes);
                } else if let Some((head, after)) = reader.push(bytes).unwrap() {
                    found = Some(head);
                    rest.extend_from_slice(after);
                }
            }
            let location = whole("https://a.b/c");
            assert_eq!(found, Some(Head { status: 302, location, length: Some(5) }));
            assert_eq!(rest, b"UF2\n\n");
        }
    }

    fn bad_heads_are_refused() {
        let refused = |text: &str| HeadReader::default().push(text.as_bytes()) == Err(BadAnswer);
        assert!(refused("SSH-2.0-OpenSSH\r\n"));
        assert!(refused("HTTP/1.1 abc\r\n"));
        assert!(refused("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n"));
        assert!(refused(&format!("HTTP/1.1 200 OK\r\nA: {}", "x".repeat(MAX_HEAD))));
        assert_eq!(HeadReader::default().push(b"HTTP/1.1 200 OK\r\n"), Ok(None));
    }
}
