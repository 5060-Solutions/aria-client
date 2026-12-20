//! Identifiers (branches, tags, Call-IDs, instance UUIDs, cnonces) from a seeded
//! generator: SHA-256 over the seed and a counter. The runtime seeds it from the OS,
//! so they are unpredictable to an attacker (a forged in-dialog request needs the
//! agent's tag); tests seed it with a constant, so traces are reproducible.

use sha2::{Digest, Sha256};

#[derive(Debug)]
pub(crate) struct Ids {
    seed: [u8; 32],
    counter: u64,
}

impl Ids {
    pub(crate) fn new(seed: [u8; 32]) -> Self {
        Self { seed, counter: 0 }
    }

    fn block(&mut self) -> [u8; 32] {
        self.counter = self.counter.wrapping_add(1);
        let mut h = Sha256::new();
        h.update(self.seed);
        h.update(self.counter.to_be_bytes());
        h.finalize().into()
    }

    pub(crate) fn hex(&mut self, bytes: usize) -> String {
        use std::fmt::Write;
        let block = self.block();
        block
            .iter()
            .take(bytes.min(32))
            .fold(String::with_capacity(bytes * 2), |mut s, b| {
                let _ = write!(s, "{b:02x}");
                s
            })
    }

    pub(crate) fn u64(&mut self) -> u64 {
        let b = self.block();
        u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
    }

    pub(crate) fn branch(&mut self) -> String {
        format!("z9hG4bK{}", self.hex(12))
    }

    pub(crate) fn tag(&mut self) -> String {
        self.hex(8)
    }

    pub(crate) fn call_id(&mut self) -> String {
        self.hex(16)
    }

    pub(crate) fn uuid(&mut self) -> String {
        let h = self.hex(16);
        let g = |a: usize, b: usize| h.get(a..b).unwrap_or_default();
        format!(
            "{}-{}-4{}-a{}-{}",
            g(0, 8),
            g(8, 12),
            g(13, 16),
            g(17, 20),
            g(20, 32)
        )
    }
}
