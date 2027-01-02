//! The tests of this crate and `pico-term-vt`, for `firmware/src/bin/selftest.rs` to run on the board.

use alloc::rc::Rc;
use core::cell::RefCell;

use pico_term_vt::Test;

use crate::psram::PsramStore;

pub const TESTS: &[&[Test]] = &[
    pico_term_vt::tests::TESTS,
    pico_term_vt::marks::tests::TESTS,
    crate::agent::tests::TESTS,
    crate::app::tests::TESTS,
    crate::config::tests::TESTS,
    crate::events::tests::TESTS,
    crate::file_map::tests::TESTS,
    crate::font::tests::TESTS,
    crate::font::marks::tests::TESTS,
    crate::herdr::tests::TESTS,
    crate::i18n::tests::TESTS,
    crate::ime::tests::TESTS,
    crate::ime::dict::tests::TESTS,
    crate::ime::kana::tests::TESTS,
    crate::ime::userdb::tests::TESTS,
    crate::ime::shuangpin::tests::TESTS,
    crate::ime::zhuyin::tests::TESTS,
    crate::key::tests::TESTS,
    crate::pages::tests::TESTS,
    crate::panes::tests::TESTS,
    crate::prediction::tests::TESTS,
    crate::json::tests::TESTS,
    crate::protocol::tests::TESTS,
    crate::renderer::tests::TESTS,
    crate::rex::tests::TESTS,
    crate::rex_output::tests::TESTS,
    crate::room::tests::TESTS,
    crate::snapshot_fit::tests::TESTS,
    crate::splash::tests::TESTS,
    crate::tailscale::tests::TESTS,
    crate::theme::tests::TESTS,
    crate::tree::tests::TESTS,
    crate::ui::tests::TESTS,
    crate::http::tests::TESTS,
    crate::update::tests::TESTS,
    crate::ws::tests::TESTS,
];

/// Tests that need more of the board than its processor.
pub const BOARD_TESTS: &[&[BoardTest]] = &[
    crate::psram::tests::BOARD_TESTS,
    crate::inbox::tests::BOARD_TESTS,
    crate::stage::tests::BOARD_TESTS,
    crate::ime::dict::tests::BOARD_TESTS,
    crate::snapshot_stream::tests::BOARD_TESTS,
    crate::app::tests::history::BOARD_TESTS,
    crate::app::tests::terminal::BOARD_TESTS,
    crate::app::tests::pages::BOARD_TESTS,
    crate::app::tests::lists::BOARD_TESTS,
    crate::app::tests::herdr::BOARD_TESTS,
    crate::update::tests::BOARD_TESTS,
];

pub type BoardTest = Test<fn(&Board)>;

pub struct Board {
    pub psram: Rc<RefCell<dyn PsramStore>>,
}

impl Board {
    /// The first `capacity` bytes of the PSRAM.
    ///
    /// # Panics
    /// If the PSRAM is smaller or missing.
    #[must_use]
    pub fn psram(&self, capacity: usize) -> BoardPsram {
        assert!(capacity <= self.psram.borrow().capacity(), "PSRAM not found");
        BoardPsram { store: self.psram.clone(), capacity }
    }
}

#[derive(Clone)]
pub struct BoardPsram {
    store: Rc<RefCell<dyn PsramStore>>,
    capacity: usize,
}

impl PsramStore for BoardPsram {
    fn capacity(&self) -> usize {
        self.capacity
    }

    fn read(&mut self, addr: usize, dst: &mut [u8]) -> bool {
        addr + dst.len() <= self.capacity && self.store.borrow_mut().read(addr, dst)
    }

    fn write(&mut self, addr: usize, src: &[u8]) -> bool {
        addr + src.len() <= self.capacity && self.store.borrow_mut().write(addr, src)
    }
}
