//! The Windows clipboard: text (`CF_UNICODETEXT`) and images, which travel
//! as PNG and are kept here as `CF_DIBV5` and the registered `PNG` format
//! (`butterpollo_session::clipboard_image`).
use anyhow::{Result, bail};
use butterpollo_session::clipboard_image::{self, ImageError};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};
use windows::{
    Win32::{
        Foundation::*,
        System::{DataExchange::*, Memory::*},
        UI::WindowsAndMessaging::*,
    },
    core::w,
};
const MAX_BYTES: usize = 1024 * 1024;
const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;
const CF_DIB: u32 = 8;
const CF_DIBV5: u32 = 17;
static LOCK: Mutex<()> = Mutex::new(());
/// Held while an image is decoded or encoded: each can take hundreds of MiB
/// at the limits (`clipboard_image::MAX_PIXELS`), so requests take turns
/// rather than adding up. Never held with the clipboard open. The host also
/// lets one image request in at a time, so their copies and bodies don't add
/// up either.
static CONVERT: Mutex<()> = Mutex::new(());
/// The lock guards no data, so one a panic poisoned still serializes.
fn lock(mutex: &Mutex<()>) -> MutexGuard<'_, ()> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
/// Runs `work`, an image conversion, after any other has finished.
fn converting<T>(work: impl FnOnce() -> T) -> T {
    let _turn = lock(&CONVERT);
    work()
}
struct Open(HWND);
impl Open {
    fn new() -> Result<Self> {
        // SAFETY: the window class and title are static literals, and the clipboard is opened only
        // for the message window created here, which is destroyed if that fails.
        unsafe {
            let owner = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("Rubylight clipboard"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )?;
            for _ in 0..10 {
                if OpenClipboard(Some(owner)).is_ok() {
                    return Ok(Self(owner));
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let _ = DestroyWindow(owner);
            bail!("clipboard is busy")
        }
    }
}
impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: this value exists only while the clipboard is open for `self.0`, which it owns.
        unsafe {
            let _ = CloseClipboard();
            let _ = DestroyWindow(self.0);
        }
    }
}
/// The clipboard's change count, which every new content raises
/// (`GetClipboardSequenceNumber`), read without opening it.
pub fn sequence() -> u32 {
    // SAFETY: takes no arguments and only reads the window station's counter.
    unsafe { GetClipboardSequenceNumber() }
}
pub fn read() -> Result<String> {
    let _lock = lock(&LOCK);
    let _open = Open::new()?;
    // SAFETY: the clipboard stays open for `_open`, so the handle stays valid, and the locked
    // memory is read only within its GlobalSize bytes before it is unlocked.
    unsafe {
        let excluded = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        if excluded != 0 && IsClipboardFormatAvailable(excluded).is_ok() {
            return Ok(String::new());
        }
        if IsClipboardFormatAvailable(CF_UNICODETEXT).is_err() {
            return Ok(String::new());
        }
        let handle = GetClipboardData(CF_UNICODETEXT)?;
        let global = HGLOBAL(handle.0);
        let size = GlobalSize(global);
        if size > MAX_BYTES {
            bail!("clipboard text exceeds the limit");
        }
        if !size.is_multiple_of(2) {
            bail!("clipboard text has an odd byte length");
        }
        let pointer = GlobalLock(global).cast::<u16>();
        if pointer.is_null() {
            bail!("cannot lock clipboard text");
        }
        let text = std::slice::from_raw_parts(pointer, size / 2);
        let end = text.iter().position(|c| *c == 0).unwrap_or(text.len());
        let result = String::from_utf16_lossy(&text[..end]);
        let _ = GlobalUnlock(global);
        Ok(result)
    }
}
/// Encodes UTF-8 `text` as NUL-terminated UTF-16LE bytes within [`MAX_BYTES`], matching
/// [`read`]'s `GlobalSize <= MAX_BYTES` check.
fn encode_utf16_text(text: &str) -> Result<Vec<u8>> {
    if text.contains('\0') {
        bail!("invalid clipboard text size or NUL character");
    }
    let utf16_units = text.encode_utf16().count();
    if utf16_units.saturating_add(1).saturating_mul(2) > MAX_BYTES {
        bail!("invalid clipboard text size or NUL character");
    }
    let mut bytes = Vec::with_capacity((utf16_units + 1) * 2);
    for unit in text.encode_utf16().chain(Some(0)) {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    Ok(bytes)
}

pub fn write(text: &str) -> Result<()> {
    let bytes = encode_utf16_text(text)?;
    let _lock = lock(&LOCK);
    let _open = Open::new()?;
    // SAFETY: the clipboard is open for `_open`.
    unsafe { EmptyClipboard()? };
    set(CF_UNICODETEXT, &bytes)
}

/// The registered `PNG` clipboard format, which browsers and Office read
/// and write besides the bitmap.
fn png_format() -> Result<u32> {
    // SAFETY: the name is a static NUL-terminated literal.
    match unsafe { RegisterClipboardFormatW(w!("PNG")) } {
        0 => Err(windows::core::Error::from_thread().into()),
        format => Ok(format),
    }
}

/// Puts `bytes` on the open clipboard as `format`.
fn set(format: u32, bytes: &[u8]) -> Result<()> {
    // SAFETY: the caller holds the clipboard open; `global` is allocated for
    // `bytes.len()` bytes, so the copy fits; the system owns it once
    // SetClipboardData succeeds, and it is freed here only on failure.
    unsafe {
        let global = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1))?;
        let pointer = GlobalLock(global).cast::<u8>();
        if pointer.is_null() {
            let _ = GlobalFree(Some(global));
            bail!("cannot allocate clipboard data");
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer, bytes.len());
        let _ = GlobalUnlock(global);
        let result = SetClipboardData(format, Some(HANDLE(global.0)));
        if result.is_err() {
            let _ = GlobalFree(Some(global));
        }
        result?;
        Ok(())
    }
}

/// Calls `read` with the bytes of `format` on the open clipboard, or
/// returns `None` while it doesn't hold that format.
fn with_data<T>(format: u32, read: impl FnOnce(&[u8]) -> Result<T>) -> Result<Option<T>> {
    // SAFETY: the caller holds the clipboard open, so the handle stays valid,
    // and the locked memory is read only within its GlobalSize bytes before
    // it is unlocked.
    unsafe {
        if IsClipboardFormatAvailable(format).is_err() {
            return Ok(None);
        }
        let global = HGLOBAL(GetClipboardData(format)?.0);
        let size = GlobalSize(global);
        let pointer = GlobalLock(global).cast::<u8>();
        if pointer.is_null() {
            bail!("cannot lock the clipboard's format {format}");
        }
        let result = read(std::slice::from_raw_parts(pointer, size));
        let _ = GlobalUnlock(global);
        result.map(Some)
    }
}

/// The clipboard's image as PNG of at most `max_bytes`, or `None` while it
/// holds none. A `PNG` another program put there is passed on as it is,
/// without anything after its end; a bitmap is converted. An image over
/// `max_bytes` fails with [`ImageError::TooManyBytes`], one over the pixel
/// limits with [`ImageError::TooLarge`], one this can't read with
/// [`ImageError::Unsupported`].
pub fn read_png(max_bytes: usize) -> Result<Option<Vec<u8>>> {
    image_png(png_format()?, max_bytes, with_clipboard_session)
}

/// Copies what is needed out of a format's bytes while the clipboard is open.
type Take<'a> = &'a dyn Fn(&[u8]) -> Result<Vec<u8>>;

trait ClipboardAccess {
    fn has_format(&mut self, format: u32) -> bool;
    fn read_format(&mut self, format: u32, take: Take<'_>) -> Result<Option<Vec<u8>>>;
}

struct WinClipboard {
    excluded: bool,
}

impl ClipboardAccess for WinClipboard {
    fn has_format(&mut self, format: u32) -> bool {
        if self.excluded {
            return false;
        }
        // SAFETY: the clipboard is open for the lifetime of `WinClipboard`.
        unsafe { IsClipboardFormatAvailable(format).is_ok() }
    }

    fn read_format(&mut self, format: u32, take: Take<'_>) -> Result<Option<Vec<u8>>> {
        if self.excluded {
            return Ok(None);
        }
        with_data(format, take)
    }
}

/// Opens the Windows clipboard once under [`LOCK`], checks exclusion, and runs `work` before
/// closing and unlocking the clipboard again.
fn with_clipboard_session<R>(
    work: &mut dyn FnMut(&mut dyn ClipboardAccess) -> Result<R>,
) -> Result<R> {
    let _lock = lock(&LOCK);
    let _open = Open::new()?;
    // SAFETY: clipboard is open for `_open`; format name is static NUL-terminated.
    let excluded = unsafe {
        let excluded = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        excluded != 0 && IsClipboardFormatAvailable(excluded).is_ok()
    };
    let mut access = WinClipboard { excluded };
    work(&mut access)
}

enum FetchStep {
    Done(Option<Vec<u8>>),
    DecodeDib {
        format: u32,
        dib: Vec<u8>,
        try_cf_dib: bool,
    },
}

type ClipboardFetch<'a> = &'a mut dyn FnMut(&mut dyn ClipboardAccess) -> Result<FetchStep>;

/// [`read_png`] probing formats inside a single open clipboard transaction before closing it
/// to decode/re-encode any bitmap.
fn image_png(
    png: u32,
    max_bytes: usize,
    mut with_open: impl FnMut(ClipboardFetch<'_>) -> Result<FetchStep>,
) -> Result<Option<Vec<u8>>> {
    let over = move |bytes: usize| ImageError::TooManyBytes {
        bytes,
        max: max_bytes,
    };
    let fits = move |bytes: Vec<u8>| -> Result<Vec<u8>> {
        if bytes.len() > max_bytes {
            Err(over(bytes.len()).into())
        } else {
            Ok(bytes)
        }
    };
    let too_large = |error: &anyhow::Error| {
        error
            .downcast_ref::<ImageError>()
            .is_some_and(ImageError::too_large)
    };
    let read_dib = |access: &mut dyn ClipboardAccess, format: u32| -> Result<Option<Vec<u8>>> {
        // Longer than any bitmap within the limits: refused before a copy.
        access.read_format(format, &|bytes| {
            if bytes.len() > clipboard_image::MAX_DIB_BYTES {
                Err(ImageError::TooLarge.into())
            } else {
                Ok(bytes.to_vec())
            }
        })
    };
    let convert_dib = |dib: Vec<u8>| -> Result<Vec<u8>> {
        converting(move || {
            let image = clipboard_image::decode_dib(&dib)?;
            drop(dib);
            fits(clipboard_image::encode_png(&image)?)
        })
    };

    let step = with_open(&mut |access| {
        let mut unusable = None;
        let passed = access.read_format(png, &|bytes| {
            let end = clipboard_image::png_extent(bytes)
                .ok_or_else(|| ImageError::Malformed("the clipboard's PNG is cut short".into()))?;
            if end > max_bytes {
                return Err(over(end).into());
            }
            Ok(bytes[..end].to_vec())
        });
        match passed {
            Ok(Some(bytes)) => return Ok(FetchStep::Done(Some(bytes))),
            Ok(None) => {}
            // A broken PNG is no reason to drop the bitmap beside it.
            Err(error) if !too_large(&error) => {
                tracing::warn!(
                    "clipboard: the PNG format is unusable, reading the bitmap: {error:#}"
                );
                unusable = Some(error);
            }
            Err(error) => return Err(error),
        }
        for format in [CF_DIBV5, CF_DIB] {
            match read_dib(access, format) {
                Ok(Some(dib)) => {
                    let try_cf_dib = format == CF_DIBV5 && access.has_format(CF_DIB);
                    return Ok(FetchStep::DecodeDib {
                        format,
                        dib,
                        try_cf_dib,
                    });
                }
                Ok(None) => {}
                // Windows makes CF_DIB from CF_DIBV5 with another header, which can be one this reads.
                Err(error) if format == CF_DIBV5 && !too_large(&error) => {
                    tracing::warn!("clipboard: CF_DIBV5 is unusable, reading CF_DIB: {error:#}");
                    unusable = Some(error);
                }
                Err(error) => return Err(error),
            }
        }
        match unusable {
            Some(error) => Err(error),
            None => Ok(FetchStep::Done(None)),
        }
    })?;

    match step {
        FetchStep::Done(bytes) => Ok(bytes),
        FetchStep::DecodeDib {
            format,
            dib,
            try_cf_dib,
        } => match convert_dib(dib) {
            Ok(png) => Ok(Some(png)),
            Err(error) if format == CF_DIBV5 && !too_large(&error) && try_cf_dib => {
                tracing::warn!("clipboard: CF_DIBV5 is unusable, reading CF_DIB: {error:#}");
                let fallback = with_open(&mut |access| match read_dib(access, CF_DIB)? {
                    Some(dib) => Ok(FetchStep::DecodeDib {
                        format: CF_DIB,
                        dib,
                        try_cf_dib: false,
                    }),
                    None => Ok(FetchStep::Done(None)),
                })?;
                match fallback {
                    FetchStep::DecodeDib { dib, .. } => convert_dib(dib).map(Some),
                    FetchStep::Done(None) => Err(error),
                    FetchStep::Done(Some(bytes)) => Ok(Some(bytes)),
                }
            }
            Err(error) => Err(error),
        },
    }
}

/// Puts the PNG `png` on the clipboard as a `CF_DIBV5` bitmap (Windows adds
/// `CF_DIB` and `CF_BITMAP` from it) and as `PNG`, re-encoded from the
/// decoded pixels, so nothing but them reaches other programs.
pub fn write_png(png: &[u8]) -> Result<()> {
    // The PNG first, while only the pixels are held besides it.
    let (png, dib) = converting(|| -> Result<_> {
        let image = clipboard_image::decode_png(png)?;
        let png = clipboard_image::encode_png(&image)?;
        Ok((png, clipboard_image::encode_dibv5(&image)?))
    })?;
    let format = png_format()?;
    let _lock = lock(&LOCK);
    let _open = Open::new()?;
    // SAFETY: the clipboard is open for `_open`.
    unsafe { EmptyClipboard()? };
    set(CF_DIBV5, &dib)?;
    set(format, &png)
}

/// Puts both UTF-8 `text` (`CF_UNICODETEXT`) and `png` (`CF_DIBV5` + `PNG`) on the
/// clipboard in one atomic transaction so compound copies survive pasting into both
/// plain-text and image targets.
pub fn write_text_and_png(text: &str, png: &[u8]) -> Result<()> {
    let text_bytes = encode_utf16_text(text)?;
    let (png, dib) = converting(|| -> Result<_> {
        let image = clipboard_image::decode_png(png)?;
        let png = clipboard_image::encode_png(&image)?;
        Ok((png, clipboard_image::encode_dibv5(&image)?))
    })?;
    let format = png_format()?;
    let _lock = lock(&LOCK);
    let _open = Open::new()?;
    // SAFETY: the clipboard is open for `_open`.
    unsafe { EmptyClipboard()? };
    set(CF_UNICODETEXT, &text_bytes)?;
    set(CF_DIBV5, &dib)?;
    set(format, &png)
}

/// Encodes local file paths into a Win32 `DROPFILES` (`fWide = 1`) buffer for `CF_HDROP`.
pub(crate) fn encode_dropfiles(paths: &[PathBuf]) -> Result<Vec<u8>> {
    if paths.is_empty() {
        bail!("cannot write an empty CF_HDROP list");
    }
    const DROPFILES_HEADER: usize = 20;
    let mut out = Vec::with_capacity(DROPFILES_HEADER + paths.len() * 64);
    out.extend_from_slice(&(DROPFILES_HEADER as u32).to_le_bytes()); // pFiles
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.x
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.y
    out.extend_from_slice(&0i32.to_le_bytes()); // fNC
    out.extend_from_slice(&1i32.to_le_bytes()); // fWide = TRUE
    for path in paths {
        let Some(s) = path.to_str() else {
            bail!("clipboard file path is not valid UTF-8");
        };
        if s.is_empty() || s.contains('\0') {
            bail!("clipboard file path is empty or contains NUL");
        }
        for unit in s.encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out.extend_from_slice(&0u16.to_le_bytes());
    }
    // Double-NUL terminator.
    out.extend_from_slice(&0u16.to_le_bytes());
    Ok(out)
}

/// Parses a Win32 `DROPFILES` buffer (`CF_HDROP`) into local `PathBuf`s.
pub(crate) fn decode_dropfiles(bytes: &[u8]) -> Result<Vec<PathBuf>> {
    const DROPFILES_HEADER: usize = 20;
    if bytes.len() < DROPFILES_HEADER {
        bail!("CF_HDROP buffer shorter than DROPFILES header");
    }
    let offset = u32::from_le_bytes(bytes[0..4].try_into().unwrap()) as usize;
    let wide = u32::from_le_bytes(bytes[16..20].try_into().unwrap()) != 0;
    if offset < DROPFILES_HEADER || offset > bytes.len() {
        bail!("invalid DROPFILES pFiles offset");
    }
    let data = &bytes[offset..];
    // GlobalSize can include padding. Stop at the first double NUL, but
    // never accept end-of-buffer in place of either terminator.
    let mut paths = Vec::new();
    if wide {
        let units: Vec<_> = data
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect();
        for path in units.split(|&unit| unit == 0) {
            if path.is_empty() {
                break;
            }
            paths.push(PathBuf::from(String::from_utf16(path)?));
        }
        if !paths.is_empty() && units.windows(2).any(|p| p == [0, 0]) {
            return Ok(paths);
        }
    } else {
        for path in data.split(|&byte| byte == 0) {
            if path.is_empty() {
                break;
            }
            paths.push(PathBuf::from(decode_codepage(
                windows::Win32::Globalization::CP_ACP,
                path,
            )?));
        }
        if !paths.is_empty() && data.windows(2).any(|p| p == [0, 0]) {
            return Ok(paths);
        }
    }
    bail!("empty or unterminated DROPFILES list")
}

fn decode_codepage(codepage: u32, bytes: &[u8]) -> Result<String> {
    use windows::Win32::Globalization::{MB_ERR_INVALID_CHARS, MultiByteToWideChar};
    // SAFETY: query size first, then provide that many UTF-16 code units.
    let needed = unsafe { MultiByteToWideChar(codepage, MB_ERR_INVALID_CHARS, bytes, None) };
    if needed <= 0 {
        bail!("invalid ANSI clipboard path");
    }
    let mut wide = vec![0u16; needed as usize];
    // SAFETY: the live output slice has the length returned above.
    let written =
        unsafe { MultiByteToWideChar(codepage, MB_ERR_INVALID_CHARS, bytes, Some(&mut wide)) };
    if written != needed {
        bail!("incomplete ANSI clipboard path");
    }
    Ok(String::from_utf16(&wide)?)
}

/// Reads the `CF_HDROP` file list from the Windows clipboard, or returns an empty list
/// when none is present (or when excluded from monitor processing).
pub fn read_files() -> Result<Vec<PathBuf>> {
    let _lock = lock(&LOCK);
    let _open = Open::new()?;
    // SAFETY: the clipboard is open for `_open`; format registration uses a static literal.
    unsafe {
        let excluded = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        if excluded != 0 && IsClipboardFormatAvailable(excluded).is_ok() {
            return Ok(Vec::new());
        }
    }
    let raw = with_data(CF_HDROP, |bytes| {
        if bytes.len() > MAX_BYTES {
            bail!("CF_HDROP list exceeds size limit");
        }
        Ok(bytes.to_vec())
    })?;
    match raw {
        Some(bytes) => decode_dropfiles(&bytes),
        None => Ok(Vec::new()),
    }
}

/// Places local file paths on the Windows clipboard as `CF_HDROP` so `Ctrl+V` in Explorer
/// pastes them natively.
pub fn write_files(paths: &[PathBuf]) -> Result<()> {
    let dropfiles = encode_dropfiles(paths)?;
    let _lock = lock(&LOCK);
    let _open = Open::new()?;
    // SAFETY: the clipboard is open for `_open`.
    unsafe { EmptyClipboard()? };
    set(CF_HDROP, &dropfiles)
}

#[cfg(test)]
mod tests {
    use super::*;
    use butterpollo_session::clipboard_image::Image;
    use std::sync::mpsc;

    /// A clipboard of `formats`, opened per transaction as [`with_clipboard_session`]
    /// would, recording the formats asked for in order and the number of opens.
    struct FakeClipboard<'a> {
        formats: &'a [(u32, Vec<u8>)],
        asked: &'a mut Vec<u32>,
    }

    impl ClipboardAccess for FakeClipboard<'_> {
        fn has_format(&mut self, format: u32) -> bool {
            self.formats.iter().any(|(held, _)| *held == format)
        }

        fn read_format(&mut self, format: u32, take: Take<'_>) -> Result<Option<Vec<u8>>> {
            self.asked.push(format);
            let _lock = lock(&LOCK);
            self.formats
                .iter()
                .find(|(held, _)| *held == format)
                .map(|(_, bytes)| take(bytes))
                .transpose()
        }
    }

    fn fake<'a>(
        formats: Vec<(u32, Vec<u8>)>,
        asked: &'a mut Vec<u32>,
        opens: &'a mut usize,
    ) -> impl FnMut(ClipboardFetch<'_>) -> Result<FetchStep> + 'a {
        move |work| {
            *opens += 1;
            let mut access = FakeClipboard {
                formats: &formats,
                asked,
            };
            work(&mut access)
        }
    }
    const PNG: u32 = 0xc000;

    fn picture() -> Image {
        Image {
            width: 3,
            height: 2,
            rgba: (0..24).map(|n| n * 10).collect(),
        }
    }

    #[test]
    fn a_bitmap_is_copied_out_and_converted_after_the_clipboard_closes() {
        let image = picture();
        let dib = clipboard_image::encode_dibv5(&image).unwrap();
        let mut asked = Vec::new();
        let mut opens = 0;
        let png = image_png(
            PNG,
            1 << 20,
            fake(vec![(CF_DIBV5, dib)], &mut asked, &mut opens),
        )
        .unwrap()
        .expect("an image");
        assert_eq!(clipboard_image::decode_png(&png).unwrap(), image);
        assert_eq!(asked, [PNG, CF_DIBV5]);
        assert_eq!(opens, 1);
        // A PNG there passes without what follows it, within the limit.
        let held = clipboard_image::encode_png(&image).unwrap();
        let held_len = held.len();
        let mut padded = held.clone();
        padded.extend_from_slice(&[0; 64]);
        let mut asked = Vec::new();
        let mut opens = 0;
        let read = image_png(
            PNG,
            1 << 20,
            fake(vec![(PNG, padded.clone())], &mut asked, &mut opens),
        );
        assert_eq!(read.unwrap(), Some(held));
        assert_eq!(opens, 1);
        // Over the byte limit, the size and the limit are named, not the
        // pixel limits.
        let mut opens = 0;
        let too_large =
            image_png(PNG, 16, fake(vec![(PNG, padded)], &mut asked, &mut opens)).unwrap_err();
        assert_eq!(opens, 1);
        assert_eq!(
            too_large.downcast_ref(),
            Some(&ImageError::TooManyBytes {
                bytes: held_len,
                max: 16
            })
        );
        let message = too_large.to_string();
        assert!(message.contains(&format!("{held_len} bytes")), "{message}");
        assert!(!message.contains("pixels"), "{message}");
        // So is a converted bitmap's PNG over it, without trying CF_DIB.
        let mut asked = Vec::new();
        let mut opens = 0;
        let dib = clipboard_image::encode_dibv5(&image).unwrap();
        let converted = image_png(
            PNG,
            16,
            fake(
                vec![(CF_DIBV5, dib.clone()), (CF_DIB, dib)],
                &mut asked,
                &mut opens,
            ),
        )
        .unwrap_err();
        assert!(matches!(
            converted.downcast_ref(),
            Some(ImageError::TooManyBytes { max: 16, .. })
        ));
        assert_eq!(asked, [PNG, CF_DIBV5]);
        assert_eq!(opens, 1);
        let mut opens = 0;
        assert_eq!(
            image_png(PNG, 1 << 20, fake(vec![], &mut asked, &mut opens)).unwrap(),
            None
        );
        assert_eq!(opens, 1);
        // CF_DIB alone is also read in a single clipboard open.
        let mut asked = Vec::new();
        let mut opens = 0;
        let dib_only = clipboard_image::encode_dibv5(&image).unwrap();
        let png = image_png(
            PNG,
            1 << 20,
            fake(vec![(CF_DIB, dib_only)], &mut asked, &mut opens),
        )
        .unwrap()
        .expect("a CF_DIB image");
        assert_eq!(clipboard_image::decode_png(&png).unwrap(), image);
        assert_eq!(asked, [PNG, CF_DIBV5, CF_DIB]);
        assert_eq!(opens, 1);
    }

    #[test]
    fn an_unusable_dibv5_falls_through_to_cf_dib_and_is_reported_without_one() {
        let image = picture();
        let dib = clipboard_image::encode_dibv5(&image).unwrap();
        // 8 bits a pixel: a palette this doesn't read.
        let mut palette = dib.clone();
        palette[14] = 8;
        let mut asked = Vec::new();
        let mut opens = 0;
        let png = image_png(
            PNG,
            1 << 20,
            fake(
                vec![(CF_DIBV5, palette.clone()), (CF_DIB, dib.clone())],
                &mut asked,
                &mut opens,
            ),
        )
        .unwrap()
        .expect("the CF_DIB image");
        assert_eq!(clipboard_image::decode_png(&png).unwrap(), image);
        assert_eq!(asked, [PNG, CF_DIBV5, CF_DIB]);
        // So does a CF_DIBV5 Windows fails to give, in a single open.
        struct ErroringDibV5<'a>(&'a [u8]);
        impl ClipboardAccess for ErroringDibV5<'_> {
            fn has_format(&mut self, format: u32) -> bool {
                format == CF_DIBV5 || format == CF_DIB
            }
            fn read_format(&mut self, format: u32, take: Take<'_>) -> Result<Option<Vec<u8>>> {
                match format {
                    CF_DIBV5 => bail!("GetClipboardData failed"),
                    CF_DIB => take(self.0).map(Some),
                    _ => Ok(None),
                }
            }
        }
        let mut err_opens = 0usize;
        let png = image_png(PNG, 1 << 20, |work| {
            err_opens += 1;
            let mut access = ErroringDibV5(&dib);
            work(&mut access)
        })
        .unwrap();
        assert!(png.is_some());
        assert_eq!(err_opens, 1);
        // With nothing after it, what was wrong is the answer, not "no image".
        let mut opens = 0;
        let error = image_png(
            PNG,
            1 << 20,
            fake(vec![(CF_DIBV5, palette)], &mut asked, &mut opens),
        )
        .unwrap_err();
        assert_eq!(opens, 1);
        assert!(matches!(
            error.downcast_ref(),
            Some(ImageError::Unsupported(_))
        ));
        let mut opens = 0;
        let error = image_png(
            PNG,
            1 << 20,
            fake(vec![(PNG, b"\x89PNG\r\n".to_vec())], &mut asked, &mut opens),
        )
        .unwrap_err();
        assert_eq!(opens, 1);
        assert!(matches!(
            error.downcast_ref(),
            Some(ImageError::Malformed(_))
        ));
    }

    #[test]
    fn a_bitmap_longer_than_any_within_the_limits_is_not_copied() {
        let huge = vec![0u8; clipboard_image::MAX_DIB_BYTES + 1];
        let copied = std::cell::Cell::new(false);
        struct HugeClipboard<'a>(&'a [u8], &'a std::cell::Cell<bool>);
        impl ClipboardAccess for HugeClipboard<'_> {
            fn has_format(&mut self, format: u32) -> bool {
                format == CF_DIBV5
            }
            fn read_format(&mut self, format: u32, take: Take<'_>) -> Result<Option<Vec<u8>>> {
                if format != CF_DIBV5 {
                    return Ok(None);
                }
                let bytes = take(self.0)?;
                self.1.set(true);
                Ok(Some(bytes))
            }
        }
        let error = image_png(PNG, 1 << 20, |work| {
            let mut access = HugeClipboard(&huge, &copied);
            work(&mut access)
        })
        .unwrap_err();
        assert_eq!(error.downcast_ref(), Some(&ImageError::TooLarge));
        assert!(!copied.get());
    }

    #[test]
    fn a_panic_holding_the_clipboard_lock_does_not_end_clipboard_access() {
        let panicked = std::thread::spawn(|| {
            let _lock = lock(&LOCK);
            panic!("a conversion failed");
        })
        .join();
        assert!(panicked.is_err());
        assert!(LOCK.is_poisoned());
        drop(lock(&LOCK));
        let _ = std::thread::spawn(|| converting(|| panic!("a conversion failed"))).join();
        assert_eq!(converting(|| 7), 7);
    }

    #[test]
    fn dropfiles_utf16_and_ansi_round_trip_and_reject_malformed() {
        let paths = vec![
            PathBuf::from(r"C:\Users\Alice\report.pdf"),
            PathBuf::from(r"C:\Users\Alice\photos\cat.png"),
        ];
        let encoded = encode_dropfiles(&paths).unwrap();
        assert_eq!(decode_dropfiles(&encoded).unwrap(), paths);

        // ANSI DROPFILES (fWide = 0).
        let mut ansi = vec![0u8; 20];
        ansi[0..4].copy_from_slice(&20u32.to_le_bytes());
        ansi.extend_from_slice(b"C:\\a.txt\0C:\\b.txt\0\0");
        assert_eq!(
            decode_dropfiles(&ansi).unwrap(),
            vec![PathBuf::from(r"C:\a.txt"), PathBuf::from(r"C:\b.txt")]
        );

        assert!(decode_dropfiles(&encoded[..encoded.len() - 2]).is_err());
        assert!(decode_dropfiles(&ansi[..ansi.len() - 1]).is_err());
        let mut unpaired = encoded;
        unpaired[20..22].copy_from_slice(&0xd800u16.to_le_bytes());
        assert!(decode_dropfiles(&unpaired).is_err());
        assert!(encode_dropfiles(&[]).is_err());
        assert!(decode_dropfiles(&[0; 10]).is_err());
        let mut bad_offset = vec![0u8; 24];
        bad_offset[0..4].copy_from_slice(&100u32.to_le_bytes());
        assert!(decode_dropfiles(&bad_offset).is_err());

        // Windows-1252 ANSI path decoding must preserve non-ASCII bytes via MultiByteToWideChar
        // rather than substituting U+FFFD under UTF-8 lossy decoding.
        assert_eq!(
            decode_codepage(1252, b"C:\\Caf\xE9\\f\xF6\xF6.txt").unwrap(),
            "C:\\Caf\u{00E9}\\f\u{00F6}\u{00F6}.txt"
        );
    }

    #[test]
    fn write_text_boundary_matches_read_max_bytes() {
        // MAX_BYTES / 2 ASCII chars + NUL = MAX_BYTES + 2 bytes -> must be refused before write.
        let too_long = "a".repeat(MAX_BYTES / 2);
        assert!(encode_utf16_text(&too_long).is_err());

        // Exact fit: (MAX_BYTES / 2 - 1) ASCII chars + NUL = MAX_BYTES bytes.
        let exact_fit = "a".repeat(MAX_BYTES / 2 - 1);
        let encoded = encode_utf16_text(&exact_fit).unwrap();
        assert_eq!(encoded.len(), MAX_BYTES);

        assert!(encode_utf16_text("hello\0world").is_err());
    }

    #[test]
    fn image_conversions_take_turns() {
        let order = Mutex::new(Vec::new());
        let (entered, first_inside) = mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                converting(|| {
                    entered.send(()).unwrap();
                    // Long enough for the second to reach its turn.
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    order.lock().unwrap().push("first ends");
                })
            });
            first_inside.recv().unwrap();
            scope.spawn(|| converting(|| order.lock().unwrap().push("second starts")));
        });
        assert_eq!(*order.lock().unwrap(), ["first ends", "second starts"]);
    }

    /// Replaces the clipboard of the PC it runs on (its text is put back), so
    /// it runs only on request: tools/hw/catalog.yaml `clipboard-image-desktop`.
    #[test]
    #[ignore = "uses the real clipboard"]
    fn images_round_trip_through_the_real_clipboard() {
        let saved = read().unwrap();
        let rgba = (0..48u32 * 32)
            .flat_map(|n| {
                [
                    n as u8,
                    (n >> 4) as u8,
                    200,
                    if n % 5 == 0 { 64 } else { 255 },
                ]
            })
            .collect();
        let image = Image {
            width: 48,
            height: 32,
            rgba,
        };
        let png = clipboard_image::encode_png(&image).unwrap();
        let result = (|| -> Result<()> {
            write_png(&png)?;
            let read = read_png(1 << 20)?.expect("an image");
            assert_eq!(clipboard_image::decode_png(&read)?, image);
            assert!(matches!(
                read_png(16).unwrap_err().downcast_ref::<ImageError>(),
                Some(ImageError::TooManyBytes { max: 16, .. })
            ));
            // Without the PNG format, the bitmap is converted.
            {
                let _lock = lock(&LOCK);
                let _open = Open::new()?;
                // SAFETY: the clipboard is open for `_open`.
                unsafe { EmptyClipboard()? };
                set(CF_DIBV5, &clipboard_image::encode_dibv5(&image)?)?;
            }
            let read = read_png(1 << 20)?.expect("an image");
            assert_eq!(clipboard_image::decode_png(&read)?, image);
            write("no image")?;
            assert_eq!(read_png(1 << 20)?, None);
            Ok(())
        })();
        write(&saved).unwrap();
        result.unwrap();
    }
}
