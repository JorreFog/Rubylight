//! Local launcher discovery. Scanning never starts a launcher or changes its files.
//!
//! Steam keeps its own records. Epic and GOG games are the ones Heroic installed. Folders of
//! games and ROMs are scanned as on Windows, and programs the desktop's menu lists as games
//! (Lutris, Bottles, distribution packages) come with the folders.
use anyhow::{Context, Result};
use butterpollo_session::library::{self, Game, Launch, Source};
use serde::Serialize;
use serde_json::Value;
use std::{
    io::Read,
    path::{Path, PathBuf},
};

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
fn files(folder: &Path, errors: &mut Vec<String>) -> Vec<PathBuf> {
    match std::fs::read_dir(folder) {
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
fn add(result: Result<Option<Game>>, games: &mut Vec<Game>, errors: &mut Vec<String>) {
    match result {
        Ok(Some(mut game)) => {
            let install_dir = Path::new(&game.install_dir);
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

/// Whether a file in a game's folder is a program Linux starts.
fn runs(name: &str, metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let library = name.contains(".so") || name.ends_with(".exe") || name.ends_with(".dll");
    metadata.permissions().mode() & 0o100 != 0 && !library
}

/// How many files and folders the scan looks at in one game folder.
const GAME_FOLDER_ENTRIES: usize = 2000;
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
            let (Some(name), Ok(metadata)) = (path.file_name(), std::fs::symlink_metadata(&path))
            else {
                continue;
            };
            let lower = name.to_string_lossy().to_lowercase();
            let relative = relative.join(name);
            if metadata.is_dir() {
                if depth < 2 && !library::LOCAL_SKIPPED_FOLDERS.contains(&lower.as_str()) {
                    pending.push_back((relative, depth + 1));
                }
            } else if metadata.is_file() && runs(&lower, &metadata) {
                found.push(library::Program {
                    path: relative,
                    size: metadata.len(),
                });
            }
        }
    }
    (found, false)
}

/// Why a configured game folder cannot be read, if it cannot.
fn unreadable_root(root: &Path) -> Option<String> {
    let shown = root.display();
    if !root.is_absolute() {
        return Some(format!("The game folder {shown} is not a full path."));
    }
    let os_root = root;
    if os_root.is_dir() {
        return None;
    }
    if os_root.exists() {
        return Some(format!("The game folder {shown} is a file, not a folder."));
    }
    Some(format!("The game folder {shown} does not exist."))
}
/// Folders a folder of games holds that are not games.
fn hidden_folder(folder: &Path) -> bool {
    folder
        .file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with(['$', '.']))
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
        .find(|candidate| candidate.is_file())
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
    .find(|candidate| candidate.is_file())
}

/// Scans configured emulator ROM-folder profiles for matching ROM files, following file symlinks
/// while never recursing into directory symlinks.
fn roms(settings: &library::Settings, games: &mut Vec<Game>, errors: &mut Vec<String>) {
    for profile in &settings.rom_profiles {
        if let Some(error) = unreadable_root(&profile.rom_dir) {
            errors.push(format!("{}: {error}", profile.name));
            continue;
        }
        let emulator_available = profile.emulator.is_file();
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
                let os_path = &path;
                let metadata = match std::fs::symlink_metadata(os_path) {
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
                        let target = std::fs::metadata(os_path)?;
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

/// Runs `work` at the lowest CPU and disk priority, so reading a library's files never competes
/// with a running stream. Hold no lock in it.
pub fn in_background<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| {
        let thread = scope.spawn(|| {
            // An ordinary user cannot raise a thread's priority again, so the work gets a
            // thread of its own.
            // SAFETY: acts on this thread by its id and takes no pointers.
            unsafe {
                let thread = libc::syscall(libc::SYS_gettid) as libc::id_t;
                libc::setpriority(libc::PRIO_PROCESS, thread, 19);
                const IOPRIO_CLASS_IDLE: libc::c_long = 3 << 13;
                libc::syscall(libc::SYS_ioprio_set, 1, 0, IOPRIO_CLASS_IDLE);
            }
            work()
        });
        thread
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

fn steam(include_shortcuts: bool, games: &mut Vec<Game>, errors: &mut Vec<String>) -> bool {
    let roots = crate::steam::roots();
    let discovery = butterpollo_session::steam::discover_checked_with(&roots, include_shortcuts);
    for game in discovery.games {
        if !butterpollo_session::steam::importable(&game, false) {
            continue;
        }
        let mut entry = Game::new(
            Source::Steam,
            game.appid.to_string(),
            game.name.clone(),
            Path::new(&game.install_dir),
            Some(Launch::Uri {
                uri: butterpollo_session::steam::launch_uri(&game),
            }),
        );
        entry.cover = game.artwork().map(Path::to_path_buf);
        add(Ok(Some(entry)), games, errors);
    }
    !roots.is_empty()
}

/// Heroic's settings folders: a package's, then the Flatpak's.
fn heroic() -> Vec<PathBuf> {
    let Some(home) = std::env::home_dir() else {
        return vec![];
    };
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    [
        config.join("heroic"),
        home.join(".var/app/com.heroicgameslauncher.hgl/config/heroic"),
    ]
    .into_iter()
    .filter(|folder| folder.is_dir())
    .collect()
}
fn json(path: &Path) -> Result<Option<Value>> {
    if !path.is_file() {
        return Ok(None);
    }
    serde_json::from_slice(&bytes(path)?)
        .map(Some)
        .with_context(|| format!("Reading {}", path.display()))
}
/// The titles and square covers Heroic keeps of a store's library, by the store's game id.
fn titles(path: &Path) -> std::collections::BTreeMap<String, (String, Option<String>)> {
    let library = json(path).ok().flatten().unwrap_or_default();
    let games = library["library"]
        .as_array()
        .or_else(|| library["games"].as_array());
    games
        .into_iter()
        .flatten()
        .filter_map(|game| {
            let cover = game["art_square"]
                .as_str()
                .filter(|url| url.starts_with("https://"));
            Some((
                game["app_name"].as_str()?.to_owned(),
                (game["title"].as_str()?.to_owned(), cover.map(str::to_owned)),
            ))
        })
        .collect()
}
fn heroic_game(
    source: Source,
    runner: &str,
    id: &str,
    title: Option<&str>,
    folder: &str,
    known: &std::collections::BTreeMap<String, (String, Option<String>)>,
) -> Option<Game> {
    let safe = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    if id.is_empty() || !id.chars().all(safe) {
        return None;
    }
    let known = known.get(id);
    let title = title.or_else(|| known.map(|(title, _)| title.as_str()))?;
    let mut game = Game::new(
        source,
        id.to_owned(),
        title.to_owned(),
        Path::new(folder),
        Some(Launch::Uri {
            uri: format!("heroic://launch/{runner}/{id}"),
        }),
    );
    game.cover_url = known.and_then(|(_, cover)| cover.clone());
    Some(game)
}
fn epic(folder: &Path) -> Result<Vec<Game>> {
    let installed = folder.join("legendaryConfig/legendary/installed.json");
    let Some(installed) = json(&installed)? else {
        return Ok(vec![]);
    };
    let known = titles(&folder.join("store_cache/legendary_library.json"));
    Ok(installed
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, game)| game["is_dlc"] != true)
        .filter_map(|(id, game)| {
            let folder = game["install_path"].as_str()?;
            heroic_game(
                Source::Epic,
                "legendary",
                id,
                game["title"].as_str(),
                folder,
                &known,
            )
        })
        .collect())
}
fn gog(folder: &Path) -> Result<Vec<Game>> {
    let Some(installed) = json(&folder.join("gog_store/installed.json"))? else {
        return Ok(vec![]);
    };
    let known = titles(&folder.join("store_cache/gog_library.json"));
    Ok(installed["installed"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|game| game["is_dlc"] != true)
        .filter_map(|game| {
            let (id, folder) = (game["appName"].as_str()?, game["install_path"].as_str()?);
            heroic_game(Source::Gog, "gog", id, None, folder, &known)
        })
        .collect())
}

/// The programs of the desktop's menu that are games, but for launchers and the games Steam
/// and Heroic list themselves.
fn menu(games: &mut Vec<Game>, errors: &mut Vec<String>) {
    let mut roots = vec![];
    let home = std::env::home_dir();
    roots.extend(
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| home.map(|home| home.join(".local/share"))),
    );
    let system = std::env::var_os("XDG_DATA_DIRS").filter(|dirs| !dirs.is_empty());
    roots.extend(std::env::split_paths(
        &system.unwrap_or_else(|| "/usr/local/share:/usr/share".into()),
    ));
    let mut seen = std::collections::BTreeSet::new();
    for root in roots.into_iter().filter(|root| root.is_absolute()) {
        for path in files(&root.join("applications"), errors) {
            let Some(id) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !id.ends_with(".desktop") || !seen.insert(id.to_owned()) {
                continue;
            }
            if let Some(game) = bytes(&path)
                .ok()
                .and_then(|text| menu_entry(id, &String::from_utf8_lossy(&text)))
            {
                games.push(game);
            }
        }
    }
}
fn menu_entry(id: &str, text: &str) -> Option<Game> {
    let mut entry = std::collections::BTreeMap::new();
    let mut inside = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = line == "[Desktop Entry]";
        } else if inside && let Some((key, value)) = line.split_once('=') {
            entry.entry(key.trim()).or_insert(value.trim());
        }
    }
    let get = |key: &str| entry.get(key).copied().unwrap_or("");
    let categories: Vec<_> = get("Categories").split(';').collect();
    if get("Type") != "Application"
        || get("NoDisplay") == "true"
        || get("Hidden") == "true"
        || get("Terminal") == "true"
        || !categories.contains(&"Game")
        || categories.contains(&"PackageManager")
    {
        return None;
    }
    let exec = get("Exec");
    if exec.contains("steam://") || exec.contains("heroic://") {
        return None;
    }
    // Field codes stand for files the menu would pass; there are none.
    let words: Vec<String> = crate::process::words(exec)
        .into_iter()
        .filter(|word| !(word.len() == 2 && word.starts_with('%') && word != "%%"))
        .map(|word| word.replace("%%", "%"))
        .collect();
    let (program, arguments) = words.split_first()?;
    let program = crate::process::find_program(program)?;
    let launcher = program.file_name()?.to_str()?.to_lowercase();
    if [
        "steam",
        "steam-runtime",
        "steam-native",
        "lutris",
        "heroic",
        "bottles",
    ]
    .contains(&launcher.as_str())
        && arguments.is_empty()
    {
        return None;
    }
    let folder = Some(PathBuf::from(get("Path")))
        .filter(|path| path.is_absolute() && path.is_dir())
        .or_else(|| program.parent().map(Path::to_path_buf))?;
    let quoted: Vec<_> = arguments
        .iter()
        .map(|word| crate::process::quoted(word))
        .collect();
    let mut game = Game::new(
        Source::Local,
        format!("menu:{}", id.trim_end_matches(".desktop")),
        get("Name").to_owned(),
        &folder,
        Some(Launch::Program {
            program: program.to_string_lossy().into_owned(),
            arguments: quoted.join(" "),
        }),
    );
    let icon = PathBuf::from(get("Icon"));
    game.cover = (icon.is_absolute() && icon.is_file()).then_some(icon);
    (!game.name.is_empty()).then_some(game)
}

pub fn discover(settings: &library::Settings) -> Discovery {
    let mut sources = vec![];
    let mut games = vec![];
    let heroic = heroic();
    for source in Source::ALL {
        let mut status = SourceStatus {
            source,
            name: source.name(),
            state: "disabled",
            errors: vec![],
            signed_out: false,
        };
        if !settings.enabled(source) {
            sources.push(status);
            continue;
        }
        let errors = &mut status.errors;
        let available = match source {
            Source::Steam => steam(settings.steam_include_shortcuts, &mut games, errors),
            Source::Epic | Source::Gog => {
                for folder in &heroic {
                    let found = if source == Source::Epic {
                        epic(folder)
                    } else {
                        gog(folder)
                    };
                    match found {
                        Ok(found) => {
                            for game in found {
                                add(Ok(Some(game)), &mut games, errors);
                            }
                        }
                        Err(error) => errors.push(format!("{error:#}")),
                    }
                }
                !heroic.is_empty()
            }
            Source::Local => {
                local(settings, &mut games, errors);
                menu(&mut games, errors);
                true
            }
            Source::Rom => {
                roms(settings, &mut games, errors);
                true
            }
            // These clients run in Wine, where each keeps its own prefix; Lutris and Bottles
            // put their games in the menu.
            Source::Battlenet | Source::Ea | Source::Ubisoft | Source::Microsoft => false,
        };
        if !errors.is_empty() {
            // One launcher's trouble never hides the others: its games found so far stay.
            tracing::warn!(
                source = source.key(),
                ?errors,
                "the launcher scan is incomplete"
            );
        }
        status.state = if !status.errors.is_empty() {
            "error"
        } else if available {
            "available"
        } else {
            "unavailable"
        };
        sources.push(status);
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
    let (program, arguments) = match action {
        Launch::Uri { uri } => {
            let scheme = uri.split_once(':').context("Invalid launcher URI")?.0;
            anyhow::ensure!(
                matches!(scheme, "steam" | "heroic" | "lutris" | "bottles"),
                "The {scheme} launcher is unavailable on Linux."
            );
            // The launcher itself where it is installed: a desktop without a handler for its
            // addresses would open a browser.
            let program = crate::process::find_program(scheme)
                .or_else(|| crate::process::find_program("xdg-open"))
                .with_context(|| {
                    format!("The {scheme} launcher is unavailable. Install or repair the launcher.")
                })?;
            let silent = crate::steam::starts_for_a_game(uri) && program.ends_with("steam");
            let mut arguments = vec![uri.clone()];
            if silent {
                arguments.insert(0, "-silent".to_owned());
            }
            (program, arguments)
        }
        Launch::Program { program, arguments } => {
            (PathBuf::from(program), crate::process::words(arguments))
        }
    };
    // The launcher may already serve other games. Own only the new game
    // processes discovered by the tracker, never the shared launcher.
    crate::process::Process::launch(&program, &arguments, directory, elevated, environment)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_games_are_found_and_launchers_left_out() {
        let entry = |exec: &str, categories: &str| {
            menu_entry(
                "test.desktop",
                &format!(
                    "[Desktop Entry]\nType=Application\nName=A Game\nExec={exec}\nCategories={categories}\n[Desktop Action x]\nExec=false\n"
                ),
            )
        };
        let game = entry("sh -c \"echo a b\" %U", "Game;ArcadeGame;").unwrap();
        assert_eq!(game.id, "menu:test");
        let Some(Launch::Program { program, arguments }) = game.launch else {
            panic!("no program");
        };
        assert!(program.ends_with("/sh"), "{program}");
        assert_eq!(arguments, "'-c' 'echo a b'");
        assert!(entry("sh", "Utility;").is_none());
        assert!(entry("sh steam://rungameid/5", "Game;").is_none());
    }
    #[test]
    fn heroic_lists_epic_and_gog_games() {
        let dir = tempfile::tempdir().unwrap();
        let write = |path: &str, text: &str| {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(
            "legendaryConfig/legendary/installed.json",
            r#"{"Abc":{"title":"One","install_path":"/g/One","is_dlc":false},"D":{"title":"DLC","install_path":"/g/One","is_dlc":true}}"#,
        );
        write(
            "gog_store/installed.json",
            r#"{"installed":[{"appName":"12","install_path":"/g/Two"}]}"#,
        );
        write(
            "store_cache/gog_library.json",
            r#"{"games":[{"app_name":"12","title":"Two","art_square":"https://x/y.jpg"}]}"#,
        );
        let epic = epic(dir.path()).unwrap();
        assert_eq!((epic.len(), epic[0].name.as_str()), (1, "One"));
        let gog = gog(dir.path()).unwrap();
        assert_eq!(gog[0].name, "Two");
        assert_eq!(gog[0].cover_url.as_deref(), Some("https://x/y.jpg"));
    }
}
