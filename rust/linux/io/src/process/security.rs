//! Owners and access of files and folders, in the terms the host checks them.
use super::session::{own_sid, sid_of, uid_of};
use anyhow::{Context, Result};
use std::{
    ffi::CStr,
    fs::{File, OpenOptions, Permissions},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    sync::Arc,
};

/// Everyone, as Windows names it: who a world-writable file can be written by.
const EVERYONE: &str = "S-1-1-0";

/// Whether an object owned by `owner` is one this process can trust: root's or its own user's.
pub fn trusted_owner(owner: &str) -> Result<bool> {
    Ok(owner == "S-1-5-18" || owner == own_sid()?)
}
pub fn open_file_owner(file: &File) -> Result<String> {
    Ok(sid_of(file.metadata()?.uid()))
}
/// `path` opened to check and read through one descriptor: a link is refused, never followed.
pub fn open_unfollowed(path: &Path, folder: bool) -> std::io::Result<File> {
    let mut flags = libc::O_NOFOLLOW | libc::O_CLOEXEC;
    if folder {
        flags |= libc::O_DIRECTORY;
    } else {
        // A FIFO in the file's place must not block the open.
        flags |= libc::O_NONBLOCK;
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(path)?;
    let kind = file.metadata()?;
    if kind.is_dir() != folder || (!folder && !kind.is_file()) {
        return Err(std::io::Error::other(if folder {
            "not a folder"
        } else {
            "not a plain file"
        }));
    }
    Ok(file)
}

/// Folders held open. Linux lets their owner rename them anyway; the descriptors keep naming the
/// folders that were checked, and [`open_unfollowed`] refuses a link put in their place.
#[derive(Clone, Debug, Default)]
pub struct Hold {
    _folders: Arc<Vec<File>>,
}
impl Hold {
    pub fn new<'a>(folders: impl IntoIterator<Item = &'a Path>) -> std::io::Result<Self> {
        Ok(Self {
            _folders: Arc::new(
                folders
                    .into_iter()
                    .map(|folder| open_unfollowed(folder, true))
                    .collect::<std::io::Result<_>>()?,
            ),
        })
    }
}

/// The people with an account on this PC, as domain (none here) and user name, for leaving their
/// names out of a report.
pub fn profile_accounts() -> Vec<(String, String)> {
    let mut people: Vec<_> = std::fs::read_to_string("/etc/passwd")
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(':');
            let name = fields.next()?;
            // Below are the system's own, and at the top `nobody`.
            let person = (1000..60_000).contains(&fields.nth(1)?.parse::<u32>().ok()?);
            person.then(|| (String::new(), name.to_owned()))
        })
        .collect();
    // An account of a directory service or of systemd-homed is not in that file.
    // SAFETY: the call has no conditions.
    let own = uid_name(unsafe { libc::getuid() });
    let home = std::env::home_dir();
    let home = home.as_ref().and_then(|home| home.file_name());
    for name in own
        .into_iter()
        .chain(home.map(|name| name.to_string_lossy().into_owned()))
    {
        if name != "root" && !people.iter().any(|(_, known)| *known == name) {
            people.push((String::new(), name));
        }
    }
    people
}
/// The user name `sid` names.
pub fn account_name(sid: &str) -> Option<String> {
    if sid == EVERYONE {
        return Some("everyone".into());
    }
    if let Some(group) = sid.strip_prefix("S-1-22-2-") {
        return Some(format!("group {group}"));
    }
    uid_name(uid_of(sid)?)
}
fn uid_name(uid: u32) -> Option<String> {
    let mut buffer = vec![0u8; 16 * 1024];
    // SAFETY: the record and buffer are live and sized; the name is read before either goes.
    unsafe {
        let mut record: libc::passwd = std::mem::zeroed();
        let mut found = std::ptr::null_mut();
        let result = libc::getpwuid_r(
            uid,
            &mut record,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut found,
        );
        (result == 0 && !found.is_null()).then(|| {
            CStr::from_ptr(record.pw_name)
                .to_string_lossy()
                .into_owned()
        })
    }
}

/// Give only the host's user access to `folder` and the files in it.
pub fn restrict_to_administrators(folder: &Path) -> Result<()> {
    let checked =
        open_unfollowed(folder, true).with_context(|| format!("opening {}", folder.display()))?;
    checked.set_permissions(Permissions::from_mode(0o700))?;
    for entry in std::fs::read_dir(folder)?.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_file())
            && let Ok(file) = open_unfollowed(&entry.path(), false)
        {
            let mode = file.metadata()?.mode() & 0o700;
            file.set_permissions(Permissions::from_mode(mode))?;
        }
    }
    Ok(())
}
pub fn create_folder_administrators_readable(path: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new().mode(0o755).create(path)
}
pub fn create_folder_administrators_only(path: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new().mode(0o700).create(path)
}
pub fn create_file_administrators_readable(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

/// Who may write the open file or folder, or change its permissions: its owner, root, and the
/// group or everyone where the mode lets them.
pub fn open_file_writers(file: &File) -> Result<Vec<String>> {
    let meta = file.metadata()?;
    let mut writers = vec![sid_of(meta.uid())];
    if meta.uid() != 0 {
        writers.push(sid_of(0));
    }
    // A user's own group (the default on every current distribution) adds nobody.
    if meta.mode() & 0o020 != 0 && !private_group(meta.gid(), meta.uid()) {
        writers.push(format!("S-1-22-2-{}", meta.gid()));
    }
    if meta.mode() & 0o002 != 0 {
        writers.push(EVERYONE.into());
    }
    Ok(writers)
}
/// As [`open_file_writers`]: writing a folder is what lets someone move or delete its files,
/// except in a sticky one, where only their owners may.
pub fn open_file_child_movers(file: &File) -> Result<Vec<String>> {
    let meta = file.metadata()?;
    if meta.is_dir() && meta.mode() & libc::S_ISVTX != 0 {
        return Ok(vec![sid_of(meta.uid()), sid_of(0)]);
    }
    open_file_writers(file)
}
pub fn open_file_movers(file: &File) -> Result<Vec<String>> {
    open_file_child_movers(file)
}

/// Whether `gid` is `uid`'s own group: its primary one, named after the user, without other
/// members. The member list leaves out users whose primary group it is, so a shared `users` can
/// look empty; only the name tells it from a private group. Anything unclear counts as shared.
fn private_group(gid: u32, uid: u32) -> bool {
    let mut buffer = vec![0u8; 64 * 1024];
    // SAFETY: each record and the buffer are live and sized for the calls; names are copied and
    // the member list is read before the buffer is used again.
    unsafe {
        let mut user: libc::passwd = std::mem::zeroed();
        let mut found = std::ptr::null_mut();
        if libc::getpwuid_r(
            uid,
            &mut user,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut found,
        ) != 0
            || found.is_null()
            || user.pw_name.is_null()
        {
            return false;
        }
        let user_name = std::ffi::CStr::from_ptr(user.pw_name).to_owned();
        let primary = user.pw_gid;
        let mut group: libc::group = std::mem::zeroed();
        let mut found = std::ptr::null_mut();
        if libc::getgrgid_r(
            gid,
            &mut group,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut found,
        ) != 0
            || found.is_null()
            || group.gr_name.is_null()
            || group.gr_mem.is_null()
        {
            return false;
        }
        own_group(
            gid,
            primary,
            &user_name,
            std::ffi::CStr::from_ptr(group.gr_name),
            !(*group.gr_mem).is_null(),
        )
    }
}
fn own_group(
    gid: u32,
    primary: u32,
    user: &std::ffi::CStr,
    group: &std::ffi::CStr,
    has_members: bool,
) -> bool {
    gid == primary && user == group && !has_members
}

#[cfg(test)]
mod private_group_tests {
    use super::*;

    #[test]
    fn a_shared_primary_group_is_not_private() {
        assert!(own_group(1000, 1000, c"ana", c"ana", false));
        // `users` as everyone's primary group lists no members.
        assert!(!own_group(100, 100, c"ana", c"users", false));
        assert!(!own_group(1000, 1000, c"ana", c"ana", true));
        assert!(!own_group(1000, 100, c"ana", c"ana", false));
        assert!(!private_group(u32::MAX - 7, u32::MAX - 7));
    }
}
