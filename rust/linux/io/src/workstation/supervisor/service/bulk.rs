//! Binary clipboard payloads following one authenticated RPC envelope. The
//! RPC mutex serializes both directions. Frame order is enforced by the pipe.
use anyhow::{Result, ensure};
use butterpollo_session::workstation::provider::clipboard::{Format, Item};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const MAX_TEXT_UTF16_BYTES: usize = 1024 * 1024;
pub const MAX_IMAGE_RGBA_BYTES: usize = 32 * 1024 * 1024;
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Text,
    Image,
    Files,
}
impl From<Kind> for Format {
    fn from(kind: Kind) -> Self {
        match kind {
            Kind::Text => Self::Text,
            Kind::Image => Self::Image,
            Kind::Files => Self::Files,
        }
    }
}
impl From<Format> for Kind {
    fn from(kind: Format) -> Self {
        match kind {
            Format::Text => Self::Text,
            Format::Image => Self::Image,
            Format::Files => Self::Files,
        }
    }
}
#[derive(Default)]
pub struct Bytes(pub Vec<u8>);
pub fn wipe<T: Default + Copy>(data: &mut [T]) {
    for byte in data {
        // SAFETY: each byte is exclusively borrowed, valid and initialized.
        unsafe {
            std::ptr::write_volatile(byte, T::default());
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}
impl Drop for Bytes {
    fn drop(&mut self) {
        wipe(&mut self.0)
    }
}

#[derive(Serialize, Deserialize)]
pub struct Payload {
    pub kind: Kind,
    width: u32,
    height: u32,
    size: usize,
    #[serde(skip)]
    data: Bytes,
}
impl Payload {
    pub fn from_item(item: &mut Item) -> Result<Self> {
        ensure!(item.validate().is_ok());
        let kind = item.format().into();
        let (width, height, bytes) = match item {
            Item::Text(s) => (0, 0, std::mem::take(s).into_bytes()),
            Item::Image {
                width,
                height,
                rgba,
            } => (*width, *height, std::mem::take(rgba)),
            Item::Files(_) => (0, 0, vec![]),
        };
        Ok(Self {
            kind,
            width,
            height,
            size: bytes.len(),
            data: Bytes(bytes),
        })
    }
    pub fn paths(_paths: &[PathBuf]) -> Result<Self> {
        Err(crate::workstation::unsupported())
    }
    pub fn into_paths(self) -> Result<Vec<PathBuf>> {
        Err(crate::workstation::unsupported())
    }
    pub fn into_item(mut self) -> Result<Item> {
        ensure!(self.size == self.data.0.len());
        let bytes = std::mem::take(&mut self.data.0);
        let item = match self.kind {
            Kind::Text => Item::Text(String::from_utf8(bytes)?),
            Kind::Image => Item::Image {
                width: self.width,
                height: self.height,
                rgba: bytes,
            },
            Kind::Files => anyhow::bail!("file paths require local approval"),
        };
        ensure!(item.validate().is_ok());
        Ok(item)
    }
}
