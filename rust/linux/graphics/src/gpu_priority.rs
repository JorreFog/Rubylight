//! GPU scheduling. Linux has no scheduling class for a whole process; an encoder's queue priority
//! is asked for where the queue is made.
use anyhow::Result;

pub const AMD_REALTIME_KEY: &str = "amd_realtime_gpu_priority";
pub fn amd_realtime(config: &butterpollo_config::config::Config) -> bool {
    config.boolean(AMD_REALTIME_KEY, false)
}
pub fn configure(
    _gpu: &crate::capture::Device,
    _config: &butterpollo_config::config::Config,
) -> Result<()> {
    Ok(())
}
