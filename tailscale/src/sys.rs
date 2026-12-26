//! Random numbers, the time and the saved identity.
use crate::sdcard::SdCardStorage;
use alloc::{rc::Rc, vec, vec::Vec};
use core::cell::{Cell, RefCell};
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use critical_section::Mutex;
use embassy_net::{
    Stack,
    dns::DnsQueryType,
    udp::{PacketMetadata, UdpSocket},
};
use embassy_rp::clocks::RoscRng;
use embassy_time::{Duration, Instant, with_timeout};
use tailfeather::{
    node::PersistState,
    state::{SLOT_SIZE, SlotStorage, TwoSlot},
    tunnel::crypto::hash,
};
use tailfeather_reactor::runtime::State;

/// BLAKE2s in counter mode, seeded from the TRNG and the ring oscillator. Either is enough alone.
pub struct Rng;
static SEED: Mutex<Cell<[u8; 32]>> = Mutex::new(Cell::new([0; 32]));

pub fn seed(entropy: &[u8]) {
    let mut noise = [0; 1024];
    RoscRng.fill_bytes(&mut noise);
    // Different on every chip, in case both sources fail.
    let chip = embassy_rp::otp::get_private_random_number()
        .unwrap_or_default()
        .to_le_bytes();
    let time = Instant::now().as_ticks().to_le_bytes();
    critical_section::with(|cs| SEED.borrow(cs).set(hash(&[entropy, &noise, &chip, &time])));
}

impl rand_core::RngCore for Rng {
    fn next_u32(&mut self) -> u32 {
        let mut b = [0; 4];
        self.fill_bytes(&mut b);
        u32::from_le_bytes(b)
    }
    fn next_u64(&mut self) -> u64 {
        let mut b = [0; 8];
        self.fill_bytes(&mut b);
        u64::from_le_bytes(b)
    }
    fn fill_bytes(&mut self, out: &mut [u8]) {
        for chunk in out.chunks_mut(32) {
            let mut noise = [0; 8];
            RoscRng.fill_bytes(&mut noise);
            let block = critical_section::with(|cs| {
                let seed = SEED.borrow(cs).get();
                SEED.borrow(cs).set(hash(&[b"next", &seed, &noise]));
                hash(&[b"output", &seed, &noise])
            });
            chunk.copy_from_slice(&block[..chunk.len()]);
        }
    }
    fn try_fill_bytes(&mut self, out: &mut [u8]) -> Result<(), rand_core::Error> {
        self.fill_bytes(out);
        Ok(())
    }
}
impl rand_core::CryptoRng for Rng {}

/// Unix time at boot, or 0 while unknown.
static BOOT: AtomicU32 = AtomicU32::new(0);
pub struct Wall;
impl embedded_tls::TlsClock for Wall {
    fn now() -> Option<u64> {
        match BOOT.load(Relaxed) {
            0 => None,
            boot => Some(u64::from(boot) + Instant::now().as_secs()),
        }
    }
}

pub const fn number(s: &str) -> u64 {
    let b = s.as_bytes();
    let (mut i, mut v) = (0, 0);
    while i < b.len() {
        v = v * 10 + (b[i] - b'0') as u64;
        i += 1
    }
    v
}

/// Ask one time server after another until one answers. Certificates need the time.
pub async fn set_clock(stack: Stack<'static>) -> Result<(), &'static str> {
    let (mut rm, mut tm) = ([PacketMetadata::EMPTY; 1], [PacketMetadata::EMPTY; 1]);
    let (mut rx, mut tx) = ([0; 128], [0; 64]);
    let mut socket = UdpSocket::new(stack, &mut rm, &mut rx, &mut tm, &mut tx);
    socket.bind(0).map_err(|_| "no port for the clock")?;
    let mut error = "no address for a time server (DNS)";
    for host in [
        "time.cloudflare.com",
        "time.google.com",
        "pool.ntp.org",
        "ntp.nict.jp",
        "time.apple.com",
    ] {
        let Ok(Ok(addresses)) = with_timeout(
            Duration::from_secs(5),
            stack.dns_query(host, DnsQueryType::A),
        )
        .await
        else {
            continue;
        };
        let Some(address) = addresses.first() else {
            continue;
        };
        error = "no time server answered";
        let mut nonce = [0; 8];
        rand_core::RngCore::fill_bytes(&mut Rng, &mut nonce);
        if socket
            .send_to(&tailfeather::time::request(nonce), (*address, 123))
            .await
            .is_err()
        {
            continue;
        }
        let mut packet = [0; 128];
        let answer = with_timeout(Duration::from_secs(2), async {
            loop {
                if let Ok((len, _)) = socket.recv_from(&mut packet).await
                    && let Ok(now) = tailfeather::time::response(
                        &packet[..len],
                        nonce,
                        number(env!("BUILD_EPOCH")),
                    )
                {
                    return now;
                }
            }
        })
        .await;
        if let Ok(now) = answer {
            BOOT.store((now - Instant::now().as_secs()) as u32, Relaxed);
            return Ok(());
        }
    }
    Err(error)
}

/// The identity in two files, of which at least one is whole whenever the power fails.
pub struct Files(pub Rc<RefCell<SdCardStorage>>);
const NAMES: [&str; 2] = ["TS0.KEY", "TS1.KEY"];
impl Files {
    fn slot(&self, slot: usize) -> Vec<u8> {
        let mut bytes = self.0.borrow_mut().load_file(NAMES[slot], SLOT_SIZE);
        bytes.resize(SLOT_SIZE, 0xFF);
        bytes
    }
    fn store(&self, slot: usize, bytes: &[u8]) -> Result<(), &'static str> {
        if self.0.borrow_mut().save_file(NAMES[slot], bytes) {
            Ok(())
        } else {
            Err("cannot write to the SD card")
        }
    }
}
impl SlotStorage for Files {
    type Error = &'static str;
    fn read(&mut self, slot: usize, offset: usize, out: &mut [u8]) -> Result<(), Self::Error> {
        out.copy_from_slice(&self.slot(slot)[offset..][..out.len()]);
        Ok(())
    }
    fn erase(&mut self, slot: usize) -> Result<(), Self::Error> {
        self.store(slot, &vec![0xFF; SLOT_SIZE])
    }
    fn write(&mut self, slot: usize, offset: usize, bytes: &[u8]) -> Result<(), Self::Error> {
        let mut all = self.slot(slot);
        all[offset..][..bytes.len()].copy_from_slice(bytes);
        self.store(slot, &all)
    }
}

pub const DAMAGED: &str = "the saved identity is damaged";

/// Forgets a damaged identity.
pub fn forget(card: &RefCell<SdCardStorage>) {
    for name in NAMES {
        card.borrow_mut().save_file(name, &[]);
    }
}

/// Whether a card holds an identity that cannot be read.
pub fn is_damaged(card: &Rc<RefCell<SdCardStorage>>) -> bool {
    TwoSlot::new(Files(card.clone())).load().is_err()
}

pub struct Identity(pub Option<Rc<RefCell<SdCardStorage>>>);
impl State for Identity {
    fn load(&self, out: &mut [u8]) -> Result<Option<usize>, &'static str> {
        let Some(card) = &self.0 else { return Ok(None) };
        match TwoSlot::new(Files(card.clone()))
            .load()
            .map_err(|_| DAMAGED)?
        {
            Some(state) => {
                let bytes = state.as_bytes();
                out[..bytes.len()].copy_from_slice(bytes);
                Ok(Some(bytes.len()))
            }
            None => Ok(None),
        }
    }
    fn save(&self, bytes: &[u8]) -> Result<(), &'static str> {
        let Some(card) = &self.0 else { return Ok(()) };
        let state = PersistState::from_bytes(bytes).map_err(|_| "identity format")?;
        TwoSlot::new(Files(card.clone()))
            .save(&state)
            .map_err(|_| "cannot save the identity")
    }
    // Handshake timestamps come from the time servers, so they grow across restarts by themselves.
    fn load_timestamp(&self, _: &mut [u8; 12]) -> Result<bool, &'static str> {
        Ok(false)
    }
    fn save_timestamp(&self, _: &[u8; 12]) -> Result<(), &'static str> {
        Ok(())
    }
}
