//! The helpers a workstation runs in. None start here.
use super::{Never, unsupported};
use crate::ipc::WorkstationMedia;
use anyhow::Result;
use butterpollo_config::config::Config;
use butterpollo_media_policy::{rtsp::Negotiated, workstation::app_video::AppVideo};
use butterpollo_session::{
    audio_scope::Identity,
    workstation::{
        child::ChildSessions,
        presentation::{
            bridge::{ApprovalScope, Selection},
            feed::WindowSource,
        },
        provider::ProviderError,
        supervisor::{
            AccountKey, Application, Channel, LaunchBackend, Launcher, Reply, Request,
            SupervisedDesktop, VideoLauncher, WorkerStamp,
        },
    },
};
use service::{Answer, Operation, Process};

pub mod service;
pub mod setup;
pub mod share;

type ProviderResult<T> = std::result::Result<T, ProviderError>;

use super::identity::ApprovedExecutable;
pub use super::identity::WorkerIdentity;

#[derive(Clone)]
pub struct ApprovedApplication(Never);
impl ApprovedApplication {
    pub fn new(
        _id: u64,
        _image: ApprovedExecutable,
        _negotiated: &Negotiated,
        _config: &Config,
    ) -> Result<Self> {
        Err(unsupported())
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaybackSource {
    pub app: u64,
    pub identity: Identity,
}

pub trait WindowFactory: LaunchBackend<WorkerIdentity> {
    type Source: WindowSource<Encoded = Vec<u8>>;
    fn configure_video(&mut self, video: AppVideo) -> Result<()>;
    fn approve(&mut self, id: u64, image: ApprovedExecutable, video: AppVideo) -> Result<()>;
    fn withdraw(&mut self, id: u64);
    fn select(
        &mut self,
        worker: &WorkerIdentity,
        generation: u64,
        scope: ApprovalScope,
        application: Application,
    ) -> ProviderResult<Selection>;
    fn claim(
        &mut self,
        worker: &WorkerIdentity,
        selection: Selection,
    ) -> ProviderResult<Self::Source>;
    fn clear(&mut self);
    fn prove_capture(&self, worker: &WorkerIdentity, hwnd: usize, size: (u32, u32)) -> Result<()>;
    fn first(
        &mut self,
        worker: &WorkerIdentity,
        generation: u64,
        allowed: &dyn Fn() -> bool,
    ) -> Result<()>;
    fn inventory(&mut self, worker: &WorkerIdentity) -> Result<Vec<Process>>;
    fn dispatch(
        &mut self,
        worker: &WorkerIdentity,
        op: Operation,
        allowed: &dyn Fn() -> bool,
    ) -> Result<Answer>;
    fn release(&mut self, media: bool) -> Result<()>;
    fn check_input(&mut self) -> Result<()>;
    fn playback_sources(&mut self, _worker: &WorkerIdentity) -> Result<Vec<PlaybackSource>> {
        Ok(Vec::new())
    }
}
/// This process is never a helper.
pub fn run_helper(_factory: impl WindowFactory) -> Option<Result<()>> {
    None
}

/// A launcher that starts nothing.
struct Nowhere;
struct NoHelper(Never);
impl Channel for NoHelper {
    fn exchange(&mut self, _request: Request) -> ProviderResult<Reply> {
        match self.0 {}
    }
    fn reap(&mut self) -> ProviderResult<()> {
        match self.0 {}
    }
}
impl Launcher for Nowhere {
    type Handle = NoHelper;
    fn owner(&mut self) -> ProviderResult<(NoHelper, u32)> {
        Err(ProviderError::Unavailable)
    }
    fn worker(
        &mut self,
        owner: &NoHelper,
        _pair: ChildSessions,
    ) -> ProviderResult<(NoHelper, WorkerStamp)> {
        match owner.0 {}
    }
    fn verify(
        &self,
        owner: &NoHelper,
        _worker: &NoHelper,
        _pair: ChildSessions,
        _stamp: WorkerStamp,
    ) -> ProviderResult<AccountKey> {
        match owner.0 {}
    }
    fn verify_closed(&self, owner: &NoHelper) -> ProviderResult<()> {
        match owner.0 {}
    }
}
impl VideoLauncher for Nowhere {
    type Media = WorkstationMedia;
    fn prepare_media(&self, worker: &NoHelper) -> ProviderResult<(WorkstationMedia, String)> {
        match worker.0 {}
    }
    fn verify_media(&self, worker: &NoHelper, _media: &WorkstationMedia) -> ProviderResult<()> {
        match worker.0 {}
    }
}
pub fn provisioned_desktop(
    sign_in: super::desktop::SignIn,
    _apps: Vec<ApprovedApplication>,
    _link: service::WorkerLink,
    _playback: bool,
    _microphone: bool,
) -> Result<
    SupervisedDesktop<impl VideoLauncher<Media = WorkstationMedia, Handle: Send> + Send + use<>>,
> {
    let _would_be = SupervisedDesktop::new(
        Nowhere,
        matches!(sign_in, super::desktop::SignIn::LocalWindowsPrompt),
    );
    if true {
        return Err(unsupported());
    }
    Ok(_would_be)
}
