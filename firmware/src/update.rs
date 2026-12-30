//! Downloads from GitHub: dictionaries to the SD card, and the newest release of the firmware, which
//! [`download`] puts into the PSRAM, and [`install`] from there into the flash.
//!
//! There is no room for two of them in the flash, so what runs is overwritten. The first sector is
//! erased first and written last: without it the boot ROM finds nothing to start, and waits for a
//! UF2 file over USB, as with BOOTSEL held down. So if the power fails on the way, that is all it
//! takes to repair it.

use core::cell::RefCell;
use core::hint::black_box;
use core::num::NonZeroUsize;
use core::pin::pin;
use core::ptr::read_volatile;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering, compiler_fence};

use embassy_futures::select::{Either, select};
use embassy_net::IpEndpoint;
use embassy_net::dns::DnsQueryType;
use embassy_rp::flash::{Blocking, Flash};
use embassy_rp::peripherals::FLASH;
use embassy_rp::{pac, rom_data};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use embedded_io_async::{Read, Write};
use embedded_tls::{TlsConfig, TlsConnection, TlsContext, TlsError};
use heapless::String;
use pico_term_core::fixed::{Line, cut};
use pico_term_core::http::{HeadReader, MAX_LINE, Url, release_tag};
use pico_term_core::ime::{DictFile, DictWriter};
use pico_term_core::key::Key;
use pico_term_core::psram::PsramStore;
use pico_term_core::renderer::{SCREEN_W, StripRenderer};
use pico_term_core::splash::{self, Name, Paint};
use pico_term_core::text;
use pico_term_core::update::{
    CRC_START, FLASH_BYTES, Firmware, INFO_LEN, Receiver, SECTOR, Sector, Target, Unpacker,
    UpdateError, crc, crc_step, firmware_info,
};
use pico_term_vt::num::to_u32;
use tailfeather::control::tls::{
    RsaWorkspace, Suite, TLS_READ_BUFFER, TLS_WRITE_BUFFER, VerifyingProvider,
};

use crate::core1::LastTurn;
use crate::display::{DMA_CHANNEL, DSS_8BIT, DSS_16BIT, PicoCalcDisplay, pixel_transfer};
use crate::net::{DialError, Dialer, Socket};
use crate::psram::{READ_CHUNK, ram_psram_read};
use crate::random::Rng;
use crate::screens::now_ms;
use crate::sdcard::SdCardStorage;
use crate::tailscale::{self, WallClock};
use crate::{core1, keyboard};

/// `scripts/build-uf2.sh` says which commit this is.
pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), " (", env!("PICO_TERM_BUILD"), ")");

#[expect(unsafe_code, reason = "the linker has to put it there")]
#[unsafe(link_section = ".boot_info")]
#[used]
static INFO: [u8; INFO_LEN] = firmware_info(VERSION);

/// The newest release. Another address is for tests.
const LATEST: &str = match option_env!("UPDATE_URL") {
    Some(url) => url,
    None => "https://github.com/aliez-ren/pico-term/releases/latest/download/pico-term.uf2.gz",
};
/// Where the dictionaries are that this version knows. The number is that of their format. Another address
/// is for tests.
const DICTIONARIES: &str = match option_env!("DICTIONARIES_URL") {
    Some(url) => url,
    None => "https://github.com/aliez-ren/pico-term/releases/download/dict-1",
};
/// The page around the emulator has them, too, as a browser may not get them from GitHub.
const DICTIONARIES_OF_PAGE: &str = "http://100.100.100.100:81";
/// The tag of the release that this is, if .github/workflows/firmware.yml built it for one.
const RELEASE: Option<&str> = option_env!("PICO_TERM_RELEASE");
/// GitHub needs two: to the newest release, and to where its files are.
const MAX_REDIRECTS: usize = 4;

/// How far a download is.
pub enum Step<'a> {
    /// This version was found.
    Found(&'a str),
    /// So many bytes of so many came.
    Got(usize, usize),
}

/// For one connection after the other, and what comes of them.
pub struct Buffers {
    url: Address,
    link: LinkBuffers,
    sector: [u8; SECTOR],
    pub firmware: Firmware,
}

struct LinkBuffers {
    rsa: RsaWorkspace,
    rx: [u8; TLS_READ_BUFFER],
    tx: [u8; TLS_WRITE_BUFFER],
    head: HeadReader,
}

impl Buffers {
    #[expect(clippy::large_stack_arrays, reason = "it is made in the room")]
    pub const fn new() -> Self {
        Self {
            url: Address::new(),
            link: LinkBuffers {
                rsa: RsaWorkspace::new(),
                rx: [0; TLS_READ_BUFFER],
                tx: [0; TLS_WRITE_BUFFER],
                head: HeadReader::new(),
            },
            sector: [0; SECTOR],
            firmware: Firmware::EMPTY,
        }
    }
}

type Address = String<MAX_LINE>;

/// Reads the newest release from GitHub into the PSRAM, unless it is what runs. The `buffers` say then what
/// it is.
pub async fn download<P: PsramStore>(
    dialer: Dialer,
    psram: &mut P,
    buffers: &mut Buffers,
    progress: &mut dyn FnMut(&Step<'_>),
) -> Result<(), Line> {
    if psram.capacity() < FLASH_BYTES {
        return Err(text::NEEDS_PSRAM.into());
    }
    let Buffers { url, link, sector, firmware } = buffers;
    let mut receiver = Receiver::new(psram, firmware, sector);
    *url = cut(LATEST);
    let is_complete = fetch(dialer, url, link, &mut receiver, progress).await?;
    if is_complete { Ok(()) } else { Err(text::UPDATE_STOPPED.into()) }
}

/// Puts a dictionary on the card. Returns whether it is there, or else the user stopped that.
pub async fn download_dictionary(
    dialer: Dialer,
    sd: &RefCell<SdCardStorage>,
    file: DictFile,
    is_web: bool,
    buffers: &mut Buffers,
    progress: &mut dyn FnMut(&Step<'_>),
) -> Result<bool, Line> {
    if !sd.borrow_mut().start_dictionary(file) {
        return Err(text::CARD_FAILED.into());
    }
    let folder = if is_web { DICTIONARIES_OF_PAGE } else { DICTIONARIES };
    let Buffers { url, link, sector, .. } = buffers;
    *url = cut(format_args!("{folder}/{}.gz", file.name()));
    let write = |at, bytes: &[u8]| sd.borrow_mut().write_dictionary_at(at, bytes);
    let mut writer = DictWriter::new(file, sector, write);
    let result = fetch(dialer, url, link, &mut writer, progress).await;
    let is_complete = matches!(result, Ok(true));
    if sd.borrow_mut().end_dictionary(file, is_complete) == is_complete {
        result
    } else {
        Err(text::CARD_FAILED.into())
    }
}

/// Reads the file at `url` into `target`. Returns whether it is complete, or else the user stopped that.
/// Not generic, as its frame on the stack would have all of it twice.
async fn fetch(
    dialer: Dialer,
    url: &mut Address,
    buffers: &mut LinkBuffers,
    target: &mut dyn Target,
    progress: &mut dyn FnMut(&Step<'_>),
) -> Result<bool, Line> {
    let work = async {
        let is_safe = is_safe(url);
        if is_safe {
            tailscale::need_clock(dialer.stack).await?;
        }
        let mut target = Some(target);
        for _ in 0..=MAX_REDIRECTS {
            if get(dialer, url, buffers, &mut target, progress).await? {
                return Ok(true);
            }
            let moved = buffers.head.head.location.as_ref();
            // Nobody in between may choose the file.
            let moved = moved.filter(|to| !is_safe || self::is_safe(to));
            url.clone_from(moved.ok_or(text::GITHUB_UNEXPECTED)?);
            if let Some(tag) = release_tag(url) {
                if RELEASE == Some(tag) {
                    return Err(text::runs_already(VERSION));
                }
                progress(&Step::Found(tag));
            }
        }
        Err(text::GITHUB_UNEXPECTED.into())
    };
    let stop = async {
        while keyboard::try_poll_key() != Some(Key::Esc) {
            Timer::after_millis(20).await;
        }
    };
    match select(pin!(work), stop).await {
        Either::First(result) => result,
        Either::Second(()) => Ok(false),
    }
}

fn is_safe(url: &str) -> bool {
    Url::parse(url).is_some_and(|url| url.is_safe)
}

/// A connection to a server.
enum Link<'a> {
    Tls(TlsConnection<'a, Socket, Suite>),
    Plain(Socket, &'a mut [u8]),
}

impl Link<'_> {
    /// Nothing may be sent before, with [`Self::Tls`].
    async fn open(&mut self, host: &str, rsa: &mut RsaWorkspace) -> Result<(), Line> {
        let Self::Tls(tls) = self else {
            return Ok(());
        };
        // The servers with the files have RSA certificates.
        let config = TlsConfig::new().with_server_name(host).enable_rsa_signatures();
        let trust = VerifyingProvider::<_, WallClock>::new(Rng, None, rsa);
        let context = TlsContext::new(&config, trust);
        match with_timeout(Duration::from_secs(20), tls.open(context)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(
                TlsError::InvalidCertificate
                | TlsError::InvalidCertificateEntry
                | TlsError::InvalidSignature
                | TlsError::InvalidSignatureScheme,
            )) => Err(text::NOT_TRUSTED.into()),
            Ok(Err(_)) => Err(text::CONNECTION_WAS_LOST.into()),
            Err(_) => Err(text::GITHUB_NO_ANSWER.into()),
        }
    }

    async fn send(&mut self, parts: &[&str]) -> Result<(), Line> {
        for part in parts {
            let sent = match self {
                Self::Tls(tls) => tls.write_all(part.as_bytes()).await.is_ok(),
                Self::Plain(socket, _) => socket.write_all(part.as_bytes()).await.is_ok(),
            };
            if !sent {
                return Err(text::CONNECTION_WAS_LOST.into());
            }
        }
        let flushed = match self {
            Self::Tls(tls) => tls.flush().await.is_ok(),
            Self::Plain(socket, _) => socket.flush().await.is_ok(),
        };
        if flushed { Ok(()) } else { Err(text::CONNECTION_WAS_LOST.into()) }
    }

    /// Waits for more, and has `take` use it.
    async fn receive(
        &mut self,
        take: &mut impl FnMut(&[u8]) -> Result<Got, Line>,
    ) -> Result<Got, Line> {
        let more = async {
            match self {
                Self::Tls(tls) => {
                    let mut read = tls.read_buffered().await.ok()?;
                    Some(read.pop_all()).filter(|bytes| !bytes.is_empty()).map(take)
                }
                Self::Plain(socket, buffer) => {
                    let len = socket.read(buffer).await.ok().filter(|len| *len > 0)?;
                    Some(take(&buffer[..len]))
                }
            }
        };
        let more = with_timeout(Duration::from_secs(20), more).await;
        more.map_err(|_| text::SERVER_STOPPED_SENDING)?.ok_or(text::CONNECTION_WAS_LOST)?
    }
}

/// What came of a part of the answer.
enum Got {
    More,
    All,
    Moved,
}

/// Asks for `url`, and puts it into the `target` if it is a file. Returns whether it is, or else the head says
/// where it is now.
async fn get(
    dialer: Dialer,
    url: &str,
    buffers: &mut LinkBuffers,
    target: &mut Option<&mut dyn Target>,
    progress: &mut dyn FnMut(&Step<'_>),
) -> Result<bool, Line> {
    let url = Url::parse(url).ok_or(text::GITHUB_UNEXPECTED)?;
    let query = dialer.stack.dns_query(url.host, DnsQueryType::A);
    let addresses = with_timeout(Duration::from_secs(10), query).await;
    let address = addresses.ok().and_then(Result::ok).and_then(|found| found.first().copied());
    let address = address.ok_or(text::GITHUB_NO_ADDRESS)?;
    let socket = dialer.dial_alone(IpEndpoint::new(address, url.port)).await;
    let socket = socket.map_err(|error| match error {
        DialError::NoMemory => text::NOT_ENOUGH_MEMORY.into(),
        DialError::Timeout | DialError::Refused => text::GITHUB_NO_ANSWER.into(),
        DialError::Tailscale(error) => error,
    })?;
    let LinkBuffers { rsa, rx, tx, head } = buffers;
    let mut link = if url.is_safe {
        Link::Tls(TlsConnection::new(socket, rx, tx))
    } else {
        Link::Plain(socket, rx)
    };
    link.open(url.host, rsa).await?;
    link.send(&url.request()).await?;

    head.clear();
    // Once the file begins.
    let mut unpacker = None;
    let (mut done, mut total) = (0, 0);
    let mut take = |mut bytes: &[u8]| {
        if unpacker.is_none() {
            let answer = head.push(bytes).map_err(|_| text::GITHUB_UNEXPECTED)?;
            let Some(rest) = answer else { return Ok(Got::More) };
            match (head.head.status, &head.head.location) {
                (200, _) => {
                    let inflater = dialer.stage.inflater().ok_or(text::NOT_ENOUGH_MEMORY)?;
                    unpacker = target.take().map(|target| Unpacker::new(inflater, target));
                    total = head.head.length.ok_or(text::GITHUB_UNEXPECTED)?;
                }
                (301 | 302 | 303 | 307 | 308, Some(_)) => return Ok(Got::Moved),
                (404, _) => return Err(text::NO_RELEASE.into()),
                (status, _) => return Err(text::github_answers(status)),
            }
            bytes = rest;
        }
        if let Some(unpacker) = &mut unpacker {
            unpacker.push(bytes).map_err(UpdateError::message)?;
            done += bytes.len();
            progress(&Step::Got(done, total));
        }
        if let Some(unpacker) = unpacker.take_if(|unpacker| unpacker.is_complete()) {
            unpacker.finish().map_err(UpdateError::message)?;
            return Ok(Got::All);
        }
        Ok(Got::More)
    };
    loop {
        match link.receive(&mut take).await? {
            Got::More => {}
            Got::All => return Ok(true),
            Got::Moved => return Ok(false),
        }
    }
}

/// The flash, to read it.
pub type InstalledFlash = Flash<'static, FLASH, Blocking, FLASH_BYTES>;

impl Buffers {
    /// Leaves out the sectors that are in the flash already, but for the first one. Returns how many are
    /// not.
    pub fn leave_out(&mut self, flash: &mut InstalledFlash) -> usize {
        let Self { sector: installed, firmware, .. } = self;
        let mut new = 0;
        firmware.sectors.retain(|sector| {
            let at = sector.index * to_u32(SECTOR);
            let is_new =
                flash.blocking_read(at, installed).is_err() || crc(installed) != sector.crc;
            new += usize::from(is_new);
            is_new || sector.index == 0
        });
        new
    }
}

/// The flash without its cache.
const FLASH_UNCACHED: usize = 0x1400_0000;
/// What the flash erases almost as fast as one sector.
const BLOCK_SECTORS: usize = 16;

/// Everything [`write_flash`] needs, as it cannot look anything up.
struct Plan<'a> {
    /// Written last.
    first: Sector,
    others: &'a [Sector],
    /// Of all of them. Not 0, as dividing by that would panic, which is in the flash.
    count: NonZeroUsize,
    buf: &'a mut [u8; SECTOR],
    connect: unsafe extern "C" fn(),
    exit_xip: unsafe extern "C" fn(),
    erase: unsafe extern "C" fn(u32, usize, u32, u8),
    program: unsafe extern "C" fn(u32, *const u8, usize),
    flush_cache: unsafe extern "C" fn(),
    enter_xip: unsafe extern "C" fn(),
    reboot: Reboot,
}

type Reboot = extern "C" fn(u32, u32, u32, u32) -> i32;

/// Writes the sectors from the PSRAM to the flash, and restarts. Core 1 shows how far it is, on the start
/// screen that is there.
#[expect(unsafe_code, reason = "it stops all else that `write_flash` wants stopped")]
pub fn install(
    buffers: &mut Buffers,
    renderer: &StripRenderer,
    display: &mut PicoCalcDisplay,
    turn: LastTurn,
) -> ! {
    /// This much is enough to start it.
    const START: Duration = Duration::from_millis(100);

    let Buffers { sector: buf, firmware, .. } = buffers;
    // `Unpacker::finish` saw to it that there is a first one.
    let (first, others) = firmware.sectors.split_first().expect("a firmware");
    let mut plan = Plan {
        first: *first,
        others,
        count: NonZeroUsize::MIN.saturating_add(others.len()),
        buf,
        connect: rom_data::connect_internal_flash::ptr(),
        exit_xip: rom_data::flash_exit_xip::ptr(),
        erase: rom_data::flash_range_erase::ptr(),
        program: rom_data::flash_range_program::ptr(),
        flush_cache: rom_data::flash_flush_cache::ptr(),
        enter_xip: rom_data::flash_enter_cmd_xip::ptr(),
        reboot: rom_data::reboot::ptr(),
    };
    display.finish();
    let mut paint = Paint::EMPTY;
    let (name, font) = (renderer.splash_name().in_ram(&mut paint), renderer.font());
    let mut show = Show {
        left: (SCREEN_W - name.width()) / 2,
        top: renderer.splash_top() * font.line_h(),
        line_h: font.line_h(),
        name,
        ms: now_ms(),
        lines: [[0; splash::MAX_WIDTH]; 2],
        red: 0xE9A6,
    };
    // SAFETY: `play` takes such a `Show`, and this one stays, as this function never returns.
    unsafe { core1::give_to(turn, play, (&raw mut show).cast()) };
    let started = Instant::now();
    while !IS_IN_RAM.load(Ordering::Acquire) {
        // The old firmware is still there then.
        assert!(started.elapsed() < START, "Core 1 does not start");
    }
    cortex_m::interrupt::disable();
    // SAFETY: nothing else runs any more that could need the flash: here because of the line above, and
    // Core 1 has all that it still does in RAM.
    unsafe { write_flash(&mut plan) }
}

/// From here on nothing may touch the flash but the ROM. All of this is in RAM, and calls only what
/// is there, too; `scripts/build-uf2.sh` checks that. So nothing that could panic.
///
/// # Safety
/// Interrupts have to be off, and Core 1 may not need the flash.
#[expect(
    unsafe_code,
    reason = "in RAM and with a name for `scripts/build-uf2.sh`, which checks it"
)]
#[unsafe(link_section = ".data.ram_func")]
#[unsafe(no_mangle)]
#[inline(never)]
unsafe extern "Rust" fn write_flash(plan: &mut Plan) -> ! {
    const ERASE_64K: u8 = 0xD8;
    // Unknown to the compiler, which would otherwise write out the loops, in RAM that is scarce.
    let (load_tries, write_tries, size) = (black_box(8), black_box(3), black_box(SECTOR));
    let mut erased_until = 0;
    let mut at = 0;
    // SAFETY: as the boot ROM wants it: the flash is connected and left its mode for reading before
    // it is erased or written, always whole sectors, and is made readable again before it is read.
    // The caller has made sure that nobody else needs it.
    unsafe {
        (plan.connect)();
        (plan.exit_xip)();
        (plan.erase)(0, SECTOR, 1 << 31, 0);
        loop {
            let other = plan.others.get(at);
            let sector = other.unwrap_or(&plan.first);
            let index = sector.index as usize;
            let offset = index * SECTOR;
            // Read again if it did not arrive as it should.
            let mut tries = 0;
            while ram_load(offset, plan.buf) != sector.crc {
                tries += 1;
                if tries == load_tries {
                    ram_give_up(plan.reboot);
                }
            }
            if other.is_some() && index >= erased_until {
                let last = plan.others.get(at + BLOCK_SECTORS - 1);
                let is_block = index & (BLOCK_SECTORS - 1) == 0
                    && last.is_some_and(|last| last.index as usize == index + BLOCK_SECTORS - 1);
                let sectors = if is_block { BLOCK_SECTORS } else { 1 };
                let block = to_u32(BLOCK_SECTORS * SECTOR);
                (plan.erase)(to_u32(offset), sectors * SECTOR, block, ERASE_64K);
                erased_until = index + sectors;
            }
            tries = 0;
            loop {
                (plan.program)(to_u32(offset), plan.buf.as_ptr(), SECTOR);
                (plan.flush_cache)();
                (plan.enter_xip)();
                let mut crc = CRC_START;
                let mut byte = 0;
                while byte < size {
                    crc =
                        crc_step(crc, read_volatile((FLASH_UNCACHED + offset + byte) as *const u8));
                    byte += 1;
                }
                (plan.connect)();
                (plan.exit_xip)();
                if crc == sector.crc {
                    break;
                }
                tries += 1;
                if tries == write_tries {
                    // Not a firmware that starts, but is not right.
                    (plan.erase)(0, SECTOR, 1 << 31, 0);
                    ram_give_up(plan.reboot);
                }
                (plan.erase)(to_u32(offset), SECTOR, 1 << 31, 0);
            }
            at += 1;
            BAR.store(splash::BAR_W * at / plan.count, Ordering::Relaxed);
            if other.is_none() {
                break;
            }
        }
        (plan.flush_cache)();
    }
    crate::crash::restart()
}

/// Waits for a UF2 file over USB.
#[expect(
    unsafe_code,
    reason = "in RAM and with a name for `scripts/build-uf2.sh`, which checks it"
)]
#[unsafe(link_section = ".data.ram_func")]
#[unsafe(no_mangle)]
#[inline(never)]
extern "C" fn ram_give_up(reboot: Reboot) -> ! {
    const BOOTSEL: u32 = 2;
    const NO_RETURN: u32 = 0x100;
    // In milliseconds. Until then the bar is red.
    const AFTER: u32 = 100;
    BAR.store(BAR_FAILED, Ordering::Relaxed);
    reboot(BOOTSEL | NO_RETURN, AFTER, 0, 0);
    loop {
        cortex_m::asm::nop();
    }
}

/// Reads a sector from the PSRAM, and returns its checksum.
#[expect(
    unsafe_code,
    reason = "in RAM and with a name for `scripts/build-uf2.sh`, which checks it"
)]
#[unsafe(link_section = ".data.ram_func")]
#[unsafe(no_mangle)]
#[inline(never)]
extern "C" fn ram_load(mut from: usize, to: &mut [u8; SECTOR]) -> u32 {
    for chunk in to.chunks_mut(READ_CHUNK) {
        ram_psram_read(from, chunk);
        from += READ_CHUNK;
    }
    to.iter().fold(CRC_START, |crc, byte| crc_step(crc, *byte))
}

/// Has Core 1 do nothing but this.
///
/// # Safety
/// It has to be a [`Show`] that stays, and that nobody else uses.
#[expect(unsafe_code, reason = "it comes from the other core")]
unsafe fn play(show: *mut ()) -> ! {
    // What handles them is in the flash.
    cortex_m::interrupt::disable();
    // SAFETY: the caller promises it.
    ram_show(unsafe { &mut *show.cast::<Show>() })
}

/// So many pixels of the bar are full.
static BAR: AtomicUsize = AtomicUsize::new(0);
/// What [`BAR`] is if there is no hope.
const BAR_FAILED: usize = usize::MAX;
/// Whether Core 1 no longer needs the flash.
static IS_IN_RAM: AtomicBool = AtomicBool::new(false);

/// What Core 1 shows meanwhile, in RAM like all that it refers to.
struct Show<'a> {
    name: Name<'a>,
    /// Of the name.
    left: usize,
    top: usize,
    line_h: usize,
    ms: u32,
    /// The DMA sends one of them while the other one is drawn.
    lines: [[u16; splash::MAX_WIDTH]; 2],
    /// For the bar if there is no hope.
    red: u16,
}

/// Moves the name on the start screen and fills the bar, until the chip restarts. Core 0 does not wait
/// for any of this, so nothing that goes wrong here stops the update.
#[expect(
    unsafe_code,
    reason = "in RAM and with a name for `scripts/build-uf2.sh`, which checks it"
)]
#[unsafe(link_section = ".data.ram_func")]
#[unsafe(no_mangle)]
#[inline(never)]
extern "Rust" fn ram_show(show: &mut Show) -> ! {
    // As in the loops of `write_flash`.
    let (rows, bar_h) = (black_box(splash::ROWS), black_box(splash::BAR_H));
    let clock = pac::TIMER0.timerawl();
    let start = clock.read();
    let mut next = start;
    IS_IN_RAM.store(true, Ordering::Release);
    loop {
        while clock.read().wrapping_sub(next).cast_signed() < 0 {}
        next = next.wrapping_add(splash::FRAME_US);
        let ms = show.ms.wrapping_add(clock.read().wrapping_sub(start) / 1000);
        let width = show.name.width();
        ram_window([show.left, show.top, width, rows * show.line_h]);
        let mut row = 0;
        while row < rows {
            let mut y = 0;
            while y < show.line_h {
                let line = &mut show.lines[y & 1];
                show.name.draw_line(row, y, ms, line);
                ram_pixels(line.as_ptr(), width, false);
                y += 1;
            }
            row += 1;
        }
        ram_window([splash::BAR_X, splash::BAR_Y, splash::BAR_W, bar_h]);
        let done = BAR.load(Ordering::Relaxed);
        let mut y = 0;
        while y < bar_h {
            let line = &mut show.lines[y & 1];
            show.name.draw_bar_line(done, y, ms, line);
            let failed = done == BAR_FAILED;
            let from = if failed { &raw const show.red } else { line.as_ptr() };
            ram_pixels(from, splash::BAR_W, failed);
            y += 1;
        }
    }
}

/// Has the display take the pixels of an area with this left, top, width and height.
#[expect(
    unsafe_code,
    reason = "in RAM and with a name for `scripts/build-uf2.sh`, which checks it"
)]
#[unsafe(link_section = ".data.ram_func")]
#[unsafe(no_mangle)]
#[inline(never)]
extern "Rust" fn ram_window([left, top, width, height]: [usize; 4]) {
    const LCD_CS: u32 = 1 << 13;
    // Off since the last pixels, and on until those that follow this are there.
    ram_sent();
    while pac::SPI1.sr().read().bsy() {}
    ram_word_bits(DSS_8BIT);
    pac::SIO.gpio_out(0).value_set().write_value(LCD_CS);
    cortex_m::asm::delay(10);
    pac::SIO.gpio_out(0).value_clr().write_value(LCD_CS);
    for (command, from, size) in [(0x2A, left, width), (0x2B, top, height)] {
        let to = from + size - 1;
        ram_lcd(false, command);
        ram_lcd(true, to_u32(from >> 8));
        ram_lcd(true, to_u32(from & 0xFF));
        ram_lcd(true, to_u32(to >> 8));
        ram_lcd(true, to_u32(to & 0xFF));
    }
    ram_lcd(false, 0x2C);
    pac::SIO.gpio_out(0).value_set().write_value(LCD_DC);
    ram_word_bits(DSS_16BIT);
}

/// Has the DMA send `count` pixels from `from`, or as many times the one there, once it has sent the last
/// ones.
#[expect(
    unsafe_code,
    reason = "in RAM and with a name for `scripts/build-uf2.sh`, which checks it"
)]
#[unsafe(link_section = ".data.ram_func")]
#[unsafe(no_mangle)]
#[inline(never)]
extern "Rust" fn ram_pixels(from: *const u16, count: usize, is_one: bool) {
    ram_sent();
    let dma = pac::DMA.ch(DMA_CHANNEL);
    // The pixels have to be in memory first.
    cortex_m::asm::dsb();
    dma.read_addr().write_value(to_u32(from.addr()));
    dma.write_addr().write_value(to_u32(pac::SPI1.dr().as_ptr().addr()));
    dma.trans_count().write(|to_send| to_send.set_count(to_u32(count)));
    dma.ctrl_trig().write(|ctrl| pixel_transfer(ctrl, !is_one));
}

/// Waits until the DMA has read all pixels.
#[expect(clippy::inline_always, reason = "code in RAM uses it")]
#[inline(always)]
fn ram_sent() {
    while pac::DMA.ch(DMA_CHANNEL).ctrl_trig().read().busy() {}
    compiler_fence(Ordering::Acquire);
}

/// Sets how many bits the display gets at a time, once it has the last ones.
#[expect(clippy::inline_always, reason = "code in RAM uses it")]
#[inline(always)]
fn ram_word_bits(dss: u8) {
    pac::SPI1.cr1().modify(|cr1| cr1.set_sse(false));
    pac::SPI1.cr0().modify(|cr0| cr0.set_dss(dss));
    pac::SPI1.cr1().modify(|cr1| cr1.set_sse(true));
}

/// High for data, and low for a command.
const LCD_DC: u32 = 1 << 14;

/// Sends a command or a byte of data to the display.
#[expect(
    unsafe_code,
    reason = "in RAM and with a name for `scripts/build-uf2.sh`, which checks it"
)]
#[unsafe(link_section = ".data.ram_func")]
#[unsafe(no_mangle)]
#[inline(never)]
extern "C" fn ram_lcd(is_data: bool, byte: u32) {
    let gpio = pac::SIO.gpio_out(0);
    if is_data { gpio.value_set() } else { gpio.value_clr() }.write_value(LCD_DC);
    pac::SPI1.dr().write_value(pac::spi::regs::Dr(byte));
    while pac::SPI1.sr().read().bsy() {}
    while pac::SPI1.sr().read().rne() {
        pac::SPI1.dr().read();
    }
}
