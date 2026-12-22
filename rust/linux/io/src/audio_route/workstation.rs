//! Workstation Mode's audio checks. Workstation Mode runs a second Windows session, which has no
//! counterpart here, so every check refuses.
use serde::Serialize;

/// Stable diagnostic labels.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum PinRefusal {
    Com,
    Watch,
    Inventory,
    Notification,
    UnstableInventory,
    RenderCandidate,
    CaptureCandidate,
    DefaultOutput,
    DefaultMicrophone,
    SharedContainer,
    SharedEndpoint,
    DefaultContainer,
    Unknown,
}
impl std::fmt::Display for PinRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "workstation audio check failed at {self:?}")
    }
}
impl std::error::Error for PinRefusal {}

pub struct RouteChecks {
    pub playback: Result<(), PinRefusal>,
    pub duplex: Result<(), PinRefusal>,
}
impl RouteChecks {
    pub fn observe() -> Self {
        Self {
            playback: Err(PinRefusal::Unknown),
            duplex: Err(PinRefusal::Unknown),
        }
    }
}

/// Never made: [`Self::acquire`] always refuses.
pub struct ChildPlaybackPin(std::convert::Infallible);
impl ChildPlaybackPin {
    pub fn acquire(_worker: &crate::workstation::identity::WorkerIdentity) -> anyhow::Result<Self> {
        Err(PinRefusal::Unknown.into())
    }
    pub fn recheck(&self) -> anyhow::Result<()> {
        match self.0 {}
    }
    pub fn never(&self) -> ! {
        match self.0 {}
    }
}
