//! One-way removal of game-folder files recorded by earlier host versions.
use anyhow::{Context, Result, bail, ensure};
use butterpollo_session::network_path;
use butterpollo_win_io::os::fs::MetadataExt;
use butterpollo_win_io::{files, process::open_unfollowed, user_folder};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    time::Duration,
};

pub const RECORDS: [(&str, &str); 2] = [
    ("neural-anr", "rubylight-neural-anr.json"),
    ("neural-rendering", "rubylight-neural.json"),
];
pub const PENDING: &str = "pending-game-file-removals";
/// Pending removal imported from a pre-upgrade `neural.json` `pending_removals`
/// list, which recorded only the game `.exe` path and covers both manifests.
pub const IMPORTED_PENDING: &str = "neural-pending";
/// Legacy Neural Rendering settings and pending-removal file in the profile directory.
pub const NEURAL_JSON: &str = "neural.json";
/// Periodic retry interval for unresolved pending removals (e.g. disconnected drive).
pub const RETRY_INTERVAL: Duration = Duration::from_secs(300);
/// Maximum bounded retry passes before the background retry task exits.
pub const RETRY_MAX_ATTEMPTS: usize = 24;

/// OptiScaler proxy DLL names recognized by legacy Rubylight manifests when an
/// imported `neural.json` pending entry carries no app-level `proxy` field.
const PROXIES: [&str; 7] = [
    "dxgi.dll",
    "d3d12.dll",
    "winmm.dll",
    "version.dll",
    "dbghelp.dll",
    "winhttp.dll",
    "wininet.dll",
];

/// Outcome of one bounded background retry pass over pending legacy removals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RetryOutcome {
    Drained,
    StillPending,
    Stopped,
}

/// Single exclusive open file handle for verified read-modify-rewrite of
/// `apps.json` during background legacy cleanup and external library reload.
///
/// Production opens `apps.json` via
/// [`butterpollo_win_io::files::open_for_verified_rewrite`] (`FILE_GENERIC_READ |
/// FILE_GENERIC_WRITE`, `FILE_SHARE_READ` only — no `FILE_SHARE_WRITE` and no
/// `FILE_SHARE_DELETE`, `FILE_FLAG_OPEN_REPARSE_POINT`), guaranteeing that no
/// external process can modify, rename, delete, or atomically replace
/// `apps.json` between reading its bytes, rewriting the merged JSON, flushing
/// via `sync_all`, and refreshing the recorded file stamp.
pub(crate) trait ExclusiveAppsHandle {
    fn read_to_end(&mut self) -> io::Result<Vec<u8>>;
    fn rewrite_and_sync(&mut self, bytes: &[u8]) -> io::Result<()>;
    /// Current `(modified, len)` stamp while this exclusive handle is still held.
    fn current_stamp(&self, path: &Path) -> Option<(std::time::SystemTime, u64)>;
    /// Mark and delete a newly created file directly through this already-open
    /// handle (`DELETE` access via [`butterpollo_win_io::files::create_new_exclusive`])
    /// without dropping or reopening by pathname. Used when an initial write to
    /// a newly created file fails.
    fn delete_on_abort(self: Box<Self>) -> Result<()> {
        bail!("handle was not opened with delete-on-abort support")
    }
}

/// Exclusive Windows file handle (`FILE_SHARE_READ` only — no write or delete
/// sharing, `FILE_FLAG_OPEN_REPARSE_POINT`) used to read, validate, merge, and
/// rewrite `apps.json` in place through a single handle with zero read-to-commit
/// TOCTOU window.
pub(crate) struct WinExclusiveAppsHandle {
    path: PathBuf,
    file: File,
}

impl ExclusiveAppsHandle for WinExclusiveAppsHandle {
    fn read_to_end(&mut self) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.file.read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    fn rewrite_and_sync(&mut self, bytes: &[u8]) -> io::Result<()> {
        files::rewrite_open_file(&mut self.file, bytes)
    }

    fn current_stamp(&self, path: &Path) -> Option<(std::time::SystemTime, u64)> {
        let metadata = std::fs::metadata(path).ok()?;
        Some((metadata.modified().ok()?, metadata.len()))
    }

    fn delete_on_abort(self: Box<Self>) -> Result<()> {
        let Self { path, file } = *self;
        files::delete_open_all(vec![(path, file)]).map_err(|(_, error)| error.into())
    }
}

pub(crate) fn open_exclusive_apps_handle(path: &Path) -> io::Result<WinExclusiveAppsHandle> {
    files::open_for_verified_rewrite(path).map(|file| WinExclusiveAppsHandle {
        path: path.to_path_buf(),
        file,
    })
}

pub(crate) fn create_new_exclusive_apps_handle(path: &Path) -> io::Result<WinExclusiveAppsHandle> {
    files::create_new_exclusive(path).map(|file| WinExclusiveAppsHandle {
        path: path.to_path_buf(),
        file,
    })
}

fn cleanup_backup_path(apps_path: &Path) -> Option<PathBuf> {
    let name = apps_path.file_name()?.to_string_lossy();
    let parent = apps_path.parent()?;
    Some(parent.join(format!(".{name}.cleanup-{}.bak", uuid::Uuid::new_v4())))
}

fn write_cleanup_backup(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

/// Write a crash-safety backup of the verified pre-rewrite bytes, rewrite
/// `apps.json` in place directly through the held exclusive `handle`
/// (`seek(0)`, `write_all`, `set_len`, `sync_all`), and remove the backup on
/// success. If rewriting fails, attempt to restore `original_bytes` through
/// that same open handle and retain the backup if restoration also fails.
pub(crate) fn rewrite_exclusive_with_backup<H: ExclusiveAppsHandle>(
    apps_path: &Path,
    handle: &mut H,
    original_bytes: &[u8],
    new_bytes: &[u8],
) -> Result<()> {
    let backup = cleanup_backup_path(apps_path);
    if let Some(backup_path) = &backup {
        write_cleanup_backup(backup_path, original_bytes).with_context(|| {
            format!(
                "writing crash-safety backup {} before rewriting {}",
                backup_path.display(),
                apps_path.display()
            )
        })?;
    }
    match handle.rewrite_and_sync(new_bytes) {
        Ok(()) => {
            if let Some(backup_path) = &backup
                && let Err(error) = std::fs::remove_file(backup_path)
                && error.kind() != io::ErrorKind::NotFound
            {
                tracing::warn!(
                    error = %error,
                    file = %backup_path.display(),
                    "could not remove temporary cleanup backup file"
                );
            }
            Ok(())
        }
        Err(error) => {
            if let Err(rollback_error) = handle.rewrite_and_sync(original_bytes) {
                tracing::error!(
                    error = %error,
                    rollback = %rollback_error,
                    file = %apps_path.display(),
                    backup = ?backup,
                    "failed to rewrite apps.json and could not restore original contents; crash-safety backup preserved"
                );
            } else if let Some(backup_path) = &backup {
                let _ = std::fs::remove_file(backup_path);
            }
            Err(error).with_context(|| format!("rewriting {}", apps_path.display()))
        }
    }
}

/// Result of startup legacy migration before committing `apps.json`.
///
/// Keeps the verified open handle to legacy `neural.json` (opened with
/// `FILE_SHARE_READ` only and `FILE_FLAG_OPEN_REPARSE_POINT`) alive across
/// reading, migrating, and persisting `apps.json` so `finish()` deletes that
/// exact file handle without reopening by pathname, and leaves `neural.json`
/// untouched if `apps.json` persistence fails or cannot store unresolved work.
pub(crate) struct StartupMigration<'a, F: CleanupFs = WinFs> {
    pub apps_changed: bool,
    apps_path: PathBuf,
    normalize: fn(&mut Value) -> bool,
    resolved: Vec<Value>,
    unresolved: Vec<Value>,
    neural_json_to_remove: Option<(PathBuf, F::FileHandle)>,
    fs: &'a F,
}

impl<F: CleanupFs> StartupMigration<'_, F> {
    /// Path of the held `neural.json` handle queued for removal, if any.
    #[cfg(test)]
    pub(crate) fn neural_json_path(&self) -> Option<&Path> {
        self.neural_json_to_remove
            .as_ref()
            .map(|(path, _)| path.as_path())
    }

    /// Revalidate and merge startup migration changes into the latest on-disk
    /// `apps.json` through a single exclusive handle (`FILE_SHARE_READ` only),
    /// updating `document` in place, and ONLY THEN delete the held
    /// `neural.json` handle while holding the validated `apps.json` handle.
    ///
    /// Even when `self.apps_changed` is `false`, if `neural.json` is queued for
    /// removal this still exclusively revalidates any on-disk `apps.json`
    /// (skipping unnecessary rewrites when unchanged, and allowing `NotFound`
    /// only when nothing unresolved needs persisting) before removing
    /// `neural.json`.
    ///
    /// Returns `Ok(Some(stamp))` when `apps.json` was opened/created and
    /// revalidated (with the stamp captured while holding the exclusive
    /// handle), or `Ok(None)` when neither `apps.json` needed changes nor
    /// `neural.json` was queued for removal (or `apps.json` was absent on disk
    /// with nothing to persist). If revalidation, merging, or writing fails,
    /// returns `Err` and drops the held `neural.json` handle unmarked so
    /// `neural.json` stays intact on disk.
    pub(crate) fn commit(
        self,
        document: &mut Value,
    ) -> Result<Option<Option<(std::time::SystemTime, u64)>>> {
        self.commit_with(
            document,
            open_exclusive_apps_handle,
            create_new_exclusive_apps_handle,
        )
    }

    pub(crate) fn commit_with<H: ExclusiveAppsHandle>(
        self,
        document: &mut Value,
        mut open_exclusive: impl FnMut(&Path) -> io::Result<H>,
        mut create_new_exclusive: impl FnMut(&Path) -> io::Result<H>,
    ) -> Result<Option<Option<(std::time::SystemTime, u64)>>> {
        if !self.apps_changed && self.neural_json_to_remove.is_none() {
            return Ok(None);
        }
        self.persist_or_revalidate_and_finish(
            document,
            &mut open_exclusive,
            &mut create_new_exclusive,
        )
    }

    fn persist_or_revalidate_and_finish<H: ExclusiveAppsHandle>(
        self,
        document: &mut Value,
        open_exclusive: &mut impl FnMut(&Path) -> io::Result<H>,
        create_new_exclusive: &mut impl FnMut(&Path) -> io::Result<H>,
    ) -> Result<Option<Option<(std::time::SystemTime, u64)>>> {
        for attempt in 0..2 {
            match open_exclusive(&self.apps_path) {
                Ok(mut handle) => {
                    let original_bytes = handle
                        .read_to_end()
                        .with_context(|| format!("reading {}", self.apps_path.display()))?;
                    let json = butterpollo_session::state::json_bytes(&original_bytes)
                        .context("the app library is empty or not text")?;
                    let disk_doc: Value = serde_json::from_slice(json)
                        .with_context(|| format!("parsing {}", self.apps_path.display()))?;
                    if !disk_doc.is_object() {
                        bail!("the app library must be a JSON object");
                    }
                    let _: Vec<butterpollo_session::state::App> =
                        serde_json::from_value(disk_doc.get("apps").cloned().unwrap_or(json!([])))
                            .with_context(|| {
                                format!("validating apps in {}", self.apps_path.display())
                            })?;

                    let mut merged = disk_doc.clone();
                    let _ =
                        preserve_pending_without_io(&mut merged, &self.unresolved, self.normalize);
                    let _ = apply_resolved(&mut merged, &self.resolved);
                    if !merged.is_object() {
                        bail!("merged app library must be a JSON object");
                    }
                    let merged_pending = pending_entries(&merged);
                    ensure!(
                        self.unresolved
                            .iter()
                            .all(|entry| merged_pending.contains(entry)),
                        "could not store all unresolved legacy removals in {}",
                        self.apps_path.display()
                    );
                    let _: Vec<butterpollo_session::state::App> =
                        serde_json::from_value(merged.get("apps").cloned().unwrap_or(json!([])))
                            .with_context(|| {
                                format!("validating merged apps for {}", self.apps_path.display())
                            })?;

                    if merged != disk_doc {
                        let new_bytes = serde_json::to_vec_pretty(&merged)?;
                        rewrite_exclusive_with_backup(
                            &self.apps_path,
                            &mut handle,
                            &original_bytes,
                            &new_bytes,
                        )?;
                    }
                    let stamp = handle.current_stamp(&self.apps_path);
                    *document = merged;
                    // Delete migrated `neural.json` via its verified open handle
                    // while still holding the validated exclusive `apps.json`
                    // handle so no concurrent corruption can land in between.
                    self.finish();
                    drop(handle);
                    return Ok(Some(stamp));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    if !document.is_object() {
                        bail!("the app library must be a JSON object");
                    }
                    let _: Vec<butterpollo_session::state::App> =
                        serde_json::from_value(document.get("apps").cloned().unwrap_or(json!([])))
                            .with_context(|| {
                                format!("validating new apps for {}", self.apps_path.display())
                            })?;
                    if !self.apps_changed && self.unresolved.is_empty() {
                        // Nothing changed in `apps.json` and no unresolved
                        // entries need persisting; an absent `apps.json` does
                        // not need to be created before deleting `neural.json`.
                        self.finish();
                        return Ok(None);
                    }
                    let doc_pending = pending_entries(document);
                    ensure!(
                        self.unresolved
                            .iter()
                            .all(|entry| doc_pending.contains(entry)),
                        "could not store all unresolved legacy removals in {}",
                        self.apps_path.display()
                    );
                    let new_bytes = serde_json::to_vec_pretty(document)?;
                    if let Some(parent) = self.apps_path.parent()
                        && !parent.as_os_str().is_empty()
                    {
                        std::fs::create_dir_all(parent).with_context(|| {
                            format!("creating parent directory for {}", self.apps_path.display())
                        })?;
                    }
                    match create_new_exclusive(&self.apps_path) {
                        Ok(mut handle) => {
                            if let Err(write_error) = handle.rewrite_and_sync(&new_bytes) {
                                if let Err(abort_error) = Box::new(handle).delete_on_abort() {
                                    tracing::warn!(
                                        error = %format!("{abort_error:#}"),
                                        file = %self.apps_path.display(),
                                        "could not delete newly created apps.json via open handle after write failure"
                                    );
                                }
                                return Err(write_error).with_context(|| {
                                    format!("writing new {}", self.apps_path.display())
                                });
                            }
                            let stamp = handle.current_stamp(&self.apps_path);
                            self.finish();
                            drop(handle);
                            return Ok(Some(stamp));
                        }
                        Err(create_error)
                            if create_error.kind() == io::ErrorKind::AlreadyExists
                                && attempt == 0 =>
                        {
                            // Another process created `apps.json` between `open_exclusive`
                            // (`NotFound`) and `create_new`; loop once to open exclusively
                            // and merge its contents instead of overwriting.
                            continue;
                        }
                        Err(create_error) => {
                            return Err(create_error)
                                .with_context(|| format!("creating {}", self.apps_path.display()));
                        }
                    }
                }
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!(
                            "opening {} exclusively during startup migration",
                            self.apps_path.display()
                        )
                    });
                }
            }
        }
        bail!(
            "could not open or create {} exclusively after concurrent creation race",
            self.apps_path.display()
        )
    }

    /// Remove the migrated `neural.json` via the SAME open handle that was read
    /// and parsed, ONLY after `apps.json` has been durably written (or
    /// immediately when no `apps.json` write was needed).
    pub(crate) fn finish(self) {
        if let Some((path, handle)) = self.neural_json_to_remove
            && let Err(error) = self.fs.delete_open_all(vec![(path.clone(), handle)])
        {
            tracing::warn!(
                error = %format!("{error:#}"),
                file = %path.display(),
                "could not remove migrated legacy neural.json"
            );
        }
    }
}

/// Normalize a path lexically (resolving `.` and `..`, unifying slashes,
/// stripping verbatim `\\?\` prefix) for case-insensitive path comparisons
/// even when one target does not yet exist on disk.
fn lexical_key(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = raw
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| raw.strip_prefix(r"\\?\").map(str::to_owned))
        .unwrap_or_else(|| raw.into_owned());
    let mut prefix = String::new();
    let mut rest = stripped.as_str();
    if let Some(unc) = rest.strip_prefix(r"\\").or_else(|| rest.strip_prefix("//")) {
        prefix.push_str("//");
        rest = unc;
    } else if rest.len() >= 2 && rest.as_bytes()[1] == b':' {
        prefix.push(rest.as_bytes()[0].to_ascii_lowercase() as char);
        prefix.push(':');
        rest = &rest[2..];
        if rest.starts_with(['/', '\\']) {
            prefix.push('/');
            rest = &rest[1..];
        }
    } else if rest.starts_with(['/', '\\']) {
        prefix.push('/');
        rest = &rest[1..];
    }
    let mut out: Vec<String> = Vec::new();
    for part in rest.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            other => out.push(other.to_ascii_lowercase()),
        }
    }
    format!("{prefix}{}", out.join("/"))
}

/// Whether `a` and `b` resolve to the same target path (checked via both
/// case-insensitive lexical normalization and filesystem canonicalization).
fn same_target_path(a: &Path, b: &Path) -> bool {
    if lexical_key(a) == lexical_key(b) {
        return true;
    }
    if let (Ok(ca), Ok(cb)) = (std::fs::canonicalize(a), std::fs::canonicalize(b))
        && lexical_key(&ca) == lexical_key(&cb)
    {
        return true;
    }
    false
}

fn dir_key(path: &Path) -> String {
    lexical_key(path)
}

/// Whether `document` still holds any unresolved legacy game-folder removals.
pub(crate) fn has_pending(document: &Value) -> bool {
    if document
        .get(PENDING)
        .and_then(Value::as_array)
        .is_some_and(|list| !list.is_empty())
    {
        return true;
    }
    document
        .get("apps")
        .and_then(Value::as_array)
        .is_some_and(|apps| {
            apps.iter()
                .any(|app| RECORDS.iter().any(|(key, _)| app.get(key).is_some()))
        })
}

/// Snapshot every unresolved legacy removal entry currently stored in `document`
/// (from both the document-level `PENDING` queue and any remaining app records).
pub(crate) fn pending_entries(document: &Value) -> Vec<Value> {
    let mut entries = document
        .get(PENDING)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if let Some(apps) = document.get("apps").and_then(Value::as_array) {
        for app in apps {
            for (key, _) in RECORDS {
                if let Some(record) = app.get(key) {
                    let entry = json!({ (key): record });
                    if !entries.contains(&entry) {
                        entries.push(entry);
                    }
                }
            }
        }
    }
    entries
}

/// Run startup migration: import any pre-existing `neural.json` `pending_removals`
/// entries alongside `apps.json` legacy records, reconcile and clean reachable
/// folders, and keep the verified `neural.json` handle open until the caller
/// durably persists `apps.json`.
pub(crate) fn migrate_startup(
    directory: &Path,
    apps_path: &Path,
    document: &mut Value,
    normalize: fn(&mut Value) -> bool,
) -> StartupMigration<'static, WinFs> {
    migrate_startup_with(
        directory,
        apps_path,
        document,
        normalize,
        &WinFs,
        run_entry_as_user,
    )
}

fn migrate_startup_with<'a, F: CleanupFs>(
    directory: &Path,
    apps_path: &Path,
    document: &mut Value,
    normalize: fn(&mut Value) -> bool,
    fs: &'a F,
    attempt: impl FnMut(&Value) -> bool,
) -> StartupMigration<'a, F> {
    let neural_path = directory.join(NEURAL_JSON);
    let (imported, mut neural_handle) = if same_target_path(apps_path, &neural_path) {
        tracing::warn!(
            apps = %apps_path.display(),
            neural = %neural_path.display(),
            "configured apps file resolves to legacy neural.json; refusing to migrate or delete it"
        );
        (Vec::new(), None)
    } else {
        match load_neural_pending(fs, &neural_path) {
            Ok(Some((entries, handle))) => match fs.same_file(apps_path, &handle) {
                Ok(false) => (entries, Some((neural_path, handle))),
                Ok(true) => {
                    tracing::warn!(
                        apps = %apps_path.display(),
                        neural = %neural_path.display(),
                        "configured apps file shares file identity with legacy neural.json; refusing to migrate or delete it"
                    );
                    drop(handle);
                    (Vec::new(), None)
                }
                Err(error) => {
                    tracing::warn!(
                        error = %format!("{error:#}"),
                        apps = %apps_path.display(),
                        neural = %neural_path.display(),
                        "could not verify whether configured apps file aliases legacy neural.json; refusing to migrate or delete it"
                    );
                    drop(handle);
                    (Vec::new(), None)
                }
            },
            Ok(None) => (Vec::new(), None),
            Err(error) => {
                tracing::warn!(
                    error = %format!("{error:#}"),
                    file = %neural_path.display(),
                    "could not read legacy neural.json; leaving it untouched"
                );
                (Vec::new(), None)
            }
        }
    };
    let outcome = migrate_with(document, &imported, normalize, attempt);
    // Never delete `neural.json` when `app_document` is not a JSON object or
    // when any unresolved pending entry failed to be stored in `app_document`.
    let can_remove_neural = document.is_object() && outcome.all_unresolved_stored;
    if !can_remove_neural && neural_handle.is_some() {
        tracing::warn!(
            file = %directory.join(NEURAL_JSON).display(),
            "could not persist unresolved legacy removals into apps.json; preserving legacy neural.json"
        );
        neural_handle = None;
    }
    // Whenever `neural.json` is about to be deleted while unresolved cleanup
    // entries exist, ALWAYS force `apps_changed = true` so `commit()` durably
    // persists `apps.json` containing all unresolved entries before `finish()`
    // deletes `neural.json` — even if in-memory `document` already held those
    // entries (e.g. an external process replaced `apps.json` on disk during
    // startup migration omitting them).
    let apps_changed = outcome.changed
        || (neural_handle.is_some() && outcome.has_unresolved)
        || (can_remove_neural && outcome.has_unresolved && !apps_path.is_file());
    StartupMigration {
        apps_changed,
        apps_path: apps_path.to_path_buf(),
        normalize,
        resolved: outcome.resolved,
        unresolved: outcome.unresolved,
        neural_json_to_remove: neural_handle,
        fs,
    }
}

/// Stash the two host-owned records across ordinary app normalization. Also
/// keep outstanding work at library level so a subsequent sync, external
/// reload or deletion of an offline app cannot lose the only copy.
#[cfg(test)]
fn migrate(document: &mut Value, normalize: fn(&mut Value) -> bool) -> bool {
    migrate_with(document, &[], normalize, run_entry_as_user).changed
}

/// Normalize `document` while preserving legacy app records and carrying
/// forward `extra_pending` purely in memory — performing ZERO filesystem or
/// user-impersonation I/O while holding `Host::apps.write()`. Actual cleanup
/// runs off-lock in the background retry worker.
pub(crate) fn preserve_pending_without_io(
    document: &mut Value,
    extra_pending: &[Value],
    normalize: fn(&mut Value) -> bool,
) -> bool {
    migrate_with(document, extra_pending, normalize, |_| false).changed
}

struct MigrateOutcome {
    changed: bool,
    all_unresolved_stored: bool,
    has_unresolved: bool,
    resolved: Vec<Value>,
    unresolved: Vec<Value>,
}

fn migrate_with(
    document: &mut Value,
    extra_pending: &[Value],
    normalize: fn(&mut Value) -> bool,
    mut attempt: impl FnMut(&Value) -> bool,
) -> MigrateOutcome {
    let original_pending = document.get(PENDING).and_then(Value::as_array).cloned();
    let mut work = original_pending.clone().unwrap_or_default();
    let mut saved = Vec::new();
    if let Some(apps) = document.get_mut("apps").and_then(Value::as_array_mut) {
        for (index, app) in apps.iter_mut().enumerate() {
            for (key, _) in RECORDS {
                if let Some(record) = app.as_object_mut().and_then(|fields| fields.remove(key)) {
                    let entry = json!({ (key): record });
                    if !work.contains(&entry) {
                        work.push(entry.clone());
                    }
                    saved.push((index, key, entry));
                }
            }
        }
    }
    for entry in extra_pending {
        if !work.contains(entry) {
            work.push(entry.clone());
        }
    }
    let mut changed = normalize(document);
    if work.is_empty() {
        return MigrateOutcome {
            changed,
            all_unresolved_stored: true,
            has_unresolved: false,
            resolved: Vec::new(),
            unresolved: Vec::new(),
        };
    }
    // Never use the service account's rights on a game-owned manifest.
    let mut resolved = Vec::new();
    let mut unresolved = Vec::new();
    for entry in work {
        if attempt(&entry) {
            resolved.push(entry);
        } else {
            unresolved.push(entry);
        }
    }
    for (index, key, entry) in saved {
        if unresolved.contains(&entry) {
            if let Some(app) = document
                .get_mut("apps")
                .and_then(Value::as_array_mut)
                .and_then(|apps| apps.get_mut(index))
                .and_then(Value::as_object_mut)
            {
                app.insert(key.into(), entry[key].clone());
            }
        } else {
            changed = true;
        }
    }
    let has_unresolved = !unresolved.is_empty();
    let all_unresolved_stored = if unresolved.is_empty() {
        changed |= document
            .as_object_mut()
            .is_some_and(|d| d.remove(PENDING).is_some());
        true
    } else if let Some(obj) = document.as_object_mut() {
        if original_pending.as_ref() != Some(&unresolved) {
            obj.insert(PENDING.into(), Value::Array(unresolved.clone()));
            changed = true;
        }
        obj.get(PENDING)
            .and_then(Value::as_array)
            .is_some_and(|stored| unresolved.iter().all(|entry| stored.contains(entry)))
    } else {
        false
    };
    MigrateOutcome {
        changed,
        all_unresolved_stored,
        has_unresolved,
        resolved,
        unresolved,
    }
}

/// Attempt cleanup for each entry in `entries` (without holding host locks)
/// and return the entries whose game-folder cleanup completed cleanly.
pub(crate) fn attempt_entries(entries: &[Value]) -> Vec<Value> {
    entries
        .iter()
        .filter(|entry| run_entry_as_user(entry))
        .cloned()
        .collect()
}

/// Drop `resolved` entries from `document[PENDING]` and from matching app
/// records in `document["apps"]`. Returns whether `document` changed.
pub(crate) fn apply_resolved(document: &mut Value, resolved: &[Value]) -> bool {
    if resolved.is_empty() {
        return false;
    }
    let mut changed = false;
    if let Some(apps) = document.get_mut("apps").and_then(Value::as_array_mut) {
        for app in apps.iter_mut().filter_map(Value::as_object_mut) {
            for (key, _) in RECORDS {
                let done = app.get(key).is_some_and(|record| {
                    resolved.iter().any(|entry| entry.get(key) == Some(record))
                });
                if done {
                    app.remove(key);
                    changed = true;
                }
            }
        }
    }
    if let Some(list) = document.get_mut(PENDING).and_then(Value::as_array_mut) {
        let before = list.len();
        list.retain(|entry| !resolved.contains(entry));
        if list.len() != before {
            changed = true;
        }
        if list.is_empty()
            && let Some(obj) = document.as_object_mut()
        {
            obj.remove(PENDING);
            changed = true;
        }
    }
    changed
}

fn run_entry_as_user(entry: &Value) -> bool {
    matches!(
        user_folder::as_user(|| remove_entry(&WinFs, entry)),
        Ok(Ok(()))
    )
}

#[derive(Deserialize)]
struct LegacyPending {
    exe: String,
}

fn load_neural_pending<F: CleanupFs>(
    fs: &F,
    path: &Path,
) -> Result<Option<(Vec<Value>, F::FileHandle)>> {
    let Some((mut file, len)) = fs.open_for_delete(path)? else {
        return Ok(None);
    };
    let text = read_text(&mut file, len)?;
    let Some(bytes) = butterpollo_session::state::json_bytes(text.as_bytes()) else {
        bail!("legacy {NEURAL_JSON} is empty");
    };
    let value: Value =
        serde_json::from_slice(bytes).with_context(|| format!("{NEURAL_JSON} is damaged"))?;
    let object = value
        .as_object()
        .with_context(|| format!("{NEURAL_JSON} is damaged: not a JSON object"))?;
    let mut entries = Vec::new();
    match object.get("pending_removals") {
        None | Some(Value::Null) => {}
        Some(list) => {
            let pending: Vec<LegacyPending> = serde_json::from_value(list.clone())
                .with_context(|| format!("{NEURAL_JSON}'s pending_removals is damaged"))?;
            for item in pending {
                let entry = json!({ IMPORTED_PENDING: { "exe": item.exe } });
                if !entries.contains(&entry) {
                    entries.push(entry);
                }
            }
        }
    }
    Ok(Some((entries, file)))
}

#[derive(Deserialize)]
struct Manifest {
    by: String,
    proxy: String,
    files: BTreeMap<String, Placed>,
    #[serde(default)]
    previous: BTreeMap<String, Placed>,
    #[serde(default)]
    folders: Vec<String>,
    #[serde(default)]
    taken_over: Vec<String>,
    ini: Option<Ini>,
}

#[derive(Deserialize)]
struct Placed {
    size: u64,
    sha256: String,
}

#[derive(Deserialize)]
struct Ini {
    path: String,
    before: BTreeMap<String, Option<String>>,
    #[serde(default)]
    section_added: bool,
    #[serde(default)]
    break_added: bool,
}

/// Handle-based filesystem operations for legacy cleanup. Production uses
/// [`WinFs`]; tests can substitute a mock implementation to prove same-handle
/// verification, in-place INI restoration, pinned directory removal, and
/// all-or-none deletion without reopening paths.
pub(crate) trait CleanupFs {
    type DirHandle;
    type DirDeleteHandle;
    type FileHandle: Read;
    type RewriteHandle: Read;

    fn is_local_volume(&self, path: &Path) -> bool;
    /// Whether `path` refers to the same underlying file as open `handle`
    /// (e.g. hardlink check on Windows).
    ///
    /// Returns `Ok(false)` ONLY when opening `path` returns `NotFound` (so it
    /// cannot alias an existing open handle) or when identity verification
    /// succeeds and confirms distinct files. Any other open error or identity
    /// query error returns `Err` so callers fail closed and preserve `handle`.
    fn same_file(&self, path: &Path, handle: &Self::FileHandle) -> Result<bool>;
    /// Open a directory unfollowed, refusing reparse points and non-directories.
    /// Returns `Ok(None)` only for a genuinely absent path.
    fn open_dir(&self, path: &Path) -> Result<Option<Self::DirHandle>>;
    /// Open a managed directory unfollowed with `DELETE` access and without
    /// sharing deletion so it stays pinned until `delete_open_dir`.
    /// Returns `Ok(None)` only for a genuinely absent path.
    fn open_dir_for_delete(&self, path: &Path) -> Result<Option<Self::DirDeleteHandle>>;
    /// Delete an already-open pinned directory handle directly (zero path
    /// reopen; atomically fails with `ERROR_DIR_NOT_EMPTY` if non-empty).
    fn delete_open_dir(&self, path: PathBuf, handle: Self::DirDeleteHandle) -> io::Result<()>;
    /// Open a regular file unfollowed for read-only inspection.
    /// Returns `Ok(None)` only for a genuinely absent path.
    fn open_read(&self, path: &Path) -> Result<Option<(Self::FileHandle, u64)>>;
    /// Open a regular file unfollowed with read + write access and
    /// `FILE_SHARE_READ` only so the inspected handle stays pinned until
    /// in-place rewrite via `rewrite_open`.
    /// Returns `Ok(None)` only for a genuinely absent path.
    fn open_for_rewrite(&self, path: &Path) -> Result<Option<(Self::RewriteHandle, u64)>>;
    /// Rewrite an already-open verified handle in place (seek to 0, write
    /// bytes, truncate to exact length, flush) without reopening by pathname.
    fn rewrite_open(&self, handle: Self::RewriteHandle, bytes: &[u8]) -> Result<()>;
    /// Open a regular file unfollowed with read + delete access and
    /// `FILE_SHARE_READ` only so the verified handle stays pinned until deletion.
    /// Returns `Ok(None)` only for a genuinely absent path.
    fn open_for_delete(&self, path: &Path) -> Result<Option<(Self::FileHandle, u64)>>;
    /// Mark all verified open handles for deletion all or none through those
    /// SAME open handles (zero path reopen).
    fn delete_open_all(&self, handles: Vec<(PathBuf, Self::FileHandle)>) -> Result<()>;
}

/// Fail-closed file identity check: ONLY `ErrorKind::NotFound` when opening the
/// comparison path proves it cannot alias an already-open handle. Any other
/// open error, metadata/reparse rejection, or identity-query failure returns
/// `Err` so callers refuse to delete the open handle.
fn check_same_file_identity<H>(
    open_other: impl FnOnce() -> io::Result<H>,
    validate_and_compare: impl FnOnce(&H) -> Result<bool>,
) -> Result<bool> {
    let other = match open_other() {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    validate_and_compare(&other)
}

pub(crate) struct WinFs;

impl CleanupFs for WinFs {
    type DirHandle = File;
    type DirDeleteHandle = File;
    type FileHandle = File;
    type RewriteHandle = File;

    fn is_local_volume(&self, path: &Path) -> bool {
        files::local_volume(path)
    }

    fn same_file(&self, path: &Path, handle: &Self::FileHandle) -> Result<bool> {
        check_same_file_identity(
            || open_unfollowed(path, false),
            |other| {
                let meta = other.metadata()?;
                ensure!(meta.file_attributes() & 0x400 == 0 && !meta.is_dir());
                Ok(files::same_open_file(other, handle)?)
            },
        )
    }

    fn open_dir(&self, path: &Path) -> Result<Option<Self::DirHandle>> {
        open(path, true)
    }

    fn open_dir_for_delete(&self, path: &Path) -> Result<Option<Self::DirDeleteHandle>> {
        let file = match files::open_dir_for_pinned_delete(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let meta = file.metadata()?;
        ensure!(meta.file_attributes() & 0x400 == 0 && meta.is_dir());
        Ok(Some(file))
    }

    fn delete_open_dir(&self, path: PathBuf, handle: Self::DirDeleteHandle) -> io::Result<()> {
        files::delete_open_all(vec![(path, handle)]).map_err(|(_, e)| e)
    }

    fn open_read(&self, path: &Path) -> Result<Option<(Self::FileHandle, u64)>> {
        let Some(file) = open(path, false)? else {
            return Ok(None);
        };
        let len = file.metadata()?.len();
        Ok(Some((file, len)))
    }

    fn open_for_rewrite(&self, path: &Path) -> Result<Option<(Self::RewriteHandle, u64)>> {
        let file = match files::open_for_verified_rewrite(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let meta = file.metadata()?;
        ensure!(meta.file_attributes() & 0x400 == 0 && !meta.is_dir());
        Ok(Some((file, meta.len())))
    }

    fn rewrite_open(&self, mut handle: Self::RewriteHandle, bytes: &[u8]) -> Result<()> {
        files::rewrite_open_file(&mut handle, bytes)?;
        Ok(())
    }

    fn open_for_delete(&self, path: &Path) -> Result<Option<(Self::FileHandle, u64)>> {
        let file = match files::open_for_verified_delete(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let meta = file.metadata()?;
        ensure!(meta.file_attributes() & 0x400 == 0 && !meta.is_dir());
        Ok(Some((file, meta.len())))
    }

    fn delete_open_all(&self, handles: Vec<(PathBuf, Self::FileHandle)>) -> Result<()> {
        files::delete_open_all(handles).map_err(|(_, e)| e.into())
    }
}

fn plain(part: &str) -> bool {
    !part.is_empty()
        && !part.ends_with(['.', ' '])
        && !part.contains(['\\', ':', '<', '>', '"', '|', '?', '*'])
        && !part.chars().any(char::is_control)
        && network_path::refused(part).is_none()
}

/// Pin each ancestor without sharing deletion. Refuse all reparse points,
/// including junctions. Only a genuinely absent child counts as gone.
fn open(path: &Path, folder: bool) -> Result<Option<File>> {
    let file = match open_unfollowed(path, folder) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let meta = file.metadata()?;
    ensure!(meta.file_attributes() & 0x400 == 0 && meta.is_dir() == folder);
    Ok(Some(file))
}

fn read_text<R: Read>(file: &mut R, len: u64) -> Result<String> {
    const LIMIT: u64 = 4 * 1024 * 1024;
    ensure!(len <= LIMIT);
    let mut text = String::new();
    file.take(LIMIT + 1).read_to_string(&mut text)?;
    ensure!(text.len() as u64 <= LIMIT);
    Ok(text)
}

fn remove_entry<F: CleanupFs>(fs: &F, entry: &Value) -> Result<()> {
    if let Some((key, name)) = RECORDS
        .into_iter()
        .find(|(key, _)| entry.get(key).is_some())
    {
        return remove_record_with(fs, &entry[key], name);
    }
    if let Some(record) = entry.get(IMPORTED_PENDING) {
        return remove_imported_with(fs, record);
    }
    bail!("unrecognized legacy cleanup entry")
}

fn pin_game_root<F: CleanupFs>(
    fs: &F,
    record: &Value,
) -> Result<(PathBuf, BTreeMap<String, F::DirHandle>)> {
    let exe = record["exe"].as_str().context("missing game path")?;
    let path = Path::new(exe);
    ensure!(path.is_absolute() && network_path::refused(exe).is_none());
    ensure!(
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    );
    ensure!(exe.split(['/', '\\']).skip(1).all(plain) && fs.is_local_volume(path));
    let root = path.parent().context("missing game folder")?;
    ensure!(root.parent().is_some());
    let mut held = BTreeMap::new();
    for dir in root.ancestors().collect::<Vec<_>>().into_iter().rev() {
        held.insert(
            dir_key(dir),
            fs.open_dir(dir)?.context("game folder offline")?,
        );
    }
    Ok((root.to_owned(), held))
}

fn remove_record_with<F: CleanupFs>(fs: &F, record: &Value, name: &str) -> Result<()> {
    let (root, held) = pin_game_root(fs, record)?;
    let proxy = record["proxy"].as_str().context("missing proxy")?;
    ensure!(plain(proxy) && !proxy.contains('/') && proxy.to_ascii_lowercase().ends_with(".dll"));
    let addon = record["mode"] == "addon";
    remove_manifest_with(fs, &root, &held, name, Some(proxy), addon)
}

fn remove_imported_with<F: CleanupFs>(fs: &F, record: &Value) -> Result<()> {
    let (root, held) = pin_game_root(fs, record)?;
    for (_, name) in RECORDS {
        remove_manifest_with(fs, &root, &held, name, None, false)?;
    }
    Ok(())
}

fn remove_manifest_with<F: CleanupFs>(
    fs: &F,
    root: &Path,
    root_held: &BTreeMap<String, F::DirHandle>,
    name: &str,
    expected_proxy: Option<&str>,
    addon_mode: bool,
) -> Result<()> {
    let manifest_path = root.join(name);
    let Some((mut manifest_file, manifest_len)) = fs.open_for_delete(&manifest_path)? else {
        // A missing manifest cannot prove ownership of a remaining proxy.
        // In add-on mode the proxy was already the user's.
        if let Some(proxy) = expected_proxy {
            ensure!(addon_mode || fs.open_read(&root.join(proxy))?.is_none());
        }
        return Ok(());
    };
    let m: Manifest = serde_json::from_str(&read_text(&mut manifest_file, manifest_len)?)?;
    ensure!(m.by == "Rubylight");
    match expected_proxy {
        Some(proxy) => ensure!(proxy == m.proxy),
        None => ensure!(
            PROXIES.contains(&m.proxy.as_str()) && plain(&m.proxy) && !m.proxy.contains('/')
        ),
    }
    ensure!(m.previous.keys().all(|key| m.files.contains_key(key)));
    ensure!(
        m.files
            .values()
            .chain(m.previous.values())
            .all(|file| file.sha256.len() == 64
                && file.sha256.bytes().all(|c| c.is_ascii_hexdigit()))
    );
    let mut seen_files: Vec<String> = Vec::with_capacity(m.files.len());
    for key in m.files.keys() {
        let lower = key.to_ascii_lowercase();
        ensure!(!seen_files.contains(&lower));
        seen_files.push(lower);
    }
    let mut managed_folders: Vec<String> = Vec::with_capacity(m.folders.len());
    for folder in &m.folders {
        let lower = folder.to_ascii_lowercase();
        ensure!(!managed_folders.contains(&lower));
        managed_folders.push(lower);
    }
    ensure!(
        m.taken_over
            .iter()
            .chain(&m.folders)
            .all(|key| !seen_files.contains(&key.to_ascii_lowercase()))
    );
    ensure!(
        m.taken_over
            .iter()
            .all(|t| !m.folders.iter().any(|f| f.eq_ignore_ascii_case(t)))
    );

    // Validate the entire plan, pin every parent (opening managed folders once
    // with `DELETE` access and without sharing deletion), and keep every
    // verified open handle alive across ALL hash checks before marking any
    // handle for deletion.
    let mut manifest_held: BTreeMap<String, F::DirHandle> = BTreeMap::new();
    let mut deletable_dirs: BTreeMap<String, (PathBuf, F::DirDeleteHandle)> = BTreeMap::new();
    let mut delete_handles: Vec<(PathBuf, F::FileHandle)> = Vec::new();
    let mut held_files: Vec<F::FileHandle> = Vec::new();
    for relative in m.files.keys().chain(&m.folders).chain(&m.taken_over) {
        ensure!(relative.split('/').all(plain));
        let path = root.join(relative);
        ensure!(
            path.starts_with(root)
                && !relative.eq_ignore_ascii_case(name)
                && !relative.to_ascii_lowercase().ends_with(".exe")
        );
        let mut dir = root.to_path_buf();
        let mut missing = false;
        for part in path
            .parent()
            .context("missing parent")?
            .strip_prefix(root)?
        {
            dir.push(part);
            let key = dir_key(&dir);
            if !root_held.contains_key(&key)
                && !manifest_held.contains_key(&key)
                && !deletable_dirs.contains_key(&key)
            {
                let rel_lower = dir.strip_prefix(root).ok().map(|rel| {
                    rel.to_string_lossy()
                        .replace('\\', "/")
                        .to_ascii_lowercase()
                });
                if rel_lower
                    .as_deref()
                    .is_some_and(|rel| managed_folders.iter().any(|f| f == rel))
                {
                    let Some(handle) = fs.open_dir_for_delete(&dir)? else {
                        missing = true;
                        break;
                    };
                    deletable_dirs.insert(key, (dir.clone(), handle));
                } else {
                    let Some(handle) = fs.open_dir(&dir)? else {
                        missing = true;
                        break;
                    };
                    manifest_held.insert(key, handle);
                }
            }
        }
        if missing {
            continue;
        }
        let Some(placed) = m.files.get(relative) else {
            if m.folders.contains(relative) {
                let key = dir_key(&path);
                if !root_held.contains_key(&key)
                    && !manifest_held.contains_key(&key)
                    && !deletable_dirs.contains_key(&key)
                    && let Some(handle) = fs.open_dir_for_delete(&path)?
                {
                    deletable_dirs.insert(key, (path, handle));
                }
            } else if let Some((handle, _)) = fs.open_read(&path)? {
                held_files.push(handle);
            }
            continue;
        };
        let Some((mut file, size)) = fs.open_for_delete(&path)? else {
            continue;
        };
        let mut forms = std::iter::once(placed).chain(m.previous.get(relative));
        if forms.clone().any(|f| f.size == size) {
            let mut hash = Sha256::new();
            io::copy(&mut file, &mut hash)?;
            let digest = hex::encode(hash.finalize());
            if forms.any(|f| f.size == size && f.sha256.eq_ignore_ascii_case(&digest)) {
                // Keep the exact verified handle open until the all-or-none delete pass.
                delete_handles.push((path, file));
            }
        }
    }
    delete_handles.sort_by_key(|(path, _)| {
        if path.file_name().and_then(|n| n.to_str()) == Some(m.proxy.as_str()) {
            0u8
        } else if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
        {
            1u8
        } else {
            2u8
        }
    });
    // The old add-on backed up the original INI lines inside the manifest.
    // Open for read + in-place rewrite through ONE handle (`FILE_SHARE_READ`
    // only, `FILE_FLAG_OPEN_REPARSE_POINT`) and keep it pinned across
    // `delete_open_all` so no concurrent edit can slip in between inspection
    // and restoration.
    let mut restore = None;
    if let Some(ini) = &m.ini {
        ensure!(
            ini.path == "OptiScaler.ini" && !seen_files.contains(&ini.path.to_ascii_lowercase())
        );
        let path = root.join(&ini.path);
        if let Some((mut file, len)) = fs.open_for_rewrite(&path)? {
            let text = read_text(&mut file, len)?;
            let restored = ini.restore(&text)?;
            if restored != text {
                restore = Some((file, restored));
            }
        }
    }
    fs.delete_open_all(delete_handles)?;
    if let Some((file, text)) = restore {
        fs.rewrite_open(file, text.as_bytes())?;
    }
    drop(held_files);
    // Delete managed folders deepest-first directly through their pinned open
    // directory handles (zero drop-then-remove pathname race); Windows
    // atomically refuses non-empty directories with ERROR_DIR_NOT_EMPTY.
    let mut folders_by_depth: Vec<&String> = m.folders.iter().collect();
    folders_by_depth.sort_by_key(|folder| std::cmp::Reverse(folder.split('/').count()));
    for relative in folders_by_depth {
        let dir = root.join(relative);
        let key = dir_key(&dir);
        if let Some((pinned_path, dir_handle)) = deletable_dirs.remove(&key) {
            let _ = fs.delete_open_dir(pinned_path, dir_handle);
        }
    }
    drop(manifest_held);
    // Delete the manifest through the SAME handle we read and validated.
    fs.delete_open_all(vec![(manifest_path, manifest_file)])?;
    Ok(())
}

impl Ini {
    /// Restore only the recorded keys in the original section. Preserve the
    /// BOM, mixed line endings, comments and settings added since installation.
    fn restore(&self, text: &str) -> Result<String> {
        let body = text.trim_start_matches('\u{feff}');
        let mut out = text[..text.len() - body.len()].to_owned();
        let mut section = None;
        let mut end = None;
        let mut seen = Vec::new();
        for line in body.split_inclusive('\n') {
            let trimmed = line.trim();
            if let Some(header) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                if header.trim().eq_ignore_ascii_case("FrameGen") {
                    ensure!(section.is_none());
                    section = Some((out.len(), out.len() + line.len()));
                } else if section.is_some() {
                    end.get_or_insert(out.len());
                }
            } else if section.is_some()
                && end.is_none()
                && let Some((key, _)) = trimmed.split_once('=')
                && let Some((key, before)) = self
                    .before
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(key.trim()))
            {
                ensure!(matches!(
                    key.as_str(),
                    "FGInput" | "FGNvngxReplacement" | "DisableHudless"
                ));
                ensure!(!seen.contains(&key));
                seen.push(key);
                if let Some(original) = before {
                    ensure!(!original.contains(['\r', '\n', '\0']));
                    ensure!(
                        original
                            .split_once('=')
                            .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case(key))
                    );
                    out.push_str(original);
                    out.push_str(&line[line.trim_end_matches(['\r', '\n']).len()..]);
                }
                continue;
            }
            out.push_str(line);
        }
        if let Some((start, after)) = section
            && after == end.unwrap_or(out.len())
        {
            if self.section_added {
                out.replace_range(start..after, "");
            }
            if self.break_added && end.is_none() && out.ends_with('\n') {
                out.pop();
                if out.ends_with('\r') {
                    out.pop();
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::test_support::Fixture;
    use std::cell::RefCell;
    use std::fs;
    use std::io::{Seek, SeekFrom, Write};

    fn library(root: &Path, key: &str) -> Value {
        json!({"apps":[{"name":"Test","uuid":"game", (key):{
            "exe":root.join("game.exe"),"proxy":"dxgi.dll","release":"old"
        }}]})
    }

    fn migrate_library(doc: &mut Value) -> bool {
        migrate(doc, |doc| {
            butterpollo_config::config::migrate_app(doc["apps"][0].as_object_mut().unwrap())
        })
    }

    fn placed() -> Value {
        json!({"size":3,"sha256":hex::encode(Sha256::digest(b"old"))})
    }

    struct TrackedHandle {
        id: u64,
        path: PathBuf,
        file: File,
    }

    impl Read for TrackedHandle {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.file.read(buf)
        }
    }

    struct TrackedDirDeleteHandle {
        id: u64,
        path: PathBuf,
    }

    enum SameFileMode {
        OpenReal,
        Same,
        OpenError(io::ErrorKind),
        QueryError(io::ErrorKind),
    }

    struct TrackingFs {
        next_id: RefCell<u64>,
        opened_for_delete: RefCell<Vec<(u64, PathBuf)>>,
        delete_batches: RefCell<Vec<Vec<(u64, PathBuf)>>>,
        opened_for_rewrite: RefCell<Vec<(u64, PathBuf)>>,
        rewritten: RefCell<Vec<(u64, PathBuf)>>,
        opened_dirs_for_delete: RefCell<Vec<(u64, PathBuf)>>,
        deleted_dirs: RefCell<Vec<(u64, PathBuf)>>,
        fail_delete_named: Option<String>,
        refuse_open_named: Option<String>,
        same_file_mode: SameFileMode,
    }

    impl TrackingFs {
        fn new() -> Self {
            Self {
                next_id: RefCell::new(1),
                opened_for_delete: RefCell::new(Vec::new()),
                delete_batches: RefCell::new(Vec::new()),
                opened_for_rewrite: RefCell::new(Vec::new()),
                rewritten: RefCell::new(Vec::new()),
                opened_dirs_for_delete: RefCell::new(Vec::new()),
                deleted_dirs: RefCell::new(Vec::new()),
                fail_delete_named: None,
                refuse_open_named: None,
                same_file_mode: SameFileMode::OpenReal,
            }
        }

        fn alloc_id(&self) -> u64 {
            let mut next = self.next_id.borrow_mut();
            let id = *next;
            *next += 1;
            id
        }
    }

    impl CleanupFs for TrackingFs {
        type DirHandle = PathBuf;
        type DirDeleteHandle = TrackedDirDeleteHandle;
        type FileHandle = TrackedHandle;
        type RewriteHandle = TrackedHandle;

        fn is_local_volume(&self, _path: &Path) -> bool {
            true
        }

        fn same_file(&self, path: &Path, _handle: &Self::FileHandle) -> Result<bool> {
            check_same_file_identity(
                || match self.same_file_mode {
                    SameFileMode::OpenError(kind) => {
                        Err(io::Error::new(kind, "simulated apps_path open error"))
                    }
                    _ => File::open(path),
                },
                |other| {
                    let meta = other.metadata()?;
                    ensure!(!meta.is_dir());
                    match self.same_file_mode {
                        SameFileMode::OpenReal => Ok(false),
                        SameFileMode::Same => Ok(true),
                        SameFileMode::QueryError(kind) => {
                            Err(io::Error::new(kind, "simulated same_open_file error").into())
                        }
                        SameFileMode::OpenError(_) => unreachable!(),
                    }
                },
            )
        }

        fn open_dir(&self, path: &Path) -> Result<Option<Self::DirHandle>> {
            match fs::symlink_metadata(path) {
                Ok(meta) => {
                    ensure!(!meta.file_type().is_symlink() && meta.is_dir());
                    Ok(Some(path.to_path_buf()))
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error.into()),
            }
        }

        fn open_dir_for_delete(&self, path: &Path) -> Result<Option<Self::DirDeleteHandle>> {
            match fs::symlink_metadata(path) {
                Ok(meta) => {
                    ensure!(!meta.file_type().is_symlink() && meta.is_dir());
                    let id = self.alloc_id();
                    self.opened_dirs_for_delete
                        .borrow_mut()
                        .push((id, path.to_path_buf()));
                    Ok(Some(TrackedDirDeleteHandle {
                        id,
                        path: path.to_path_buf(),
                    }))
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error.into()),
            }
        }

        fn delete_open_dir(&self, path: PathBuf, handle: Self::DirDeleteHandle) -> io::Result<()> {
            assert_eq!(path, handle.path);
            self.deleted_dirs
                .borrow_mut()
                .push((handle.id, path.clone()));
            fs::remove_dir(path)
        }

        fn open_read(&self, path: &Path) -> Result<Option<(Self::FileHandle, u64)>> {
            let file = match File::open(path) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            let len = file.metadata()?.len();
            Ok(Some((
                TrackedHandle {
                    id: 0,
                    path: path.to_path_buf(),
                    file,
                },
                len,
            )))
        }

        fn open_for_rewrite(&self, path: &Path) -> Result<Option<(Self::RewriteHandle, u64)>> {
            let file = match fs::OpenOptions::new().read(true).write(true).open(path) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            let len = file.metadata()?.len();
            let id = self.alloc_id();
            self.opened_for_rewrite
                .borrow_mut()
                .push((id, path.to_path_buf()));
            Ok(Some((
                TrackedHandle {
                    id,
                    path: path.to_path_buf(),
                    file,
                },
                len,
            )))
        }

        fn rewrite_open(&self, mut handle: Self::RewriteHandle, bytes: &[u8]) -> Result<()> {
            self.rewritten
                .borrow_mut()
                .push((handle.id, handle.path.clone()));
            handle.file.seek(SeekFrom::Start(0))?;
            handle.file.write_all(bytes)?;
            handle.file.set_len(bytes.len() as u64)?;
            handle.file.sync_all()?;
            Ok(())
        }

        fn open_for_delete(&self, path: &Path) -> Result<Option<(Self::FileHandle, u64)>> {
            if let Some(refused) = &self.refuse_open_named
                && path.file_name().and_then(|n| n.to_str()) == Some(refused.as_str())
            {
                bail!("simulated reparse/lock refusal on {refused}");
            }
            let file = match File::open(path) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            let len = file.metadata()?.len();
            let id = self.alloc_id();
            self.opened_for_delete
                .borrow_mut()
                .push((id, path.to_path_buf()));
            Ok(Some((
                TrackedHandle {
                    id,
                    path: path.to_path_buf(),
                    file,
                },
                len,
            )))
        }

        fn delete_open_all(&self, handles: Vec<(PathBuf, Self::FileHandle)>) -> Result<()> {
            let ids: Vec<(u64, PathBuf)> = handles
                .iter()
                .map(|(path, handle)| {
                    assert_eq!(path, &handle.path);
                    (handle.id, path.clone())
                })
                .collect();
            self.delete_batches.borrow_mut().push(ids);
            if let Some(fail) = &self.fail_delete_named
                && handles.iter().any(|(path, _)| {
                    path.file_name().and_then(|n| n.to_str()) == Some(fail.as_str())
                })
            {
                bail!("simulated disposition failure on {fail}");
            }
            for (path, handle) in handles {
                drop(handle);
                fs::remove_file(path)?;
            }
            Ok(())
        }
    }

    #[test]
    fn removes_only_verified_files_and_restores_backed_up_lines() {
        let f = Fixture::new();
        let root = f.host.directory.join("game");
        fs::create_dir_all(root.join("custom")).unwrap();
        fs::write(root.join("custom/provider.dll"), b"old").unwrap();
        fs::write(root.join("other.dll"), b"new").unwrap();
        let ini = root.join("OptiScaler.ini");
        fs::write(
            &ini,
            "\u{feff}[FrameGen]\r\nFGInput=changed\r\nDisableHudless=false\r\n; keep\n",
        )
        .unwrap();
        let (key, name) = RECORDS[0];
        let manifest = json!({"by":"Rubylight","proxy":"dxgi.dll","release":"old",
            "files":{"custom/provider.dll":placed(),"other.dll":placed()},"folders":["custom"],
            "ini":{"path":"OptiScaler.ini","before":{"FGInput":"  FGInput = original","DisableHudless":null}}});
        fs::write(root.join(name), manifest.to_string()).unwrap();
        let mut doc = library(&root, key);
        assert!(migrate_library(&mut doc));
        assert_eq!(
            fs::read_to_string(ini).unwrap(),
            "\u{feff}[FrameGen]\r\n  FGInput = original\r\n; keep\n"
        );
        assert!(!root.join("custom").exists());
        assert_eq!(fs::read(root.join("other.dll")).unwrap(), b"new");
        assert!(!root.join(name).exists());
        assert!(doc["apps"][0].get(key).is_none());
        assert!(doc.get(PENDING).is_none());
        assert!(!migrate_library(&mut doc));
    }

    #[test]
    fn offline_record_survives_normalization_and_retries_when_folder_returns() {
        let f = Fixture::new();
        let root = f.host.directory.join("offline");
        let (key, name) = RECORDS[1];
        let mut doc = library(&root, key);
        let original = doc["apps"][0][key].clone();
        assert!(migrate_library(&mut doc));
        assert_eq!(doc["apps"][0][key], original);
        assert!(!migrate_library(&mut doc));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("dxgi.dll"), b"old").unwrap();
        fs::write(
            root.join(name),
            json!({"by":"Rubylight","proxy":"dxgi.dll","files":{"dxgi.dll":placed()}}).to_string(),
        )
        .unwrap();
        assert!(migrate_library(&mut doc));
        assert!(!root.join("dxgi.dll").exists());
        assert!(doc["apps"][0].get(key).is_none());
        assert!(doc.get(PENDING).is_none());
        let mut already_gone = library(&root, key);
        assert!(migrate_library(&mut already_gone));
        assert!(already_gone["apps"][0].get(key).is_none());
    }

    #[test]
    fn missing_manifest_never_authorizes_deleting_a_proxy() {
        let f = Fixture::new();
        let root = f.host.directory.join("game");
        fs::create_dir(&root).unwrap();
        let (key, _) = RECORDS[0];
        let mut doc = library(&root, key);
        fs::write(root.join("dxgi.dll"), b"unknown").unwrap();
        migrate_library(&mut doc);
        assert!(doc["apps"][0].get(key).is_some());
        assert_eq!(fs::read(root.join("dxgi.dll")).unwrap(), b"unknown");
        // Even a later sync dropping the app must leave the retry intact.
        doc["apps"] = json!([]);
        assert!(!migrate(&mut doc, |_| false));
        fs::remove_file(root.join("dxgi.dll")).unwrap();
        assert!(migrate(&mut doc, |_| false));
        assert!(doc.get(PENDING).is_none());
    }

    #[test]
    fn traversal_refuses_the_whole_plan() {
        let f = Fixture::new();
        let root = f.host.directory.join("game");
        fs::create_dir(&root).unwrap();
        let (key, name) = RECORDS[0];
        fs::write(f.host.directory.join("outside"), b"old").unwrap();
        fs::write(root.join("dxgi.dll"), b"old").unwrap();
        for bad in [
            "../outside",
            "z/../../outside",
            r"..\outside",
            "C:/outside",
            "/outside",
            "x:stream",
            "NUL",
        ] {
            let manifest = json!({
                "by":"Rubylight", "proxy":"dxgi.dll",
                "files":{"dxgi.dll":placed(), (bad):placed()}
            });
            fs::write(root.join(name), manifest.to_string()).unwrap();
            let mut doc = library(&root, key);
            migrate_library(&mut doc);
            assert!(doc["apps"][0].get(key).is_some());
            assert!(root.join(name).is_file());
            assert!(root.join("dxgi.dll").is_file());
            assert!(f.host.directory.join("outside").is_file());
        }
    }

    #[test]
    fn imports_neural_json_pending_removals_for_dropped_games_both_formats() {
        let f = Fixture::new();
        let anr_root = f.host.directory.join("dropped-anr");
        let legacy_root = f.host.directory.join("dropped-legacy");
        fs::create_dir_all(anr_root.join("custom")).unwrap();
        fs::create_dir_all(&legacy_root).unwrap();
        fs::write(anr_root.join("custom/provider.dll"), b"old").unwrap();
        fs::write(anr_root.join("other.dll"), b"user").unwrap();
        let ini = anr_root.join("OptiScaler.ini");
        fs::write(&ini, "[FrameGen]\nFGInput=changed\n; keep\n").unwrap();
        fs::write(
            anr_root.join(RECORDS[0].1),
            json!({
                "by": "Rubylight",
                "release": "v1",
                "proxy": "dxgi.dll",
                "mode": "addon",
                "files": {
                    "custom/provider.dll": placed(),
                    "other.dll": placed()
                },
                "folders": ["custom"],
                "ini": {
                    "path": "OptiScaler.ini",
                    "before": { "FGInput": "FGInput=original" }
                }
            })
            .to_string(),
        )
        .unwrap();
        fs::write(legacy_root.join("winmm.dll"), b"old").unwrap();
        fs::write(
            legacy_root.join(RECORDS[1].1),
            json!({
                "by": "Rubylight",
                "release": "3.0",
                "proxy": "winmm.dll",
                "files": { "winmm.dll": placed() }
            })
            .to_string(),
        )
        .unwrap();

        let neural_path = f.host.directory.join(NEURAL_JSON);
        fs::write(
            &neural_path,
            json!({
                "anr_accepted_at": 1_730_000_000u64,
                "pending_removals": [
                    { "name": "Dropped ANR", "exe": anr_root.join("game.exe"), "uuid": "u1" },
                    { "name": "Dropped 3.0", "exe": legacy_root.join("legacy.exe") }
                ]
            })
            .to_string(),
        )
        .unwrap();

        // Neither game is in `apps.json` anymore.
        let mut doc = json!({ "env": {}, "apps": [{ "name": "Desktop", "uuid": "desk" }] });
        let migration = migrate_startup(&f.host.directory, &f.host.apps_path, &mut doc, |_| false);
        assert!(!migration.apps_changed);
        assert_eq!(migration.neural_json_path(), Some(neural_path.as_path()));
        // `neural.json` is not deleted until the caller explicitly finishes after persistence.
        assert!(neural_path.is_file());
        migration.finish();
        assert!(!neural_path.exists());

        assert!(!anr_root.join("custom").exists());
        assert_eq!(fs::read(anr_root.join("other.dll")).unwrap(), b"user");
        assert_eq!(
            fs::read_to_string(&ini).unwrap(),
            "[FrameGen]\nFGInput=original\n; keep\n"
        );
        assert!(!anr_root.join(RECORDS[0].1).exists());
        assert!(!legacy_root.join("winmm.dll").exists());
        assert!(!legacy_root.join(RECORDS[1].1).exists());
        assert!(doc.get(PENDING).is_none());
    }

    #[test]
    fn imports_neural_json_offline_pending_persists_before_removing_neural_json() {
        let f = Fixture::new();
        let offline_root = f.host.directory.join("offline-dropped");
        let exe = offline_root.join("game.exe");
        let neural_path = f.host.directory.join(NEURAL_JSON);
        fs::write(
            &neural_path,
            json!({
                "pending_removals": [
                    { "name": "Offline", "exe": &exe, "uuid": "dropped-id" }
                ]
            })
            .to_string(),
        )
        .unwrap();

        let mut doc = json!({ "env": {}, "apps": [] });
        let migration = migrate_startup(&f.host.directory, &f.host.apps_path, &mut doc, |_| false);
        assert!(migration.apps_changed);
        assert_eq!(
            doc[PENDING],
            json!([{ (IMPORTED_PENDING): { "exe": &exe } }])
        );
        // Crash safety: `neural.json` remains intact until `apps.json` is saved and `finish()` runs.
        assert!(neural_path.is_file());
        migration.finish();
        assert!(!neural_path.exists());

        // Later, the missing drive/folder reconnects; a subsequent cleanup pass drains it.
        fs::create_dir_all(&offline_root).unwrap();
        fs::write(offline_root.join("dxgi.dll"), b"old").unwrap();
        fs::write(
            offline_root.join(RECORDS[0].1),
            json!({
                "by": "Rubylight",
                "proxy": "dxgi.dll",
                "files": { "dxgi.dll": placed() }
            })
            .to_string(),
        )
        .unwrap();
        assert!(migrate(&mut doc, |_| false));
        assert!(!offline_root.join("dxgi.dll").exists());
        assert!(!offline_root.join(RECORDS[0].1).exists());
        assert!(doc.get(PENDING).is_none());
    }

    #[test]
    fn damaged_neural_json_is_preserved_without_failing_migration() {
        let f = Fixture::new();
        let neural_path = f.host.directory.join(NEURAL_JSON);
        fs::write(&neural_path, r#"{"pending_removals":"corrupt"}"#).unwrap();
        let mut doc = json!({ "env": {}, "apps": [] });
        let migration = migrate_startup(&f.host.directory, &f.host.apps_path, &mut doc, |_| false);
        assert!(!migration.apps_changed);
        assert!(migration.neural_json_path().is_none());
        migration.finish();
        assert!(neural_path.is_file());
    }

    #[test]
    fn non_object_apps_document_and_write_failure_preserve_neural_json() {
        let f = Fixture::new();
        let offline_exe = f.host.directory.join("offline-h1/game.exe");
        let neural_path = f.host.directory.join(NEURAL_JSON);
        let neural_body = json!({
            "pending_removals": [{ "name": "Offline", "exe": &offline_exe }]
        })
        .to_string();
        fs::write(&neural_path, &neural_body).unwrap();

        // 1. Non-object `apps.json` (`[]`) cannot store pending entries: `neural.json`
        //    MUST be preserved even after `commit`/`finish`.
        let mut non_object = json!([]);
        let fs_mock = TrackingFs::new();
        let migration = migrate_startup_with(
            &f.host.directory,
            &f.host.apps_path,
            &mut non_object,
            |_| false,
            &fs_mock,
            |_| false,
        );
        assert!(!migration.apps_changed);
        assert!(migration.neural_json_path().is_none());
        migration
            .commit_with(
                &mut non_object,
                |_| -> io::Result<TrackedExclusiveAppsHandle> { unreachable!() },
                |_| -> io::Result<TrackedExclusiveAppsHandle> { unreachable!() },
            )
            .unwrap();
        assert!(neural_path.is_file());
        assert_eq!(fs::read_to_string(&neural_path).unwrap(), neural_body);
        assert!(fs_mock.delete_batches.borrow().is_empty());

        // 2. Valid object `apps.json`, but exclusive open/write fails: `commit_with`
        //    returns Err and drops the held handle unmarked so `neural.json` is preserved.
        let mut valid_doc = json!({ "env": {}, "apps": [] });
        let fs_fail = TrackingFs::new();
        let migration = migrate_startup_with(
            &f.host.directory,
            &f.host.apps_path,
            &mut valid_doc,
            |_| false,
            &fs_fail,
            |_| false,
        );
        assert!(migration.apps_changed);
        assert_eq!(migration.neural_json_path(), Some(neural_path.as_path()));
        let err = migration
            .commit_with(
                &mut valid_doc,
                |_| -> io::Result<TrackedExclusiveAppsHandle> {
                    Err(io::Error::other("simulated apps.json write failure"))
                },
                |_| -> io::Result<TrackedExclusiveAppsHandle> {
                    Err(io::Error::other("simulated apps.json write failure"))
                },
            )
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("simulated apps.json write failure"),
            "{err:#}"
        );
        assert!(neural_path.is_file());
        assert!(fs_fail.delete_batches.borrow().is_empty());
    }

    #[test]
    fn neural_json_identity_protected_across_read_to_delete_and_refuses_file_apps() {
        let f = Fixture::new();
        let neural_path = f.host.directory.join(NEURAL_JSON);
        let neural_body = json!({
            "pending_removals": [{ "name": "Offline", "exe": f.host.directory.join("offline/game.exe") }]
        })
        .to_string();
        fs::write(&neural_path, &neural_body).unwrap();

        // 1. Refuse when `file_apps` resolves to `neural.json` via exact path,
        //    different casing, relative traversal, or same underlying file identity.
        let alias_cases = [
            neural_path.clone(),
            f.host.directory.join("NEURAL.JSON"),
            f.host.directory.join("sub").join("..").join(NEURAL_JSON),
        ];
        for apps_alias in &alias_cases {
            let mut doc = json!({ "env": {}, "apps": [] });
            let fs_mock = TrackingFs::new();
            let migration = migrate_startup_with(
                &f.host.directory,
                apps_alias,
                &mut doc,
                |_| false,
                &fs_mock,
                |_| false,
            );
            assert!(
                migration.neural_json_path().is_none(),
                "{}",
                apps_alias.display()
            );
            assert!(doc.get(PENDING).is_none());
            migration.finish();
            assert!(neural_path.is_file());
            assert!(fs_mock.opened_for_delete.borrow().is_empty());
        }

        // Simulated hardlink / same file identity check.
        let mut doc = json!({ "env": {}, "apps": [] });
        let mut hardlink_fs = TrackingFs::new();
        hardlink_fs.same_file_mode = SameFileMode::Same;
        let migration = migrate_startup_with(
            &f.host.directory,
            &f.host.apps_path,
            &mut doc,
            |_| false,
            &hardlink_fs,
            |_| false,
        );
        assert!(migration.neural_json_path().is_none());
        assert!(doc.get(PENDING).is_none());
        migration.finish();
        assert!(neural_path.is_file());
        assert!(hardlink_fs.delete_batches.borrow().is_empty());

        // 2. Normal `apps.json`: `neural.json` is opened ONCE via `open_for_delete`,
        //    held across migration/commit, and deleted via THAT EXACT handle ID.
        let mut doc = json!({ "env": {}, "apps": [] });
        let ok_fs = TrackingFs::new();
        let migration = migrate_startup_with(
            &f.host.directory,
            &f.host.apps_path,
            &mut doc,
            |_| false,
            &ok_fs,
            |_| false,
        );
        assert!(migration.apps_changed);
        assert_eq!(ok_fs.opened_for_delete.borrow().len(), 1);
        let opened_id = ok_fs.opened_for_delete.borrow()[0].0;
        assert!(ok_fs.delete_batches.borrow().is_empty());
        assert!(neural_path.is_file());
        let handle_log = TrackedAppsHandleLog::new();
        let open_log = handle_log.clone();
        let create_log = handle_log.clone();
        migration
            .commit_with(
                &mut doc,
                move |path| TrackedExclusiveAppsHandle::open(path, open_log.clone()),
                move |path| TrackedExclusiveAppsHandle::create_new(path, create_log.clone()),
            )
            .unwrap();
        assert!(!neural_path.exists());
        let batches = ok_fs.delete_batches.borrow();
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0], vec![(opened_id, neural_path)]);
    }

    #[test]
    fn unresolved_neural_imports_already_in_memory_still_persist_apps_json_before_deleting_neural_json()
     {
        let f = Fixture::new();
        let offline_exe = f.host.directory.join("offline-h1-replaced/game.exe");
        let pending_entry = json!({ (IMPORTED_PENDING): { "exe": &offline_exe } });
        let neural_path = f.host.directory.join(NEURAL_JSON);
        let neural_body = json!({
            "pending_removals": [{ "name": "Offline", "exe": &offline_exe }]
        })
        .to_string();
        let external_apps_without_pending = json!({
            "env": {},
            "apps": [{ "name": "Externally Replaced", "uuid": "ext-only" }]
        });

        // 1. In-memory `doc` ALREADY contains the unresolved record AND `apps_path`
        //    exists on disk WITHOUT that unresolved record (simulating an external
        //    process replacing `apps.json` during startup migration). `commit_with()`
        //    MUST open `apps.json` exclusively, merge the unresolved pending record
        //    WITHOUT overwriting the externally added/replaced app on disk OR in
        //    memory, and ONLY THEN delete `neural.json`.
        fs::write(&neural_path, &neural_body).unwrap();
        fs::write(
            &f.host.apps_path,
            serde_json::to_vec_pretty(&external_apps_without_pending).unwrap(),
        )
        .unwrap();
        assert!(f.host.apps_path.is_file());

        let mut doc = json!({
            "env": {},
            "apps": [{ "name": "Desktop", "uuid": "desk" }],
            (PENDING): [&pending_entry]
        });
        let fs_ok = TrackingFs::new();
        let migration = migrate_startup_with(
            &f.host.directory,
            &f.host.apps_path,
            &mut doc,
            |_| false,
            &fs_ok,
            |_| false,
        );
        assert!(
            migration.apps_changed,
            "must force apps.json persistence whenever deleting neural.json with unresolved entries"
        );
        assert_eq!(migration.neural_json_path(), Some(neural_path.as_path()));
        let handle_log = TrackedAppsHandleLog::new();
        let open_log = handle_log.clone();
        let create_log = handle_log.clone();
        let neural_check = neural_path.clone();
        migration
            .commit_with(
                &mut doc,
                move |path| {
                    // `neural.json` MUST still be intact until `apps.json` rewrite finishes.
                    assert!(neural_check.is_file());
                    TrackedExclusiveAppsHandle::open(path, open_log.clone())
                },
                move |path| TrackedExclusiveAppsHandle::create_new(path, create_log.clone()),
            )
            .unwrap();
        assert!(!neural_path.exists());
        {
            let log = handle_log.lock().unwrap();
            assert_eq!(log.opens, vec![(1, f.host.apps_path.clone())]);
            assert!(log.creates.is_empty());
            assert_eq!(log.reads, vec![1]);
            assert_eq!(log.rewrites.len(), 1);
            assert_eq!(log.rewrites[0].0, 1);
        }
        let saved: Value = serde_json::from_slice(&fs::read(&f.host.apps_path).unwrap()).unwrap();
        assert_eq!(saved[PENDING], json!([&pending_entry]));
        assert_eq!(
            saved["apps"],
            json!([{ "name": "Externally Replaced", "uuid": "ext-only" }]),
            "externally written app must survive startup migration commit on disk"
        );
        assert_eq!(
            doc["apps"],
            json!([{ "name": "Externally Replaced", "uuid": "ext-only" }]),
            "externally written app must be reflected in memory after startup migration commit"
        );
        assert_eq!(doc[PENDING], json!([&pending_entry]));

        // 2. If that forced persistence fails (e.g. sharing violation), `commit_with()`
        //    returns Err, leaves disk `apps.json` untouched, and preserves `neural.json`
        //    unmarked on disk.
        fs::write(&neural_path, &neural_body).unwrap();
        let external_bytes = serde_json::to_vec_pretty(&external_apps_without_pending).unwrap();
        fs::write(&f.host.apps_path, &external_bytes).unwrap();
        let fs_fail = TrackingFs::new();
        let migration = migrate_startup_with(
            &f.host.directory,
            &f.host.apps_path,
            &mut doc,
            |_| false,
            &fs_fail,
            |_| false,
        );
        assert!(migration.apps_changed);
        assert!(
            migration
                .commit_with(
                    &mut doc,
                    |_| -> io::Result<TrackedExclusiveAppsHandle> {
                        Err(io::Error::from_raw_os_error(32))
                    },
                    |_| -> io::Result<TrackedExclusiveAppsHandle> { unreachable!() },
                )
                .is_err()
        );
        assert_eq!(fs::read(&f.host.apps_path).unwrap(), external_bytes);
        assert!(neural_path.is_file());
        assert_eq!(fs::read_to_string(&neural_path).unwrap(), neural_body);
        assert!(fs_fail.delete_batches.borrow().is_empty());
    }

    #[test]
    fn startup_migration_commit_merges_external_edits_handles_create_race_and_fails_closed_on_corrupt_or_locked()
     {
        let f = Fixture::new();
        let resolved_root = f.host.directory.join("startup-resolved");
        let offline_exe = f.host.directory.join("startup-offline/game.exe");
        let (key, manifest_name) = RECORDS[0];
        let resolved_record = json!({
            "exe": resolved_root.join("game.exe"),
            "proxy": "dxgi.dll",
            "release": "old"
        });
        let imported_pending = json!({ (IMPORTED_PENDING): { "exe": &offline_exe } });
        let neural_path = f.host.directory.join(NEURAL_JSON);
        let neural_body = json!({
            "pending_removals": [{ "name": "Offline", "exe": &offline_exe }]
        })
        .to_string();

        fn normalize_test_apps(doc: &mut Value) -> bool {
            let mut changed = false;
            if let Some(apps) = doc.get_mut("apps").and_then(Value::as_array_mut) {
                for app in apps.iter_mut().filter_map(Value::as_object_mut) {
                    if app
                        .get("uuid")
                        .and_then(Value::as_str)
                        .is_none_or(|uuid| uuid.trim().is_empty())
                    {
                        app.insert("uuid".into(), json!(uuid::Uuid::new_v4().to_string()));
                        changed = true;
                    }
                    changed |= butterpollo_config::config::migrate_app(app);
                }
            }
            changed
        }

        // Case 1: Between initial load and `commit_with`, an external process adds
        // a new app (with custom fields) to `apps.json` while leaving the existing
        // app's resolved legacy record and retired fields (`frame-gen-limiter-fix`,
        // `virtual-screen`) intact. Startup commit MUST merge through one exclusive
        // handle, preserving the external app & fields on disk AND in memory,
        // stripping resolved records & retired fields, persisting unresolved
        // `neural.json` entries, and deleting `neural.json` only afterwards.
        fs::create_dir_all(&resolved_root).unwrap();
        fs::write(resolved_root.join("dxgi.dll"), b"old").unwrap();
        fs::write(
            resolved_root.join(manifest_name),
            json!({
                "by": "Rubylight",
                "proxy": "dxgi.dll",
                "files": { "dxgi.dll": placed() }
            })
            .to_string(),
        )
        .unwrap();
        fs::write(&neural_path, &neural_body).unwrap();

        let mut doc = json!({
            "env": {},
            "apps": [{
                "name": "Existing Game",
                "uuid": "exist-1",
                "frame-gen-limiter-fix": true,
                "virtual-screen": true,
                (key): &resolved_record
            }]
        });
        fs::write(&f.host.apps_path, serde_json::to_vec_pretty(&doc).unwrap()).unwrap();

        let fs_merge = TrackingFs::new();
        let migration = migrate_startup_with(
            &f.host.directory,
            &f.host.apps_path,
            &mut doc,
            normalize_test_apps,
            &fs_merge,
            |entry| {
                entry.get(key).is_some()
                    && remove_record_with(&fs_merge, &entry[key], manifest_name).is_ok()
            },
        );
        assert!(migration.apps_changed);
        assert!(!resolved_root.join("dxgi.dll").exists());
        assert!(neural_path.is_file());

        // External process writes an added app before `commit_with` runs.
        let external_disk = json!({
            "env": { "CUSTOM_ENV": "1" },
            "apps": [
                {
                    "name": "Existing Game",
                    "uuid": "exist-1",
                    "frame-gen-limiter-fix": true,
                    "virtual-screen": true,
                    "user-tag": "keep",
                    (key): &resolved_record
                },
                {
                    "name": "Added During Startup",
                    "uuid": "ext-added-1",
                    "cmd": "C:/Games/external.exe",
                    "custom-meta": { "source": "external-tool" }
                }
            ]
        });
        fs::write(
            &f.host.apps_path,
            serde_json::to_vec_pretty(&external_disk).unwrap(),
        )
        .unwrap();

        let merge_log = TrackedAppsHandleLog::new();
        let open_log = merge_log.clone();
        let create_log = merge_log.clone();
        let stamp = migration
            .commit_with(
                &mut doc,
                move |path| TrackedExclusiveAppsHandle::open(path, open_log.clone()),
                move |path| TrackedExclusiveAppsHandle::create_new(path, create_log.clone()),
            )
            .unwrap();
        assert!(stamp.is_some());
        assert!(!neural_path.exists());
        {
            let log = merge_log.lock().unwrap();
            assert_eq!(log.opens, vec![(1, f.host.apps_path.clone())]);
            assert!(log.creates.is_empty());
            assert_eq!(log.reads, vec![1]);
            assert_eq!(log.rewrites.len(), 1);
            assert_eq!(log.rewrites[0].0, 1);
        }
        let leftover: Vec<_> = fs::read_dir(&f.host.directory)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".cleanup-") || name.ends_with(".tmp"))
            .collect();
        assert!(leftover.is_empty(), "unexpected leftovers: {leftover:?}");

        let saved: Value = serde_json::from_slice(&fs::read(&f.host.apps_path).unwrap()).unwrap();
        assert_eq!(
            doc, saved,
            "in-memory document must match committed disk state"
        );
        assert_eq!(saved["env"]["CUSTOM_ENV"], json!("1"));
        assert_eq!(saved[PENDING], json!([&imported_pending]));
        let saved_apps = saved["apps"].as_array().unwrap();
        assert_eq!(saved_apps.len(), 2);
        assert_eq!(saved_apps[0]["name"], json!("Existing Game"));
        assert_eq!(saved_apps[0]["user-tag"], json!("keep"));
        assert_eq!(saved_apps[0]["virtual-display"], json!(true));
        assert!(saved_apps[0].get("frame-gen-limiter-fix").is_none());
        assert!(saved_apps[0].get("virtual-screen").is_none());
        assert!(saved_apps[0].get(key).is_none());
        assert_eq!(saved_apps[1]["name"], json!("Added During Startup"));
        assert_eq!(saved_apps[1]["uuid"], json!("ext-added-1"));
        assert_eq!(
            saved_apps[1]["custom-meta"],
            json!({ "source": "external-tool" })
        );

        // Case 2: `apps_path` does not exist on first `open_exclusive` (`NotFound`),
        // then an external process creates it before `create_new_exclusive` runs
        // (`AlreadyExists`). `commit_with` MUST loop once, open exclusively, and
        // merge without truncating or discarding the newly created file.
        let race_apps = f.host.directory.join("race-apps.json");
        assert!(!race_apps.exists());
        fs::write(&neural_path, &neural_body).unwrap();
        let mut race_doc = json!({
            "env": {},
            "apps": [{ "name": "Default Desktop", "uuid": "default-1" }]
        });
        let fs_race = TrackingFs::new();
        let migration = migrate_startup_with(
            &f.host.directory,
            &race_apps,
            &mut race_doc,
            normalize_test_apps,
            &fs_race,
            |_| false,
        );
        assert!(migration.apps_changed);
        let race_log = TrackedAppsHandleLog::new();
        let open_log = race_log.clone();
        let create_log = race_log.clone();
        let raced_disk = json!({
            "env": {},
            "apps": [{ "name": "Created During Startup Race", "uuid": "race-ext-1" }]
        });
        let raced_bytes = serde_json::to_vec_pretty(&raced_disk).unwrap();
        let mut simulated_external_create = false;
        migration
            .commit_with(
                &mut race_doc,
                move |path| TrackedExclusiveAppsHandle::open(path, open_log.clone()),
                move |path| {
                    if !simulated_external_create {
                        simulated_external_create = true;
                        fs::write(path, &raced_bytes).unwrap();
                    }
                    TrackedExclusiveAppsHandle::create_new(path, create_log.clone())
                },
            )
            .unwrap();
        assert!(!neural_path.exists());
        {
            let log = race_log.lock().unwrap();
            assert_eq!(log.opens, vec![(1, race_apps.clone())]);
            assert!(log.creates.is_empty());
            assert_eq!(log.reads, vec![1]);
            assert_eq!(log.rewrites.len(), 1);
        }
        let saved_race: Value = serde_json::from_slice(&fs::read(&race_apps).unwrap()).unwrap();
        assert_eq!(race_doc, saved_race);
        assert_eq!(saved_race[PENDING], json!([&imported_pending]));
        assert_eq!(
            saved_race["apps"],
            json!([{ "name": "Created During Startup Race", "uuid": "race-ext-1" }])
        );

        // Case 3: Corrupt JSON, non-object JSON, or sharing violation on disk
        // during `commit_with` MUST fail closed: never overwrite `apps.json` and
        // preserve `neural.json` unmarked on disk.
        for bad_disk in [b"{ corrupt json" as &[u8], b"[]", b"   \r\n"] {
            fs::write(&neural_path, &neural_body).unwrap();
            fs::write(&f.host.apps_path, bad_disk).unwrap();
            let mut doc = json!({ "env": {}, "apps": [] });
            let fs_bad = TrackingFs::new();
            let migration = migrate_startup_with(
                &f.host.directory,
                &f.host.apps_path,
                &mut doc,
                normalize_test_apps,
                &fs_bad,
                |_| false,
            );
            assert!(migration.apps_changed);
            let bad_log = TrackedAppsHandleLog::new();
            let open_log = bad_log.clone();
            let create_log = bad_log.clone();
            assert!(
                migration
                    .commit_with(
                        &mut doc,
                        move |path| TrackedExclusiveAppsHandle::open(path, open_log.clone()),
                        move |path| TrackedExclusiveAppsHandle::create_new(
                            path,
                            create_log.clone()
                        ),
                    )
                    .is_err()
            );
            assert_eq!(fs::read(&f.host.apps_path).unwrap(), bad_disk);
            assert!(neural_path.is_file());
            assert_eq!(fs::read_to_string(&neural_path).unwrap(), neural_body);
            assert!(fs_bad.delete_batches.borrow().is_empty());
            assert!(bad_log.lock().unwrap().rewrites.is_empty());
        }
    }

    #[test]
    fn failed_initial_create_new_write_deletes_via_open_handle_and_preserves_external_replacement()
    {
        let f = Fixture::new();
        let offline_exe = f.host.directory.join("abort-offline/game.exe");
        let neural_path = f.host.directory.join(NEURAL_JSON);
        let neural_body = json!({
            "pending_removals": [{ "name": "Offline", "exe": &offline_exe }]
        })
        .to_string();

        // 1. Failed initial write after `create_new_exclusive` deletes the
        //    half-created file via `delete_on_abort` on THAT EXACT open handle
        //    (never pathname `remove_file`) and preserves `neural.json` unmarked.
        let missing_apps = f.host.directory.join("abort-clean-apps.json");
        assert!(!missing_apps.exists());
        fs::write(&neural_path, &neural_body).unwrap();
        let mut doc = json!({ "env": {}, "apps": [] });
        let fs_abort = TrackingFs::new();
        let migration = migrate_startup_with(
            &f.host.directory,
            &missing_apps,
            &mut doc,
            |_| false,
            &fs_abort,
            |_| false,
        );
        assert!(migration.apps_changed);
        assert_eq!(migration.neural_json_path(), Some(neural_path.as_path()));

        let abort_log = TrackedAppsHandleLog::new();
        abort_log.lock().unwrap().fail_first_rewrite = true;
        let open_log = abort_log.clone();
        let create_log = abort_log.clone();
        let err = migration
            .commit_with(
                &mut doc,
                move |path| TrackedExclusiveAppsHandle::open(path, open_log.clone()),
                move |path| TrackedExclusiveAppsHandle::create_new(path, create_log.clone()),
            )
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("simulated exclusive rewrite failure"),
            "{err:#}"
        );
        assert!(!missing_apps.exists());
        assert!(neural_path.is_file());
        assert_eq!(fs::read_to_string(&neural_path).unwrap(), neural_body);
        assert!(fs_abort.delete_batches.borrow().is_empty());
        {
            let log = abort_log.lock().unwrap();
            assert!(log.opens.is_empty());
            assert_eq!(log.creates, vec![(1, missing_apps.clone())]);
            assert_eq!(log.aborted_deletes, vec![(1, missing_apps)]);
        }

        // 2. If an external process creates/replaces `apps.json` immediately
        //    after the original open handle closes in `delete_on_abort`,
        //    `commit_with` MUST NOT perform a follow-up pathname `remove_file`
        //    that would delete the external replacement.
        let raced_apps = f.host.directory.join("abort-raced-apps.json");
        assert!(!raced_apps.exists());
        let external_replacement =
            br#"{"env":{},"apps":[{"name":"External Replacement","uuid":"ext-1"}]}"#;
        let mut doc = json!({ "env": {}, "apps": [] });
        let fs_raced = TrackingFs::new();
        let migration = migrate_startup_with(
            &f.host.directory,
            &raced_apps,
            &mut doc,
            |_| false,
            &fs_raced,
            |_| false,
        );
        assert!(migration.apps_changed);

        let raced_log = TrackedAppsHandleLog::new();
        {
            let mut guard = raced_log.lock().unwrap();
            guard.fail_first_rewrite = true;
            guard.replace_after_abort = Some(external_replacement.to_vec());
        }
        let open_log = raced_log.clone();
        let create_log = raced_log.clone();
        assert!(
            migration
                .commit_with(
                    &mut doc,
                    move |path| TrackedExclusiveAppsHandle::open(path, open_log.clone()),
                    move |path| TrackedExclusiveAppsHandle::create_new(path, create_log.clone()),
                )
                .is_err()
        );
        assert_eq!(
            fs::read(&raced_apps).unwrap(),
            external_replacement,
            "external replacement created after handle close must stay untouched"
        );
        assert!(neural_path.is_file());
        assert_eq!(fs::read_to_string(&neural_path).unwrap(), neural_body);
        assert!(fs_raced.delete_batches.borrow().is_empty());
        {
            let log = raced_log.lock().unwrap();
            assert_eq!(log.creates, vec![(1, raced_apps.clone())]);
            assert_eq!(log.aborted_deletes, vec![(1, raced_apps)]);
        }
    }

    #[test]
    fn resolved_neural_json_with_unchanged_apps_still_revalidates_apps_json_exclusively() {
        let f = Fixture::new();
        let resolved_exe = f.host.directory.join("resolved-only/game.exe");
        let neural_path = f.host.directory.join(NEURAL_JSON);
        let neural_body = json!({
            "pending_removals": [{ "name": "Resolved", "exe": &resolved_exe }]
        })
        .to_string();

        // 1. Corrupt, non-object, empty, or invalid-apps JSON on disk when
        //    `neural.json` imports fully resolved (`apps_changed == false`):
        //    `commit_with` MUST fail closed, leave `apps.json` untouched, and
        //    preserve `neural.json` unmarked.
        for bad_disk in [
            b"{ corrupt json" as &[u8],
            b"[]",
            b"   \r\n",
            br#"{"env":{},"apps":"not-an-array"}"#,
        ] {
            fs::write(&neural_path, &neural_body).unwrap();
            fs::write(&f.host.apps_path, bad_disk).unwrap();
            let mut doc = json!({ "env": {}, "apps": [{ "name": "Desktop", "uuid": "desk" }] });
            let fs_bad = TrackingFs::new();
            let migration = migrate_startup_with(
                &f.host.directory,
                &f.host.apps_path,
                &mut doc,
                |_| false,
                &fs_bad,
                |_| true,
            );
            assert!(!migration.apps_changed);
            assert_eq!(migration.neural_json_path(), Some(neural_path.as_path()));

            let bad_log = TrackedAppsHandleLog::new();
            let open_log = bad_log.clone();
            let create_log = bad_log.clone();
            assert!(
                migration
                    .commit_with(
                        &mut doc,
                        move |path| TrackedExclusiveAppsHandle::open(path, open_log.clone()),
                        move |path| TrackedExclusiveAppsHandle::create_new(
                            path,
                            create_log.clone()
                        ),
                    )
                    .is_err()
            );
            assert_eq!(fs::read(&f.host.apps_path).unwrap(), bad_disk);
            assert!(neural_path.is_file());
            assert_eq!(fs::read_to_string(&neural_path).unwrap(), neural_body);
            assert!(fs_bad.delete_batches.borrow().is_empty());
            assert!(bad_log.lock().unwrap().rewrites.is_empty());
        }

        // 2. Locked `apps.json` (`ERROR_SHARING_VIOLATION` = 32) when
        //    `apps_changed == false` MUST fail closed and preserve `neural.json`.
        let valid_minified = br#"{"env":{},"apps":[{"name":"Desktop","uuid":"desk"}]}"#;
        fs::write(&neural_path, &neural_body).unwrap();
        fs::write(&f.host.apps_path, valid_minified).unwrap();
        let mut doc = json!({ "env": {}, "apps": [{ "name": "Desktop", "uuid": "desk" }] });
        let fs_locked = TrackingFs::new();
        let migration = migrate_startup_with(
            &f.host.directory,
            &f.host.apps_path,
            &mut doc,
            |_| false,
            &fs_locked,
            |_| true,
        );
        assert!(!migration.apps_changed);
        assert_eq!(migration.neural_json_path(), Some(neural_path.as_path()));
        assert!(
            migration
                .commit_with(
                    &mut doc,
                    |_| -> io::Result<TrackedExclusiveAppsHandle> {
                        Err(io::Error::from_raw_os_error(32))
                    },
                    |_| -> io::Result<TrackedExclusiveAppsHandle> { unreachable!() },
                )
                .is_err()
        );
        assert_eq!(fs::read(&f.host.apps_path).unwrap(), valid_minified);
        assert!(neural_path.is_file());
        assert_eq!(fs::read_to_string(&neural_path).unwrap(), neural_body);
        assert!(fs_locked.delete_batches.borrow().is_empty());

        // 3. Valid unchanged on-disk `apps.json` (even minified) when
        //    `apps_changed == false`: succeeds, skips unnecessary disk rewrite,
        //    preserves exact on-disk bytes, and deletes `neural.json`.
        let fs_valid = TrackingFs::new();
        let migration = migrate_startup_with(
            &f.host.directory,
            &f.host.apps_path,
            &mut doc,
            |_| false,
            &fs_valid,
            |_| true,
        );
        assert!(!migration.apps_changed);
        assert_eq!(migration.neural_json_path(), Some(neural_path.as_path()));
        let valid_log = TrackedAppsHandleLog::new();
        let open_log = valid_log.clone();
        let create_log = valid_log.clone();
        let stamp = migration
            .commit_with(
                &mut doc,
                move |path| TrackedExclusiveAppsHandle::open(path, open_log.clone()),
                move |path| TrackedExclusiveAppsHandle::create_new(path, create_log.clone()),
            )
            .unwrap();
        assert!(stamp.is_some());
        assert!(!neural_path.exists());
        assert_eq!(fs::read(&f.host.apps_path).unwrap(), valid_minified);
        assert_eq!(fs_valid.delete_batches.borrow().len(), 1);
        {
            let log = valid_log.lock().unwrap();
            assert_eq!(log.opens, vec![(1, f.host.apps_path.clone())]);
            assert!(log.creates.is_empty());
            assert_eq!(log.reads, vec![1]);
            assert!(
                log.rewrites.is_empty(),
                "unchanged valid apps.json must not be rewritten unnecessarily"
            );
        }

        // 4. Valid external edit landing on `apps.json` when `apps_changed == false`:
        //    revalidates, updates `*document` in memory without unnecessary disk
        //    rewrite, and deletes `neural.json`.
        fs::write(&neural_path, &neural_body).unwrap();
        let fs_ext = TrackingFs::new();
        let migration = migrate_startup_with(
            &f.host.directory,
            &f.host.apps_path,
            &mut doc,
            |_| false,
            &fs_ext,
            |_| true,
        );
        assert!(!migration.apps_changed);
        let external_valid = br#"{"env":{},"apps":[{"name":"Desktop","uuid":"desk"},{"name":"External","uuid":"ext-2"}]}"#;
        fs::write(&f.host.apps_path, external_valid).unwrap();
        let ext_log = TrackedAppsHandleLog::new();
        let open_log = ext_log.clone();
        let create_log = ext_log.clone();
        migration
            .commit_with(
                &mut doc,
                move |path| TrackedExclusiveAppsHandle::open(path, open_log.clone()),
                move |path| TrackedExclusiveAppsHandle::create_new(path, create_log.clone()),
            )
            .unwrap();
        assert!(!neural_path.exists());
        assert_eq!(fs::read(&f.host.apps_path).unwrap(), external_valid);
        assert_eq!(doc["apps"].as_array().unwrap().len(), 2);
        assert_eq!(doc["apps"][1]["name"], json!("External"));
        assert!(ext_log.lock().unwrap().rewrites.is_empty());

        // 5. Missing `apps.json` (`NotFound`) when `apps_changed == false` and
        //    nothing unresolved needs persisting: does NOT create `apps.json`
        //    and removes fully resolved `neural.json`.
        let absent_apps = f.host.directory.join("absent-apps.json");
        assert!(!absent_apps.exists());
        fs::write(&neural_path, &neural_body).unwrap();
        let mut absent_doc = json!({ "env": {}, "apps": [{ "name": "Desktop", "uuid": "desk" }] });
        let fs_absent = TrackingFs::new();
        let migration = migrate_startup_with(
            &f.host.directory,
            &absent_apps,
            &mut absent_doc,
            |_| false,
            &fs_absent,
            |_| true,
        );
        assert!(!migration.apps_changed);
        assert_eq!(migration.neural_json_path(), Some(neural_path.as_path()));
        let absent_log = TrackedAppsHandleLog::new();
        let open_log = absent_log.clone();
        let create_log = absent_log.clone();
        let stamp = migration
            .commit_with(
                &mut absent_doc,
                move |path| TrackedExclusiveAppsHandle::open(path, open_log.clone()),
                move |path| TrackedExclusiveAppsHandle::create_new(path, create_log.clone()),
            )
            .unwrap();
        assert!(stamp.is_none());
        assert!(!absent_apps.exists());
        assert!(!neural_path.exists());
        assert_eq!(fs_absent.delete_batches.borrow().len(), 1);
        assert!(absent_log.lock().unwrap().creates.is_empty());
    }

    #[test]
    fn same_file_verification_fails_closed_on_open_or_identity_errors_and_allows_not_found() {
        let f = Fixture::new();
        let offline_exe = f.host.directory.join("offline-h2/game.exe");
        let neural_path = f.host.directory.join(NEURAL_JSON);
        let neural_body = json!({
            "pending_removals": [{ "name": "Offline", "exe": &offline_exe }]
        })
        .to_string();

        // Direct unit check of `check_same_file_identity`:
        assert!(
            !check_same_file_identity::<()>(
                || Err(io::Error::new(io::ErrorKind::NotFound, "absent")),
                |_| unreachable!(),
            )
            .unwrap()
        );
        assert!(
            check_same_file_identity::<()>(
                || Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied")),
                |_| unreachable!(),
            )
            .is_err()
        );
        assert!(
            check_same_file_identity::<()>(
                || Err(io::Error::other("sharing violation")),
                |_| unreachable!(),
            )
            .is_err()
        );
        assert!(
            check_same_file_identity(
                || Ok(()),
                |_| Err(io::Error::other("GetFileInformationByHandle failed").into()),
            )
            .is_err()
        );
        assert!(check_same_file_identity(|| Ok(()), |_| Ok(true)).unwrap());
        assert!(!check_same_file_identity(|| Ok(()), |_| Ok(false)).unwrap());

        // 1. Any non-`NotFound` error opening `apps_path` OR querying `same_file`
        //    identity MUST fail closed and preserve `neural.json` unmarked.
        fs::write(&neural_path, &neural_body).unwrap();
        for mode in [
            SameFileMode::OpenError(io::ErrorKind::PermissionDenied),
            SameFileMode::OpenError(io::ErrorKind::Other),
            SameFileMode::QueryError(io::ErrorKind::Other),
            SameFileMode::QueryError(io::ErrorKind::PermissionDenied),
        ] {
            let mut doc = json!({ "env": {}, "apps": [] });
            let mut fs_err = TrackingFs::new();
            fs_err.same_file_mode = mode;
            let migration = migrate_startup_with(
                &f.host.directory,
                &f.host.apps_path,
                &mut doc,
                |_| false,
                &fs_err,
                |_| false,
            );
            assert!(migration.neural_json_path().is_none());
            assert!(doc.get(PENDING).is_none());
            migration
                .commit_with(
                    &mut doc,
                    |_| -> io::Result<TrackedExclusiveAppsHandle> { unreachable!() },
                    |_| -> io::Result<TrackedExclusiveAppsHandle> { unreachable!() },
                )
                .unwrap();
            assert!(neural_path.is_file());
            assert_eq!(fs::read_to_string(&neural_path).unwrap(), neural_body);
            assert!(fs_err.delete_batches.borrow().is_empty());
        }

        // 2. Genuine `ErrorKind::NotFound` on `apps_path` proves it cannot alias
        //    an existing open `neural.json`, so migration proceeds normally and
        //    atomically creates `missing_apps` via `create_new_exclusive`.
        let missing_apps = f.host.directory.join("missing-apps.json");
        assert!(!missing_apps.exists());
        let mut doc = json!({ "env": {}, "apps": [] });
        let fs_missing = TrackingFs::new();
        let migration = migrate_startup_with(
            &f.host.directory,
            &missing_apps,
            &mut doc,
            |_| false,
            &fs_missing,
            |_| false,
        );
        assert!(migration.apps_changed);
        assert_eq!(migration.neural_json_path(), Some(neural_path.as_path()));
        let missing_log = TrackedAppsHandleLog::new();
        let open_log = missing_log.clone();
        let create_log = missing_log.clone();
        migration
            .commit_with(
                &mut doc,
                move |path| TrackedExclusiveAppsHandle::open(path, open_log.clone()),
                move |path| TrackedExclusiveAppsHandle::create_new(path, create_log.clone()),
            )
            .unwrap();
        assert!(!neural_path.exists());
        assert!(missing_apps.is_file());
        assert_eq!(fs_missing.delete_batches.borrow().len(), 1);
        {
            let log = missing_log.lock().unwrap();
            assert!(log.opens.is_empty());
            assert_eq!(log.creates, vec![(1, missing_apps)]);
            assert_eq!(log.rewrites.len(), 1);
        }
    }

    #[test]
    fn verified_handles_are_deleted_all_or_none_without_reopening_paths() {
        let f = Fixture::new();
        let root = f.host.directory.join("handle-game");
        fs::create_dir_all(&root).unwrap();
        let manifest_name = RECORDS[0].1;
        let manifest_json = json!({
            "by": "Rubylight",
            "proxy": "dxgi.dll",
            "files": {
                "dxgi.dll": placed(),
                "extra.dll": placed()
            }
        })
        .to_string();
        fs::write(root.join("dxgi.dll"), b"old").unwrap();
        fs::write(root.join("extra.dll"), b"old").unwrap();
        fs::write(root.join(manifest_name), &manifest_json).unwrap();
        let record = json!({ "exe": root.join("game.exe"), "proxy": "dxgi.dll" });

        // 1. Failing disposition mark on the second file deletes ZERO files and leaves manifest.
        let mut fail_mark = TrackingFs::new();
        fail_mark.fail_delete_named = Some("extra.dll".into());
        assert!(remove_record_with(&fail_mark, &record, manifest_name).is_err());
        assert!(root.join("dxgi.dll").is_file());
        assert!(root.join("extra.dll").is_file());
        assert!(root.join(manifest_name).is_file());

        // 2. Failing verification on the second file NEVER invokes `delete_open_all`.
        let mut fail_open = TrackingFs::new();
        fail_open.refuse_open_named = Some("extra.dll".into());
        assert!(remove_record_with(&fail_open, &record, manifest_name).is_err());
        assert!(fail_open.delete_batches.borrow().is_empty());
        assert!(root.join("dxgi.dll").is_file());
        assert!(root.join("extra.dll").is_file());
        assert!(root.join(manifest_name).is_file());

        // 3. Success: each file & manifest is opened ONCE and deleted via that SAME handle id.
        let ok_fs = TrackingFs::new();
        remove_record_with(&ok_fs, &record, manifest_name).unwrap();
        let opened = ok_fs.opened_for_delete.borrow();
        let batches = ok_fs.delete_batches.borrow();
        assert_eq!(
            opened.len(),
            3,
            "manifest + 2 verified files opened once each"
        );
        assert_eq!(
            batches.len(),
            2,
            "one batch for verified files, one for manifest"
        );
        assert_eq!(batches[0].len(), 2);
        assert_eq!(batches[1].len(), 1);
        for (id, path) in batches.iter().flatten() {
            assert!(
                opened.contains(&(*id, path.clone())),
                "deleted handle {id} for {} did not match its verified open handle",
                path.display()
            );
        }
        assert!(!root.join("dxgi.dll").exists());
        assert!(!root.join("extra.dll").exists());
        assert!(!root.join(manifest_name).exists());
    }

    #[test]
    fn ini_restore_and_empty_dir_cleanup_use_pinned_open_handles_without_reopen() {
        let f = Fixture::new();
        let root = f.host.directory.join("pinned-ini-dir");
        fs::create_dir_all(root.join("custom/sub")).unwrap();
        fs::create_dir_all(root.join("keep-dir")).unwrap();
        fs::write(root.join("custom/sub/provider.dll"), b"old").unwrap();
        fs::write(root.join("keep-dir/user.txt"), b"mine").unwrap();
        let ini = root.join("OptiScaler.ini");
        fs::write(&ini, "[FrameGen]\nFGInput=changed\n; keep\n").unwrap();
        let manifest_name = RECORDS[0].1;
        let manifest = json!({
            "by": "Rubylight",
            "proxy": "dxgi.dll",
            "files": { "custom/sub/provider.dll": placed() },
            "folders": ["custom", "custom/sub", "keep-dir"],
            "ini": {
                "path": "OptiScaler.ini",
                "before": { "FGInput": "FGInput=original" }
            }
        })
        .to_string();
        fs::write(root.join(manifest_name), &manifest).unwrap();
        let record = json!({ "exe": root.join("game.exe"), "proxy": "dxgi.dll" });

        // 1. If file deletion fails, the open INI handle is NEVER rewritten and
        //    NO pinned directory handle is deleted.
        let mut fail_fs = TrackingFs::new();
        fail_fs.fail_delete_named = Some("provider.dll".into());
        assert!(remove_record_with(&fail_fs, &record, manifest_name).is_err());
        assert!(fail_fs.rewritten.borrow().is_empty());
        assert!(fail_fs.deleted_dirs.borrow().is_empty());
        assert_eq!(
            fs::read_to_string(&ini).unwrap(),
            "[FrameGen]\nFGInput=changed\n; keep\n"
        );

        // 2. On success: INI is opened ONCE via `open_for_rewrite` and rewritten
        //    via `rewrite_open` on that SAME handle ID; managed dirs are opened
        //    ONCE via `open_dir_for_delete` and deleted deepest-first via those
        //    EXACT pinned handles; non-empty `keep-dir` stays intact.
        let ok_fs = TrackingFs::new();
        remove_record_with(&ok_fs, &record, manifest_name).unwrap();
        assert_eq!(
            fs::read_to_string(&ini).unwrap(),
            "[FrameGen]\nFGInput=original\n; keep\n"
        );
        let opened_rw = ok_fs.opened_for_rewrite.borrow();
        let rewritten = ok_fs.rewritten.borrow();
        assert_eq!(opened_rw.len(), 1);
        assert_eq!(rewritten.as_slice(), opened_rw.as_slice());

        let opened_dirs = ok_fs.opened_dirs_for_delete.borrow();
        let deleted_dirs = ok_fs.deleted_dirs.borrow();
        assert_eq!(opened_dirs.len(), 3);
        assert_eq!(deleted_dirs.len(), 3);
        for pair in deleted_dirs.iter() {
            assert!(
                opened_dirs.contains(pair),
                "deleted dir handle {:?} did not match its pinned open handle",
                pair
            );
        }
        // Deepest child folder (`custom/sub`) is deleted before its parent (`custom`).
        let sub_pos = deleted_dirs
            .iter()
            .position(|(_, p)| p == &root.join("custom/sub"))
            .unwrap();
        let parent_pos = deleted_dirs
            .iter()
            .position(|(_, p)| p == &root.join("custom"))
            .unwrap();
        assert!(sub_pos < parent_pos);
        assert!(!root.join("custom").exists());
        assert!(root.join("keep-dir").is_dir());
        assert_eq!(fs::read(root.join("keep-dir/user.txt")).unwrap(), b"mine");
    }

    #[test]
    fn external_library_reload_preserves_pending_and_legacy_app_records_without_io_under_lock() {
        let profile = Fixture::profile();
        let offline_root = profile.join("offline-ext");
        let (key, name) = RECORDS[0];
        let legacy_record = json!({
            "exe": offline_root.join("game.exe"),
            "proxy": "dxgi.dll",
            "release": "old"
        });
        fs::write(
            profile.join("apps.json"),
            json!({
                "env": {},
                "apps": [{
                    "name": "Offline Game",
                    "uuid": "offline-uuid",
                    (key): &legacy_record
                }]
            })
            .to_string(),
        )
        .unwrap();

        let f = Fixture::load(profile);
        let h = &f.host;
        assert!(has_pending(&h.app_document.read().unwrap()));
        assert_eq!(
            h.app_document.read().unwrap()["apps"][0][key],
            legacy_record
        );

        // Case A: External tool edits `apps.json` keeping the legacy key on the app
        // (and omitting `PENDING`). Reload must NOT let `normalize_library` strip it.
        fs::write(
            &h.apps_path,
            json!({
                "env": {},
                "apps": [
                    { "name": "Offline Game", "uuid": "offline-uuid", (key): &legacy_record },
                    { "name": "Added By External Tool" }
                ]
            })
            .to_string(),
        )
        .unwrap();
        h.reload_apps();
        {
            let doc = h.app_document.read().unwrap();
            assert_eq!(doc["apps"][0][key], legacy_record);
            assert!(has_pending(&doc));
        }
        let disk_after_a: Value = serde_json::from_slice(&fs::read(&h.apps_path).unwrap()).unwrap();
        assert_eq!(disk_after_a["apps"][0][key], legacy_record);
        assert!(has_pending(&disk_after_a));

        // Case B: External tool rewrites `apps.json` dropping the offline app AND
        // omitting `PENDING`. Reload must carry forward the unresolved pending record.
        fs::write(
            &h.apps_path,
            json!({
                "env": {},
                "apps": [{ "name": "Only Remaining App", "uuid": "keep-uuid" }]
            })
            .to_string(),
        )
        .unwrap();
        h.reload_apps();
        {
            let doc = h.app_document.read().unwrap();
            assert_eq!(doc[PENDING], json!([{ (key): &legacy_record }]));
        }
        let disk_after_b: Value = serde_json::from_slice(&fs::read(&h.apps_path).unwrap()).unwrap();
        assert_eq!(disk_after_b[PENDING], json!([{ (key): &legacy_record }]));

        // Case C (M2): Missing game folder returns; `reload_apps()` preserves pending
        // records purely in memory and performs ZERO game-folder cleanup I/O under
        // `Host::apps.write()`. Actual cleanup runs off-lock in `retry_legacy_cleanup()`.
        fs::create_dir_all(&offline_root).unwrap();
        fs::write(offline_root.join("dxgi.dll"), b"old").unwrap();
        fs::write(
            offline_root.join(name),
            json!({
                "by": "Rubylight",
                "proxy": "dxgi.dll",
                "files": { "dxgi.dll": placed() }
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            &h.apps_path,
            json!({
                "env": {},
                "apps": [{ "name": "Only Remaining App Updated", "uuid": "keep-uuid" }]
            })
            .to_string(),
        )
        .unwrap();
        h.reload_apps();
        // Still untouched immediately after `reload_apps()`: no cleanup I/O under lock!
        assert!(offline_root.join("dxgi.dll").is_file());
        assert!(offline_root.join(name).is_file());
        assert!(has_pending(&h.app_document.read().unwrap()));
        // Off-lock retry cleans and drains it.
        assert_eq!(h.retry_legacy_cleanup(), RetryOutcome::Drained);
        assert!(!offline_root.join("dxgi.dll").exists());
        assert!(!offline_root.join(name).exists());
        assert!(!has_pending(&h.app_document.read().unwrap()));
    }

    struct TrackedAppsHandleLog {
        next_id: u64,
        opens: Vec<(u64, PathBuf)>,
        creates: Vec<(u64, PathBuf)>,
        reads: Vec<u64>,
        rewrites: Vec<(u64, usize)>,
        aborted_deletes: Vec<(u64, PathBuf)>,
        fail_first_rewrite: bool,
        replace_after_abort: Option<Vec<u8>>,
    }

    impl TrackedAppsHandleLog {
        fn new() -> std::sync::Arc<std::sync::Mutex<Self>> {
            std::sync::Arc::new(std::sync::Mutex::new(Self {
                next_id: 1,
                opens: Vec::new(),
                creates: Vec::new(),
                reads: Vec::new(),
                rewrites: Vec::new(),
                aborted_deletes: Vec::new(),
                fail_first_rewrite: false,
                replace_after_abort: None,
            }))
        }
    }

    struct TrackedExclusiveAppsHandle {
        id: u64,
        path: PathBuf,
        file: File,
        log: std::sync::Arc<std::sync::Mutex<TrackedAppsHandleLog>>,
    }

    impl TrackedExclusiveAppsHandle {
        fn open(
            path: &Path,
            log: std::sync::Arc<std::sync::Mutex<TrackedAppsHandleLog>>,
        ) -> io::Result<Self> {
            let file = fs::OpenOptions::new().read(true).write(true).open(path)?;
            let mut guard = log.lock().unwrap();
            let id = guard.next_id;
            guard.next_id += 1;
            guard.opens.push((id, path.to_path_buf()));
            drop(guard);
            Ok(Self {
                id,
                path: path.to_path_buf(),
                file,
                log,
            })
        }

        fn create_new(
            path: &Path,
            log: std::sync::Arc<std::sync::Mutex<TrackedAppsHandleLog>>,
        ) -> io::Result<Self> {
            let file = files::create_new_exclusive(path)?;
            let mut guard = log.lock().unwrap();
            let id = guard.next_id;
            guard.next_id += 1;
            guard.creates.push((id, path.to_path_buf()));
            drop(guard);
            Ok(Self {
                id,
                path: path.to_path_buf(),
                file,
                log,
            })
        }
    }

    impl ExclusiveAppsHandle for TrackedExclusiveAppsHandle {
        fn read_to_end(&mut self) -> io::Result<Vec<u8>> {
            self.log.lock().unwrap().reads.push(self.id);
            let mut bytes = Vec::new();
            self.file.read_to_end(&mut bytes)?;
            Ok(bytes)
        }

        fn rewrite_and_sync(&mut self, bytes: &[u8]) -> io::Result<()> {
            let mut log = self.log.lock().unwrap();
            log.rewrites.push((self.id, bytes.len()));
            if log.fail_first_rewrite {
                log.fail_first_rewrite = false;
                return Err(io::Error::other("simulated exclusive rewrite failure"));
            }
            drop(log);
            self.file.seek(SeekFrom::Start(0))?;
            self.file.write_all(bytes)?;
            self.file.set_len(bytes.len() as u64)?;
            self.file.sync_all()?;
            Ok(())
        }

        fn current_stamp(&self, path: &Path) -> Option<(std::time::SystemTime, u64)> {
            let meta = fs::metadata(path).ok()?;
            Some((meta.modified().ok()?, meta.len()))
        }

        fn delete_on_abort(self: Box<Self>) -> Result<()> {
            let Self {
                id,
                path,
                file,
                log,
            } = *self;
            let replace_after_abort = {
                let mut guard = log.lock().unwrap();
                guard.aborted_deletes.push((id, path.clone()));
                guard.replace_after_abort.take()
            };
            let result = files::delete_open_all(vec![(path.clone(), file)])
                .map_err(|(_, error)| error.into());
            if let Some(replacement_bytes) = replace_after_abort {
                fs::write(&path, replacement_bytes)?;
            }
            result
        }
    }

    #[test]
    fn background_retry_never_overwrites_external_edits_or_corrupt_apps_json() {
        let profile = Fixture::profile();
        let game_root = profile.join("h3-game");
        let (key, name) = RECORDS[0];
        let legacy_record = json!({
            "exe": game_root.join("game.exe"),
            "proxy": "dxgi.dll",
            "release": "old"
        });
        fs::write(
            profile.join("apps.json"),
            json!({
                "env": {},
                "apps": [{
                    "name": "Initial Game",
                    "uuid": "init-uuid",
                    (key): &legacy_record
                }]
            })
            .to_string(),
        )
        .unwrap();
        let f = Fixture::load(profile);
        let h = &f.host;
        assert!(has_pending(&h.app_document.read().unwrap()));

        // Bring the game folder online so cleanup could resolve it.
        fs::create_dir_all(&game_root).unwrap();
        fs::write(game_root.join("dxgi.dll"), b"old").unwrap();
        fs::write(
            game_root.join(name),
            json!({
                "by": "Rubylight",
                "proxy": "dxgi.dll",
                "files": { "dxgi.dll": placed() }
            })
            .to_string(),
        )
        .unwrap();

        // 1. Invalid JSON on disk (even after `reload_apps()` negative-caches its stamp):
        //    `retry_legacy_cleanup` MUST abort without overwriting the user's file.
        let broken = b"{ broken user edit";
        fs::write(&h.apps_path, broken).unwrap();
        h.reload_apps();
        assert_eq!(h.retry_legacy_cleanup(), RetryOutcome::StillPending);
        assert_eq!(fs::read(&h.apps_path).unwrap(), broken);
        assert!(game_root.join("dxgi.dll").is_file());

        // Restore valid JSON on disk.
        let valid_v1 = json!({
            "env": {},
            "apps": [{
                "name": "Initial Game",
                "uuid": "init-uuid",
                (key): &legacy_record
            }]
        });
        let valid_v1_bytes = serde_json::to_vec_pretty(&valid_v1).unwrap();
        fs::write(&h.apps_path, &valid_v1_bytes).unwrap();
        h.reload_apps();

        // 1b. Invalid JSON read directly from the single exclusive open handle
        //     aborts without writing anything to the handle or disk.
        let mid_pass_broken = b"{ edited mid-pass";
        let log_corrupt = TrackedAppsHandleLog::new();
        let outcome = h.retry_legacy_cleanup_with(
            |pending| {
                fs::write(&h.apps_path, mid_pass_broken).unwrap();
                pending.to_vec()
            },
            |path| TrackedExclusiveAppsHandle::open(path, log_corrupt.clone()),
        );
        assert_eq!(outcome, RetryOutcome::StillPending);
        assert_eq!(fs::read(&h.apps_path).unwrap(), mid_pass_broken);
        {
            let log = log_corrupt.lock().unwrap();
            assert_eq!(log.opens.len(), 1);
            assert_eq!(log.reads, vec![1]);
            assert!(log.rewrites.is_empty());
        }

        // Restore valid JSON again.
        fs::write(&h.apps_path, &valid_v1_bytes).unwrap();
        h.reload_apps();
        let on_disk_before_sharing = fs::read(&h.apps_path).unwrap();

        // 2. Exclusive open failure (sharing violation / external editor holding
        //    `apps.json` open) aborts cleanly without touching disk.
        let outcome = h.retry_legacy_cleanup_with(
            |pending| pending.to_vec(),
            |_| -> io::Result<TrackedExclusiveAppsHandle> {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "simulated sharing violation",
                ))
            },
        );
        assert_eq!(outcome, RetryOutcome::StillPending);
        assert_eq!(fs::read(&h.apps_path).unwrap(), on_disk_before_sharing);

        // 2b. Missing `apps.json` (`NotFound`) on exclusive open MUST NOT blindly
        //     recreate or overwrite `apps.json`.
        let outcome = h.retry_legacy_cleanup_with(
            |pending| {
                fs::remove_file(&h.apps_path).unwrap();
                pending.to_vec()
            },
            |path| TrackedExclusiveAppsHandle::open(path, TrackedAppsHandleLog::new()),
        );
        assert_eq!(outcome, RetryOutcome::StillPending);
        assert!(!h.apps_path.exists());

        // Restore valid JSON on disk.
        fs::write(&h.apps_path, &valid_v1_bytes).unwrap();
        h.reload_apps();
        let on_disk_before_fail = fs::read(&h.apps_path).unwrap();

        // 2c. Write failure on the exclusive handle rolls back to original bytes
        //     through that SAME handle and keeps `apps.json` intact.
        let log_fail = TrackedAppsHandleLog::new();
        log_fail.lock().unwrap().fail_first_rewrite = true;
        let outcome = h.retry_legacy_cleanup_with(
            |pending| pending.to_vec(),
            |path| TrackedExclusiveAppsHandle::open(path, log_fail.clone()),
        );
        assert_eq!(outcome, RetryOutcome::StillPending);
        assert_eq!(fs::read(&h.apps_path).unwrap(), on_disk_before_fail);
        {
            let log = log_fail.lock().unwrap();
            assert_eq!(log.opens.len(), 1);
            assert_eq!(log.reads, vec![1]);
            assert_eq!(log.rewrites.len(), 2, "failed write + same-handle rollback");
            assert_eq!(log.rewrites[0].0, 1);
            assert_eq!(log.rewrites[1], (1, on_disk_before_fail.len()));
        }

        // 3. External edit landing during the unlocked cleanup pass is read,
        //    validated, merged, and rewritten through ONE SINGLE open handle
        //    (no `write_json`/temp-file unconditional replace), preserving the
        //    externally added app while clearing resolved records.
        let external_during_attempt = json!({
            "env": {},
            "apps": [
                { "name": "Initial Game", "uuid": "init-uuid", (key): &legacy_record },
                { "name": "Added During Cleanup", "uuid": "ext-uuid" }
            ]
        });
        let log_ok = TrackedAppsHandleLog::new();
        let outcome = h.retry_legacy_cleanup_with(
            |pending| {
                fs::write(
                    &h.apps_path,
                    serde_json::to_vec_pretty(&external_during_attempt).unwrap(),
                )
                .unwrap();
                attempt_entries(pending)
            },
            |path| TrackedExclusiveAppsHandle::open(path, log_ok.clone()),
        );
        assert_eq!(outcome, RetryOutcome::Drained);
        assert!(!game_root.join("dxgi.dll").exists());
        {
            let log = log_ok.lock().unwrap();
            assert_eq!(log.opens, vec![(1, h.apps_path.clone())]);
            assert_eq!(log.reads, vec![1]);
            assert_eq!(log.rewrites.len(), 1);
            assert_eq!(log.rewrites[0].0, 1);
        }
        // No leftover `.cleanup-*.bak` or `.tmp` files remain beside `apps.json`.
        let leftover: Vec<_> = fs::read_dir(&h.directory)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".cleanup-") || name.ends_with(".tmp"))
            .collect();
        assert!(leftover.is_empty(), "unexpected leftovers: {leftover:?}");
        let saved: Value = serde_json::from_slice(&fs::read(&h.apps_path).unwrap()).unwrap();
        assert!(!has_pending(&saved));
        let names: Vec<&str> = saved["apps"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|a| a["name"].as_str())
            .collect();
        assert_eq!(names, vec!["Initial Game", "Added During Cleanup"]);
    }

    #[test]
    fn new_pending_entries_arriving_during_final_attempt_get_fresh_budget_without_infinite_loop() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        };

        let profile = Fixture::profile();
        fs::write(
            profile.join("apps.json"),
            json!({ "env": {}, "apps": [{ "name": "Desktop", "uuid": "desk" }] }).to_string(),
        )
        .unwrap();
        let f = Fixture::load(profile);
        let h = &f.host;
        h.set_legacy_cleanup_retry_policy(Duration::from_millis(10), 2);
        assert!(!h.legacy_cleanup_retry_running());

        let (key, name) = RECORDS[0];
        let offline_a = h.directory.join("m3-offline-a");
        let entry_a = json!({
            "exe": offline_a.join("game-a.exe"),
            "proxy": "dxgi.dll",
            "release": "old"
        });
        let online_b = h.directory.join("m3-online-b");
        let entry_b = json!({
            "exe": online_b.join("game-b.exe"),
            "proxy": "dxgi.dll",
            "release": "old"
        });

        // Part 1: Unchanged failing entry A (plus an unrelated app edit introducing
        // no new pending entries) stops cleanly after its bounded 2-attempt budget.
        let part1_attempts = Arc::new(AtomicUsize::new(0));
        {
            let attempts = part1_attempts.clone();
            let host = Arc::clone(h);
            let entry_a_clone = entry_a.clone();
            h.set_legacy_cleanup_after_attempt_hook(Some(Arc::new(move |attempt| {
                attempts.fetch_add(1, Ordering::SeqCst);
                if attempt == 1 {
                    fs::write(
                        &host.apps_path,
                        json!({
                            "env": {},
                            "apps": [
                                { "name": "Offline A", "uuid": "a-uuid", (key): &entry_a_clone },
                                { "name": "Unrelated App", "uuid": "u-uuid" }
                            ]
                        })
                        .to_string(),
                    )
                    .unwrap();
                    host.reload_apps();
                }
            })));
        }
        fs::write(
            &h.apps_path,
            json!({
                "env": {},
                "apps": [{ "name": "Offline A", "uuid": "a-uuid", (key): &entry_a }]
            })
            .to_string(),
        )
        .unwrap();
        h.reload_apps();
        assert!(h.legacy_cleanup_retry_running());
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while h.legacy_cleanup_retry_running() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!h.legacy_cleanup_retry_running());
        assert_eq!(
            part1_attempts.load(Ordering::SeqCst),
            2,
            "unchanged failing entries must exhaust budget once without infinite respawn"
        );

        // Part 2: Entry B arrives via external reload DURING the final attempt (attempt 2)
        // of budget 1 while the worker is still running on offline entry A.
        // Entry B MUST be attempted and drained in a fresh budget, and then the
        // worker MUST stop cleanly once the new budget exhausts on unchanged entry A.
        fs::create_dir_all(&online_b).unwrap();
        fs::write(online_b.join("dxgi.dll"), b"old").unwrap();
        fs::write(
            online_b.join(name),
            json!({ "by": "Rubylight", "proxy": "dxgi.dll", "files": { "dxgi.dll": placed() } })
                .to_string(),
        )
        .unwrap();

        let part2_attempts = Arc::new(AtomicUsize::new(0));
        let injected_while_running = Arc::new(AtomicBool::new(false));
        {
            let attempts = part2_attempts.clone();
            let injected = injected_while_running.clone();
            let host = Arc::clone(h);
            let entry_a_clone = entry_a.clone();
            let entry_b_clone = entry_b.clone();
            h.set_legacy_cleanup_after_attempt_hook(Some(Arc::new(move |attempt| {
                attempts.fetch_add(1, Ordering::SeqCst);
                if attempt == 2 {
                    // Simulate entry B arriving via external reload during the final attempt.
                    assert!(host.legacy_cleanup_retry_running());
                    fs::write(
                        &host.apps_path,
                        json!({
                            "env": {},
                            "apps": [
                                { "name": "Offline A", "uuid": "a-uuid", (key): &entry_a_clone },
                                { "name": "Online B", "uuid": "b-uuid", (key): &entry_b_clone }
                            ]
                        })
                        .to_string(),
                    )
                    .unwrap();
                    host.reload_apps();
                    assert!(!host.ensure_legacy_cleanup_retry());
                    injected.store(true, Ordering::SeqCst);
                }
            })));
        }
        assert!(h.ensure_legacy_cleanup_retry());
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while h.legacy_cleanup_retry_running() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        h.set_legacy_cleanup_after_attempt_hook(None);

        assert!(!h.legacy_cleanup_retry_running());
        assert!(injected_while_running.load(Ordering::SeqCst));
        assert!(
            !online_b.join("dxgi.dll").exists() && !online_b.join(name).exists(),
            "entry B arriving during final attempt must be cleaned in a fresh retry budget"
        );
        assert_eq!(
            part2_attempts.load(Ordering::SeqCst),
            4,
            "expected exactly 2 attempts for budget 1 + 2 attempts for fresh budget 2"
        );
        let doc = h.app_document.read().unwrap().clone();
        assert_eq!(doc["apps"][0][key], entry_a);
        assert!(doc["apps"][1].get(key).is_none());
        assert_eq!(doc[PENDING], json!([{ (key): &entry_a }]));
        let on_disk: Value = serde_json::from_slice(&fs::read(&h.apps_path).unwrap()).unwrap();
        assert_eq!(on_disk["apps"][0][key], entry_a);
        assert!(on_disk["apps"][1].get(key).is_none());
        assert_eq!(on_disk[PENDING], json!([{ (key): &entry_a }]));
    }

    #[test]
    fn external_reload_schedules_background_retry_after_empty_startup_and_after_drain() {
        let profile = Fixture::profile();
        fs::write(
            profile.join("apps.json"),
            json!({ "env": {}, "apps": [{ "name": "Desktop", "uuid": "desk" }] }).to_string(),
        )
        .unwrap();
        let f = Fixture::load(profile);
        let h = &f.host;
        h.set_legacy_cleanup_retry_policy(Duration::from_millis(15), 4_000);
        // Empty startup with no legacy records starts no worker.
        assert!(!has_pending(&h.app_document.read().unwrap()));
        assert!(!h.legacy_cleanup_retry_running());

        // Pass 1: External reload introduces a newly pending record after empty startup.
        let first_root = h.directory.join("m3-first");
        let (key, name) = RECORDS[0];
        fs::write(
            &h.apps_path,
            json!({
                "env": {},
                "apps": [{
                    "name": "First Imported",
                    "uuid": "first-uuid",
                    (key): {
                        "exe": first_root.join("game.exe"),
                        "proxy": "dxgi.dll",
                        "release": "old"
                    }
                }]
            })
            .to_string(),
        )
        .unwrap();
        h.reload_apps();
        assert!(has_pending(&h.app_document.read().unwrap()));
        assert!(h.legacy_cleanup_retry_running());
        // Idempotent while already running.
        assert!(!h.ensure_legacy_cleanup_retry());

        // Bring first folder online; worker scheduled by `reload_apps` drains it and exits.
        fs::create_dir_all(&first_root).unwrap();
        fs::write(first_root.join("dxgi.dll"), b"old").unwrap();
        fs::write(
            first_root.join(name),
            json!({ "by": "Rubylight", "proxy": "dxgi.dll", "files": { "dxgi.dll": placed() } })
                .to_string(),
        )
        .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while (has_pending(&h.app_document.read().unwrap()) || h.legacy_cleanup_retry_running())
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(!first_root.join("dxgi.dll").exists());
        assert!(!has_pending(&h.app_document.read().unwrap()));
        assert!(!h.legacy_cleanup_retry_running());

        // Pass 2: After the earlier worker drained and exited, another external reload
        // introducing a new unresolved record schedules a fresh retry worker.
        let second_root = h.directory.join("m3-second");
        fs::write(
            &h.apps_path,
            json!({
                "env": {},
                "apps": [{
                    "name": "Second Imported",
                    "uuid": "second-uuid",
                    (key): {
                        "exe": second_root.join("game.exe"),
                        "proxy": "dxgi.dll",
                        "release": "old"
                    }
                }]
            })
            .to_string(),
        )
        .unwrap();
        h.reload_apps();
        assert!(has_pending(&h.app_document.read().unwrap()));
        assert!(h.legacy_cleanup_retry_running());

        fs::create_dir_all(&second_root).unwrap();
        fs::write(second_root.join("dxgi.dll"), b"old").unwrap();
        fs::write(
            second_root.join(name),
            json!({ "by": "Rubylight", "proxy": "dxgi.dll", "files": { "dxgi.dll": placed() } })
                .to_string(),
        )
        .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while (has_pending(&h.app_document.read().unwrap()) || h.legacy_cleanup_retry_running())
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(!second_root.join("dxgi.dll").exists());
        assert!(!has_pending(&h.app_document.read().unwrap()));
        assert!(!h.legacy_cleanup_retry_running());
    }

    #[test]
    fn background_retry_drains_when_missing_folder_appears_and_respects_bounds() {
        use std::sync::{Arc, atomic::Ordering};

        let profile = Fixture::profile();
        let app_offline = profile.join("retry-app");
        let neural_offline = profile.join("retry-dropped");
        let (key, name) = RECORDS[0];
        fs::write(
            profile.join("apps.json"),
            json!({
                "env": {},
                "apps": [{
                    "name": "Retry Game",
                    "uuid": "retry-uuid",
                    (key): {
                        "exe": app_offline.join("game.exe"),
                        "proxy": "dxgi.dll",
                        "release": "old"
                    }
                }]
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            profile.join(NEURAL_JSON),
            json!({
                "pending_removals": [
                    { "name": "Dropped Retry", "exe": neural_offline.join("dropped.exe") }
                ]
            })
            .to_string(),
        )
        .unwrap();

        let f = Fixture::load(profile);
        let h = &f.host;
        assert!(!h.directory.join(NEURAL_JSON).exists());
        assert!(has_pending(&h.app_document.read().unwrap()));

        // Bounded attempt cap exits cleanly while preserving unresolved entries.
        crate::state::Host::run_legacy_cleanup_retry_blocking(
            Arc::downgrade(h),
            Duration::from_millis(5),
            2,
        );
        assert!(has_pending(&h.app_document.read().unwrap()));

        // Start a fast-interval background retry worker, then bring both folders online.
        let weak = Arc::downgrade(h);
        let worker = std::thread::spawn(move || {
            crate::state::Host::run_legacy_cleanup_retry_blocking(
                weak,
                Duration::from_millis(15),
                200,
            );
        });
        std::thread::sleep(Duration::from_millis(35));
        assert!(has_pending(&h.app_document.read().unwrap()));

        // Stage both folders with their files and manifests before moving them into place so
        // the 15 ms background retry worker never observes a half-populated directory without
        // its Rubylight manifest.
        let app_stage = app_offline.with_file_name("app_offline.stage");
        fs::create_dir_all(&app_stage).unwrap();
        fs::write(app_stage.join("dxgi.dll"), b"old").unwrap();
        fs::write(
            app_stage.join(name),
            json!({ "by": "Rubylight", "proxy": "dxgi.dll", "files": { "dxgi.dll": placed() } })
                .to_string(),
        )
        .unwrap();
        fs::rename(&app_stage, &app_offline).unwrap();

        let neural_stage = neural_offline.with_file_name("neural_offline.stage");
        fs::create_dir_all(&neural_stage).unwrap();
        fs::write(neural_stage.join("winmm.dll"), b"old").unwrap();
        fs::write(
            neural_stage.join(RECORDS[1].1),
            json!({ "by": "Rubylight", "proxy": "winmm.dll", "files": { "winmm.dll": placed() } })
                .to_string(),
        )
        .unwrap();
        fs::rename(&neural_stage, &neural_offline).unwrap();

        worker.join().unwrap();
        assert!(!app_offline.join("dxgi.dll").exists());
        assert!(!app_offline.join(name).exists());
        assert!(!neural_offline.join("winmm.dll").exists());
        assert!(!neural_offline.join(RECORDS[1].1).exists());
        assert!(!has_pending(&h.app_document.read().unwrap()));
        let on_disk: Value = serde_json::from_slice(&fs::read(&h.apps_path).unwrap()).unwrap();
        assert!(!has_pending(&on_disk));
        assert!(on_disk["apps"][0].get(key).is_none());

        // Host shutdown (`stop = true`) terminates a pending retry promptly.
        h.app_document.write().unwrap()[PENDING] =
            json!([{ (IMPORTED_PENDING): { "exe": h.directory.join("never/game.exe") } }]);
        h.stop.store(true, Ordering::Release);
        crate::state::Host::run_legacy_cleanup_retry_blocking(
            Arc::downgrade(h),
            Duration::from_secs(60),
            100,
        );
    }
}
