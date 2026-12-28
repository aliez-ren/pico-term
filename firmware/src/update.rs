//! Replaces the firmware with the newest release on GitHub: [`download`] puts it into the PSRAM, and
//! [`install`] from there into the flash.
//!
//! There is no room for two of them in the flash, so what runs is overwritten. The first sector is
//! erased first and written last: without it the boot ROM finds nothing to start, and waits for a
//! UF2 file over USB, as with BOOTSEL held down. So if the power fails on the way, that is all it
//! takes to repair it.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::hint::black_box;
use core::num::NonZeroUsize;
use core::pin::Pin;
use core::ptr::read_volatile;

use embassy_futures::select::{Either, select};
use embassy_net::IpEndpoint;
use embassy_net::dns::DnsQueryType;
use embassy_rp::flash::{Blocking, Flash};
use embassy_rp::peripherals::FLASH;
use embassy_rp::{pac, rom_data};
use embassy_time::{Duration, Timer, with_timeout};
use embedded_io_async::Write;
use embedded_tls::{TlsConfig, TlsConnection, TlsContext, TlsError};
use pico_term_core::http::{HeadReader, Url, release_tag};
use pico_term_core::key::Key;
use pico_term_core::psram::PsramStore;
use pico_term_core::text;
use pico_term_core::update::{
    CRC_START, FLASH_BYTES, Firmware, INFO_LEN, SECTOR, Sector, Unpacker, crc, crc_step,
    firmware_info,
};
use pico_term_vt::num::to_u32;
use tailfeather::control::tls::{
    RsaWorkspace, Suite, TLS_READ_BUFFER, TLS_WRITE_BUFFER, VerifyingProvider,
};

use crate::display::PicoCalcDisplay;
use crate::net::{DialError, Dialer, alloc_zeroed_box, try_boxed};
use crate::psram::{READ_CHUNK, ram_psram_read};
use crate::random::Rng;
use crate::room;
use crate::tailscale::{self, WallClock};
use crate::{core1, keyboard};

/// `scripts/build-uf2.sh` says which commit this is.
pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), " (", env!("PICO_TERM_BUILD"), ")");

#[expect(unsafe_code, reason = "the linker has to put it there")]
#[unsafe(link_section = ".boot_info")]
#[used]
static INFO: [u8; INFO_LEN] = firmware_info(VERSION);

/// Nothing else is connected meanwhile, so there is memory for a large window.
const TCP_RX_BUF: usize = 32 * 1024;

/// The newest release. Another address is for tests.
const LATEST: &str = match option_env!("UPDATE_URL") {
    Some(url) => url,
    None => "https://github.com/aliez-ren/pico-term/releases/latest/download/pico-term.uf2.gz",
};
/// The tag of the release that this is, if .github/workflows/firmware.yml built it for one.
const RELEASE: Option<&str> = option_env!("PICO_TERM_RELEASE");
/// GitHub needs two: to the newest release, and to where its files are.
const MAX_REDIRECTS: usize = 4;

/// How far [`download`] is.
pub enum Step<'a> {
    /// This version was found.
    Found(&'a str),
    /// So many bytes of so many came.
    Got(usize, usize),
}

/// For one connection after the other.
struct Buffers {
    rsa: Pin<Box<RsaWorkspace>>,
    rx: Box<[u8]>,
    tx: Box<[u8]>,
}

impl Buffers {
    fn new() -> Option<Self> {
        Some(Self {
            rsa: try_boxed(RsaWorkspace::new)?,
            rx: alloc_zeroed_box(TLS_READ_BUFFER)?,
            tx: alloc_zeroed_box(TLS_WRITE_BUFFER)?,
        })
    }
}

enum Answer {
    Moved(String),
    Firmware(Firmware),
}

/// Reads the newest release from GitHub into the PSRAM, unless it is what runs.
pub async fn download<P: PsramStore>(
    dialer: Dialer,
    psram: &mut P,
    mut progress: impl FnMut(Step<'_>),
) -> Result<Firmware, String> {
    let work = async {
        if psram.capacity() < FLASH_BYTES {
            return Err(text::NEEDS_PSRAM.into());
        }
        tailscale::need_clock(dialer.stack).await?;
        let mut buffers = Buffers::new().ok_or(text::NOT_ENOUGH_MEMORY.get())?;
        let mut url = String::from(LATEST);
        for _ in 0..=MAX_REDIRECTS {
            match get(dialer, &url, &mut buffers, psram, &mut progress).await? {
                Answer::Firmware(firmware) => return Ok(firmware),
                Answer::Moved(to) => url = to,
            }
            if let Some(tag) = release_tag(&url) {
                if RELEASE == Some(tag) {
                    return Err(text::runs_already(VERSION));
                }
                progress(Step::Found(tag));
            }
        }
        Err(text::GITHUB_UNEXPECTED.into())
    };
    let stop = async {
        while keyboard::try_poll_key() != Some(Key::Esc) {
            Timer::after_millis(20).await;
        }
    };
    match select(work, stop).await {
        Either::First(result) => result,
        Either::Second(()) => Err(text::UPDATE_STOPPED.into()),
    }
}

/// Asks for `url`, and puts it into the PSRAM if it is a file.
async fn get<P: PsramStore>(
    dialer: Dialer,
    url: &str,
    buffers: &mut Buffers,
    psram: &mut P,
    progress: &mut impl FnMut(Step<'_>),
) -> Result<Answer, String> {
    let url = Url::parse(url).ok_or(text::GITHUB_UNEXPECTED.get())?;
    let query = dialer.stack.dns_query(url.host, DnsQueryType::A);
    let addresses = with_timeout(Duration::from_secs(10), query).await;
    let address = addresses.ok().and_then(Result::ok).and_then(|found| found.first().copied());
    let address = address.ok_or(text::GITHUB_NO_ADDRESS.get())?;
    let socket = dialer.dial(IpEndpoint::new(address, 443), TCP_RX_BUF).await;
    let socket = socket.map_err(|error| match error {
        DialError::NoMemory => text::NOT_ENOUGH_MEMORY.into(),
        DialError::Timeout | DialError::Refused => text::GITHUB_NO_ANSWER.into(),
        DialError::Tailscale(error) => error,
    })?;

    let Buffers { rsa, rx, tx } = buffers;
    let mut tls = TlsConnection::<_, Suite>::new(socket, rx, tx);
    // The servers with the files have RSA certificates.
    let config = TlsConfig::new().with_server_name(url.host).enable_rsa_signatures();
    let trust = VerifyingProvider::<_, WallClock>::new(Rng, None, rsa);
    match with_timeout(Duration::from_secs(20), tls.open(TlsContext::new(&config, trust))).await {
        Ok(Ok(())) => {}
        Ok(Err(
            TlsError::InvalidCertificate
            | TlsError::InvalidCertificateEntry
            | TlsError::InvalidSignature
            | TlsError::InvalidSignatureScheme,
        )) => return Err(text::NOT_TRUSTED.into()),
        Ok(Err(_)) => return Err(text::CONNECTION_WAS_LOST.into()),
        Err(_) => return Err(text::GITHUB_NO_ANSWER.into()),
    }
    let lost = |_: TlsError| String::from(text::CONNECTION_WAS_LOST);
    tls.write_all(url.request().as_bytes()).await.map_err(lost)?;
    tls.flush().await.map_err(lost)?;

    let mut head = HeadReader::default();
    let mut unpacker = None;
    let (mut done, mut total) = (0, 0);
    loop {
        let read = with_timeout(Duration::from_secs(20), tls.read_buffered()).await;
        let mut read = read.map_err(|_| text::SERVER_STOPPED_SENDING.get())?.map_err(lost)?;
        let mut bytes = read.pop_all();
        if bytes.is_empty() {
            return Err(text::CONNECTION_WAS_LOST.into());
        }
        if unpacker.is_none() {
            let answer = head.push(bytes).map_err(|_| text::GITHUB_UNEXPECTED.get())?;
            let Some((head, rest)) = answer else { continue };
            match (head.status, head.location) {
                (200, _) => {
                    unpacker = {
                        let inflater = room::inflater().ok_or(text::NOT_ENOUGH_MEMORY.get())?;
                        Some(Unpacker::new(inflater))
                    };
                    total = head.length.ok_or(text::GITHUB_UNEXPECTED.get())?;
                }
                (301 | 302 | 303 | 307 | 308, Some(to)) => return Ok(Answer::Moved(to)),
                (404, _) => return Err(text::NO_RELEASE.into()),
                (status, _) => return Err(text::github_answers(status)),
            }
            bytes = rest;
        }
        if let Some(unpacker) = &mut unpacker {
            unpacker.push(psram, bytes).map_err(|error| String::from(error.message()))?;
            done += bytes.len();
            progress(Step::Got(done, total));
        }
        if let Some(unpacker) = unpacker.take_if(|unpacker| unpacker.is_complete()) {
            let firmware = unpacker.finish(psram).map_err(|error| String::from(error.message()))?;
            return Ok(Answer::Firmware(firmware));
        }
    }
}

/// The flash, to read it.
pub type InstalledFlash = Flash<'static, FLASH, Blocking, FLASH_BYTES>;

/// The sectors that are not in the flash yet.
pub fn changes(firmware: &Firmware, flash: &mut InstalledFlash) -> Vec<Sector> {
    let mut installed = vec![0; SECTOR];
    let is_new = |sector: &&Sector| {
        let at = sector.index * to_u32(SECTOR);
        flash.blocking_read(at, &mut installed).is_err() || crc(&installed) != sector.crc
    };
    firmware.sectors.iter().filter(is_new).copied().collect()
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

/// Writes what [`changes`] found from the PSRAM, which has the firmware, to the flash, and restarts.
/// Draws how far it is at [`BAR_Y`].
#[expect(unsafe_code, reason = "it stops all else that `write_flash` wants stopped")]
pub fn install(firmware: &Firmware, sectors: &[Sector], display: &mut PicoCalcDisplay) -> ! {
    // The first one always, see above.
    let has_first = sectors.first().is_some_and(|sector| sector.index == 0);
    let others = &sectors[usize::from(has_first)..];
    let mut buf = vec![0u8; SECTOR];
    let mut plan = Plan {
        first: firmware.sectors[0],
        others,
        count: NonZeroUsize::MIN.saturating_add(others.len()),
        buf: buf.as_mut_slice().try_into().expect("it is one sector"),
        connect: rom_data::connect_internal_flash::ptr(),
        exit_xip: rom_data::flash_exit_xip::ptr(),
        erase: rom_data::flash_range_erase::ptr(),
        program: rom_data::flash_range_program::ptr(),
        flush_cache: rom_data::flash_flush_cache::ptr(),
        enter_xip: rom_data::flash_enter_cmd_xip::ptr(),
        reboot: rom_data::reboot::ptr(),
    };
    display.finish();
    core1::stop();
    cortex_m::interrupt::disable();
    // SAFETY: nothing else runs any more that could need the flash, neither here nor on Core 1.
    unsafe { write_flash(&mut plan) }
}

/// From here on nothing may touch the flash but the ROM. All of this is in RAM, and calls only what
/// is there, too; `scripts/build-uf2.sh` checks that. So nothing that could panic.
///
/// # Safety
/// Interrupts have to be off, and Core 1 has to be stopped.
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
    ram_bar(0, BAR_W, BAR_TRACK);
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
            ram_bar(0, BAR_W * at / plan.count, BAR_DONE);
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
    ram_bar(0, BAR_W, BAR_FAILED);
    reboot(BOOTSEL | NO_RETURN, 10, 0, 0);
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

/// Where the bar is on the screen: below the message of the start screen.
pub const BAR_Y: u32 = 260;
const BAR_X: usize = 40;
const BAR_W: usize = 240;
const BAR_H: usize = 6;
const BAR_TRACK: u32 = 0x4208;
const BAR_DONE: u32 = 0x4DAF;
const BAR_FAILED: u32 = 0xE9A6;
const LCD_CS: u32 = 1 << 13;

/// Fills the bar from `from` to `to`.
#[expect(
    unsafe_code,
    reason = "in RAM and with a name for `scripts/build-uf2.sh`, which checks it"
)]
#[unsafe(link_section = ".data.ram_func")]
#[unsafe(no_mangle)]
#[inline(never)]
extern "C" fn ram_bar(from: usize, to: usize, color: u32) {
    if from >= to {
        return;
    }
    let (left, right) = (to_u32(BAR_X + from), to_u32(BAR_X + to - 1));
    let bottom = BAR_Y + to_u32(BAR_H) - 1;
    let mut left_pixels = (to - from) * BAR_H;
    // Until the end, as a pixel is two bytes.
    pac::SIO.gpio_out(0).value_clr().write_value(LCD_CS);
    ram_lcd(false, 0x2A);
    ram_lcd(true, left >> 8);
    ram_lcd(true, left & 0xFF);
    ram_lcd(true, right >> 8);
    ram_lcd(true, right & 0xFF);
    ram_lcd(false, 0x2B);
    ram_lcd(true, BAR_Y >> 8);
    ram_lcd(true, BAR_Y & 0xFF);
    ram_lcd(true, bottom >> 8);
    ram_lcd(true, bottom & 0xFF);
    ram_lcd(false, 0x2C);
    while left_pixels > 0 {
        ram_lcd(true, color >> 8);
        ram_lcd(true, color & 0xFF);
        left_pixels -= 1;
    }
    pac::SIO.gpio_out(0).value_set().write_value(LCD_CS);
}

/// Sends a command or a byte of data to the display.
#[expect(
    unsafe_code,
    reason = "in RAM and with a name for `scripts/build-uf2.sh`, which checks it"
)]
#[unsafe(link_section = ".data.ram_func")]
#[unsafe(no_mangle)]
#[inline(never)]
extern "C" fn ram_lcd(is_data: bool, byte: u32) {
    const DC: u32 = 1 << 14;
    let gpio = pac::SIO.gpio_out(0);
    if is_data { gpio.value_set() } else { gpio.value_clr() }.write_value(DC);
    pac::SPI1.dr().write_value(pac::spi::regs::Dr(byte));
    while pac::SPI1.sr().read().bsy() {}
    while pac::SPI1.sr().read().rne() {
        pac::SPI1.dr().read();
    }
}
