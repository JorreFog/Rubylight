//! Programs and windows of a workstation. None exist here.
use super::{Never, unsupported};
use anyhow::Result;
use butterpollo_session::workstation::{
    presentation::feed::{self, video::Topology},
    provider::ProviderError,
};
use std::path::Path;

macro_rules! none {
    ($(#[$meta:meta])* $name:ident { $(fn $method:ident(&self $(, $arg:ident: $ty:ty)*) $(-> $out:ty)?;)* }) => {
        $(#[$meta])*
        pub struct $name(Never);
        #[allow(unused_variables)]
        impl $name {
            $(pub fn $method(&self $(, $arg: $ty)*) $(-> $out)? { match self.0 {} })*
        }
    };
}
none!(#[derive(Clone)] WorkerIdentity {
    fn recheck(&self) -> Result<()>;
    fn bind_process(&self, pid: u32) -> Result<BoundProcess>;
    fn recheck_process(&self, process: &BoundProcess) -> Result<()>;
    fn application_windows(&self, process: &BoundProcess) -> Result<Vec<BoundWindow>>;
    fn application_window(&self, process: &BoundProcess) -> Result<BoundWindow>;
    fn prepare_application(&self, image: &ApprovedExecutable) -> Result<PreparedApplication>;
    fn prepare_terminal(&self) -> Result<(ApprovedExecutable, PreparedApplication)>;
    fn bind_window(&self, process: &BoundProcess, hwnd: usize) -> Result<BoundWindow>;
    fn desktop_foreground(&self) -> Result<BoundWindow>;
    fn terminal_window(&self, host: &BoundProcess, shell: &BoundProcess) -> Result<BoundWindow>;
});
impl WorkerIdentity {
    pub fn refusal(_error: &anyhow::Error) -> Option<&'static str> {
        None
    }
}
none!(#[derive(Clone)] BoundProcess {
    fn creation_stamp(&self) -> u64;
    fn pid(&self) -> u32;
    fn exited(&self) -> Result<bool>;
});
none!(#[derive(Clone)] ApprovedExecutable {
    fn same_file(&self, other: &Self) -> bool;
    fn verify_instance(&self, bound: &BoundProcess) -> Result<()>;
});
impl ApprovedExecutable {
    pub fn pin(_path: &Path) -> Result<Self> {
        Err(unsupported())
    }
}
none!(PreparedApplication {
    fn process(&self) -> &BoundProcess;
});
impl PreparedApplication {
    pub fn start(self, _until: std::time::Instant) -> Result<BoundProcess> {
        match self.0 {}
    }
    pub fn start_terminal(self, _until: std::time::Instant) -> Result<BoundProcess> {
        match self.0 {}
    }
}
none!(BoundWindow {
    fn recheck_application(&self, worker: &WorkerIdentity) -> Result<()>;
    fn recheck_worker(&self, worker: &WorkerIdentity) -> Result<()>;
    fn recheck(&self) -> Result<()>;
    fn handle(&self) -> usize;
    fn pid(&self) -> u32;
    fn audio_process(&self) -> Result<crate::process::AudioProcess>;
    fn client_origin(&self) -> (i32, i32);
    fn dpi(&self) -> u32;
    fn size(&self) -> (u32, u32);
    fn check_keyboard_target(&self) -> Result<()>;
    fn pin_keyboard_target(&self) -> Result<FocusPin>;
    fn check_pointer_target(&self, x: u32, y: u32) -> Result<()>;
    fn pin_pointer_target(&self, x: u32, y: u32) -> Result<FocusPin>;
    fn activate_for_control(&self) -> Result<()>;
    fn private_input(&self) -> Result<WindowInput>;
    fn request_close(&self) -> Result<()>;
});
none!(FocusPin {
    fn recheck(&self) -> Result<()>;
    fn recheck_pointer(&self, x: u32, y: u32) -> Result<()>;
});
pub struct WindowInput(Never);
impl WindowInput {
    pub fn for_monitor(self, _origin: (i32, i32)) -> Self {
        match self.0 {}
    }
    pub fn wheel(&mut self, _x: u32, _y: u32, _delta: i16, _horizontal: bool) -> Result<()> {
        match self.0 {}
    }
    pub fn send(&mut self, _event: feed::input::Event) -> Result<()> {
        match self.0 {}
    }
    pub fn current(&self) -> bool {
        match self.0 {}
    }
    pub fn release(&mut self) -> Result<()> {
        match self.0 {}
    }
}
impl feed::input::Endpoint for WindowInput {
    fn recheck_input(&mut self) -> Result<bool, ProviderError> {
        match self.0 {}
    }
    fn deliver(&mut self, _event: feed::input::Event) -> Result<bool, ProviderError> {
        match self.0 {}
    }
    fn release_pen(&mut self) -> Result<bool, ProviderError> {
        match self.0 {}
    }
    fn close(self: Box<Self>) -> Result<(), ProviderError> {
        match self.0 {}
    }
}
pub enum ResizeDesktopObservation {
    Pinned(Box<ChildDisplayPin>),
    TransientGeometryChange,
}
#[derive(PartialEq)]
pub struct ChildDisplayPin(Never);
#[allow(unused_variables)]
impl ChildDisplayPin {
    pub fn desktop(worker: &WorkerIdentity) -> Result<Self> {
        match worker.0 {}
    }
    pub fn observe_desktop_for_resize(
        worker: &WorkerIdentity,
        expected_slot: u64,
    ) -> Result<ResizeDesktopObservation> {
        match worker.0 {}
    }
    pub fn acquire(target: &BoundWindow) -> Result<Self> {
        match target.0 {}
    }
    pub fn check_desktop(&self, worker: &WorkerIdentity) -> Result<()> {
        match self.0 {}
    }
    pub fn recheck(&self, target: &BoundWindow) -> Result<()> {
        match self.0 {}
    }
    pub fn topology(&self) -> &Topology {
        match self.0 {}
    }
    pub fn monitor(&self, worker: &WorkerIdentity) -> Result<(&str, usize, u32)> {
        match self.0 {}
    }
}
