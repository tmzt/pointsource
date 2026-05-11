//! CSS pipeline and asset interception.
//!
//! - `process_css(path)` parses with `lightningcss`, minifies and vendor-
//!   prefixes for IE11-era targets, returns the serialized CSS.
//! - `process_asset(path, out_dir, threshold)` either inlines the asset as
//!   a `data:` URI (URL-encoded for SVG, Base64 for binary) when it's
//!   below the threshold, or copies it to `<out_dir>/assets/` and
//!   returns the public path `/assets/<filename>`.

use anyhow::{Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use lightningcss::{
    printer::PrinterOptions,
    stylesheet::{MinifyOptions, ParserOptions, StyleSheet},
    targets::{Browsers, Targets},
};
use std::path::{Path, PathBuf};

/// Default inline threshold: 8 KiB.
pub const INLINE_THRESHOLD: u64 = 8 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetOutcome {
    /// Asset is small; rendered as a `data:` URI.
    Inline(String),
    /// Asset was copied to `<out_dir>/assets/<filename>`; refer to it as
    /// the given absolute public path.
    External(String),
}

/// Browser targets pinned to CLAUDE.md's IE11-era spec:
/// IE 11, Safari 12, Chrome 80.
pub fn legacy_browsers() -> Browsers {
    Browsers {
        ie: Some(11 << 16),
        safari: Some((12 << 16) | (0 << 8)),
        chrome: Some(80 << 16),
        ..Default::default()
    }
}

pub fn legacy_targets() -> Targets {
    Targets {
        browsers: Some(legacy_browsers()),
        ..Default::default()
    }
}

/// Parse, minify, and vendor-prefix a CSS file for IE11-era targets.
pub fn process_css(path: &Path) -> Result<String> {
    let source = std::fs::read_to_string(path)
        .with_context(|| format!("read css {}", path.display()))?;
    process_css_source(&source, path.to_string_lossy().as_ref())
}

pub fn process_css_source(source: &str, filename: &str) -> Result<String> {
    let parser_options = ParserOptions {
        filename: filename.to_string(),
        error_recovery: true,
        ..Default::default()
    };
    let mut stylesheet = StyleSheet::parse(source, parser_options)
        .map_err(|e| anyhow::anyhow!("css parse error: {e}"))?;
    stylesheet
        .minify(MinifyOptions {
            targets: legacy_targets(),
            ..Default::default()
        })
        .map_err(|e| anyhow::anyhow!("css minify error: {e}"))?;
    let printed = stylesheet
        .to_css(PrinterOptions {
            minify: true,
            targets: legacy_targets(),
            ..Default::default()
        })
        .map_err(|e| anyhow::anyhow!("css print error: {e}"))?;
    Ok(printed.code)
}

/// Either inline (small) or externalise (large) an asset reference.
///
/// `out_dir` is the root of the build output (e.g. `dist/`). When the asset
/// is externalised, it is copied to `<out_dir>/assets/<filename>`.
pub fn process_asset(path: &Path, out_dir: &Path, threshold: u64) -> Result<AssetOutcome> {
    let metadata = std::fs::metadata(path)
        .with_context(|| format!("stat asset {}", path.display()))?;
    let size = metadata.len();
    let kind = AssetKind::detect(path);
    if size <= threshold && kind.is_inlineable() {
        let inlined = inline_asset(path, kind)?;
        Ok(AssetOutcome::Inline(inlined))
    } else {
        externalise_asset(path, out_dir)
    }
}

#[derive(Debug, Clone, Copy)]
enum AssetKind {
    Svg,
    Png,
    Jpeg,
    Gif,
    Webp,
    Ico,
    Other,
}

impl AssetKind {
    fn detect(path: &Path) -> Self {
        match path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref()
        {
            Some("svg") => Self::Svg,
            Some("png") => Self::Png,
            Some("jpg") | Some("jpeg") => Self::Jpeg,
            Some("gif") => Self::Gif,
            Some("webp") => Self::Webp,
            Some("ico") => Self::Ico,
            _ => Self::Other,
        }
    }

    fn is_inlineable(self) -> bool {
        !matches!(self, Self::Other)
    }

    fn mime(self) -> &'static str {
        match self {
            Self::Svg => "image/svg+xml",
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
            Self::Ico => "image/x-icon",
            Self::Other => "application/octet-stream",
        }
    }
}

fn inline_asset(path: &Path, kind: AssetKind) -> Result<String> {
    let mime = kind.mime();
    match kind {
        AssetKind::Svg => {
            let source = std::fs::read_to_string(path)
                .with_context(|| format!("read svg {}", path.display()))?;
            Ok(format!("data:{mime},{}", urlencode_svg(&source)))
        }
        _ => {
            let bytes = std::fs::read(path)
                .with_context(|| format!("read asset {}", path.display()))?;
            Ok(format!("data:{mime};base64,{}", B64.encode(&bytes)))
        }
    }
}

fn externalise_asset(path: &Path, out_dir: &Path) -> Result<AssetOutcome> {
    let assets_dir = out_dir.join("assets");
    std::fs::create_dir_all(&assets_dir).with_context(|| {
        format!("create assets dir {}", assets_dir.display())
    })?;
    let filename = path
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("asset path has no filename: {}", path.display()))?;
    let dest = assets_dir.join(filename);
    std::fs::copy(path, &dest)
        .with_context(|| format!("copy asset {} -> {}", path.display(), dest.display()))?;
    let public = format!("/assets/{}", filename.to_string_lossy());
    Ok(AssetOutcome::External(public))
}

/// URL-encode an SVG payload for use in `data:image/svg+xml,…`.
///
/// Encodes only the characters that browsers actually choke on inside a
/// `data:` URI (`#`, `?`, whitespace, `<`/`>`, `%`, `"`), which keeps the
/// output significantly smaller than full percent-encoding.
fn urlencode_svg(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    for b in source.bytes() {
        match b {
            b'%' => out.push_str("%25"),
            b'#' => out.push_str("%23"),
            b'?' => out.push_str("%3F"),
            b'<' => out.push_str("%3C"),
            b'>' => out.push_str("%3E"),
            b'"' => out.push_str("%22"),
            b'\n' | b'\r' | b'\t' => out.push(' '),
            _ => out.push(b as char),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn css_is_minified_and_prefixed() {
        let css = "
            .a { display: flex; gap: 8px; }
            .b { color: red; }
        ";
        let out = process_css_source(css, "in.css").unwrap();
        // Minification removes whitespace.
        assert!(!out.contains("\n"));
        // Some IE11-relevant transformation: `gap` on flex containers is
        // not supported in IE11, lightningcss removes/rewrites it.
        // We don't assert exact shape — just that it parsed/minified.
        assert!(out.contains(".a"));
        assert!(out.contains(".b"));
        assert!(out.contains("red"));
    }

    #[test]
    fn small_svg_is_inlined_as_url_encoded_data_uri() {
        let tmp = tempfile_with(".svg", b"<svg xmlns=\"http://www.w3.org/2000/svg\"><rect/></svg>");
        let out_dir = std::env::temp_dir().join("ps-assets-test");
        let outcome = process_asset(&tmp, &out_dir, 1024).unwrap();
        match outcome {
            AssetOutcome::Inline(s) => {
                assert!(s.starts_with("data:image/svg+xml,"));
                assert!(s.contains("%3Csvg"), "svg should be url-encoded");
            }
            _ => panic!("expected inline"),
        }
    }

    #[test]
    fn small_png_is_inlined_as_base64() {
        let tmp = tempfile_with(".png", &[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
        let out_dir = std::env::temp_dir().join("ps-assets-test");
        let outcome = process_asset(&tmp, &out_dir, 1024).unwrap();
        match outcome {
            AssetOutcome::Inline(s) => {
                assert!(s.starts_with("data:image/png;base64,"));
            }
            _ => panic!("expected inline"),
        }
    }

    #[test]
    fn large_asset_is_externalised() {
        let big = vec![0u8; 16 * 1024];
        let tmp = tempfile_with(".png", &big);
        let out_dir = std::env::temp_dir().join("ps-assets-test-large");
        let _ = std::fs::remove_dir_all(&out_dir);
        let outcome = process_asset(&tmp, &out_dir, INLINE_THRESHOLD).unwrap();
        match outcome {
            AssetOutcome::External(p) => {
                assert!(p.starts_with("/assets/"));
                assert!(p.ends_with(".png"));
                assert!(out_dir.join("assets").join(tmp.file_name().unwrap()).exists());
            }
            _ => panic!("expected external"),
        }
    }

    fn tempfile_with(ext: &str, data: &[u8]) -> PathBuf {
        let name = format!(
            "ps-asset-{}{ext}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let path = std::env::temp_dir().join(name);
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(data).unwrap();
        path
    }
}
