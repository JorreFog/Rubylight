//! What sway and Hyprland do for a program that asks over their own sockets: displays without
//! hardware, for a PC without the virtual display driver, and the display new windows open on.
use anyhow::{Context, Result, bail, ensure};
use rubylight_linux_desktop as desktop;
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    time::Duration,
};

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Sway,
    Hyprland,
}
fn kind() -> Option<Kind> {
    if std::env::var_os("SWAYSOCK").is_some() {
        Some(Kind::Sway)
    } else if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
        Some(Kind::Hyprland)
    } else {
        None
    }
}
pub(crate) fn makes_displays() -> bool {
    kind().is_some()
}
const PATIENCE: Duration = Duration::from_secs(3);
fn sway(command: &str) -> Result<()> {
    let path = std::env::var_os("SWAYSOCK").context("SWAYSOCK is not set")?;
    let mut socket = UnixStream::connect(path).context("connecting to sway")?;
    socket.set_read_timeout(Some(PATIENCE))?;
    let mut message = b"i3-ipc".to_vec();
    message.extend_from_slice(&u32::try_from(command.len())?.to_ne_bytes());
    message.extend_from_slice(&0u32.to_ne_bytes());
    message.extend_from_slice(command.as_bytes());
    socket.write_all(&message)?;
    let mut head = [0; 14];
    socket.read_exact(&mut head)?;
    let length = u32::from_ne_bytes([head[6], head[7], head[8], head[9]]);
    ensure!(length < 1 << 20, "sway's answer is too long");
    let mut body = vec![0; length as usize];
    socket.read_exact(&mut body)?;
    let answer: serde_json::Value = serde_json::from_slice(&body)?;
    match answer
        .as_array()
        .and_then(|all| all.iter().find(|one| one["success"] != true))
    {
        Some(refused) => bail!("sway refused \"{command}\": {}", refused["error"]),
        None => Ok(()),
    }
}
fn hyprland(command: &str) -> Result<()> {
    let signature =
        std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").context("Hyprland is not running")?;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is not set")?;
    let path = PathBuf::from(runtime)
        .join("hypr")
        .join(signature)
        .join(".socket.sock");
    let mut socket = UnixStream::connect(path).context("connecting to Hyprland")?;
    socket.set_read_timeout(Some(PATIENCE))?;
    socket.write_all(command.as_bytes())?;
    let mut answer = String::new();
    socket.read_to_string(&mut answer)?;
    ensure!(
        answer.trim() == "ok",
        "Hyprland refused \"{command}\": {answer}"
    );
    Ok(())
}
/// New windows open on this display from now on.
pub(crate) fn focus(output: &str) {
    let result = match kind() {
        Some(Kind::Sway) => sway(&format!("focus output \"{output}\"")),
        Some(Kind::Hyprland) => hyprland(&format!("dispatch focusmonitor {output}")),
        None => return,
    };
    if let Err(error) = result {
        tracing::warn!(output, error = %format!("{error:#}"), "the stream's display did not get the focus");
    }
}
/// A display the compositor made without hardware; dropping it takes it away.
pub(crate) struct Headless {
    pub name: String,
    kind: Kind,
}
impl Headless {
    pub fn create() -> Result<Self> {
        let kind = kind().context("this compositor makes no virtual displays")?;
        let before: Vec<String> = desktop::heads()?.into_iter().map(|h| h.name).collect();
        match kind {
            Kind::Sway => sway("create_output")?,
            Kind::Hyprland => hyprland("output create headless")?,
        }
        let mut name = None;
        desktop::wait_outputs(PATIENCE, |outputs| {
            name = outputs
                .iter()
                .find(|output| !before.contains(&output.name))
                .map(|output| output.name.clone());
            name.is_some()
        })?;
        let name = name.context("the compositor's virtual display did not appear")?;
        Ok(Self { name, kind })
    }
}
impl Drop for Headless {
    fn drop(&mut self) {
        let result = match self.kind {
            Kind::Sway => sway(&format!("output \"{}\" unplug", self.name)),
            Kind::Hyprland => hyprland(&format!("output remove {}", self.name)),
        };
        if let Err(error) = result {
            tracing::warn!(output = %self.name, error = %format!("{error:#}"), "the virtual display could not be removed");
        }
    }
}
