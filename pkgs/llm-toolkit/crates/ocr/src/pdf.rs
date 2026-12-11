//! PDF handling: use the text layer where there is one and OCR only what has
//! none (scanned pages, raster images). Ported from the Python `local_ocr.py`;
//! the unit tests below are its test-suite.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use tokio::process::Command;

/// Unique 1-indexed pages in request order, all pages when `spec` is `None`.
pub fn parse_page_spec(spec: Option<&str>, total: usize) -> Result<Vec<usize>, String> {
    if total < 1 {
        return Err("The PDF has no pages".into());
    }
    let Some(spec) = spec else { return Ok((1..=total).collect()) };
    let digits = |s: &str| -> Option<usize> {
        let s = s.trim();
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.parse().ok()
    };
    let mut pages = Vec::new();
    let mut seen = HashSet::new();
    for raw in spec.split(',') {
        let bad = || format!("Invalid page range: {raw:?}");
        let part = raw.trim();
        let (first, last) = match part.split_once('-') {
            Some((a, b)) => (digits(a).ok_or_else(bad)?, digits(b).ok_or_else(bad)?),
            None => {
                let n = digits(part).ok_or_else(bad)?;
                (n, n)
            }
        };
        if first < 1 || last < first || last > total {
            return Err(format!("Page range must be within 1-{total}: {raw:?}"));
        }
        for page in first..=last {
            if seen.insert(page) {
                pages.push(page);
            }
        }
    }
    Ok(pages)
}

/// Splits pdftotext's form-feed separated output without losing blank pages.
pub fn split_pdf_text(raw: &str, expected: usize) -> Result<Vec<String>, String> {
    let mut parts: Vec<&str> = raw.split('\x0c').collect();
    if parts.last().is_some_and(|p| p.trim().is_empty()) {
        parts.pop();
    }
    if parts.len() != expected {
        return Err(format!("Poppler returned {} page text blocks; expected {expected}", parts.len()));
    }
    Ok(parts.into_iter().map(|p| p.trim_matches(['\r', '\n']).to_string()).collect())
}

/// Indexes of pages with no native text, or with raster regions to read.
pub fn pages_needing_ocr(texts: &[String], raster: &HashSet<usize>) -> Vec<usize> {
    texts
        .iter()
        .enumerate()
        .filter(|(i, t)| raster.contains(i) || !t.chars().any(char::is_alphanumeric))
        .map(|(i, _)| i)
        .collect()
}

/// Keeps the native text when full-page OCR only supplements image regions.
pub fn merge_ocr_text(native: &str, ocr: &str) -> String {
    if native.chars().any(char::is_alphanumeric) {
        let ocr = ocr.trim();
        format!(
            "{}\n\nAdditional OCR output (may repeat native text):\n{}",
            native.trim(),
            if ocr.is_empty() { "[No text detected]" } else { ocr }
        )
    } else {
        ocr.trim().to_string()
    }
}

/// Runs a poppler utility without a shell.
pub async fn run_command(program: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                format!("Required command is unavailable: {program}")
            } else {
                format!("{program} failed: {e}")
            }
        })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let detail = stderr.trim();
        return Err(format!("{program} failed: {}", if detail.is_empty() { out.status.to_string() } else { detail.to_string() }));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub async fn page_count(path: &Path) -> Result<usize, String> {
    let info = run_command("pdfinfo", &[&path.to_string_lossy()]).await?;
    info.lines()
        .find_map(|l| l.strip_prefix("Pages:").and_then(|n| n.trim().parse().ok()))
        .ok_or_else(|| format!("Cannot determine the page count for {}", path.display()))
}

/// Native text of each requested page, in request order.
pub async fn native_pages(path: &Path, pages: &[usize]) -> Result<Vec<String>, String> {
    let (lo, hi) = (*pages.iter().min().unwrap(), *pages.iter().max().unwrap());
    let raw = run_command(
        "pdftotext",
        &["-f", &lo.to_string(), "-l", &hi.to_string(), "-layout", &path.to_string_lossy(), "-"],
    )
    .await?;
    let texts = split_pdf_text(&raw, hi - lo + 1)?;
    Ok(pages.iter().map(|p| texts[p - lo].clone()).collect())
}

/// Zero-based indexes (into `pages`) of the pages that contain raster images.
pub async fn raster_page_indexes(path: &Path, pages: &[usize]) -> Result<HashSet<usize>, String> {
    let (lo, hi) = (*pages.iter().min().unwrap(), *pages.iter().max().unwrap());
    let listing = run_command(
        "pdfimages",
        &["-f", &lo.to_string(), "-l", &hi.to_string(), "-list", &path.to_string_lossy()],
    )
    .await?;
    let with_images: HashSet<usize> = listing
        .lines()
        .filter_map(|l| {
            let mut t = l.split_whitespace();
            let (page, num, kind) = (t.next()?, t.next()?, t.next()?);
            (num.parse::<usize>().is_ok() && kind == "image").then(|| page.parse().ok())?
        })
        .collect();
    Ok(pages.iter().enumerate().filter(|(_, p)| with_images.contains(p)).map(|(i, _)| i).collect())
}

/// Renders one page to a 200 dpi PNG in `dir`.
pub async fn render_page(path: &Path, page: usize, dir: &Path) -> Result<PathBuf, String> {
    let base = dir.join(format!("page-{page}"));
    run_command(
        "pdftoppm",
        &["-f", &page.to_string(), "-l", &page.to_string(), "-r", "200", "-png", "-singlefile",
          &path.to_string_lossy(), &base.to_string_lossy()],
    )
    .await?;
    let png = base.with_extension("png");
    if png.is_file() { Ok(png) } else { Err(format!("Poppler did not render PDF page {page}")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn none_selects_every_page() {
        assert_eq!(parse_page_spec(None, 4).unwrap(), [1, 2, 3, 4]);
    }

    #[test]
    fn comma_separated_pages_and_ranges_keep_request_order() {
        assert_eq!(parse_page_spec(Some("5,1,3-4"), 5).unwrap(), [5, 1, 3, 4]);
    }

    #[test]
    fn duplicate_pages_are_processed_once() {
        assert_eq!(parse_page_spec(Some("2,1-3,2"), 3).unwrap(), [2, 1, 3]);
    }

    #[test]
    fn spaces_around_the_dash_are_fine() {
        assert_eq!(parse_page_spec(Some("1 - 3"), 3).unwrap(), [1, 2, 3]);
    }

    #[test]
    fn malformed_ranges_are_rejected() {
        for spec in ["", " ", "0", "-1", "2-1", "one", "1-", "-2", "1,,2", "1.5", "1;2"] {
            assert!(parse_page_spec(Some(spec), 5).is_err(), "{spec:?} should be rejected");
        }
    }

    #[test]
    fn out_of_range_pages_are_rejected() {
        for spec in ["6", "1-6", "0-2"] {
            assert!(parse_page_spec(Some(spec), 5).is_err(), "{spec:?} should be rejected");
        }
    }

    #[test]
    fn a_pdf_without_pages_is_an_error() {
        assert!(parse_page_spec(None, 0).is_err());
    }

    #[test]
    fn form_feeds_preserve_blank_pages_and_page_order() {
        let raw = "Native page one\n\x0c\n\x0cNative page three\n\x0c";
        assert_eq!(split_pdf_text(raw, 3).unwrap(), ["Native page one", "", "Native page three"]);
    }

    #[test]
    fn missing_final_form_feed_is_accepted() {
        assert_eq!(split_pdf_text("One\n\x0cTwo", 2).unwrap(), ["One", "Two"]);
    }

    #[test]
    fn wrong_page_count_is_rejected_instead_of_misaligning_text() {
        assert!(split_pdf_text("Only one page\x0c", 2).is_err());
    }

    fn texts(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn only_pages_without_native_text_need_ocr_without_raster_content() {
        let pages = texts(&[
            "This native page has selectable text to use directly.",
            "Invoice 42",
            " \n\t ",
            "Tento přehled obsahuje český text.",
        ]);
        assert_eq!(pages_needing_ocr(&pages, &HashSet::new()), [2]);
    }

    #[test]
    fn raster_regions_require_ocr_even_when_native_text_exists() {
        let pages = texts(&["Native heading plus an image", "Invoice 42", ""]);
        assert_eq!(pages_needing_ocr(&pages, &HashSet::from([0, 1])), [0, 1, 2]);
    }

    #[test]
    fn ocr_supplements_instead_of_replacing_native_text() {
        assert_eq!(
            merge_ocr_text("Invoice 42", "Image text"),
            "Invoice 42\n\nAdditional OCR output (may repeat native text):\nImage text"
        );
    }

    #[test]
    fn ocr_only_page_does_not_gain_native_section() {
        assert_eq!(merge_ocr_text(" \n", "Image text"), "Image text");
    }
}
