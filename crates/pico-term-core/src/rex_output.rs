//! What comes from a `rex.data.terminal.v1` stream, on its way from the WebSocket to the app:
//! decompresses it (RFC 7692), and drops the history right there. The history comes between the
//! screen and the live output and cannot be left out, but it can be megabytes, and the app would
//! only throw it away. The pixels of images come there too, and are kept.

use alloc::alloc::alloc_zeroed;
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::alloc::Layout;
use core::ops::Range;

use miniz_oxide::inflate::TINFLStatus;
use miniz_oxide::inflate::core::inflate_flags::TINFL_FLAG_HAS_MORE_INPUT;
use miniz_oxide::inflate::core::{DecompressorOxide, decompress};

use crate::snapshot_stream::{ENVELOPE, RECORD_HEADER_LEN, TAG_FINISH, TAG_IMAGE_PIXELS, TAG_READY};

/// The most that the app gets at a time, but for the header of a record.
const MAX_CHUNK: usize = 2048;

/// Rex refers back this far, and does not take a smaller limit.
const WINDOW: usize = 32 * 1024;
/// Each message ends with this, which is not sent.
const MESSAGE_TAIL: [u8; 4] = [0, 0, 0xFF, 0xFF];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Damaged;

pub struct Inflater {
    state: Box<DecompressorOxide>,
    window: Vec<u8>,
    /// Where in `window` the next output goes.
    at: usize,
    /// The last block of the message is over.
    done: bool,
}

impl Inflater {
    /// The heap it takes.
    pub const BYTES: usize = WINDOW + size_of::<DecompressorOxide>();

    /// Returns `None` if there is not enough memory.
    #[must_use]
    pub fn new() -> Option<Self> {
        let mut window = Vec::new();
        window.try_reserve_exact(WINDOW).ok()?;
        window.resize(WINDOW, 0);
        // Not `DecompressorOxide::new()`, which has all 10 KiB on the stack first.
        // SAFETY: it consists of integers and an enum whose first variant is 0, and `new` sets
        // all of it to 0 too. The box frees it with the same layout.
        let state = unsafe {
            let ptr = alloc_zeroed(Layout::new::<DecompressorOxide>());
            if ptr.is_null() {
                return None;
            }
            Box::from_raw(ptr.cast::<DecompressorOxide>())
        };
        Some(Self { state, window, at: 0, done: false })
    }

    /// Decompresses some of `input`. Returns how much of it, and where in `window` the output is.
    fn inflate(&mut self, input: &[u8]) -> Result<(usize, Range<usize>), Damaged> {
        if self.done {
            return Ok((input.len(), 0..0));
        }
        let start = self.at;
        let (status, read, written) =
            decompress(&mut self.state, input, &mut self.window, start, TINFL_FLAG_HAS_MORE_INPUT);
        match status {
            TINFLStatus::Done => self.done = true,
            TINFLStatus::NeedsMoreInput | TINFLStatus::HasMoreOutput => {}
            _ => return Err(Damaged),
        }
        self.at = (start + written) % WINDOW;
        Ok((read, start..start + written))
    }

    fn end_message(&mut self) {
        self.state.init();
        self.done = false;
    }
}

enum Stage {
    Envelope,
    /// Records up to READY.
    Screen,
    /// In the READY record.
    Ready,
    /// Records up to FINISH.
    History,
    /// Everything after the header of the FINISH record.
    Live,
}

/// Running out of memory ends the stream too, but not the firmware.
fn append(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), Damaged> {
    out.try_reserve_exact(bytes.len()).map_err(|_| Damaged)?;
    out.extend_from_slice(bytes);
    Ok(())
}

/// Takes the history out of a stream that starts with a snapshot.
struct HistoryDropper {
    stage: Stage,
    header: [u8; RECORD_HEADER_LEN],
    header_len: usize,
    /// What is left of the record.
    body: usize,
    /// It is history.
    is_dropped: bool,
    dropped: usize,
}

impl HistoryDropper {
    const fn new() -> Self {
        Self {
            stage: Stage::Envelope,
            header: [0; RECORD_HEADER_LEN],
            header_len: 0,
            body: 0,
            is_dropped: false,
            dropped: 0,
        }
    }

    /// Adds to `out` what the app should get of `input`, until `out` is long enough. Returns how
    /// much of `input` that was.
    fn pass(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<usize, Damaged> {
        let mut rest = input;
        while !rest.is_empty() && out.len() < MAX_CHUNK {
            let room = MAX_CHUNK - out.len();
            if matches!(self.stage, Stage::Live) {
                let (now, later) = rest.split_at(rest.len().min(room));
                append(out, now)?;
                rest = later;
                continue;
            }
            if self.body > 0 {
                let mut n = rest.len().min(self.body);
                if self.is_dropped {
                    self.dropped += n;
                } else {
                    n = n.min(room);
                    append(out, &rest[..n])?;
                }
                self.body -= n;
                rest = &rest[n..];
                continue;
            }
            if matches!(self.stage, Stage::Ready) {
                self.stage = Stage::History;
            }

            let (now, later) = rest.split_at(rest.len().min(RECORD_HEADER_LEN - self.header_len));
            self.header[self.header_len..][..now.len()].copy_from_slice(now);
            self.header_len += now.len();
            rest = later;
            if self.header_len < RECORD_HEADER_LEN {
                break;
            }
            self.header_len = 0;
            let [t0, t1, l0, l1, l2, l3, ..] = self.header;
            let tag = u16::from_le_bytes([t0, t1]);
            match self.stage {
                // Not a snapshot, which the app will say.
                Stage::Envelope if self.header != *ENVELOPE => self.stage = Stage::Live,
                Stage::Envelope => self.stage = Stage::Screen,
                _ => {
                    self.body = u32::from_le_bytes([l0, l1, l2, l3]) as usize;
                    self.is_dropped = matches!(self.stage, Stage::History)
                        && !matches!(tag, TAG_FINISH | TAG_READY | TAG_IMAGE_PIXELS);
                    match tag {
                        TAG_FINISH => self.stage = Stage::Live,
                        TAG_READY => self.stage = Stage::Ready,
                        _ if self.is_dropped => {
                            self.dropped += RECORD_HEADER_LEN;
                            continue;
                        }
                        _ => {}
                    }
                }
            }
            append(out, &self.header)?;
        }
        Ok(input.len() - rest.len())
    }
}

/// What `RexOutput::input` is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Input {
    Plain,
    Compressed,
    /// The same, and the end of its message.
    CompressedEnd,
    /// [`MESSAGE_TAIL`]
    Tail,
}

pub struct RexOutput {
    /// `None` if the server does not compress.
    inflater: Option<Inflater>,
    filter: HistoryDropper,
    /// Received and not taken yet, from `input_at`.
    input: Vec<u8>,
    input_at: usize,
    kind: Input,
    /// Decompressed and not taken yet, in the window.
    inflated: Range<usize>,
    damaged: bool,
}

impl RexOutput {
    #[must_use]
    pub const fn new(inflater: Option<Inflater>) -> Self {
        Self {
            inflater,
            filter: HistoryDropper::new(),
            input: Vec::new(),
            input_at: 0,
            kind: Input::Plain,
            inflated: 0..0,
            damaged: false,
        }
    }

    /// Bytes of history that were dropped so far.
    #[must_use]
    pub const fn dropped(&self) -> usize {
        self.filter.dropped
    }

    /// Takes the next part of a message. All output has to be taken before.
    pub fn push(&mut self, part: Vec<u8>, compressed: bool, ends: bool) {
        debug_assert!(self.input_at == self.input.len() && self.inflated.is_empty());
        (self.input, self.input_at) = (part, 0);
        self.kind = match (compressed, ends) {
            (false, _) => Input::Plain,
            (true, false) => Input::Compressed,
            (true, true) => Input::CompressedEnd,
        };
    }

    /// Returns the next output for the app, or `None` if that takes another [`Self::push`].
    pub fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, Damaged> {
        let mut out = Vec::new();
        self.damaged |= self.fill(&mut out).is_err();
        if self.damaged {
            return Err(Damaged);
        }
        Ok((!out.is_empty()).then_some(out))
    }

    fn fill(&mut self, out: &mut Vec<u8>) -> Result<(), Damaged> {
        while out.len() < MAX_CHUNK {
            if !self.inflated.is_empty() {
                let Some(inflater) = &self.inflater else {
                    return Err(Damaged);
                };
                self.inflated.start +=
                    self.filter.pass(&inflater.window[self.inflated.clone()], out)?;
                continue;
            }
            let input = &self.input[self.input_at..];
            if self.kind == Input::Plain {
                if input.is_empty() {
                    break;
                }
                self.input_at += self.filter.pass(input, out)?;
                continue;
            }
            let Some(inflater) = &mut self.inflater else {
                return Err(Damaged);
            };
            // More output may be left even if all input was read.
            let (read, inflated) = inflater.inflate(input)?;
            self.input_at += read;
            if read == 0 && inflated.is_empty() {
                if !input.is_empty() {
                    return Err(Damaged);
                }
                match self.kind {
                    Input::Plain | Input::Compressed => break,
                    Input::CompressedEnd => {
                        self.kind = Input::Tail;
                        self.input_at = 0;
                        self.input.clear();
                        append(&mut self.input, &MESSAGE_TAIL)?;
                    }
                    Input::Tail => {
                        inflater.end_message();
                        self.kind = Input::Plain;
                        break;
                    }
                }
            }
            self.inflated = inflated;
        }
        Ok(())
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use crate::ws::{WsDecoder, WsError, WsMessage};
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        history_is_dropped_however_the_stream_is_cut,
        compressed_messages_give_the_same_output,
        damaged_messages_end_the_stream,
        other_streams_pass_unchanged,
        pixels_of_images_are_kept,
    ];

    const SNAPSHOT: &[u8] = include_bytes!("../assets/selftest/both-screens.snap");
    /// Without the FINISH record.
    const RECORDS: usize = SNAPSHOT.len() - RECORD_HEADER_LEN;
    /// More history, to go before that.
    const HISTORY: usize = 200_000;
    const LIVE: &[u8] = b"live output\r\n";
    const LIVE_AT: usize = SNAPSHOT.len() + RECORD_HEADER_LEN + HISTORY;
    /// The stream as WebSocket frames, one message for each 64 KiB. Made with zlib as Rex does:
    /// raw, level 6, `Z_SYNC_FLUSH`, without the last 4 bytes.
    const COMPRESSED: &[u8] = include_bytes!("../assets/selftest/both-screens.ws");

    /// Byte `at` of the stream, all of which does not fit in memory.
    fn stream(at: usize) -> u8 {
        const HEADER: usize = RECORDS + RECORD_HEADER_LEN;
        const FINISH: usize = HEADER + HISTORY;
        match at {
            ..RECORDS => SNAPSHOT[at],
            RECORDS..HEADER => {
                let [a, b, c, d] = (HISTORY as u32).to_le_bytes();
                [4, 0, a, b, c, d, 0, 0, 0, 0][at - RECORDS]
            }
            HEADER..FINISH => match at - HEADER {
                i if i / 8 % 5 == 0 => (i / 40 % 251) as u8,
                i => b"history "[i % 8],
            },
            FINISH..LIVE_AT => SNAPSHOT[RECORDS + at - FINISH],
            _ => LIVE[at - LIVE_AT],
        }
    }

    /// Where the history starts.
    fn history_start() -> usize {
        let mut at = 10;
        loop {
            let len = u32::from_le_bytes(SNAPSHOT[at + 2..at + 6].try_into().unwrap());
            let tag = u16::from(SNAPSHOT[at]);
            at += RECORD_HEADER_LEN + len as usize;
            if tag == TAG_READY {
                return at;
            }
        }
    }

    /// Feeds a decoder `step` bytes at a time, and `check`s each byte of its output. Returns the
    /// lengths of the output and of the dropped history.
    fn receive(
        frames: impl Iterator<Item = impl AsRef<[u8]>>,
        step: usize,
        inflater: Option<Inflater>,
        check: impl Fn(usize) -> u8,
    ) -> Result<(usize, usize), WsError> {
        let mut decoder = WsDecoder::new(1024);
        decoder.set_rex_output(RexOutput::new(inflater));
        let mut len = 0;
        for frame in frames {
            for bytes in frame.as_ref().chunks(step) {
                decoder.push_bytes(bytes);
                while let Some(event) = decoder.next_stream_event()? {
                    let WsMessage::Binary(chunk) = event else {
                        panic!("{event:?}");
                    };
                    assert!(!chunk.is_empty() && chunk.len() <= MAX_CHUNK + RECORD_HEADER_LEN);
                    for byte in chunk {
                        assert_eq!(byte, check(len), "byte {len} of the output");
                        len += 1;
                    }
                }
            }
        }
        Ok((len, decoder.rex_output().unwrap().dropped()))
    }

    fn frame(payload: &[u8]) -> Vec<u8> {
        let mut frame = alloc::vec![0x82, 126];
        frame.extend_from_slice(&u16::try_from(payload.len()).unwrap().to_be_bytes());
        frame.extend_from_slice(payload);
        frame
    }

    /// The output that the stream should have at `at`, followed by `more`.
    fn expected(more: &[u8]) -> impl Fn(usize) -> u8 {
        let (start, dropped) = (history_start(), dropped());
        move |at| match at {
            _ if at < start => stream(at),
            _ if at + dropped < LIVE_AT + LIVE.len() => stream(at + dropped),
            _ => more[at + dropped - LIVE_AT - LIVE.len()],
        }
    }

    fn dropped() -> usize {
        LIVE_AT - RECORD_HEADER_LEN - history_start()
    }

    fn history_is_dropped_however_the_stream_is_cut() {
        let end = LIVE_AT + LIVE.len();
        for (message, step) in [(65535, 2048), (997, 1500), (30_000, 13)] {
            let frames = (0..end).step_by(message).map(|start| {
                frame(&(start..end.min(start + message)).map(stream).collect::<Vec<u8>>())
            });
            let got = receive(frames, step, None, expected(b"")).unwrap();
            assert_eq!(got, (end - dropped(), dropped()), "{message}, {step}");
        }
    }

    fn compressed_messages_give_the_same_output() {
        // Small messages are not compressed, and one may come in several frames. This is "hello"
        // in a fixed block, with the frame at the end.
        let hello = [0x42, 3, 0xCA, 0x48, 0xCD, 0x00, 3, 0xC9, 0xC9, 0x07, 0x80, 1, 0x00];
        let more = [&frame(b"more")[..], &hello, &frame(b"!")].concat();
        let end = LIVE_AT + LIVE.len() + b"morehello!".len();
        for step in [2048, 1500, 17] {
            let frames = [COMPRESSED, &more].into_iter();
            let got = receive(frames, step, Inflater::new(), expected(b"morehello!")).unwrap();
            assert_eq!(got, (end - dropped(), dropped()), "{step}");
        }
    }

    fn damaged_messages_end_the_stream() {
        // A block of a type that does not exist.
        let damaged = [0xC2, 4, 0xFF, 0xFF, 0xFF, 0xFF];
        let got = receive([damaged].iter(), 2048, Inflater::new(), |_| 0);
        assert_eq!(got, Err(WsError::Protocol));
        // Compressed although we did not offer that.
        let got = receive([COMPRESSED].iter(), 2048, None, |_| 0);
        assert_eq!(got, Err(WsError::Protocol));
    }

    fn other_streams_pass_unchanged() {
        let text = b"This is not a snapshot, so the app has to say what is wrong.";
        let got = receive([frame(text)].iter(), 9, None, |at| text[at]);
        assert_eq!(got, Ok((text.len(), 0)));
    }

    fn pixels_of_images_are_kept() {
        let mut stream = ENVELOPE.to_vec();
        let mut expected = stream.clone();
        let mut dropped = 0;
        // The list of images comes before READY, and is kept like all that is there.
        for (tag, len) in [(1_u16, 40), (3, 3000), (8, 150), (5, 0), (3, 500), (9, 5000), (4, 6), (9, 0), (10, 70), (6, 0)] {
            let mut record = tag.to_le_bytes().to_vec();
            record.extend_from_slice(&(len as u32).to_le_bytes());
            record.resize(RECORD_HEADER_LEN, 0);
            record.extend((0..len).map(|i| (i * 7 + usize::from(tag)) as u8));
            stream.extend_from_slice(&record);
            if matches!((tag, len), (3, 500) | (4 | 10, _)) {
                dropped += record.len();
            } else {
                expected.extend_from_slice(&record);
            }
        }
        for bytes in [&mut stream, &mut expected] {
            bytes.extend_from_slice(LIVE);
        }
        for step in [1, 7, 1500, 10_000] {
            let got = receive([frame(&stream)].iter(), step, None, |at| expected[at]);
            assert_eq!(got, Ok((expected.len(), dropped)), "{step}");
        }
    }
}
