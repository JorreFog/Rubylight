//! The desktop's clipboard, through the data control protocols that clipboard managers use:
//! `ext-data-control` (KDE, and wlroots since 0.19) and `wlr-data-control` before it. GNOME
//! offers neither to a background program.
//!
//! One thread keeps the connection. It counts every new selection and serves what the host put
//! on the clipboard until another program replaces it.
use anyhow::{Context, Result, bail, ensure};
use butterpollo_session::clipboard_image::{self, ImageError};
use rubylight_linux_desktop::{self as desktop, wayland_client as client};
use std::{
    io::{PipeReader, Read, Write},
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::ffi::{OsStrExt, OsStringExt},
    },
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

mod control;
use control::Control;

/// What the host puts on the clipboard: each type's bytes.
type Contents = Vec<(&'static str, Vec<u8>)>;

const MAX_BYTES: usize = 1024 * 1024;
/// How long the program that owns the clipboard may take to hand it over.
const PATIENCE: Duration = Duration::from_secs(2);
const TEXT: [&str; 5] = [
    "text/plain;charset=utf-8",
    "UTF8_STRING",
    "text/plain",
    "TEXT",
    "STRING",
];
const PNG: &str = "image/png";
const FILES: &str = "text/uri-list";
/// KDE's mark, which password managers of other desktops set too, for what no history may keep.
const SECRET: &str = "x-kde-passwordManagerHint";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
/// The connection, made again once the compositor went away.
fn control() -> Result<Arc<Control>> {
    static CONTROL: Mutex<Option<Arc<Control>>> = Mutex::new(None);
    /// When the desktop refused last, so that each poll does not connect again.
    static REFUSED: Mutex<Option<Instant>> = Mutex::new(None);
    const AGAIN: Duration = Duration::from_secs(5);
    const UNAVAILABLE: &str = "this desktop gives background programs no access to the clipboard";
    let mut slot = lock(&CONTROL);
    if let Some(control) = slot.as_ref().filter(|control| control.alive()) {
        return Ok(control.clone());
    }
    let mut refused = lock(&REFUSED);
    ensure!(refused.is_none_or(|at| at.elapsed() >= AGAIN), UNAVAILABLE);
    match Control::open() {
        Ok(control) => Ok(slot.insert(Arc::new(control)).clone()),
        Err(error) => {
            *slot = None;
            *refused = Some(Instant::now());
            Err(error.context(UNAVAILABLE))
        }
    }
}
/// Raised by every new content.
pub fn sequence() -> u32 {
    control().map_or(0, |control| control.sequence())
}
/// The first of `types` the clipboard has, at most `limit` bytes of it.
fn take(types: &[&str], limit: usize) -> Result<Option<Vec<u8>>> {
    let control = control()?;
    let Some(pipe) = control.receive(|offered| {
        if offered.iter().any(|kind| kind == SECRET) {
            return None;
        }
        types
            .iter()
            .find(|wanted| offered.iter().any(|kind| kind == *wanted))
            .map(|kind| (*kind).to_owned())
    })?
    else {
        return Ok(None);
    };
    drain(pipe, limit).map(Some)
}
/// Reads to the end. Another program writes, so neither its pace nor its size is trusted.
fn drain(mut pipe: PipeReader, limit: usize) -> Result<Vec<u8>> {
    let end = Instant::now() + PATIENCE;
    let mut bytes = vec![];
    let mut room = [0; 65536];
    loop {
        let left = end.saturating_duration_since(Instant::now());
        ensure!(!left.is_zero(), "the clipboard's owner does not answer");
        let mut poll = libc::pollfd {
            fd: pipe.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one live entry.
        if unsafe { libc::poll(&mut poll, 1, left.as_millis().max(1) as i32) } <= 0 {
            continue;
        }
        match pipe.read(&mut room)? {
            0 => return Ok(bytes),
            count => bytes.extend_from_slice(&room[..count]),
        }
        if bytes.len() > limit {
            return Err(ImageError::TooManyBytes {
                bytes: bytes.len(),
                max: limit,
            }
            .into());
        }
    }
}
pub fn read() -> Result<String> {
    let bytes = take(&TEXT, MAX_BYTES).context("reading the clipboard's text")?;
    let text = String::from_utf8_lossy(&bytes.unwrap_or_default()).into_owned();
    Ok(text.split('\0').next().unwrap_or_default().to_owned())
}
fn text_contents(text: &str) -> Result<Contents> {
    ensure!(
        !text.contains('\0') && text.len() <= MAX_BYTES,
        "invalid clipboard text size or NUL character"
    );
    Ok(TEXT
        .iter()
        .map(|kind| (*kind, text.as_bytes().to_vec()))
        .collect())
}
pub fn write(text: &str) -> Result<()> {
    control()?.offer(text_contents(text)?)
}
/// The image as PNG of at most `max_bytes`, or `None` while the clipboard holds none.
pub fn read_png(max_bytes: usize) -> Result<Option<Vec<u8>>> {
    let Some(mut png) = take(&[PNG], max_bytes)? else {
        return Ok(None);
    };
    match clipboard_image::png_extent(&png) {
        Some(end) => png.truncate(end),
        None => bail!(ImageError::NotPng),
    }
    Ok(Some(png))
}
/// Encodes the image again from its pixels, so that nothing but them reaches other programs.
fn clean(png: &[u8]) -> Result<Vec<u8>> {
    /// An image takes hundreds of MiB at the limits; they take turns.
    static CONVERT: Mutex<()> = Mutex::new(());
    let _turn = lock(&CONVERT);
    Ok(clipboard_image::encode_png(&clipboard_image::decode_png(
        png,
    )?)?)
}
pub fn write_png(png: &[u8]) -> Result<()> {
    control()?.offer(vec![(PNG, clean(png)?)])
}
pub fn write_text_and_png(text: &str, png: &[u8]) -> Result<()> {
    let mut contents = text_contents(text)?;
    contents.push((PNG, clean(png)?));
    control()?.offer(contents)
}
pub fn has_files() -> bool {
    control().is_ok_and(|control| {
        control.offers(|kinds| {
            kinds.iter().any(|kind| kind == FILES) && !kinds.iter().any(|kind| kind == SECRET)
        })
    })
}
pub fn read_files() -> Result<Vec<PathBuf>> {
    let list = take(&[FILES], MAX_BYTES)?.unwrap_or_default();
    Ok(paths(&list))
}
pub fn write_files(paths: &[PathBuf]) -> Result<()> {
    ensure!(
        !paths.is_empty() && paths.iter().all(|path| path.is_absolute()),
        "clipboard files need absolute paths"
    );
    let list = uris(paths);
    let mut gnome = b"copy\n".to_vec();
    gnome.extend_from_slice(list.trim_ascii_end());
    control()?.offer(vec![
        (FILES, list),
        // Nautilus and its kin paste files only from this.
        ("x-special/gnome-copied-files", gnome),
    ])
}
fn uris(paths: &[PathBuf]) -> Vec<u8> {
    let mut list = vec![];
    for path in paths {
        list.extend_from_slice(b"file://");
        for byte in path.as_os_str().as_bytes() {
            match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                    list.push(*byte);
                }
                _ => list.extend_from_slice(format!("%{byte:02X}").as_bytes()),
            }
        }
        list.extend_from_slice(b"\r\n");
    }
    list
}
/// The local files of a `text/uri-list`.
fn paths(list: &[u8]) -> Vec<PathBuf> {
    list.split(|byte| *byte == b'\n')
        .filter_map(|line| {
            let rest = line.trim_ascii().strip_prefix(b"file://")?;
            // The host's name may stand before the path.
            let path = &rest[rest.iter().position(|byte| *byte == b'/')?..];
            let mut bytes = vec![];
            let mut at = 0;
            while at < path.len() {
                let coded = (path[at] == b'%')
                    .then(|| path.get(at + 1..at + 3))
                    .flatten()
                    .and_then(|digits| std::str::from_utf8(digits).ok())
                    .and_then(|digits| u8::from_str_radix(digits, 16).ok());
                bytes.push(coded.unwrap_or(path[at]));
                at += if coded.is_some() { 3 } else { 1 };
            }
            (!bytes.contains(&0)).then(|| std::ffi::OsString::from_vec(bytes).into())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_travel_as_uris() {
        let files = [
            PathBuf::from("/home/a b/ü%.txt"),
            PathBuf::from("/tmp/plain-1_2.zip"),
        ];
        let list = uris(&files);
        assert!(list.starts_with(b"file:///home/a%20b/%C3%BC%25.txt\r\n"));
        assert_eq!(paths(&list), files);
        assert_eq!(
            paths(b"# comment\r\nhttps://example.com/x\r\nfile://pc/a%zz\n"),
            [PathBuf::from("/a%zz")]
        );
    }
    #[test]
    fn a_slow_or_endless_owner_is_given_up() {
        let (reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all(&[7; 100]).unwrap();
        assert!(drain(reader, 99).is_err());
        let (reader, writer) = std::io::pipe().unwrap();
        let started = Instant::now();
        assert!(drain(reader, 10).is_err());
        assert!(started.elapsed() >= PATIENCE && started.elapsed() < PATIENCE * 3);
        drop(writer);
    }
    #[test]
    fn what_is_written_is_read_back_from_the_desktop() {
        if control().is_err() {
            eprintln!("not run: no desktop with a data control protocol");
            return;
        }
        let settled = |before: u32| {
            let end = Instant::now() + PATIENCE;
            while sequence() == before && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_ne!(sequence(), before);
        };
        let before = sequence();
        write("Grüße ✓").unwrap();
        settled(before);
        assert_eq!(read().unwrap(), "Grüße ✓");
        assert!(read_png(1000).unwrap().is_none() && !has_files());
        let before = sequence();
        write_files(&[PathBuf::from("/tmp/a b")]).unwrap();
        settled(before);
        assert!(has_files());
        assert_eq!(read_files().unwrap(), [PathBuf::from("/tmp/a b")]);
    }
}
