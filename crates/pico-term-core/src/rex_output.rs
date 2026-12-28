//! What comes from a `rex.data.terminal.v1` stream, on its way from the WebSocket to the app:
//! decompresses it (RFC 7692), and drops the history right there. The history comes between the
//! screen and the live output and cannot be left out, but it can be megabytes, and the app would
//! only throw it away.

use core::ops::Range;

use miniz_oxide::inflate::TINFLStatus;
use miniz_oxide::inflate::core::inflate_flags::TINFL_FLAG_HAS_MORE_INPUT;
use miniz_oxide::inflate::core::{DecompressorOxide, decompress};

use crate::psram::PsramStore;
use crate::snapshot_fit::{TAG_FINISH, TAG_READY};
use crate::snapshot_stream::{ENVELOPE, RECORD_HEADER_LEN};
use crate::stage::{Held, Space};

/// Rex refers back this far, and does not take a smaller limit.
const WINDOW: usize = 32 * 1024;
/// Each message ends with this, which is not sent.
const MESSAGE_TAIL: [u8; 4] = [0, 0, 0xFF, 0xFF];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Damaged;

/// The memory of an [`Inflater`].
pub trait InflaterMemory {
    /// Does something with the state and the window.
    fn with<R>(&mut self, work: impl FnOnce(&mut DecompressorOxide, &mut [u8; WINDOW]) -> R) -> R;
}

impl<P: PsramStore, const USERS: usize> InflaterMemory
    for Held<'_, DecompressorOxide, [u8; WINDOW], P, USERS>
{
    fn with<R>(&mut self, work: impl FnOnce(&mut DecompressorOxide, &mut [u8; WINDOW]) -> R) -> R {
        self.with(work)
    }
}

/// The space that an [`Inflater`] takes.
pub const INFLATER_BYTES: usize = size_of::<DecompressorOxide>().next_multiple_of(16) + WINDOW;

pub struct Inflater<M> {
    memory: M,
    /// Where in the window the next output goes.
    at: usize,
    /// The last block of the message is over.
    done: bool,
}

/// On a [`Stage`](crate::stage::Stage).
pub type StagedMemory<'s, P, const USERS: usize> =
    Held<'s, DecompressorOxide, [u8; WINDOW], P, USERS>;

impl<'s, P: PsramStore, const USERS: usize> Inflater<StagedMemory<'s, P, USERS>> {
    /// Returns `None` if the space is too small.
    #[must_use]
    #[expect(clippy::large_stack_arrays, reason = "`hold` makes it in the space")]
    pub fn new(space: Space<'s, P, USERS>) -> Option<Self> {
        let memory = space.hold(DecompressorOxide::new, || [0; WINDOW])?;
        Some(Self { memory, at: 0, done: false })
    }

    /// Waits until its memory can be used.
    pub async fn ready(&self) {
        self.memory.ready().await;
    }
}

impl<M: InflaterMemory> Inflater<M> {
    /// Whether that was all, and what comes next is not compressed.
    #[must_use]
    pub const fn is_done(&self) -> bool {
        self.done
    }

    /// Does something with what [`Self::inflate`] made, until that is called again.
    pub fn with_output<R>(&mut self, range: Range<usize>, work: impl FnOnce(&[u8]) -> R) -> R {
        self.memory.with(|_, window| work(&window[range]))
    }

    /// Decompresses some of `input`. Returns how much of it, and where in the window the output is.
    ///
    /// # Errors
    /// If the input is damaged.
    pub fn inflate(&mut self, input: &[u8]) -> Result<(usize, Range<usize>), Damaged> {
        if self.done {
            return Ok((input.len(), 0..0));
        }
        let start = self.at;
        let (status, read, written) = self.memory.with(|state, window| {
            decompress(state, input, window, start, TINFL_FLAG_HAS_MORE_INPUT)
        });
        match status {
            TINFLStatus::Done => self.done = true,
            TINFLStatus::NeedsMoreInput | TINFLStatus::HasMoreOutput => {}
            _ => return Err(Damaged),
        }
        self.at = (start + written) % WINDOW;
        Ok((read, start..start + written))
    }

    fn end_message(&mut self) {
        self.memory.with(|state, _| state.init());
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

/// Where output goes.
pub struct Out<'a> {
    room: usize,
    put: &'a mut dyn FnMut(&[u8]),
}

impl<'a> Out<'a> {
    /// `put` gets at most `room` bytes.
    pub fn new(room: usize, put: &'a mut dyn FnMut(&[u8])) -> Self {
        Self { room, put }
    }

    /// Whether the header of a record may not fit any more, which comes in one piece.
    #[must_use]
    pub const fn is_full(&self) -> bool {
        self.room < RECORD_HEADER_LEN
    }

    fn put(&mut self, bytes: &[u8]) {
        self.room -= bytes.len();
        (self.put)(bytes);
    }
}

/// Takes the history out of a stream that starts with a snapshot.
struct HistoryDropper {
    stage: Stage,
    header: [u8; RECORD_HEADER_LEN],
    header_len: usize,
    /// What is left of the record.
    body: usize,
    dropped: usize,
}

impl HistoryDropper {
    const fn new() -> Self {
        Self {
            stage: Stage::Envelope,
            header: [0; RECORD_HEADER_LEN],
            header_len: 0,
            body: 0,
            dropped: 0,
        }
    }

    /// Moves to `out` what the app should get of `input`, until it is full. Returns how much of `input`
    /// that was.
    fn pass(&mut self, input: &[u8], out: &mut Out<'_>) -> usize {
        let mut rest = input;
        while !rest.is_empty() && !out.is_full() {
            let room = out.room;
            if matches!(self.stage, Stage::Live) {
                let (now, later) = rest.split_at(rest.len().min(room));
                out.put(now);
                rest = later;
                continue;
            }
            if self.body > 0 {
                let mut n = rest.len().min(self.body);
                if matches!(self.stage, Stage::History) {
                    self.dropped += n;
                } else {
                    n = n.min(room);
                    out.put(&rest[..n]);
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
                    match (tag, &self.stage) {
                        (TAG_FINISH, _) => self.stage = Stage::Live,
                        (TAG_READY, _) => self.stage = Stage::Ready,
                        (_, Stage::History) => {
                            self.dropped += RECORD_HEADER_LEN;
                            continue;
                        }
                        _ => {}
                    }
                }
            }
            out.put(&self.header);
        }
        input.len() - rest.len()
    }
}

pub struct RexOutput<M> {
    /// `None` if the server does not compress.
    inflater: Option<Inflater<M>>,
    filter: HistoryDropper,
    /// Decompressed and not taken yet, in the window.
    inflated: Range<usize>,
    /// The inflater may have more.
    has_more: bool,
    /// How much it got of [`MESSAGE_TAIL`], if it got all of the message.
    tail: Option<usize>,
}

impl<M: InflaterMemory> RexOutput<M> {
    #[must_use]
    pub const fn new(inflater: Option<Inflater<M>>) -> Self {
        Self {
            inflater,
            filter: HistoryDropper::new(),
            inflated: 0..0,
            has_more: false,
            tail: None,
        }
    }

    /// `None` if the server does not compress.
    #[must_use]
    pub const fn inflater(&self) -> Option<&Inflater<M>> {
        self.inflater.as_ref()
    }

    /// Bytes of history that were dropped so far.
    #[must_use]
    pub const fn dropped(&self) -> usize {
        self.filter.dropped
    }

    /// Takes the next part of a message, after [`Self::go_on`]. Returns how much of it, which is all
    /// unless `out` is full or [`Self::go_on`] has to come first.
    ///
    /// # Errors
    /// If the stream is damaged.
    pub fn take(
        &mut self,
        part: &[u8],
        compressed: bool,
        out: &mut Out<'_>,
    ) -> Result<usize, Damaged> {
        if !compressed {
            return Ok(self.filter.pass(part, out));
        }
        let inflater = self.inflater.as_mut().ok_or(Damaged)?;
        let (read, output) = inflater.inflate(part)?;
        if read == 0 && output.is_empty() && !part.is_empty() {
            return Err(Damaged);
        }
        (self.inflated, self.has_more) = (output, true);
        Ok(read)
    }

    /// The message, which was compressed, is over.
    pub const fn end_message(&mut self) {
        (self.tail, self.has_more) = (Some(0), true);
    }

    /// Moves to `out` what is left, until it is full.
    ///
    /// # Errors
    /// If the stream is damaged.
    pub fn go_on(&mut self, out: &mut Out<'_>) -> Result<(), Damaged> {
        while self.has_more && !out.is_full() {
            let inflater = self.inflater.as_mut().ok_or(Damaged)?;
            if !self.inflated.is_empty() {
                let filter = &mut self.filter;
                self.inflated.start +=
                    inflater.with_output(self.inflated.clone(), |output| filter.pass(output, out));
                continue;
            }
            let input = &MESSAGE_TAIL[self.tail.unwrap_or(MESSAGE_TAIL.len())..];
            let (read, output) = inflater.inflate(input)?;
            self.tail = self.tail.map(|tail| tail + read);
            if read == 0 && output.is_empty() {
                if !input.is_empty() {
                    return Err(Damaged);
                }
                if self.tail.take().is_some() {
                    inflater.end_message();
                }
                self.has_more = false;
            }
            self.inflated = output;
        }
        Ok(())
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
#[expect(unsafe_code, reason = "the window would not fit on the stack")]
pub mod tests {
    use alloc::boxed::Box;
    use alloc::vec::Vec;

    use super::*;
    use crate::ws::{StreamEvent, WsDecoder, WsError};
    use pico_term_vt::num::{to_u8, to_u32};
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        history_is_dropped_however_the_stream_is_cut,
        compressed_messages_give_the_same_output,
        damaged_messages_end_the_stream,
        other_streams_pass_unchanged,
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
                let [a, b, c, d] = to_u32(HISTORY).to_le_bytes();
                [4, 0, a, b, c, d, 0, 0, 0, 0][at - RECORDS]
            }
            HEADER..FINISH => match at - HEADER {
                i if i / 8 % 5 == 0 => to_u8(i / 40 % 251),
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

    /// On the heap.
    pub struct Boxed(Box<(DecompressorOxide, [u8; WINDOW])>);

    impl InflaterMemory for Boxed {
        fn with<R>(
            &mut self,
            work: impl FnOnce(&mut DecompressorOxide, &mut [u8; WINDOW]) -> R,
        ) -> R {
            let (state, window) = &mut *self.0;
            work(state, window)
        }
    }

    #[must_use]
    pub fn inflater() -> Inflater<Boxed> {
        let mut memory = Box::<(DecompressorOxide, [u8; WINDOW])>::new_uninit();
        // SAFETY: both are written, right there.
        let memory = unsafe {
            let at = memory.as_mut_ptr();
            (&raw mut (*at).0).write(DecompressorOxide::new());
            (&raw mut (*at).1).write_bytes(0, 1);
            memory.assume_init()
        };
        Inflater { memory: Boxed(memory), at: 0, done: false }
    }

    /// Feeds a decoder `step` bytes at a time, and `check`s each byte of its output. Returns the
    /// lengths of the output and of the dropped history.
    fn receive(
        frames: impl Iterator<Item = impl AsRef<[u8]>>,
        step: usize,
        inflater: Option<Inflater<Boxed>>,
        check: impl Fn(usize) -> u8,
    ) -> Result<(usize, usize), WsError> {
        let mut decoder = WsDecoder::new();
        let mut output = RexOutput::new(inflater);
        let mut len = 0;
        // As much as the app takes, or little.
        let room = if step % 2 == 0 { 2048 } else { RECORD_HEADER_LEN + 3 };
        for frame in frames {
            for mut bytes in frame.as_ref().chunks(step) {
                loop {
                    let start = len;
                    let mut put = |chunk: &[u8]| {
                        for &byte in chunk {
                            assert_eq!(byte, check(len), "byte {len} of the output");
                            len += 1;
                        }
                    };
                    let mut out = Out::new(room, &mut put);
                    let event = decoder.next_output(&mut output, &mut bytes, &mut out)?;
                    assert!(len - start <= room);
                    match event {
                        None => break,
                        Some(StreamEvent::Full) => assert!(len > start),
                        Some(event) => panic!("{event:?}"),
                    }
                }
                assert_eq!(bytes, b"");
            }
        }
        Ok((len, output.dropped()))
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
            let got = receive(frames, step, Some(inflater()), expected(b"morehello!")).unwrap();
            assert_eq!(got, (end - dropped(), dropped()), "{step}");
        }
    }

    fn damaged_messages_end_the_stream() {
        // A block of a type that does not exist.
        let damaged = [0xC2, 4, 0xFF, 0xFF, 0xFF, 0xFF];
        let got = receive([damaged].iter(), 2048, Some(inflater()), |_| 0);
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
}
