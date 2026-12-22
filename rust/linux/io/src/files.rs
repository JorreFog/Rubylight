//! Mounted volumes, for the console's file picker, and deleting a set of files all or none.
use std::{
    fs::File,
    io::{Error, ErrorKind, Result as IoResult},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

struct Mount {
    point: PathBuf,
    kind: String,
}
fn mounts() -> Vec<Mount> {
    fn unescape(text: &str) -> String {
        text.replace("\\040", " ")
            .replace("\\011", "\t")
            .replace("\\012", "\n")
            .replace("\\134", "\\")
    }
    std::fs::read_to_string("/proc/self/mounts")
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(' ');
            let _device = fields.next()?;
            Some(Mount {
                point: unescape(fields.next()?).into(),
                kind: fields.next()?.to_owned(),
            })
        })
        .collect()
}

/// Where the file picker starts: the root, the home folder and mounted drives.
pub fn drives() -> Vec<String> {
    let mut found = vec!["/".to_owned()];
    found.extend(std::env::var("HOME").ok());
    found.extend(
        mounts()
            .into_iter()
            .filter(|m| {
                ["/mnt", "/media", "/run/media"]
                    .iter()
                    .any(|base| m.point.starts_with(base))
            })
            .filter_map(|m| m.point.into_os_string().into_string().ok()),
    );
    let mut seen = std::collections::BTreeSet::new();
    found.retain(|path| seen.insert(path.clone()));
    found
}

/// Whether `path` is on a local file system, so that a file missing there is really missing.
pub fn local_volume(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let network = |kind: &str| {
        matches!(
            kind,
            "nfs" | "nfs4" | "cifs" | "smb3" | "smbfs" | "9p" | "autofs" | "afs" | "ceph" | "davfs"
        ) || kind.starts_with("fuse.")
    };
    mounts()
        .into_iter()
        .filter(|m| path.starts_with(&m.point))
        .max_by_key(|m| m.point.as_os_str().len())
        .is_some_and(|m| !network(&m.kind))
}

/// Whether two open files are the same file.
pub fn same_open_file(a: &File, b: &File) -> IoResult<bool> {
    let (a, b) = (a.metadata()?, b.metadata()?);
    Ok((a.dev(), a.ino()) == (b.dev(), b.ino()))
}

fn refused(what: &str) -> Error {
    Error::new(ErrorKind::InvalidInput, format!("refused {what}"))
}
fn plain(file: File) -> IoResult<File> {
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(refused("link, folder or special file"))
    }
}
/// Opens a plain file for reading, never following a link.
pub fn open_for_verified_delete(path: &Path) -> IoResult<File> {
    plain(
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?,
    )
}
/// Opens a plain file for reading and rewriting in place, never following a link.
pub fn open_for_verified_rewrite(path: &Path) -> IoResult<File> {
    plain(
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?,
    )
}
/// Creates a new file at `path`; fails when anything is there already.
pub fn create_new_exclusive(path: &Path) -> IoResult<File> {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)
}
pub fn rewrite_open_file(file: &mut File, bytes: &[u8]) -> IoResult<()> {
    use std::io::{Seek, SeekFrom, Write};
    file.seek(SeekFrom::Start(0))?;
    file.write_all(bytes)?;
    file.set_len(bytes.len() as u64)?;
    file.sync_all()
}
/// Opens a folder for deletion, never following a link.
pub fn open_dir_for_pinned_delete(path: &Path) -> IoResult<File> {
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(path)
}

/// Deletes every file, or none of them. Linux deletes by name, so each is first moved to a
/// private name in its own folder, checked to be the opened file, and moved back when a later
/// one fails.
pub fn delete_open_all(files: Vec<(PathBuf, File)>) -> Result<(), (PathBuf, Error)> {
    let mut moved: Vec<(PathBuf, PathBuf, bool)> = Vec::with_capacity(files.len());
    let mut failed = None;
    for (index, (path, file)) in files.iter().enumerate() {
        let step = || -> IoResult<(PathBuf, bool)> {
            let opened = file.metadata()?;
            let folder = path.parent().ok_or_else(|| refused("the root folder"))?;
            if opened.is_dir() && std::fs::read_dir(path)?.next().is_some() {
                return Err(Error::from_raw_os_error(libc::ENOTEMPTY));
            }
            let aside = folder.join(format!(
                ".rubylight-delete-{}-{}-{index}",
                std::process::id(),
                file.as_raw_fd()
            ));
            std::fs::rename(path, &aside)?;
            let now = std::fs::symlink_metadata(&aside)?;
            if (now.dev(), now.ino()) != (opened.dev(), opened.ino()) {
                std::fs::rename(&aside, path)?;
                return Err(refused("a file replaced since it was opened"));
            }
            Ok((aside, opened.is_dir()))
        };
        match step() {
            Ok((aside, dir)) => moved.push((path.clone(), aside, dir)),
            Err(error) => {
                failed = Some((path.clone(), error));
                break;
            }
        }
    }
    if let Some((path, error)) = failed {
        for (original, aside, _) in moved.into_iter().rev() {
            if let Err(rollback) = std::fs::rename(&aside, &original) {
                tracing::error!(path = %original.display(), error = %rollback, "could not put back a file whose deletion was undone");
            }
        }
        return Err((path, error));
    }
    for (original, aside, dir) in moved {
        let removed = if dir {
            std::fs::remove_dir(&aside)
        } else {
            std::fs::remove_file(&aside)
        };
        removed.map_err(|error| (original, error))?;
    }
    Ok(())
}

/// Deletes every file in `paths`, or none of them.
pub fn delete_all(paths: &[PathBuf]) -> Result<(), (PathBuf, Error)> {
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        let file = open_for_verified_delete(path).map_err(|error| (path.clone(), error))?;
        files.push((path.clone(), file));
    }
    delete_open_all(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_deleted_all_or_none() {
        let folder = tempfile::tempdir().unwrap();
        let (a, b) = (folder.path().join("a"), folder.path().join("b"));
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        let open = vec![
            (a.clone(), open_for_verified_delete(&a).unwrap()),
            (b.clone(), open_for_verified_delete(&b).unwrap()),
        ];
        std::fs::remove_file(&b).unwrap();
        std::fs::write(&b, "replaced").unwrap();
        let (path, _) = delete_open_all(open).unwrap_err();
        assert_eq!(path, b);
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "a");
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "replaced");
        delete_all(&[a.clone(), b.clone()]).unwrap();
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
    }

    #[test]
    fn links_are_refused() {
        let folder = tempfile::tempdir().unwrap();
        let (a, link) = (folder.path().join("a"), folder.path().join("l"));
        std::fs::write(&a, "a").unwrap();
        std::os::unix::fs::symlink(&a, &link).unwrap();
        assert!(open_for_verified_delete(&link).is_err());
        assert!(open_for_verified_rewrite(&link).is_err());
        assert!(delete_all(std::slice::from_ref(&link)).is_err());
        assert!(a.exists());
        assert!(local_volume(&a));
        assert!(!local_volume(Path::new("relative")));
    }
}
