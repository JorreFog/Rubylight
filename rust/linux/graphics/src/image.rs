//! Cover images: decoded from the usual formats and written as PNG for Moonlight.
use anyhow::{Context, Result, ensure};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, imageops::FilterType};
use std::{
    io::{BufRead, Cursor, Seek},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// Maximum source image file size decoded (16 MiB).
pub const MAX_SOURCE_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum single edge decoded into a PNG cover (8192 px).
const MAX_DIMENSION: u32 = 8192;
/// Maximum total pixel count decoded into a PNG cover (64 MP).
const MAX_PIXELS: u64 = 64_000_000;

fn check_source_size(bytes: u64) -> Result<()> {
    ensure!(
        bytes <= MAX_SOURCE_BYTES,
        "image source is too large ({bytes} bytes, max {MAX_SOURCE_BYTES})"
    );
    Ok(())
}
fn check_dimensions(width: u32, height: u32) -> Result<()> {
    ensure!(
        width > 0
            && height > 0
            && width <= MAX_DIMENSION
            && height <= MAX_DIMENSION
            && u64::from(width) * u64::from(height) <= MAX_PIXELS,
        "image dimensions {width}x{height} are not supported"
    );
    Ok(())
}
fn read(path: &Path) -> Result<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    ensure!(
        file.metadata()?.is_file(),
        "{} is not a file",
        path.display()
    );
    let mut bytes = vec![];
    // The file may grow while it is read.
    file.take(MAX_SOURCE_BYTES + 1).read_to_end(&mut bytes)?;
    check_source_size(bytes.len() as u64)?;
    Ok(bytes)
}
/// The format is told from the content, as upstream's decoder does, not from the name.
fn reader(bytes: &[u8]) -> Result<ImageReader<impl BufRead + Seek + '_>> {
    check_source_size(bytes.len() as u64)?;
    Ok(ImageReader::new(Cursor::new(bytes)).with_guessed_format()?)
}
/// An image's width and height.
pub fn dimensions(path: &Path) -> Result<(u32, u32)> {
    dimensions_bytes(&read(path)?)
}
/// An in-memory image's width and height.
pub fn dimensions_bytes(bytes: &[u8]) -> Result<(u32, u32)> {
    Ok(reader(bytes)?.into_dimensions()?)
}
fn decode(bytes: &[u8]) -> Result<DynamicImage> {
    // The size is checked before anything of that size is allocated.
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(MAX_PIXELS * 16);
    let mut reader = reader(bytes)?;
    reader.limits(limits);
    let mut decoder = reader.into_decoder()?;
    let (width, height) = decoder.dimensions();
    check_dimensions(width, height)?;
    let turned = decoder.orientation()?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    // A cover photographed sideways is stored so.
    image.apply_orientation(turned);
    Ok(image)
}
/// Decode a local image file into top-down 32bpp BGRA pixels, scaled down proportionally if either
/// edge exceeds `max_dimension`.
pub fn decode_bgra(path: &Path, max_dimension: u32) -> Result<(u32, u32, Vec<u8>)> {
    let mut image = decode(&read(path)?)?;
    let max = max_dimension.max(1);
    if image.width() > max || image.height() > max {
        let (w, h) = (u64::from(image.width()), u64::from(image.height()));
        let longest = w.max(h);
        let scaled = |edge: u64| (edge * u64::from(max) / longest).max(1) as u32;
        image = image.resize_exact(scaled(w), scaled(h), FilterType::Triangle);
    }
    let image = image.into_rgba8();
    let (width, height) = image.dimensions();
    let mut pixels = image.into_raw();
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Ok((width, height, pixels))
}
/// Write `source` (JPEG, PNG, WebP, ...) to `destination` as a PNG, replacing it only once the new
/// file is complete.
pub fn to_png(source: &Path, destination: &Path) -> Result<(u32, u32)> {
    to_png_bytes(&read(source)?, destination)
}
/// Write in-memory encoded image `bytes` to `destination` as a PNG.
pub fn to_png_bytes(bytes: &[u8], destination: &Path) -> Result<(u32, u32)> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let image = decode(bytes)?;
    let mut partial = destination.as_os_str().to_owned();
    partial.push(format!(
        ".{}.{}.partial",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let partial = PathBuf::from(partial);
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let result = DynamicImage::ImageRgba8(image.to_rgba8())
        .save_with_format(&partial, ImageFormat::Png)
        .map_err(anyhow::Error::from)
        .and_then(|()| Ok(std::fs::rename(&partial, destination)?));
    if let Err(error) = result {
        let _ = std::fs::remove_file(&partial);
        return Err(error);
    }
    Ok((image.width(), image.height()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_limits_match_the_windows_host() {
        assert!(check_source_size(MAX_SOURCE_BYTES).is_ok());
        assert!(check_source_size(MAX_SOURCE_BYTES + 1).is_err());
        assert!(check_dimensions(8000, 8000).is_ok());
        for (w, h) in [
            (0, 100),
            (100, 0),
            (8193, 1),
            (1, 8193),
            (8192, 8192),
            (8001, 8000),
        ] {
            assert!(check_dimensions(w, h).is_err(), "{w}x{h}");
        }
    }
    #[test]
    fn covers_become_png_whatever_their_name_says() {
        let directory = tempfile::tempdir().unwrap();
        let mut picture = image::RgbImage::new(64, 32);
        picture.put_pixel(0, 0, image::Rgb([200, 100, 50]));
        for format in [
            ImageFormat::Png,
            ImageFormat::Bmp,
            ImageFormat::Jpeg,
            ImageFormat::WebP,
        ] {
            let source = directory.path().join("cover.dat");
            picture.save_with_format(&source, format).unwrap();
            let target = directory.path().join("new/cover.png");
            assert_eq!(to_png(&source, &target).unwrap(), (64, 32));
            let bytes = std::fs::read(&target).unwrap();
            assert!(bytes.starts_with(b"\x89PNG"));
            assert_eq!(dimensions_bytes(&bytes).unwrap(), (64, 32));
            assert_eq!(dimensions(&source).unwrap(), (64, 32));
            if format == ImageFormat::Png {
                let (w, h, pixels) = decode_bgra(&source, 100).unwrap();
                assert_eq!((w, h, &pixels[..4]), (64, 32, &[50, 100, 200, 255][..]));
            }
            assert_eq!(decode_bgra(&source, 16).unwrap().0, 16);
            // No partial file stays.
            assert_eq!(
                std::fs::read_dir(target.parent().unwrap()).unwrap().count(),
                1
            );
        }
        assert!(to_png_bytes(b"not a picture", &directory.path().join("x.png")).is_err());
        assert!(!directory.path().join("x.png").exists());
    }
}
