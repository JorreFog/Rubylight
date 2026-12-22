//! Local launcher discovery. Scanning never starts a launcher or changes its files.
use anyhow::{Context, Result};
use butterpollo_session::library::{self, Game, Launch, Source};
use serde::Serialize;
#[cfg(test)]
use std::collections::BTreeMap;
use std::{
    borrow::Cow,
    io::Read,
    path::{Path, PathBuf},
};

mod launchers;
mod registry;
mod store;

#[cfg(test)]
use launchers::gog_registered;

#[derive(Serialize)]
pub struct SourceStatus {
    pub source: Source,
    pub name: &'static str,
    pub state: &'static str,
    pub errors: Vec<String>,
    /// Windows named no signed-in user, so the source's games were not read (Microsoft Store
    /// and Xbox, or per-user Epic Games Launcher at the sign-in screen): [`Discovery::skipped`],
    /// not "not installed".
    #[serde(skip)]
    pub signed_out: bool,
}
pub struct Discovery {
    pub sources: Vec<SourceStatus>,
    pub games: Vec<Game>,
}

fn bytes(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .with_context(|| format!("Reading {}", path.display()))?
        .take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() <= 16 * 1024 * 1024,
        "Launcher record is too large: {}",
        path.display()
    );
    Ok(bytes)
}
/// Windows directory/path length threshold (UTF-16 code units) at which filesystem calls switch
/// to extended-length (`\\?\`) paths to avoid the legacy 260-char `MAX_PATH` limit.
const WINDOWS_EXTENDED_PATH_THRESHOLD: usize = 248;

/// Returns a Windows extended-length (`\\?\` or `\\?\UNC\`) path when `path` is an absolute path
/// at or above [`WINDOWS_EXTENDED_PATH_THRESHOLD`] UTF-16 code units, preserving shorter,
/// relative, or already-prefixed paths unchanged.
///
/// Used only for filesystem API calls (`read_dir`, `symlink_metadata`, `metadata`) so display
/// and launch paths stored on [`Game`] remain clean and unprefixed.
fn fs_path(path: &Path) -> Cow<'_, Path> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    const BS: u16 = b'\\' as u16;
    const FS: u16 = b'/' as u16;
    const COLON: u16 = b':' as u16;
    const QMARK: u16 = b'?' as u16;
    const DOT: u16 = b'.' as u16;
    let is_sep = |unit: u16| unit == BS || unit == FS;

    if path.as_os_str().encode_wide().count() < WINDOWS_EXTENDED_PATH_THRESHOLD {
        return Cow::Borrowed(path);
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.len() >= 4
        && is_sep(wide[0])
        && is_sep(wide[1])
        && (wide[2] == QMARK || wide[2] == DOT)
        && is_sep(wide[3])
    {
        return Cow::Borrowed(path);
    }
    // Windows skips path normalization for `\\?\` paths, so leave paths containing `.` or `..`
    // segments untouched rather than emitting an unnormalized extended-length path.
    let has_dot_segment = wide
        .split(|&unit| is_sep(unit))
        .any(|segment| segment == [DOT] || segment == [DOT, DOT]);
    if has_dot_segment
        || path.components().any(|component| {
            matches!(
                component,
                std::path::Component::CurDir | std::path::Component::ParentDir
            )
        })
    {
        return Cow::Borrowed(path);
    }

    let push_normalized = |out: &mut Vec<u16>, tail: &[u16]| {
        for &unit in tail {
            if is_sep(unit) {
                if out.last().copied() != Some(BS) {
                    out.push(BS);
                }
            } else {
                out.push(unit);
            }
        }
    };

    // UNC share path: \\server\share\... -> \\?\UNC\server\share\...
    if wide.len() >= 3 && is_sep(wide[0]) && is_sep(wide[1]) && !is_sep(wide[2]) {
        let mut out = Vec::with_capacity(wide.len() + 6);
        out.extend_from_slice(&[BS, BS, QMARK, BS, b'U' as u16, b'N' as u16, b'C' as u16, BS]);
        push_normalized(&mut out, &wide[2..]);
        return Cow::Owned(PathBuf::from(std::ffi::OsString::from_wide(&out)));
    }

    // Drive-letter absolute path: C:\... -> \\?\C:\...
    if wide.len() >= 3
        && wide[0] <= u8::MAX as u16
        && (wide[0] as u8).is_ascii_alphabetic()
        && wide[1] == COLON
        && is_sep(wide[2])
    {
        let mut out = Vec::with_capacity(wide.len() + 4);
        out.extend_from_slice(&[BS, BS, QMARK, BS, wide[0], COLON, BS]);
        push_normalized(&mut out, &wide[3..]);
        return Cow::Owned(PathBuf::from(std::ffi::OsString::from_wide(&out)));
    }

    Cow::Borrowed(path)
}

fn files(folder: &Path, errors: &mut Vec<String>) -> Vec<PathBuf> {
    match std::fs::read_dir(fs_path(folder).as_ref()) {
        Ok(entries) => entries
            .filter_map(|entry| match entry {
                Ok(entry) => Some(folder.join(entry.file_name())),
                Err(error) => {
                    errors.push(format!("Reading {}: {error}", folder.display()));
                    None
                }
            })
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => vec![],
        Err(error) => {
            errors.push(format!("Reading {}: {error}", folder.display()));
            vec![]
        }
    }
}
/// Whether `path` sits on a local drive of this PC (never touching network shares as SYSTEM).
pub(super) fn on_this_pc(path: &Path) -> bool {
    butterpollo_session::nucleus::generic::on_this_pc(&path.to_string_lossy()).is_some()
}
fn add(result: Result<Option<Game>>, games: &mut Vec<Game>, errors: &mut Vec<String>) {
    match result {
        Ok(Some(mut game)) => {
            let install_dir = Path::new(&game.install_dir);
            if game.source != Source::Local && !on_this_pc(install_dir) {
                return;
            }
            if !install_dir.is_dir() {
                return;
            }
            if game.cover.is_none() {
                game.cover = ["cover.png", "cover.jpg", "folder.jpg"]
                    .iter()
                    .map(|file| install_dir.join(file))
                    .find(|file| file.is_file());
            }
            games.push(game);
        }
        Ok(None) => {}
        // With its causes: the outermost context alone names only the record or package.
        Err(error) => errors.push(format!("{error:#}")),
    }
}

/// How many files and folders the scan looks at in one game folder.
const GAME_FOLDER_ENTRIES: usize = if cfg!(test) { 100 } else { 2000 };
/// The programs in a game folder and up to two folders below it, the top first, leaving
/// out the folders that never hold the game's own program, and not following links.
/// Whether the scan stopped at [`GAME_FOLDER_ENTRIES`] before it read them all.
fn programs(folder: &Path, errors: &mut Vec<String>) -> (Vec<library::Program>, bool) {
    let mut found = vec![];
    let mut pending = std::collections::VecDeque::from([(PathBuf::new(), 0)]);
    let mut seen = 0;
    while let Some((relative, depth)) = pending.pop_front() {
        for path in files(&folder.join(&relative), errors) {
            seen += 1;
            if seen > GAME_FOLDER_ENTRIES {
                return (found, true);
            }
            let (Some(name), Ok(metadata)) = (
                path.file_name(),
                std::fs::symlink_metadata(fs_path(&path).as_ref()),
            ) else {
                continue;
            };
            let lower = name.to_string_lossy().to_lowercase();
            let relative = relative.join(name);
            if metadata.is_dir() {
                if depth < 2 && !library::LOCAL_SKIPPED_FOLDERS.contains(&lower.as_str()) {
                    pending.push_back((relative, depth + 1));
                }
            } else if metadata.is_file() && lower.ends_with(".exe") {
                found.push(library::Program {
                    path: relative,
                    size: metadata.len(),
                });
            }
        }
    }
    (found, false)
}

/// Why a configured game folder cannot be read, if it cannot. The host runs as a
/// service, which does not see the drive letters a user mapped.
fn unreadable_root(root: &Path) -> Option<String> {
    let shown = root.display();
    if !root.is_absolute() {
        return Some(format!("The game folder {shown} is not a full path."));
    }
    let os_root = fs_path(root);
    if os_root.is_dir() {
        return None;
    }
    if os_root.exists() {
        return Some(format!("The game folder {shown} is a file, not a folder."));
    }
    let drive = root.ancestors().last().unwrap_or(root);
    Some(if drive.exists() {
        format!("The game folder {shown} does not exist.")
    } else {
        format!(
            "The game folder {shown} is on a drive the host cannot see. A mapped network drive belongs to one user: enter its network path (\\\\server\\share) instead."
        )
    })
}
/// Folders a drive or a folder of games holds that are not games: hidden and system
/// folders, such as `$RECYCLE.BIN` and `System Volume Information`.
fn hidden_folder(folder: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN_OR_SYSTEM: u32 = 0x2 | 0x4;
    folder
        .file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with('$'))
        || std::fs::metadata(fs_path(folder).as_ref())
            .is_ok_and(|metadata| metadata.file_attributes() & HIDDEN_OR_SYSTEM != 0)
}

/// Maximum filesystem entries inspected for a single ROM profile before stopping.
const ROM_PROFILE_ENTRIES: usize = 10_000;
/// Maximum subdirectory nesting scanned when a ROM profile enables recursive scanning.
const ROM_MAX_DEPTH: usize = 6;
/// Maximum per-profile skip warnings emitted into `butterpollo.log` so unreadable trees do not spam.
const ROM_SKIP_WARN_LIMIT: usize = 20;

/// Result of inspecting a single filesystem entry during a ROM folder scan.
#[derive(Debug, PartialEq, Eq)]
enum RomEntryKind {
    /// Regular file, or a symlink/reparse point resolving to a regular file.
    File,
    /// Regular directory (never a symlink) that may be recursed into.
    Directory,
    /// Symlink or junction resolving to a directory (never recursed into).
    LinkedDirectory,
    /// Non-file, non-directory entry (or an unrelated symlink/reparse point).
    Other,
}

/// Classifies a ROM folder entry from its `symlink_metadata` flags, resolving file symlinks
/// via `follow` while never turning symlinked directories into recursable [`RomEntryKind::Directory`].
fn classify_rom_entry<F>(
    is_symlink: bool,
    is_dir: bool,
    is_file: bool,
    matches_extension: bool,
    follow: F,
) -> std::io::Result<RomEntryKind>
where
    F: FnOnce() -> std::io::Result<(bool, bool)>,
{
    if is_symlink {
        if !matches_extension {
            return Ok(RomEntryKind::Other);
        }
        let (target_is_file, target_is_dir) = follow()?;
        return Ok(if target_is_file {
            RomEntryKind::File
        } else if target_is_dir {
            RomEntryKind::LinkedDirectory
        } else {
            RomEntryKind::Other
        });
    }
    if is_dir {
        return Ok(RomEntryKind::Directory);
    }
    if is_file {
        return Ok(RomEntryKind::File);
    }
    if !matches_extension {
        return Ok(RomEntryKind::Other);
    }
    let (target_is_file, target_is_dir) = follow()?;
    Ok(if target_is_file {
        RomEntryKind::File
    } else if target_is_dir {
        RomEntryKind::LinkedDirectory
    } else {
        RomEntryKind::Other
    })
}

fn warn_rom_skip(
    warnings: &mut usize,
    profile: &str,
    path: &Path,
    error: Option<&std::io::Error>,
    message: &'static str,
) {
    *warnings = warnings.saturating_add(1);
    if *warnings <= ROM_SKIP_WARN_LIMIT {
        if let Some(error) = error {
            tracing::warn!(profile, path = %path.display(), %error, "{message}");
        } else {
            tracing::warn!(profile, path = %path.display(), "{message}");
        }
    }
}

/// Per-ROM sidecar cover next to a ROM file (`<stem>.{png,jpg,jpeg}`), or
/// `cover.{png,jpg,jpeg}` / `folder.{png,jpg,jpeg}` when the ROM sits inside a
/// dedicated subfolder below `rom_root` (never inheriting from the shared root).
fn rom_sidecar_cover(rom_path: &Path, rom_root: &Path) -> Option<PathBuf> {
    let parent = rom_path.parent()?;
    let stem = rom_path.file_stem()?.to_string_lossy();
    if let Some(exact) = ["png", "jpg", "jpeg"]
        .into_iter()
        .map(|ext| parent.join(format!("{stem}.{ext}")))
        .find(|candidate| fs_path(candidate).is_file())
    {
        return Some(exact);
    }
    let in_subfolder = library::folder_key(&parent.to_string_lossy())
        != library::folder_key(&rom_root.to_string_lossy());
    if !in_subfolder {
        return None;
    }
    [
        "cover.png",
        "cover.jpg",
        "cover.jpeg",
        "folder.png",
        "folder.jpg",
        "folder.jpeg",
    ]
    .into_iter()
    .map(|name| parent.join(name))
    .find(|candidate| fs_path(candidate).is_file())
}

/// Scans configured emulator ROM-folder profiles for matching ROM files, following file symlinks
/// while never recursing into directory symlinks.
fn roms(settings: &library::Settings, games: &mut Vec<Game>, errors: &mut Vec<String>) {
    for profile in &settings.rom_profiles {
        if let Some(error) = unreadable_root(&profile.rom_dir) {
            errors.push(format!("{}: {error}", profile.name));
            continue;
        }
        let emulator_available = fs_path(&profile.emulator).is_file();
        if !emulator_available {
            errors.push(format!(
                "{}: Emulator executable was not found: {}",
                profile.name,
                profile.emulator.display()
            ));
        }
        let mut pending = std::collections::VecDeque::from([(profile.rom_dir.clone(), 0usize)]);
        let mut seen = 0usize;
        let mut skipped_warnings = 0usize;
        let mut cut_short = false;
        while let Some((dir, depth)) = pending.pop_front() {
            for path in files(&dir, errors) {
                seen += 1;
                if seen > ROM_PROFILE_ENTRIES {
                    cut_short = true;
                    break;
                }
                let os_path = fs_path(&path);
                let metadata = match std::fs::symlink_metadata(os_path.as_ref()) {
                    Ok(metadata) => metadata,
                    Err(error) => {
                        warn_rom_skip(
                            &mut skipped_warnings,
                            &profile.name,
                            &path,
                            Some(&error),
                            "skipping unreadable entry during ROM folder scan",
                        );
                        continue;
                    }
                };
                let matches_ext = profile.matches_extension(&path);
                let kind = match classify_rom_entry(
                    metadata.file_type().is_symlink(),
                    metadata.is_dir(),
                    metadata.is_file(),
                    matches_ext,
                    || {
                        let target = std::fs::metadata(os_path.as_ref())?;
                        Ok((target.is_file(), target.is_dir()))
                    },
                ) {
                    Ok(kind) => kind,
                    Err(error) => {
                        warn_rom_skip(
                            &mut skipped_warnings,
                            &profile.name,
                            &path,
                            Some(&error),
                            "skipping broken or unreadable ROM symlink",
                        );
                        continue;
                    }
                };
                match kind {
                    RomEntryKind::File if matches_ext => {
                        if let Some(mut game) =
                            library::rom_game(profile, &path, emulator_available)
                        {
                            game.cover = rom_sidecar_cover(&path, &profile.rom_dir);
                            games.push(game);
                        }
                    }
                    RomEntryKind::File => {}
                    RomEntryKind::Directory => {
                        if matches_ext {
                            warn_rom_skip(
                                &mut skipped_warnings,
                                &profile.name,
                                &path,
                                None,
                                "skipping directory matching ROM extension (split ROM folder is a directory, not a single file)",
                            );
                        }
                        if profile.recursive && depth < ROM_MAX_DEPTH && !hidden_folder(&path) {
                            pending.push_back((path, depth + 1));
                        }
                    }
                    RomEntryKind::LinkedDirectory => {
                        warn_rom_skip(
                            &mut skipped_warnings,
                            &profile.name,
                            &path,
                            None,
                            "skipping symlink or junction matching ROM extension that points to a directory",
                        );
                    }
                    RomEntryKind::Other if matches_ext => {
                        warn_rom_skip(
                            &mut skipped_warnings,
                            &profile.name,
                            &path,
                            None,
                            "skipping ROM entry whose target is not a regular file",
                        );
                    }
                    RomEntryKind::Other => {}
                }
            }
            if cut_short {
                break;
            }
        }
        if skipped_warnings > ROM_SKIP_WARN_LIMIT {
            tracing::warn!(
                profile = %profile.name,
                folder = %profile.rom_dir.display(),
                suppressed = skipped_warnings - ROM_SKIP_WARN_LIMIT,
                "suppressed additional ROM folder scan warnings"
            );
        }
        if cut_short {
            tracing::warn!(
                profile = %profile.name,
                folder = %profile.rom_dir.display(),
                "the ROM folder scan read only its first {ROM_PROFILE_ENTRIES} entries"
            );
        }
    }
}

/// One game per subfolder of the configured game folders. A folder that is missing is an
/// error of its own; the other folders are still read.
fn local(settings: &library::Settings, games: &mut Vec<Game>, errors: &mut Vec<String>) {
    for root in &settings.local_folders {
        if let Some(error) = unreadable_root(root) {
            errors.push(error);
            continue;
        }
        for folder in files(root, errors) {
            if !folder.is_dir() || hidden_folder(&folder) || settings.excluded(&folder) {
                continue;
            }
            let (found, cut_short) = programs(&folder, errors);
            let game = library::local(&folder, &found);
            if cut_short {
                if game.is_none() {
                    errors.push(format!(
                        "No game program is among the first {GAME_FOLDER_ENTRIES} files in {}.",
                        folder.display()
                    ));
                } else {
                    // The top folders came first, so the program found is the top one.
                    tracing::debug!(folder = %folder.display(), "the game folder scan read only its first {GAME_FOLDER_ENTRIES} files");
                }
            }
            add(Ok(game), games, errors);
        }
    }
}

impl Discovery {
    /// The sources the scan did not read: turned off in the settings, or not readable while no
    /// user is signed in ([`Self::signed_out`]).
    pub fn skipped(&self) -> impl Iterator<Item = Source> + '_ {
        self.sources
            .iter()
            .filter(|status| status.state == "disabled" || status.signed_out)
            .map(|status| status.source)
    }
    /// The sources not read because Windows named no signed-in user: their games keep the state
    /// an earlier scan found (`Scan::carrying`).
    pub fn signed_out(&self) -> impl Iterator<Item = Source> + '_ {
        self.sources
            .iter()
            .filter(|status| status.signed_out)
            .map(|status| status.source)
    }
}

/// Runs `work` in the thread's background mode (lowest CPU, disk and memory priority), so reading
/// a library's files never competes with a running stream. Hold no lock in it: a thread that gets
/// no time would hold up whoever waits for the lock. The mode ends with `work`, also on a panic.
pub fn in_background<T>(work: impl FnOnce() -> T) -> T {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
        THREAD_MODE_BACKGROUND_END,
    };
    struct Background {
        began: bool,
    }
    impl Drop for Background {
        fn drop(&mut self) {
            if self.began {
                // SAFETY: acts on the current thread's pseudo-handle and takes no pointers.
                unsafe {
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END);
                }
            }
        }
    }
    // SAFETY: acts on the current thread's pseudo-handle and takes no pointers. It fails when the
    // thread is in the mode already: the caller's mode then stays until the caller ends it.
    let began =
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) }.is_ok();
    let _background = Background { began };
    work()
}

pub fn discover(settings: &library::Settings) -> Discovery {
    let mut registry_errors = vec![];
    let installs = registry::installed(&mut registry_errors);
    let program_folders = launchers::program_folders();
    let program_data =
        PathBuf::from(std::env::var_os("PROGRAMDATA").unwrap_or_else(|| r"C:\ProgramData".into()));
    let mut sources = vec![];
    let mut games = vec![];
    for source in Source::ALL {
        if !settings.enabled(source) {
            sources.push(SourceStatus {
                source,
                name: source.name(),
                state: "disabled",
                errors: vec![],
                signed_out: false,
            });
            continue;
        }
        let mut errors = if matches!(
            source,
            Source::Steam | Source::Epic | Source::Microsoft | Source::Local | Source::Rom
        ) {
            vec![]
        } else {
            registry_errors.clone()
        };
        let mut signed_out = false;
        let available = match source {
            Source::Steam => {
                launchers::scan_steam(settings.steam_include_shortcuts, &mut games, &mut errors)
            }
            Source::Epic => launchers::scan_epic(
                &installs,
                &program_data,
                &mut games,
                &mut errors,
                &mut signed_out,
            ),
            Source::Battlenet => launchers::scan_battlenet(
                &installs,
                &program_folders,
                &program_data,
                &mut games,
                &mut errors,
            ),
            Source::Ea => launchers::scan_ea(&installs, &program_folders, &mut games, &mut errors),
            Source::Ubisoft => launchers::scan_ubisoft(&installs, &mut games, &mut errors),
            Source::Gog => {
                launchers::scan_gog(&installs, &program_folders, &mut games, &mut errors)
            }
            Source::Local => {
                local(settings, &mut games, &mut errors);
                true
            }
            Source::Rom => {
                roms(settings, &mut games, &mut errors);
                true
            }
            Source::Microsoft => {
                // Packages, not the registry: the scan reports its own errors.
                let scan = store::discover();
                signed_out = scan.signed_out;
                errors.extend(scan.errors);
                games.extend(scan.games);
                scan.available
            }
        };
        if !errors.is_empty() {
            // One launcher's trouble never hides the others: its games found so far stay.
            tracing::warn!(
                source = source.key(),
                ?errors,
                "the launcher scan is incomplete"
            );
        }
        sources.push(SourceStatus {
            source,
            name: source.name(),
            state: if !errors.is_empty() {
                "error"
            } else if available {
                "available"
            } else {
                "unavailable"
            },
            errors,
            signed_out,
        });
    }
    Discovery {
        sources,
        games: library::finish(games),
    }
}

pub fn launch(
    action: &Launch,
    directory: Option<&Path>,
    elevated: bool,
    environment: &std::collections::BTreeMap<String, String>,
) -> Result<u32> {
    use crate::process::{Process, Target, quote};
    let (program, arguments) = match action {
        Launch::Uri { uri } => {
            // A Store or Xbox game starts through the shell by its application id. That is
            // no protocol handler, and the id is checked again since `apps.json` is editable.
            if uri.starts_with("shell:") {
                anyhow::ensure!(
                    library::store_launch_target(uri).is_some(),
                    "{uri:?} is not the launch address of a Microsoft Store or Xbox game."
                );
            } else {
                let scheme = uri.split_once(':').context("Invalid launcher URI")?.0;
                anyhow::ensure!(
                    registry::protocol(scheme),
                    "The {scheme} launcher is unavailable. Install or repair the launcher."
                );
            }
            let program =
                PathBuf::from(std::env::var_os("WINDIR").context("Windows directory unavailable")?)
                    .join("explorer.exe");
            (program, quote(std::ffi::OsStr::new(uri))?)
        }
        Launch::Program { program, arguments } => (PathBuf::from(program), arguments.clone()),
    };
    let line = if arguments.trim().is_empty() {
        quote(program.as_os_str())?
    } else {
        format!("{} {arguments}", quote(program.as_os_str())?)
    };
    // The launcher may already serve other games. Own only the new game
    // processes discovered by the tracker, never the shared launcher job.
    // Never pass `hidden = true`: `STARTF_USESHOWWINDOW` + `SW_HIDE` makes
    // Windows override the child's first `ShowWindow()` call, leaving Qt
    // emulators (such as Eden) and standalone games running with audio but no
    // visible window.
    let process = Process::spawn_command(
        &program,
        &line,
        directory,
        Target::User { elevated },
        environment,
        false,
        true,
    )?;
    Ok(process.pid)
}

#[cfg(test)]
mod tests;
