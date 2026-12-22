//! Whether controllers are visible to a second session.
pub use butterpollo_session::workstation::game::controllers::Exposure;

pub fn observe() -> Exposure {
    Exposure::Unknown
}
pub struct ControllerWatch(super::Never);
impl ControllerWatch {
    pub fn acquire() -> Result<Self, Exposure> {
        Err(Exposure::Unknown)
    }
    pub fn unchanged(&self) -> bool {
        match self.0 {}
    }
    pub fn recheck(&self) -> Result<(), Exposure> {
        match self.0 {}
    }
}
