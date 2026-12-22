//! The virtual microphone a client speaks into, and the default recording device around it.
use super::*;

/// The node name of the host's microphone, made by [`crate::mic::Render`].
pub(crate) const MICROPHONE: &str = "rubylight-microphone";
pub(super) const JOURNAL: &str = "microphone-recovery.json";
static USERS: Mutex<usize> = Mutex::new(0);

pub(super) fn in_use() -> bool {
    *USERS.lock().unwrap_or_else(PoisonError::into_inner) > 0
}
/// Where the client's microphone is played: always there, as the host makes it when it opens.
pub fn steam_microphone(_endpoints: &[Endpoint]) -> Option<&'static Endpoint> {
    static OWN: std::sync::LazyLock<Endpoint> = std::sync::LazyLock::new(|| Endpoint {
        id: MICROPHONE.into(),
        name: "Rubylight Microphone".into(),
        description: "Rubylight Microphone".into(),
        adapter: String::new(),
        default: false,
        virtual_sink: true,
    });
    Some(&OWN)
}

/// The client's microphone as the default recording device, while it lives.
pub struct MicrophoneRoute {
    directory: PathBuf,
}
impl MicrophoneRoute {
    pub fn acquire(directory: &Path) -> Result<Self> {
        let mut users = USERS.lock().unwrap_or_else(PoisonError::into_inner);
        if *users == 0 {
            let connection = pw::connect()?;
            let pending = read(directory, JOURNAL);
            let journal = Journal {
                configured: match &pending {
                    Some(before) => before.configured.clone(),
                    None => connection.default(pw::Default::ConfiguredSource),
                },
                current: None,
                applied: MICROPHONE.into(),
            };
            save(directory, JOURNAL, &journal)?;
            hooks::mark_microphone(true)?;
            if let Err(error) = connection.set_default(true, Some(MICROPHONE)) {
                let _ = restore(directory, JOURNAL, true);
                let _ = hooks::mark_microphone(false);
                return Err(error);
            }
        }
        *users += 1;
        Ok(Self {
            directory: directory.into(),
        })
    }
}
impl Drop for MicrophoneRoute {
    fn drop(&mut self) {
        let mut users = USERS.lock().unwrap_or_else(PoisonError::into_inner);
        *users -= 1;
        if *users == 0 {
            let restored = restore(&self.directory, JOURNAL, true)
                .and_then(|()| hooks::mark_microphone(false));
            if let Err(error) = restored {
                tracing::warn!(error = %format!("{error:#}"), "the recording device was not restored");
            }
        }
    }
}
pub fn recover_microphone(directory: &Path) -> Result<()> {
    if in_use() {
        return Ok(());
    }
    restore(directory, JOURNAL, true)?;
    hooks::mark_microphone(false)
}

/// Defaults a driver installation could have moved. Nothing is installed here.
pub struct SavedDefaults(());
impl SavedDefaults {
    pub fn restore(&self) -> Result<()> {
        Ok(())
    }
}
pub fn install_steam_microphone(_config: &Config) -> Result<Option<SavedDefaults>> {
    Ok(None)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MicrophoneFormats {
    pub before: String,
    pub after: String,
    pub recording: String,
}
impl MicrophoneFormats {
    pub fn changed(&self) -> bool {
        self.before != self.after
    }
}
/// The host's microphone has one format, which PipeWire converts for whoever records.
pub fn match_steam_microphone_format(_playback: &str) -> Result<MicrophoneFormats> {
    let format = "48000 Hz, 2 channels, 32-bit float".to_owned();
    Ok(MicrophoneFormats {
        before: format.clone(),
        after: format.clone(),
        recording: format,
    })
}

/// The recording level of the microphone, which PipeWire keeps apart from any gain a program
/// applies to itself.
pub struct SteamMicrophoneGain(());
impl SteamMicrophoneGain {
    pub fn open() -> Result<Self> {
        Ok(Self(()))
    }
    pub fn limit(&self) -> Result<Option<f32>> {
        Ok(None)
    }
}
