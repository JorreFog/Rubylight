//! How a workstation signs in.
use std::time::Duration;

#[derive(Clone, Copy)]
pub enum SignIn {
    Automatic,
    LocalWindowsPrompt,
}
impl SignIn {
    pub fn timeout(self) -> Duration {
        match self {
            Self::Automatic => Duration::from_secs(20),
            Self::LocalWindowsPrompt => Duration::from_secs(120),
        }
    }
}
