//! Security keys of a client inside a workstation.
use super::Never;
use anyhow::Result;
use std::sync::Arc;

type Id = [u8; 16];

pub fn set_companion(_image: &'static [u8]) {}

pub enum Event {
    Request {
        ceremony: Id,
        cancellation: Id,
        timeout_ms: u32,
        rp_id: String,
        ctap: Vec<u8>,
    },
    Cancel {
        ceremony: Id,
        cancellation: Id,
    },
}
pub struct Bridge(Never);
impl Bridge {
    pub fn bind(self: &Arc<Self>, _nonce: Id) -> Result<Binding> {
        match self.0 {}
    }
}
pub struct Binding(Never);
impl Binding {
    pub fn poll(&self) -> Result<Option<Event>> {
        match self.0 {}
    }
    pub fn complete(&self, _ceremony: Id, _status: u32, _data: &[u8]) -> Result<()> {
        match self.0 {}
    }
}
