//! A session of one game in several instances. None starts here.
use super::pads::Dropped;
use crate::input::PadReport;
use anyhow::Result;
use butterpollo_input_policy::input::Input;
use butterpollo_session::{
    audio_scope::Identity,
    nucleus::{
        coop,
        elevation::{Account, Run},
        handler::Handler,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
    time::Duration,
};

pub const UNHOOKED: &str = "nucleus_unhooked";

pub fn audio_limit(_build: Option<u32>) -> Option<String> {
    None
}
/// What a session tells about its instances as it runs.
pub trait Told: Send + Sync {
    /// Each slot's instance processes (its root and every process it
    /// started) after every pass, from the pass that finds the instance on:
    /// before its window shows, and often before the game opens its sound.
    fn found(&self, trees: &[BTreeSet<Identity>]);
    /// The instances' processes `pids`, still running, are about to be
    /// stopped with the session.
    fn stopping(&self, pids: &[u32]);
    /// ...and were stopped.
    fn stopped(&self);
}
pub type Instances = Arc<dyn Told>;
/// What starts a session.
pub struct Start<'a> {
    pub id: u32,
    pub kind: coop::Kind,
    /// The host's Nucleus Co-op folder, which keeps the compatibility
    /// settings' file.
    pub folder: &'a Path,
    /// The signed-in user's own copy ([`super::user_copy`]) when the
    /// session runs it as them without administrator rights; None runs
    /// `folder` elevated.
    pub user_copy: Option<&'a Path>,
    pub handler: &'a Handler,
    /// The game's .exe as Nucleus starts it: the user's added game's, or the
    /// one Rubylight's handler is for.
    pub exe_path: &'a str,
    /// The Steam app the game was found from, for Rubylight's own handler
    /// .
    pub steam_app: Option<u32>,
    /// The game as the stream names it.
    pub title: &'a str,
    pub players: usize,
    /// The first player's device id and name.
    pub owner: (&'a str, &'a str),
    /// The first player's stream size.
    pub size: (u32, u32),
    /// Told the instances as the session finds them.
    pub instances: Option<Instances>,
}

pub struct Running(super::Never);
impl Running {
    pub fn with_session<R>(&self, _f: impl FnOnce(&mut coop::Session) -> R) -> R {
        match self.0 {}
    }
    pub fn windows(&self) -> Vec<Option<u64>> {
        match self.0 {}
    }
    pub fn capture_target(&self, _slot: usize, _display: &str) -> Result<String> {
        match self.0 {}
    }
    pub fn resize(&self, _slot: usize, _size: (u32, u32)) -> Result<()> {
        match self.0 {}
    }
    pub fn input(&self, _device: &str, _event: Input) -> Result<(), Dropped> {
        match self.0 {}
    }
    pub fn feedback(&self) -> Vec<(usize, PadReport)> {
        match self.0 {}
    }
    pub fn audio(&self, _slot: usize) -> Result<crate::process::AudioProcess> {
        match self.0 {}
    }
    pub fn stop(&self) {
        match self.0 {}
    }
}
pub fn start_on_pc(
    _start: &Start,
    _policy: butterpollo_input_policy::input_policy::Policy,
    _warnings: Arc<butterpollo_session::session::Warnings>,
) -> Result<Running> {
    Err(super::unsupported())
}
pub fn ready(_folder: &Path, _run: Run) -> Result<()> {
    Err(super::unsupported())
}
pub fn steam_environment(_steam_app: Option<u32>) -> BTreeMap<String, String> {
    BTreeMap::new()
}
pub struct Opened(super::Never);
impl Opened {
    pub fn pid(&self) -> u32 {
        match self.0 {}
    }
    pub fn running(&self) -> Result<bool> {
        match self.0 {}
    }
    pub fn close(&self, _timeout: Duration) -> Result<()> {
        match self.0 {}
    }
}
pub fn open(_folder: &Path) -> Result<Opened> {
    Err(super::unsupported())
}
pub fn running() -> Result<Option<u32>> {
    Ok(None)
}
/// What [`open`] refuses with when the signed-in `account` has no elevated
/// token, with what to do or what still runs; the console says the same
/// before the button is pressed.
pub fn needs_administrator(_account: Account) -> String {
    super::unsupported().to_string()
}
/// Why a session does not start while Nucleus Co-op process `pid` runs.
pub fn already_running(pid: u32) -> String {
    format!(
        "The co-op helper is already running on the PC (process {pid}): close it, then start the stream again"
    )
}
