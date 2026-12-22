//! The Rubylight display driver on Windows as its frame push capture sees it.
use anyhow::Result;
use butterpollo_win_display::display::rubylight_vdd::{
    self, MonitorStatus, SetFenceRingRequest, SetHardwareCursorRequest,
};
use butterpollo_win_graphics::capture::idd_push::{VddBridge, VddControl, VddOwned};
use std::sync::Arc;

struct HostVddControl(rubylight_vdd::Control);
impl VddControl for HostVddControl {
    fn caps(&self) -> u32 {
        self.0.info.caps
    }
    fn query(&self, session_id: u64) -> Result<MonitorStatus> {
        self.0.query(session_id)
    }
    fn set_fence_ring(&self, request: &SetFenceRingRequest) -> Result<()> {
        self.0.set_fence_ring(request)
    }
    fn clear_frame_ring(&self, session_id: u64) -> Result<()> {
        self.0.clear_frame_ring(session_id)
    }
    fn clear_frame_ring_generation(&self, session_id: u64, generation: u32) -> Result<()> {
        self.0.clear_frame_ring_generation(session_id, generation)
    }
    fn set_hardware_cursor(&self, request: &SetHardwareCursorRequest) -> Result<()> {
        self.0.set_hardware_cursor(request)
    }
    fn clear_hardware_cursor(&self, session_id: u64, generation: u32) -> Result<()> {
        self.0.clear_hardware_cursor(session_id, generation)
    }
}

pub(super) struct HostVddBridge;
impl VddBridge for HostVddBridge {
    fn owned_display(&self, name: &str) -> Result<Option<VddOwned>> {
        Ok(rubylight_vdd::owned_display(name)?.map(|owned| VddOwned {
            session_id: owned.session_id,
            adapter: owned.adapter,
            target: owned.target,
            wudf_pid: owned.wudf_pid,
            registration: owned.registration,
        }))
    }
    fn open_control(&self) -> Result<Box<dyn VddControl>> {
        Ok(Box::new(HostVddControl(rubylight_vdd::Control::open()?)))
    }
}

pub(super) fn bridge() -> Arc<dyn VddBridge> {
    Arc::new(HostVddBridge)
}
