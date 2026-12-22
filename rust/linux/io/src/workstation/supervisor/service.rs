//! What the host asks a workstation's worker.
use crate::workstation::{Never, unsupported};
use anyhow::Result;
use bulk::{Kind, Payload};
use butterpollo_session::workstation::{IsolationEvidence, provider::ProviderSession};
use serde::{Deserialize, Serialize};
use std::{sync::Arc, time::Instant};

pub mod bulk;

#[derive(Serialize, Deserialize)]
pub enum Operation {
    Observe,
    Inventory,
    Resize {
        previous: Vec<u8>,
        desired: Vec<u8>,
    },
    First,
    Desktop {
        app: u64,
        generation: u64,
    },
    Terminal {
        app: u64,
        generation: u64,
    },
    Restart {
        generation: u64,
    },
    Clipboard,
    ClearClipboard {
        pending: Option<u32>,
    },
    Read(u32, Kind),
    Write(u32, Payload),
    Playback {
        route: u64,
        limit: u8,
    },
    StopPlayback(u64),
    Close {
        app: u64,
        pid: u32,
        created: u64,
        wait: bool,
    },
    Browser {
        visit: u64,
        app: u64,
        event: [u8; 16],
        wheel: Option<(i16, bool)>,
    },
    ReleaseBrowser(u64),
    Release {
        input: bool,
        media: bool,
    },
}
#[derive(Serialize, Deserialize)]
pub struct Process {
    pub app: u64,
    pub pid: u32,
    pub created: u64,
    pub size: Option<(u32, u32)>,
    pub additional: Vec<u64>,
}
/// One 5 ms stereo block from a pinned child process mix. The age is
/// measured relative to the start of the worker call, never a wall clock.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaybackPacket {
    pub age_us: u32,
    pub samples: Vec<i16>,
}
impl Drop for PlaybackPacket {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.samples);
    }
}
#[derive(Serialize, Deserialize)]
pub enum Answer {
    Sample {
        leases: [u64; 5],
        n: u64,
    },
    Inventory {
        displays: Vec<u8>,
        processes: Vec<Process>,
    },
    Frame(u64),
    Revision(u32, Option<Kind>),
    Data(Payload),
    Audio(Vec<PlaybackPacket>),
    Done,
    Denied,
    Authorize,
}

pub fn fenced() -> bool {
    false
}

/// A link no worker is ever at the end of.
#[derive(Clone, Default)]
pub struct WorkerLink(Option<Never>);
impl WorkerLink {
    pub fn with_video(
        self,
        _video: butterpollo_media_policy::workstation::app_video::AppVideo,
    ) -> Self {
        self
    }
    pub fn security_keys(
        &self,
        _session: &ProviderSession,
    ) -> Option<Arc<crate::workstation::webauthn::Bridge>> {
        None
    }
    pub fn console_user(
        &self,
        _session: &ProviderSession,
    ) -> Option<crate::user_folder::ExpectedUser> {
        None
    }
    pub fn interrupt_keys(&self) {}
    pub fn confirm_exit(&self, _session: &ProviderSession) -> Result<bool> {
        Err(unsupported())
    }
    pub fn interrupt(&self) {}
    pub fn call_playback(
        &self,
        _session: &ProviderSession,
        _op: Operation,
        _allowed: &dyn Fn() -> bool,
    ) -> Result<Answer> {
        Err(unsupported())
    }
    pub fn call_microphone(
        &self,
        _session: &ProviderSession,
        _samples: &[i16],
        _started: Instant,
        _allowed: &dyn Fn() -> bool,
    ) -> Result<bool> {
        Err(unsupported())
    }
    pub fn call(
        &self,
        _session: &ProviderSession,
        _op: Operation,
        _allowed: &dyn Fn() -> bool,
    ) -> Result<Answer> {
        Err(unsupported())
    }
    pub fn observe(&self, _session: &ProviderSession) -> Result<IsolationEvidence> {
        Err(unsupported())
    }
}
