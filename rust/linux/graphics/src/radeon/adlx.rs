//! AMD's 3D driver settings are read and written through ADLX, which exists for Windows only.
//! Mesa and amdgpu have no such settings, so the console's panel says that there are none.
use super::{
    control::{BackendError, GpuIdentity, GpuInfo, RadeonBackend},
    model::{Setting, Value},
};
use anyhow::{Result, bail};
use serde::Serialize;

const REASON: &str = "AMD's driver settings (ADLX) exist for Windows only";

#[derive(Clone, Debug, Serialize)]
pub struct GpuReport {
    pub id: i32,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub driver_path: Option<String>,
    pub driver: DriverInfo,
    pub settings: Vec<Setting>,
}
#[derive(Clone, Debug, Default, Serialize)]
pub struct DriverInfo {
    pub amd_software_version: Option<String>,
    pub amd_software_edition: Option<String>,
    pub driver_version: Option<String>,
    pub windows_driver_version: Option<String>,
}
#[derive(Clone, Debug, Serialize)]
pub struct AdlxInfo {
    pub runtime_version: Option<String>,
    pub requested_version: String,
    pub header_sdk_version: &'static str,
    pub initialize: String,
    pub services_interface: Option<&'static str>,
}
#[derive(Clone, Debug, Serialize)]
pub struct Probe {
    pub adlx: AdlxInfo,
    pub gpus: Vec<GpuReport>,
}
pub fn probe() -> Result<Probe> {
    bail!(REASON)
}
pub fn gpus() -> Result<Vec<GpuInfo>> {
    bail!(REASON)
}
pub fn gpu_identities() -> Result<Vec<GpuIdentity>> {
    bail!(REASON)
}
pub fn amd_software_version() -> Result<Option<String>> {
    bail!(REASON)
}
pub struct AdlxBackend;
impl RadeonBackend for AdlxBackend {
    fn read(&mut self, _gpu: i32) -> Result<Vec<Setting>, BackendError> {
        Err(BackendError(REASON.into()))
    }
    fn write(&mut self, _gpu: i32, _id: &str, _value: &Value) -> Result<(), BackendError> {
        Err(BackendError(REASON.into()))
    }
}
