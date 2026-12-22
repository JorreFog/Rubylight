//! Upstream runs each driver call in a helper process, so that a driver that hangs cannot stop
//! the host. There is no such call to make here.
use super::{
    adlx::AdlxBackend,
    control::{BackendError, RadeonBackend},
    model::{Setting, Value},
};
use crate::user_helper::UserLauncher;
use std::sync::Arc;

/// The helper process' own main.
pub fn run() -> i32 {
    1
}
#[derive(Clone, Debug)]
pub struct HelperBackend(());
impl HelperBackend {
    pub fn host() -> Result<Self, BackendError> {
        Ok(Self(()))
    }
    pub fn host_with(_launcher: Arc<dyn UserLauncher>) -> Result<Self, BackendError> {
        Ok(Self(()))
    }
}
impl RadeonBackend for HelperBackend {
    fn read(&mut self, gpu: i32) -> Result<Vec<Setting>, BackendError> {
        AdlxBackend.read(gpu)
    }
    fn write(&mut self, gpu: i32, id: &str, value: &Value) -> Result<(), BackendError> {
        AdlxBackend.write(gpu, id, value)
    }
}
