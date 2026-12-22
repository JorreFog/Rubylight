//! Whether the GPU still runs what it is given. A submission of its own needs a graphics API for
//! each vendor, which this host does not load for a check; the kernel resets a stuck GPU by itself
//! and the encoder then reports the lost device.
use anyhow::{Result, bail};

pub struct Probe(std::convert::Infallible);
impl Probe {
    pub fn new(_display: &str) -> Result<Self> {
        bail!("no GPU round trip on Linux; the kernel watches the GPU itself")
    }
    pub fn issue(&self) {
        match self.0 {}
    }
    pub fn done(&self) -> Result<bool> {
        match self.0 {}
    }
}
