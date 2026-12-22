//! Opaque per-attachment share selections. Windows holds the directory chain
//! through publication and the source file through all download/resume checks.
pub(super) mod browser;
use super::*;
use anyhow::{Context, bail};
use butterpollo_session::workstation::{
    setup::SharedFolderConfig,
    transfer::{
        DestinationId, FileVersion, Sha256Digest, ShareId, SourceId,
        storage::{PinnedSource, PrivateSlot},
    },
};
use butterpollo_win_io::os::fs::{MetadataExt, OpenOptionsExt};
use butterpollo_win_io::{
    shared_folder::SharedFolder,
    user_folder::{ExpectedUser, PartFile, UserContext, UserFolder},
    workstation::supervisor::share,
};
use rubylight_wire::work_files::Direction;
use std::{
    collections::{HashMap, VecDeque},
    fs::{File, OpenOptions},
    io::{Read, Seek, Write},
    path::PathBuf,
    time::UNIX_EPOCH,
};

const MAX_CURSORS: usize = 64;
const MAX_ENTRIES: usize = 2048;
const RESERVATION_TTL: Duration = Duration::from_secs(60);

struct Cursors<T>(VecDeque<(String, T)>);
impl<T> Default for Cursors<T> {
    fn default() -> Self {
        Self(VecDeque::new())
    }
}
impl<T> Cursors<T> {
    fn insert(&mut self, token: String, value: T) {
        if self.0.len() == MAX_CURSORS {
            self.0.pop_front();
        }
        self.0.push_back((token, value));
    }
    fn remove(&mut self, token: &str) -> Option<T> {
        let index = self.0.iter().position(|(key, _)| key == token)?;
        self.0.remove(index).map(|(_, value)| value)
    }
    fn clear(&mut self) {
        self.0.clear();
    }
}

fn staging(h: &Shared) -> anyhow::Result<File> {
    let _pin = workstation::supervisor::setup::pin_policy(&h.directory, true)?;
    let path = h
        .directory
        .join(format!("work-{}.part", uuid::Uuid::new_v4()));
    Ok(OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(0x04000000)
        .open(path)?)
}
fn id() -> u64 {
    rand::random::<u64>().max(1)
}
fn names(relative: &str) -> Vec<&str> {
    relative.split('/').filter(|s| !s.is_empty()).collect()
}
pub(super) struct Destination {
    name: String,
    folder: UserFolder,
    root: SharedFolder,
    user: UserContext,
    _pins: Vec<File>,
}
impl Destination {
    fn new(
        root: &SharedFolderConfig,
        relative: &str,
        name: &str,
        expected: &ExpectedUser,
    ) -> anyhow::Result<Self> {
        ensure!(root.allows_write());
        butterpollo_session::file_transfer::check_name(name)?;
        let user = UserContext::open(expected)?;
        Self::new_in(root, relative, name, user)
    }
    fn new_in(
        root: &SharedFolderConfig,
        relative: &str,
        name: &str,
        user: UserContext,
    ) -> anyhow::Result<Self> {
        ensure!(root.allows_write());
        butterpollo_session::file_transfer::check_name(name)?;
        user.verify()?;
        let pins = share::directories_in(&root.resolve_relative(relative)?, &user)?;
        let root = SharedFolder::open_in_context(&root.path, &user)?;
        let folder = root.upload_folder(&names(relative))?;
        user.verify()?;
        Ok(Self {
            name: name.into(),
            folder,
            root,
            user,
            _pins: pins,
        })
    }
    fn clipboard(name: &str, expected: &ExpectedUser) -> anyhow::Result<Self> {
        butterpollo_session::file_transfer::check_name(name)?;
        let user = UserContext::open(expected)?;
        let downloads = UserFolder::open_in_context(None, &user)?;
        let path = downloads.path().join("Workstation");
        let _parent = user.run(|| -> anyhow::Result<Vec<File>> {
            let parent = share::pin_directories(downloads.path())?;
            std::fs::create_dir_all(&path)?;
            Ok(parent)
        })??;
        Self::new_in(
            &SharedFolderConfig {
                id: 1,
                name: "Workstation".into(),
                path,
                read_only: false,
            },
            "",
            name,
            user,
        )
    }
    pub(super) fn stage(
        self,
        mut file: File,
        allowed: &dyn Fn() -> bool,
    ) -> anyhow::Result<Staged> {
        ensure!(allowed());
        self.user.verify()?;
        file.rewind()?;
        let mut upload = self.root.create_part(&self.folder, &self.name)?;
        let mut buf = vec![0; 65536];
        loop {
            ensure!(allowed());
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            upload.write_all(&buf[..n])?;
        }
        ensure!(allowed());
        self.user.verify()?;
        Ok(Staged {
            upload,
            destination: self,
        })
    }
}

pub(super) fn source(
    root: &SharedFolderConfig,
    relative: &str,
    entry: u64,
    version: u64,
    expected: &ExpectedUser,
) -> anyhow::Result<PinnedSource> {
    pin(
        open_source(root, relative, expected)?,
        root.share_id()?,
        entry,
        version,
    )
}

fn open_source(
    root: &SharedFolderConfig,
    relative: &str,
    expected: &ExpectedUser,
) -> anyhow::Result<File> {
    let path = root.resolve_relative(relative)?;
    let parent = path.parent().context("missing parent")?;
    let user = UserContext::open(expected)?;
    let _pins = share::directories_in(parent, &user)?;
    let share = SharedFolder::open_in_context(&root.path, &user)?;
    let file = share.open_work_file(&names(relative))?;
    user.verify()?;
    Ok(file)
}

fn pin(file: File, share: ShareId, entry: u64, version: u64) -> anyhow::Result<PinnedSource> {
    PinnedSource::new(
        file,
        share,
        SourceId::new(entry).map_err(|_| anyhow::anyhow!("source"))?,
        FileVersion::new(version).map_err(|_| anyhow::anyhow!("version"))?,
    )
    .map_err(|_| anyhow::anyhow!("source changed"))
}

fn clipboard_path<'a>(
    policy: &'a WorkstationProvisioning,
    path: &std::path::Path,
) -> anyhow::Result<(&'a SharedFolderConfig, String)> {
    let (folder, relative) = policy
        .shared_folders
        .iter()
        .find_map(|f| share::relative_path(path, &f.path).map(|r| (f, r)))
        .context("outside approved folders")?;
    Ok((
        folder,
        relative
            .to_str()
            .context("invalid filename")?
            .replace('\\', "/"),
    ))
}

fn finish_part_with_verify(
    mut upload: PartFile,
    post_verify: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<String> {
    let name = upload.publish_pending()?;
    post_verify()?;
    upload.keep_published();
    Ok(name)
}

pub(super) struct Staged {
    upload: PartFile,
    destination: Destination,
}
impl Staged {
    fn finish(self) -> anyhow::Result<()> {
        let Self {
            upload,
            destination,
        } = self;
        destination.user.verify()?;
        finish_part_with_verify(upload, || {
            destination.user.verify()?;
            Ok(())
        })?;
        Ok(())
    }
}

struct Selection {
    started: Instant,
    owner: Attachment,
    file: service::DirectFile,
    destination: DestinationId,
    target: Selected,
}
enum Selected {
    Download(PinnedSource),
    Upload(Destination),
}
struct Active {
    device: String,
    link: service::Link,
    lifetime: service::FileLifetime,
    download: bool,
    output: Option<Destination>,
    pending: Option<(u32, usize)>,
}
struct PendingFiles {
    revision: u32,
    names: Vec<String>,
    staged: Vec<Option<Staged>>,
}
pub(super) struct Published {
    pub revision: u32,
    pub paths: Vec<PathBuf>,
    staged: Vec<Staged>,
}
impl Published {
    pub fn keep(self) {
        for entry in self.staged {
            entry.upload.keep_published();
        }
    }
}
impl PendingFiles {
    fn publish(self) -> anyhow::Result<Published> {
        let mut staged = self
            .staged
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .context("missing file")?;
        let mut paths = Vec::new();
        for entry in &mut staged {
            entry.destination.user.verify()?;
            let name = entry.upload.publish_pending()?;
            entry.destination.user.verify()?;
            paths.push(entry.destination.folder.path().join(name));
        }
        Ok(Published {
            revision: self.revision,
            paths,
            staged,
        })
    }
}
pub(super) struct Outbound {
    item: clipboard::Item,
    downloads: Vec<Option<PinnedSource>>,
}
struct Entry {
    share: u64,
    relative: String,
    summary: wire::FileEntrySummary,
}

struct DirectoryEntry {
    name: String,
    relative: String,
    is_dir: bool,
    size: u64,
    modified_unix_ms: u64,
}

fn directory_entry(
    folder: &SharedFolderConfig,
    parent: &str,
    item: std::fs::DirEntry,
) -> Option<DirectoryEntry> {
    let name = item.file_name().into_string().ok()?;
    let relative = if parent.is_empty() {
        name.clone()
    } else {
        format!("{parent}/{name}")
    };
    folder.resolve_relative(&relative).ok()?;
    let meta = item.metadata().ok()?;
    if meta.file_attributes() & 0x400 != 0 || !(meta.is_dir() || meta.is_file()) {
        return None;
    }
    Some(DirectoryEntry {
        name,
        relative,
        is_dir: meta.is_dir(),
        size: meta.len(),
        modified_unix_ms: meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_millis() as u64),
    })
}

/// Keep one verified user token and the same directory pins for the entire
/// page. Only the host can read the private grant journal, so check authority
/// between impersonation scopes, never from inside the share reader.
fn directory_page<T>(
    folder: &SharedFolderConfig,
    parent: &str,
    start: usize,
    (max_entries, max_examined): (usize, usize),
    expected_user: &ExpectedUser,
    allowed: &dyn Fn() -> bool,
    mut project: impl FnMut(DirectoryEntry) -> Option<T>,
) -> anyhow::Result<(Vec<T>, Option<usize>)> {
    ensure!(allowed());
    let directory = folder.resolve_relative(parent)?;
    let user = UserContext::open(expected_user)?;
    let (_pins, mut items) = user.run(|| -> anyhow::Result<_> {
        let pins = share::pin_directories(&directory)?;
        let items = std::fs::read_dir(&directory)?.enumerate().skip(start);
        Ok((pins, items))
    })??;
    let mut entries = Vec::new();
    let mut next = None;
    loop {
        ensure!(allowed());
        let done = user.run(|| -> anyhow::Result<bool> {
            let Some((index, item)) = items.next() else {
                return Ok(true);
            };
            if entries.len() >= max_entries || index - start >= max_examined {
                next = Some(index);
                return Ok(true);
            }
            if let Some(entry) = directory_entry(folder, parent, item?).and_then(&mut project) {
                entries.push(entry);
            }
            Ok(false)
        })??;
        if done {
            break;
        }
    }
    ensure!(allowed());
    Ok((entries, next))
}

#[derive(Default)]
pub(super) struct Uploads {
    owner: Option<Attachment>,
    entries: HashMap<u64, Entry>,
    entry_order: VecDeque<u64>,
    cursors: Cursors<(u64, Option<u64>, usize)>,
    pub outbound: Option<(clipboard::Revision, Outbound)>,
    direct: Option<Selection>,
    downloads: Vec<Option<PinnedSource>>,
    pending: Option<PendingFiles>,
    proposed_pending: Option<(u32, usize)>,
    proposed: Option<(bool, Option<Destination>)>,
    active: Option<Active>,
    paused: Vec<Active>,
}
impl Uploads {
    /// Drop unaccepted offers, selections and cursors. The coordinator has
    /// already retired any file job affected by a grant change. A surviving
    /// stream only moves to the paused list when its controller leaves.
    pub fn close_channels(&mut self, effects: Effects) -> Option<u32> {
        let old = std::mem::take(self);
        self.paused = old.paused;
        if effects.retires_controller() {
            self.paused.extend(old.active);
        } else {
            self.active = old.active.filter(|a| a.lifetime.retained());
        }
        self.paused.retain(|a| a.lifetime.retained());
        self.pending = old.pending.filter(|batch| {
            self.paused.iter().chain(&self.active).any(|a| {
                a.pending
                    .is_some_and(|(revision, _)| batch.revision == revision)
            })
        });
        self.pending.as_ref().map(|batch| batch.revision)
    }

    pub fn expire(&mut self, now: Instant) {
        // A live upload can be between core commit and local publication.
        // Only reap paused handles here. Active completion owns its cleanup.
        self.paused.retain(|a| {
            if a.lifetime.retained() {
                return true;
            }
            if let Some((revision, _)) = a.pending {
                self.pending.take_if(|batch| batch.revision == revision);
            }
            false
        });
        if self
            .direct
            .as_ref()
            .is_some_and(|s| now.duration_since(s.started) >= RESERVATION_TTL)
        {
            self.direct = None;
        }
    }
    pub fn stat(
        &self,
        owner: &Attachment,
        share: u64,
        entry: u64,
    ) -> anyhow::Result<Option<(String, u64)>> {
        ensure!(self.owner.as_ref() == Some(owner));
        let e = self.entries.get(&entry).context("unknown entry")?;
        ensure!(e.share == share);
        Ok((!e.summary.is_dir).then(|| (e.relative.clone(), e.summary.version)))
    }
    fn parent(&self, share: u64, parent: Option<u64>) -> anyhow::Result<String> {
        let Some(id) = parent else {
            return Ok(String::new());
        };
        let e = self.entries.get(&id).context("unknown parent")?;
        ensure!(e.share == share && e.summary.is_dir);
        Ok(e.relative.clone())
    }
    #[allow(clippy::too_many_arguments)]
    pub fn browse(
        &mut self,
        owner: &Attachment,
        req: &wire::FilesRequest,
        revision: u64,
        (policy_revision, policy): &(u64, WorkstationProvisioning),
        pin: Option<PinnedSource>,
        expected_user: &ExpectedUser,
        allowed: &dyn Fn() -> bool,
    ) -> anyhow::Result<wire::FilesReply> {
        ensure!(allowed() && req.validate().is_ok());
        if self.owner.as_ref() != Some(owner) {
            self.owner = Some(owner.clone());
            self.entries.clear();
            self.entry_order.clear();
            self.cursors.clear();
            self.direct = None;
        }
        let root = |n| {
            policy
                .shared_folders
                .iter()
                .find(|f| f.id == n)
                .context("unknown share")
        };
        let mut result = wire::FilesReply {
            revision,
            generation: owner.generation,
            request_id: req.request_id,
            policy_revision: *policy_revision,
            shares: vec![],
            entries: vec![],
            next_cursor: None,
            entry: None,
            upload: None,
        };
        use wire::FilesOperation::*;
        match &req.operation {
            ListShares {} => {
                result.shares = policy
                    .shared_folders
                    .iter()
                    .map(|f| wire::ShareSummary {
                        share_id: f.id,
                        name: f.name.clone(),
                        read_only: f.read_only,
                    })
                    .collect();
            }
            ListDirectory {
                share,
                parent_entry,
                cursor,
            } => {
                let folder = root(*share)?;
                let parent = self.parent(*share, *parent_entry)?;
                let start = if let Some(token) = cursor {
                    let (s, p, n) = self.cursors.remove(token).context("unknown cursor")?;
                    ensure!((s, p) == (*share, *parent_entry));
                    n
                } else {
                    0
                };
                let (entries, next) = directory_page(
                    folder,
                    &parent,
                    start,
                    (32, 256),
                    expected_user,
                    allowed,
                    |item| {
                        let summary = wire::FileEntrySummary {
                            entry_id: id(),
                            name: item.name,
                            is_dir: item.is_dir,
                            size: if item.is_dir { 0 } else { item.size },
                            version: id(),
                            modified_unix_ms: item.modified_unix_ms,
                            sha256: None,
                        };
                        summary.validate().ok()?;
                        Some(Entry {
                            share: *share,
                            relative: item.relative,
                            summary,
                        })
                    },
                )?;
                for entry in entries {
                    let entry_id = entry.summary.entry_id;
                    ensure!(!self.entries.contains_key(&entry_id));
                    if self.entries.len() >= MAX_ENTRIES
                        && let Some(old) = self.entry_order.pop_front()
                    {
                        self.entries.remove(&old);
                    }
                    self.entry_order.push_back(entry_id);
                    result.entries.push(entry.summary.clone());
                    self.entries.insert(entry_id, entry);
                }
                if let Some(index) = next {
                    let token = uuid::Uuid::new_v4().simple().to_string();
                    self.cursors
                        .insert(token.clone(), (*share, *parent_entry, index));
                    result.next_cursor = Some(token);
                }
            }
            Stat { share, entry } => {
                let e = self.entries.get(entry).context("unknown entry")?;
                ensure!(e.share == *share);
                let mut summary = e.summary.clone();
                let folder = root(*share)?;
                if summary.is_dir {
                    let user = UserContext::open(expected_user)?;
                    let _pins =
                        share::directories_in(&folder.resolve_relative(&e.relative)?, &user)?;
                } else {
                    let pin = pin.context("missing pinned file")?;
                    ensure!(
                        pin.size() == summary.size
                            && pin.source().get() == *entry
                            && pin.version().get() == summary.version
                            && pin.share().get() == *share
                    );
                    summary.sha256 = Some(hex::encode(pin.digest().as_bytes()));
                    self.direct = Some(Selection {
                        started: Instant::now(),
                        owner: owner.clone(),
                        file: service::DirectFile::from_pinned(&pin),
                        destination: DestinationId::new(*entry)
                            .map_err(|_| anyhow::anyhow!("invalid destination"))?,
                        target: Selected::Download(pin),
                    });
                }
                result.entry = Some(summary);
            }
            PrepareUpload {
                share,
                parent_entry,
                name,
                size,
                sha256,
            } => {
                let folder = root(*share)?;
                let share_id = folder.share_id()?;
                ensure!(policy.can_write_share(share_id));
                let output = Destination::new(
                    folder,
                    &self.parent(*share, *parent_entry)?,
                    name,
                    expected_user,
                )?;
                let prepared = wire::PreparedUpload {
                    share_id: *share,
                    source_id: id(),
                    destination_id: id(),
                    version: id(),
                    policy_revision: *policy_revision,
                };
                let digest: [u8; 32] = hex::decode(sha256)?
                    .try_into()
                    .map_err(|_| anyhow::anyhow!("bad hash"))?;
                let file = service::DirectFile {
                    share: share_id,
                    source: SourceId::new(prepared.source_id).unwrap(),
                    version: FileVersion::new(prepared.version).unwrap(),
                    size: *size,
                    sha256: Sha256Digest::new(digest),
                };
                self.direct = Some(Selection {
                    started: Instant::now(),
                    owner: owner.clone(),
                    file,
                    destination: DestinationId::new(prepared.destination_id).unwrap(),
                    target: Selected::Upload(output),
                });
                result.upload = Some(prepared);
            }
        }
        ensure!(allowed() && result.validate().is_ok());
        Ok(result)
    }
    pub fn outbound(
        paths: Vec<PathBuf>,
        policy: &WorkstationProvisioning,
        expected_user: &ExpectedUser,
        allowed: &dyn Fn() -> bool,
    ) -> anyhow::Result<Outbound> {
        let mut entries = Vec::new();
        let mut downloads = Vec::new();
        for path in paths {
            ensure!(allowed());
            let (folder, relative) = clipboard_path(policy, &path)?;
            let pin = source(folder, &relative, id(), id(), expected_user)?;
            entries.push(clipboard::FileEntry {
                share: folder.id,
                source: pin.source().get(),
                version: pin.version().get(),
                size: pin.size(),
                sha256: *pin.digest().as_bytes(),
                name: path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .context("invalid name")?
                    .into(),
            });
            downloads.push(Some(pin));
        }
        let item = clipboard::Item::Files(entries);
        ensure!(item.validate().is_ok() && allowed());
        Ok(Outbound { item, downloads })
    }
    pub fn take_outbound(&mut self, revision: clipboard::Revision) -> Option<clipboard::Item> {
        let (_, offer) = self.outbound.take_if(|(at, _)| *at == revision)?;
        self.downloads = offer.downloads;
        Some(offer.item)
    }
    pub fn remember(&mut self, revision: u32, item: &clipboard::Item) {
        self.downloads.clear();
        self.outbound = None;
        self.pending = match item {
            clipboard::Item::Files(entries) => Some(PendingFiles {
                revision,
                names: entries.iter().map(|e| e.name.clone()).collect(),
                staged: (0..entries.len()).map(|_| None).collect(),
            }),
            _ => None,
        };
    }
    pub fn prepare(
        &mut self,
        h: &Shared,
        m: &Attachment,
        offer: Option<service::Offer>,
        kind: u8,
        download: bool,
        expected_user: &ExpectedUser,
    ) -> Option<FileRequest> {
        let staging = |share, destination, version| {
            let file = staging(h).ok()?;
            Some(service::Target::Upload {
                staging: PrivateSlot::new(file, share, destination, version).ok()?,
                share,
                destination,
                version,
            })
        };
        self.proposed = None;
        self.proposed_pending = None;
        self.expire(Instant::now());
        if self.active.is_some() {
            return None;
        }
        match kind {
            8 => {
                let retained: Vec<_> = self
                    .paused
                    .iter()
                    .filter(|a| a.device == m.device && a.download == download)
                    .map(|a| a.link)
                    .collect();
                (!retained.is_empty()).then_some(FileRequest::Resume(retained))
            }
            7 => {
                let offer = offer?;
                let target = if download {
                    let source = self.downloads.get_mut(offer.index)?.take()?;
                    let destination = DestinationId::new(source.source().get()).ok()?;
                    self.proposed = Some((true, None));
                    service::Target::Download {
                        source,
                        destination,
                    }
                } else {
                    let pending = self.pending.as_ref()?;
                    if pending.staged.get(offer.index)?.is_some() {
                        return None;
                    }
                    self.proposed_pending = Some((pending.revision, offer.index));
                    let name = pending.names.get(offer.index)?;
                    self.proposed = Some((
                        false,
                        Some(Destination::clipboard(name, expected_user).ok()?),
                    ));
                    staging(
                        ShareId::new(1).ok()?,
                        DestinationId::new(1).ok()?,
                        FileVersion::new(1).ok()?,
                    )?
                };
                Some(FileRequest::Begin(Box::new((offer, target))))
            }
            11 => {
                let selected = self.direct.take()?;
                if selected.owner != *m {
                    return None;
                }
                let Selection {
                    file,
                    destination,
                    target,
                    ..
                } = selected;
                let (direction, target) = match target {
                    Selected::Download(source) if download => {
                        self.proposed = Some((true, None));
                        (
                            Direction::Download,
                            service::Target::Download {
                                source,
                                destination,
                            },
                        )
                    }
                    Selected::Upload(output) if !download => {
                        self.proposed = Some((false, Some(output)));
                        (
                            Direction::Upload,
                            staging(file.share, destination, file.version)?,
                        )
                    }
                    _ => return None,
                };
                Some(FileRequest::Direct(Box::new((
                    file,
                    destination,
                    direction,
                    target,
                ))))
            }
            _ => None,
        }
    }
    pub fn bound(
        &mut self,
        m: &Attachment,
        prior: Option<service::Link>,
        link: service::Link,
        lifetime: service::FileLifetime,
    ) -> bool {
        if self.active.is_some() {
            return false;
        }
        if let Some(prior) = prior {
            let Some(index) = self
                .paused
                .iter()
                .position(|a| a.device == m.device && a.link == prior)
            else {
                return false;
            };
            let mut active = self.paused.swap_remove(index);
            active.link = link;
            active.lifetime = lifetime;
            self.active = Some(active);
        } else if let Some((download, output)) = self.proposed.take() {
            self.active = Some(Active {
                device: m.device.clone(),
                link,
                lifetime,
                download,
                output,
                pending: self.proposed_pending.take(),
            });
        } else {
            return false;
        }
        true
    }
    pub fn take_destination(
        &mut self,
        m: &Attachment,
        link: service::Link,
    ) -> anyhow::Result<Destination> {
        let active = self.active.as_mut().context("missing transfer")?;
        ensure!(active.device == m.device && active.link == link && !active.download);
        active.output.take().context("no approved destination")
    }
    pub fn downloaded(&mut self, m: &Attachment, link: service::Link) -> bool {
        self.active
            .take_if(|a| a.download && a.device == m.device && a.link == link)
            .is_some()
    }
    /// Discard this exact open destination, including any unpublished
    /// members of its clipboard batch. A stale cancellation cannot release
    /// the destination pinned by a replacement stream.
    pub fn cancel(&mut self, m: &Attachment, link: service::Link) {
        let matches = |a: &Active| a.device == m.device && a.link == link;
        if let Some(active) = self.active.take_if(|a| matches(a)).or_else(|| {
            self.paused
                .iter()
                .position(matches)
                .map(|i| self.paused.swap_remove(i))
        }) && let Some((revision, _)) = active.pending
        {
            self.pending.take_if(|batch| batch.revision == revision);
        }
    }
    pub fn commit(
        &mut self,
        m: &Attachment,
        link: service::Link,
        staged: Staged,
    ) -> anyhow::Result<Option<Published>> {
        let active = self
            .active
            .take_if(|a| !a.download && a.device == m.device && a.link == link)
            .context("no approved transfer")?;
        let Some((revision, index)) = active.pending else {
            staged.finish()?;
            return Ok(None);
        };
        let pending = self.pending.as_mut().context("offer withdrawn")?;
        ensure!(pending.revision == revision);
        let entry = pending
            .staged
            .get_mut(index)
            .context("invalid file index")?;
        ensure!(entry.is_none());
        *entry = Some(staged);
        if pending.staged.iter().all(Option::is_some) {
            return self
                .pending
                .take()
                .context("offer withdrawn")?
                .publish()
                .map(Some);
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn upload_rejects_201_utf16_units_before_opening_a_directory() {
        let folder = SharedFolderConfig {
            id: 1,
            name: "test".into(),
            path: PathBuf::new(),
            read_only: false,
        };
        for name in ["x".repeat(201), format!("{}x", "🌠".repeat(100))] {
            let error = Destination::new(&folder, "", &name, &ExpectedUser::default())
                .err()
                .unwrap();
            assert!(error.is::<butterpollo_session::file_transfer::NameError>());
        }
    }
    #[test]
    fn cursors_are_single_use_and_evict_oldest() {
        let mut cursors = Cursors::default();
        for n in 0..=MAX_CURSORS {
            cursors.insert(n.to_string(), n);
        }
        assert_eq!(cursors.remove("0"), None);
        assert_eq!(cursors.remove("1"), Some(1));
        assert_eq!(cursors.remove("1"), None);
    }

    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn test_share() -> anyhow::Result<(TempDir, SharedFolderConfig)> {
        let temp = TempDir(std::env::temp_dir().join(format!("rl-files-{}", uuid::Uuid::new_v4())));
        std::fs::create_dir_all(&temp.0)?;
        let canonical = temp.0.canonicalize()?;
        let raw = canonical.to_str().context("non-utf8 temp dir")?;
        let root = PathBuf::from(raw.strip_prefix(r"\\?\").unwrap_or(raw));
        let share_dir = root.join("w20-share1");
        std::fs::create_dir_all(share_dir.join("sub"))?;
        std::fs::write(share_dir.join("hello.txt"), b"abc")?;
        Ok((
            temp,
            SharedFolderConfig {
                id: 7,
                name: "Share1".into(),
                path: share_dir,
                read_only: false,
            },
        ))
    }

    /// Nothing lends a thread another user's rights on Linux.
    #[cfg(target_os = "linux")]
    fn host_authority() -> bool {
        true
    }

    #[cfg(windows)]
    fn host_authority() -> bool {
        use windows::Win32::{
            Foundation::{CloseHandle, ERROR_NO_TOKEN, HANDLE},
            Security::TOKEN_QUERY,
            System::Threading::{GetCurrentThread, OpenThreadToken},
        };
        let mut token = HANDLE::default();
        // SAFETY: token is a writable slot and closed on success.
        unsafe {
            match OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut token) {
                Ok(()) => {
                    let _ = CloseHandle(token);
                    false
                }
                Err(error) => error.code() == windows::core::HRESULT::from_win32(ERROR_NO_TOKEN.0),
            }
        }
    }

    #[test]
    fn directory_pages_recheck_host_grants_and_stop_on_revocation() -> anyhow::Result<()> {
        let (_temp, folder) = test_share()?;
        let user = ExpectedUser::default();
        let first = directory_page(&folder, "", 0, (1, 8), &user, &host_authority, Some)?;
        assert_eq!(first.0.len(), 1);
        assert_eq!(first.1, Some(1));
        let second = directory_page(&folder, "", 1, (1, 8), &user, &host_authority, Some)?;
        assert_eq!(second.0.len(), 1);
        assert_eq!(second.1, None);
        assert_ne!(first.0[0].name, second.0[0].name);

        let examined = std::cell::Cell::new(0);
        let revoked = directory_page(
            &folder,
            "",
            0,
            (32, 256),
            &user,
            &|| host_authority() && examined.get() == 0,
            |entry| {
                examined.set(examined.get() + 1);
                Some(entry)
            },
        );
        assert!(revoked.is_err());
        assert_eq!(examined.get(), 1);
        Ok(())
    }

    #[test]
    fn list_directory_stat_and_prepare_upload_succeed_on_real_share_directory() -> anyhow::Result<()>
    {
        use butterpollo_session::workstation::{
            AccessPath, ClipboardBoundary, DeviceBoundary, InputBoundary, IsolationEvidence,
            LockPolicy, MediaBoundary, Permissions, PresentationId, Role, SessionEvidence,
            SessionIdentity, Workstation,
        };
        let (_temp, folder) = test_share()?;
        let policy = (
            3u64,
            WorkstationProvisioning {
                enabled: true,
                shared_folders: vec![folder],
                ..Default::default()
            },
        );
        let pres = PresentationId::new();
        let mut ws = Workstation::start(
            IsolationEvidence {
                sample: 1,
                session: SessionEvidence {
                    target: SessionIdentity {
                        provider: "test".into(),
                        session_id: 2,
                        account: "test".into(),
                        logon_id: 3,
                        desktop: "default".into(),
                        worker_pid: 4,
                        worker_created: 5,
                    },
                    console_session_id: 1,
                    console_account: "test".into(),
                    target_active: true,
                    console_active: true,
                },
                media: MediaBoundary {
                    display_lease: 1,
                    audio_lease: 2,
                    display_bound: true,
                    audio_bound: true,
                },
                input: InputBoundary {
                    desktop_lease: 3,
                    targets_worker: true,
                    console_isolated: true,
                    supported: true,
                },
                clipboard: ClipboardBoundary {
                    clipboard_lease: 4,
                    isolated: true,
                },
                device: DeviceBoundary {
                    device_lease: 5,
                    isolated: true,
                },
            }
            .verify()
            .unwrap(),
            LockPolicy::DisconnectOnLock,
        );
        ws.grant(
            "dev-files",
            Permissions {
                viewer: Some(pres),
                control: true,
                ..Default::default()
            },
        );
        let owner = ws
            .admit("dev-files", Role::Control, AccessPath::Lan, pres)
            .unwrap();
        let mut uploads = Uploads::default();
        let req = |request_id, operation| wire::FilesRequest {
            request_id,
            attachment: "tok".into(),
            generation: owner.generation,
            operation,
        };
        let shares = uploads.browse(
            &owner,
            &req(1, wire::FilesOperation::ListShares {}),
            1,
            &policy,
            None,
            &ExpectedUser::default(),
            &|| true,
        )?;
        assert_eq!(shares.shares.len(), 1);
        assert_eq!(shares.shares[0].share_id, 7);

        let listed = uploads.browse(
            &owner,
            &req(
                2,
                wire::FilesOperation::ListDirectory {
                    share: 7,
                    parent_entry: None,
                    cursor: None,
                },
            ),
            1,
            &policy,
            None,
            &ExpectedUser::default(),
            &host_authority,
        )?;
        let file_entry = listed
            .entries
            .iter()
            .find(|e| e.name == "hello.txt")
            .expect("hello.txt listed");
        assert!(!file_entry.is_dir);
        assert_eq!(file_entry.size, 3);
        let dir_entry = listed
            .entries
            .iter()
            .find(|e| e.name == "sub")
            .expect("sub dir listed");
        assert!(dir_entry.is_dir);

        let (relative, version) = uploads
            .stat(&owner, 7, file_entry.entry_id)?
            .expect("file stat selection");
        assert_eq!(relative, "hello.txt");
        assert_eq!(version, file_entry.version);
        let pinned = source(
            &policy.1.shared_folders[0],
            &relative,
            file_entry.entry_id,
            version,
            &ExpectedUser::default(),
        )?;
        let stat_reply = uploads.browse(
            &owner,
            &req(
                3,
                wire::FilesOperation::Stat {
                    share: 7,
                    entry: file_entry.entry_id,
                },
            ),
            1,
            &policy,
            Some(pinned),
            &ExpectedUser::default(),
            &|| true,
        )?;
        let stat_entry = stat_reply.entry.expect("stat entry");
        assert_eq!(
            stat_entry.sha256.as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );

        let prepared = uploads.browse(
            &owner,
            &req(
                4,
                wire::FilesOperation::PrepareUpload {
                    share: 7,
                    parent_entry: Some(dir_entry.entry_id),
                    name: "uploaded.txt".into(),
                    size: 3,
                    sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
                        .into(),
                },
            ),
            1,
            &policy,
            None,
            &ExpectedUser::default(),
            &|| true,
        )?;
        assert_eq!(prepared.upload.expect("prepared upload").share_id, 7);

        // Identity mismatch (wrong user SID or session) must fail closed on ListDirectory,
        // Stat (dir), source open, and PrepareUpload.
        let wrong_user = ExpectedUser {
            session_id: None,
            account_sid: Some("S-1-5-21-0-0-0-9999".into()),
        };
        assert!(
            uploads
                .browse(
                    &owner,
                    &req(
                        5,
                        wire::FilesOperation::ListDirectory {
                            share: 7,
                            parent_entry: None,
                            cursor: None,
                        },
                    ),
                    1,
                    &policy,
                    None,
                    &wrong_user,
                    &|| true,
                )
                .is_err()
        );
        assert!(
            uploads
                .browse(
                    &owner,
                    &req(
                        6,
                        wire::FilesOperation::Stat {
                            share: 7,
                            entry: dir_entry.entry_id,
                        },
                    ),
                    1,
                    &policy,
                    None,
                    &wrong_user,
                    &|| true,
                )
                .is_err()
        );
        assert!(
            source(
                &policy.1.shared_folders[0],
                &relative,
                file_entry.entry_id,
                version,
                &wrong_user,
            )
            .is_err()
        );
        assert!(
            uploads
                .browse(
                    &owner,
                    &req(
                        7,
                        wire::FilesOperation::PrepareUpload {
                            share: 7,
                            parent_entry: Some(dir_entry.entry_id),
                            name: "blocked.txt".into(),
                            size: 3,
                            sha256:
                                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
                                    .into(),
                        },
                    ),
                    1,
                    &policy,
                    None,
                    &wrong_user,
                    &|| true,
                )
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn finish_part_with_verify_rolls_back_published_file_when_post_verify_fails()
    -> anyhow::Result<()> {
        let temp = TempDir(
            std::env::temp_dir().join(format!("rl-files-rollback-{}", uuid::Uuid::new_v4())),
        );
        std::fs::create_dir_all(&temp.0)?;
        let canonical = temp.0.canonicalize()?;
        let raw = canonical.to_str().context("non-utf8 temp dir")?;
        let dir = PathBuf::from(raw.strip_prefix(r"\\?\").unwrap_or(raw));
        let user = UserContext::open(&ExpectedUser::default())?;
        let folder = UserFolder::open_in_context(Some(&dir), &user)?;

        // 1. Failing post-publication identity continuity rolls back the renamed file.
        let mut rollback_part = folder.create_part("rollback.txt")?;
        std::io::Write::write_all(&mut rollback_part, b"secret-upload")?;
        let err = finish_part_with_verify(rollback_part, || {
            anyhow::bail!("session identity changed mid-publication")
        })
        .unwrap_err();
        assert!(err.to_string().contains("identity changed"));
        assert!(
            !dir.join("rollback.txt").exists(),
            "failed post-publish verify must roll back published file via open DELETE handle"
        );
        assert_eq!(
            std::fs::read_dir(&dir)?.count(),
            0,
            "neither published target nor .part file may remain after rollback"
        );

        // 2. Passing post-publication continuity disarms rollback and keeps the file.
        let mut keep_part = folder.create_part("kept.txt")?;
        std::io::Write::write_all(&mut keep_part, b"good-upload")?;
        let name = finish_part_with_verify(keep_part, || Ok(()))?;
        assert_eq!(name, "kept.txt");
        assert_eq!(std::fs::read(dir.join("kept.txt"))?, b"good-upload");
        Ok(())
    }
}
