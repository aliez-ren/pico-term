//! Replaces the firmware with one from a server: [`download`] puts it into the PSRAM, and
//! [`install`] from there into the flash.
//!
//! There is no room for two of them in the flash, so what runs is overwritten. The first sector is
//! erased first and written last: without it the boot ROM finds nothing to start, and waits for a
//! UF2 file over USB, as with BOOTSEL held down. So if the power fails on the way, that is all it
//! takes to repair it.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::num::NonZeroUsize;
use core::ptr::{read_volatile, write_volatile};

use embassy_rp::rom_data;
use embassy_time::{Duration, with_timeout};
use embedded_io_async::Read;
use pico_term_core::config::RexServerProfile;
use pico_term_core::key::Key;
use pico_term_core::psram::PsramStore;
use pico_term_core::update::{
    CRC_START, FLASH_BYTES, Firmware, INFO_LEN, Receiver, SECTOR, Sector, crc, crc_step,
    firmware_info, read_command,
};

use crate::keyboard;
use crate::net::{Dialer, alloc_zeroed_box};
use crate::ssh::{SshConfig, SshFailReason, run_ssh_tunnel};
use crate::ws_client::parse_ipv4_endpoint_with_default_port;

/// `scripts/build-uf2.sh` says which commit this is.
pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), " (", env!("PICO_TERM_BUILD"), ")");

#[unsafe(link_section = ".boot_info")]
#[used]
static INFO: [u8; INFO_LEN] = firmware_info(VERSION);

/// Nothing else is connected meanwhile, so there is memory for a large window.
const TCP_RX_BUF: usize = 32 * 1024;

/// Reads `file` from the server into the PSRAM. `progress` hears how many bytes of how many came,
/// which is 0 until it is known.
pub async fn download<P: PsramStore>(
    dialer: Dialer,
    server: &RexServerProfile,
    ssh_key: &str,
    sd_mounted: bool,
    file: &str,
    psram: &mut P,
    mut progress: impl FnMut(usize, usize),
) -> Result<Firmware, String> {
    if psram.capacity() < FLASH_BYTES {
        return Err(String::from("This needs the PSRAM, which does not answer"));
    }
    let endpoint = parse_ipv4_endpoint_with_default_port(server.host.trim(), 22)
        .map_err(|_| String::from("The address of the server is not right"))?;
    let no_memory = || String::from("Not enough memory");
    let mut ssh_in = alloc_zeroed_box(8192).ok_or_else(no_memory)?;
    let mut ssh_out = alloc_zeroed_box(1536).ok_or_else(no_memory)?;
    let mut buf = alloc_zeroed_box(2048).ok_or_else(no_memory)?;
    let sock = dialer
        .dial(endpoint, TCP_RX_BUF)
        .await
        .map_err(|error| SshFailReason::from(error).message())?;
    let command = read_command(file);
    let cfg = SshConfig {
        user: server.user.trim(),
        pass: &server.pass,
        key: ssh_key,
        sd_mounted,
        cmd: &command,
    };

    let mut receiver = Receiver::default();
    let fail = |text: &str| SshFailReason::Detail(String::from(text));
    run_ssh_tunnel(sock, cfg, &mut ssh_in, &mut ssh_out, async |tunnel| {
        let mut io = tunnel.open_dial_stdio().await.map_err(|_| SshFailReason::ChannelTimeout)?;
        while !receiver.is_complete() {
            if keyboard::try_poll_key() == Some(Key::Esc) {
                return Err(fail("Stopped. Nothing was changed"));
            }
            let read = with_timeout(Duration::from_secs(20), io.read(&mut buf)).await;
            match read {
                Ok(Ok(0)) => break,
                Ok(Ok(n)) => receiver.push(psram, &buf[..n]).map_err(|e| fail(e.message()))?,
                Ok(Err(_)) => return Err(fail("The connection was lost")),
                Err(_) => return Err(fail("The server stopped sending")),
            }
            let (done, total) = receiver.progress();
            progress(done, total);
        }
        Ok(())
    })
    .await
    .map_err(|error| error.message())?;

    if receiver.progress().0 == 0 {
        return Err(format!("There is no {file} on the server"));
    }
    receiver.finish(psram).map_err(|error| String::from(error.message()))
}

/// The sectors that are not in the flash yet.
pub fn changes(firmware: &Firmware) -> Vec<Sector> {
    let is_new = |sector: &&Sector| {
        let at = FLASH + sector.index as usize * SECTOR;
        crc(unsafe { core::slice::from_raw_parts(at as *const u8, SECTOR) }) != sector.crc
    };
    firmware.sectors.iter().filter(is_new).copied().collect()
}

const FLASH: usize = 0x1000_0000;
/// The flash without its cache.
const FLASH_UNCACHED: usize = 0x1400_0000;
/// What the flash erases almost as fast as one sector.
const BLOCK_SECTORS: usize = 16;

/// Everything [`write_flash`] needs, as it cannot look anything up.
struct Plan {
    sectors: *const Sector,
    /// Not 0, as dividing by that would panic, which is in the flash.
    count: NonZeroUsize,
    /// One sector.
    buf: *mut u8,
    connect: unsafe extern "C" fn(),
    exit_xip: unsafe extern "C" fn(),
    erase: unsafe extern "C" fn(u32, usize, u32, u8),
    program: unsafe extern "C" fn(u32, *const u8, usize),
    flush_cache: unsafe extern "C" fn(),
    enter_xip: unsafe extern "C" fn(),
    reboot: extern "C" fn(u32, u32, u32, u32) -> i32,
}

/// Writes what [`changes`] found from the PSRAM to the flash, and restarts. Draws how far it is
/// at [`BAR_Y`].
///
/// # Safety
/// The PSRAM has to hold the firmware, and the display has to be stopped.
pub unsafe fn install(firmware: &Firmware, mut sectors: Vec<Sector>) -> ! {
    // Always, see above.
    if sectors.first().is_none_or(|sector| sector.index != 0) {
        sectors.insert(0, firmware.sectors[0]);
    }
    let mut buf = vec![0u8; SECTOR];
    let plan = Plan {
        sectors: sectors.as_ptr(),
        count: NonZeroUsize::MIN.saturating_add(sectors.len() - 1),
        buf: buf.as_mut_ptr(),
        connect: rom_data::connect_internal_flash::ptr(),
        exit_xip: rom_data::flash_exit_xip::ptr(),
        erase: rom_data::flash_range_erase::ptr(),
        program: rom_data::flash_range_program::ptr(),
        flush_cache: rom_data::flash_flush_cache::ptr(),
        enter_xip: rom_data::flash_enter_cmd_xip::ptr(),
        reboot: rom_data::reboot::ptr(),
    };
    cortex_m::interrupt::disable();
    unsafe { write_flash(&raw const plan) }
}

/// From here on nothing may touch the flash but the ROM. All of this is in RAM, and calls only what
/// is there, too; `scripts/build-uf2.sh` checks that. So no slices, iterators or panics.
#[unsafe(link_section = ".data.ram_func")]
#[unsafe(no_mangle)]
#[inline(never)]
unsafe extern "C" fn write_flash(plan: *const Plan) -> ! {
    const ERASE_64K: u8 = 0xD8;
    let plan = unsafe { &*plan };
    let count = plan.count.get();
    let mut erased_until = 0;
    let mut at = 1;
    unsafe {
        ram_bar(0, BAR_W, BAR_TRACK);
        (plan.connect)();
        (plan.exit_xip)();
        (plan.erase)(0, SECTOR, 1 << 31, 0);
        while at <= count {
            // The first one comes last.
            let sector = plan.sectors.add(if at == count { 0 } else { at });
            let index = (*sector).index as usize;
            let offset = index * SECTOR;
            // Read again if it did not arrive as it should.
            let mut tries = 0;
            while ram_load(offset, plan.buf) != (*sector).crc {
                tries += 1;
                if tries == 8 {
                    ram_give_up(plan);
                }
            }
            if at < count && index >= erased_until {
                let last = at + BLOCK_SECTORS - 1;
                let is_block = index & (BLOCK_SECTORS - 1) == 0
                    && last < count
                    && (*plan.sectors.add(last)).index as usize == index + BLOCK_SECTORS - 1;
                let sectors = if is_block { BLOCK_SECTORS } else { 1 };
                (plan.erase)(offset as u32, sectors * SECTOR, (BLOCK_SECTORS * SECTOR) as u32, ERASE_64K);
                erased_until = index + sectors;
            }
            tries = 0;
            loop {
                (plan.program)(offset as u32, plan.buf, SECTOR);
                (plan.flush_cache)();
                (plan.enter_xip)();
                let mut crc = CRC_START;
                let mut byte = 0;
                while byte < SECTOR {
                    crc = crc_step(crc, read_volatile((FLASH_UNCACHED + offset + byte) as *const u8));
                    byte += 1;
                }
                (plan.connect)();
                (plan.exit_xip)();
                if crc == (*sector).crc {
                    break;
                }
                tries += 1;
                if tries == 3 {
                    // Not a firmware that starts, but is not right.
                    (plan.erase)(0, SECTOR, 1 << 31, 0);
                    ram_give_up(plan);
                }
                (plan.erase)(offset as u32, SECTOR, 1 << 31, 0);
            }
            ram_bar(0, BAR_W * at / plan.count, BAR_DONE);
            at += 1;
        }
        (plan.flush_cache)();
        crate::crash::restart()
    }
}

/// Waits for a UF2 file over USB.
#[unsafe(link_section = ".data.ram_func")]
#[unsafe(no_mangle)]
#[inline(never)]
unsafe extern "C" fn ram_give_up(plan: &Plan) -> ! {
    const BOOTSEL: u32 = 2;
    const NO_RETURN: u32 = 0x100;
    unsafe { ram_bar(0, BAR_W, BAR_FAILED) };
    (plan.reboot)(BOOTSEL | NO_RETURN, 10, 0, 0);
    loop {
        cortex_m::asm::nop();
    }
}

/// Reads a sector from the PSRAM as `PioPsram::read` does, and returns its checksum.
#[unsafe(link_section = ".data.ram_func")]
#[unsafe(no_mangle)]
#[inline(never)]
unsafe extern "C" fn ram_load(from: usize, to: *mut u8) -> u32 {
    const PIO1: usize = 0x5030_0000;
    const FSTAT: *const u32 = (PIO1 + 0x04) as *const u32;
    const TXF0: *mut u32 = (PIO1 + 0x10) as *mut u32;
    const RXF0: *const u32 = (PIO1 + 0x20) as *const u32;
    const RX_EMPTY: u32 = 1 << 8;
    const TX_FULL: u32 = 1 << 16;
    const FAST_READ: u32 = 0x0B;

    let mut crc = CRC_START;
    let mut at = 0;
    while at < SECTOR {
        let address = (from + at) as u32;
        // The bits to send and to receive, then the command, the address and a byte to wait.
        let words = [0x2820_0000 | FAST_READ << 8 | (address >> 16) & 0xFF, address << 16];
        let mut sent = 0;
        while sent < 7 {
            let word = if sent < 4 { words[0] << (8 * sent) } else { words[1] << (8 * (sent - 4)) };
            unsafe {
                while read_volatile(FSTAT) & TX_FULL != 0 {}
                write_volatile(TXF0, word & 0xFF00_0000);
            }
            sent += 1;
        }
        let end = at + 4;
        while at < end {
            unsafe {
                while read_volatile(FSTAT) & RX_EMPTY != 0 {}
                let byte = read_volatile(RXF0) as u8;
                write_volatile(to.add(at), byte);
                crc = crc_step(crc, byte);
            }
            at += 1;
        }
    }
    crc
}

/// Where the bar is on the screen: below the message of the start screen.
pub const BAR_Y: u32 = 260;
const BAR_X: usize = 40;
const BAR_W: usize = 240;
const BAR_H: usize = 6;
const BAR_TRACK: u32 = 0x4208;
const BAR_DONE: u32 = 0x4DAF;
const BAR_FAILED: u32 = 0xE9A6;
const GPIO_SET: *mut u32 = 0xD000_0018 as *mut u32;
const GPIO_CLEAR: *mut u32 = 0xD000_0020 as *mut u32;
const LCD_CS: u32 = 1 << 13;

/// Fills the bar from `from` to `to`.
#[unsafe(link_section = ".data.ram_func")]
#[unsafe(no_mangle)]
#[inline(never)]
unsafe extern "C" fn ram_bar(from: usize, to: usize, color: u32) {
    if from >= to {
        return;
    }
    let (left, right) = ((BAR_X + from) as u32, (BAR_X + to - 1) as u32);
    let bottom = BAR_Y + BAR_H as u32 - 1;
    let mut left_pixels = (to - from) * BAR_H;
    unsafe {
        // Until the end, as a pixel is two bytes.
        write_volatile(GPIO_CLEAR, LCD_CS);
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
        write_volatile(GPIO_SET, LCD_CS);
    }
}

/// Sends a command or a byte of data to the display.
#[unsafe(link_section = ".data.ram_func")]
#[unsafe(no_mangle)]
#[inline(never)]
unsafe extern "C" fn ram_lcd(is_data: bool, byte: u32) {
    const SPI1: usize = 0x4008_8000;
    const DR: *mut u32 = (SPI1 + 0x08) as *mut u32;
    const SR: *const u32 = (SPI1 + 0x0C) as *const u32;
    const RECEIVED: u32 = 1 << 2;
    const BUSY: u32 = 1 << 4;
    const DC: u32 = 1 << 14;
    unsafe {
        write_volatile(if is_data { GPIO_SET } else { GPIO_CLEAR }, DC);
        write_volatile(DR, byte);
        while read_volatile(SR) & BUSY != 0 {}
        while read_volatile(SR) & RECEIVED != 0 {
            read_volatile(DR);
        }
    }
}
