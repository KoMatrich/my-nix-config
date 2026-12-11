//! Getting an image into a form llama.cpp reads.

use std::io::Cursor;
use std::path::Path;

/// 64 MiB: far beyond any screenshot or scan, small enough not to hurt.
const MAX_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug)]
pub struct Prepared {
    pub mime: &'static str,
    pub bytes: Vec<u8>,
}

/// PNG and JPEG go to the engine untouched. Anything else the `image` crate
/// can read (WebP, GIF, TIFF, BMP) is converted to RGB PNG first, like the
/// Python tool's `convert("RGB")` did. Blocking: call from `spawn_blocking`.
pub fn prepare(path: &Path) -> Result<Prepared, String> {
    let meta = std::fs::metadata(path).map_err(|_| format!("File not found: {}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("File not found: {}", path.display()));
    }
    if meta.len() > MAX_BYTES {
        return Err(format!("Cannot read image {}: larger than {} MiB", path.display(), MAX_BYTES >> 20));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("Cannot read image {}: {e}", path.display()))?;
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Ok(Prepared { mime: "image/png", bytes });
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Ok(Prepared { mime: "image/jpeg", bytes });
    }
    let img = image::load_from_memory(&bytes)
        .map_err(|e| format!("Cannot read image {}: {e}", path.display()))?;
    let mut png = Vec::new();
    image::DynamicImage::ImageRgb8(img.to_rgb8())
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|e| format!("Cannot convert image {}: {e}", path.display()))?;
    Ok(Prepared { mime: "image/png", bytes: png })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_names_the_path() {
        let err = prepare(Path::new("/nonexistent/llm-ocr-test.png")).err().unwrap();
        assert!(err.starts_with("File not found: "), "{err}");
    }

    #[test]
    fn png_is_passed_through_byte_for_byte() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.png");
        let mut png = Vec::new();
        image::DynamicImage::new_rgb8(4, 3)
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        std::fs::write(&p, &png).unwrap();
        let got = prepare(&p).unwrap();
        assert_eq!((got.mime, got.bytes), ("image/png", png));
    }

    #[test]
    fn other_formats_are_converted_to_png() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.bmp");
        let mut bmp = Vec::new();
        image::DynamicImage::new_rgb8(5, 2)
            .write_to(&mut Cursor::new(&mut bmp), image::ImageFormat::Bmp)
            .unwrap();
        std::fs::write(&p, &bmp).unwrap();
        let got = prepare(&p).unwrap();
        assert_eq!(got.mime, "image/png");
        assert!(got.bytes.starts_with(b"\x89PNG"));
    }

    #[test]
    fn garbage_is_reported_not_sent_to_the_engine() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.png.txt");
        std::fs::write(&p, "not an image").unwrap();
        assert!(prepare(&p).unwrap_err().starts_with("Cannot read image"));
    }
}
