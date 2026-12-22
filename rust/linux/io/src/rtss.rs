//! RivaTuner Statistics Server is a Windows program; the host's own Vulkan layer limits frames on Linux
//! ([`crate::limiter`]).
pub fn worker(_name: &str, _parent: u32) -> anyhow::Result<()> {
    anyhow::bail!("RTSS does not run on Linux; the frame limiter is Rubylight's own")
}
