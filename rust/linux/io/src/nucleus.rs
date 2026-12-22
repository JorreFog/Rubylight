//! Co-op on one PC. Nucleus Co-op, which starts and arranges a game's instances, is a Windows
//! program that hooks Windows games from outside, so none is found here and no session starts.
use anyhow::anyhow;
pub(crate) use std::convert::Infallible as Never;

fn unsupported() -> anyhow::Error {
    anyhow!("Nucleus Co-op needs Windows and is not available on Linux")
}

pub mod desktop {
    //! The desktop its instances would be on.
    #[derive(Default)]
    pub struct Win32;
}
pub mod elevation;
pub mod files;
pub mod install;
pub mod instances;
pub mod layers;
pub mod pads;
pub mod session;
pub mod user_copy;
