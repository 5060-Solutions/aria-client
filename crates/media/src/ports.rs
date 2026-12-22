//! The pool of local RTP ports: even ports, each with its RTCP port above it.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use crate::MediaError;

/// The voice host's RTP range.
pub const DEFAULT_PORTS: (u16, u16) = (32_000, 33_999);

/// A pool of RTP/RTCP port pairs. Clones share it.
#[derive(Debug, Clone)]
pub struct PortPool {
    free: Arc<Mutex<VecDeque<u16>>>,
}

impl PortPool {
    /// Every even port `p` with `first <= p` and `p + 1 <= last`.
    ///
    /// # Errors
    /// [`MediaError::InvalidPortRange`] when that is none.
    pub fn new(first: u16, last: u16) -> Result<Self, MediaError> {
        let free: VecDeque<u16> = (first..last).filter(|p| p % 2 == 0).collect();
        if free.is_empty() {
            return Err(MediaError::InvalidPortRange { first, last });
        }
        Ok(Self {
            free: Arc::new(Mutex::new(free)),
        })
    }

    /// The voice host's range, 32000-33999: 1000 calls.
    #[must_use]
    pub fn default_range() -> Self {
        let (first, last) = DEFAULT_PORTS;
        Self {
            free: Arc::new(Mutex::new((first..last).filter(|p| p % 2 == 0).collect())),
        }
    }

    /// Lease a pair until the lease is dropped.
    ///
    /// # Errors
    /// [`MediaError::PortsExhausted`] when every pair is leased.
    pub fn lease(&self) -> Result<PortLease, MediaError> {
        let port = self
            .free
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .ok_or(MediaError::PortsExhausted)?;
        Ok(PortLease {
            port,
            free: Arc::clone(&self.free),
        })
    }

    /// Lease the pair starting at `port` again, if it is free: for media that stops
    /// and starts over at the address the peer already has.
    #[must_use]
    pub fn lease_port(&self, port: u16) -> Option<PortLease> {
        let mut free = self.free.lock().unwrap_or_else(PoisonError::into_inner);
        let at = free.iter().position(|p| *p == port)?;
        let _ = free.remove(at);
        Some(PortLease {
            port,
            free: Arc::clone(&self.free),
        })
    }

    /// Pairs free.
    #[must_use]
    pub fn available(&self) -> usize {
        self.free
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

/// One leased RTP/RTCP pair, returned to the pool on drop.
#[derive(Debug)]
pub struct PortLease {
    port: u16,
    free: Arc<Mutex<VecDeque<u16>>>,
}

impl PortLease {
    /// The RTP port (even).
    #[must_use]
    pub fn rtp_port(&self) -> u16 {
        self.port
    }

    /// The RTCP port, one above.
    #[must_use]
    pub fn rtcp_port(&self) -> u16 {
        self.port + 1
    }
}

impl Drop for PortLease {
    fn drop(&mut self) {
        self.free
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(self.port);
    }
}
