//! Compatibility helpers for lsp-types 0.97 (`Uri` replaced `Url`).
//!
//! Keeps the historical `Url` name as a type alias so call sites stay readable,
//! and restores the small constructor/path API the ALS previously relied on.

use std::path::{Path, PathBuf};
use std::str::FromStr;

pub type Url = lsp_types::Uri;

pub fn parse(s: &str) -> Result<Url, String> {
    Url::from_str(s).map_err(|e| e.to_string())
}

pub fn from_file_path(path: &Path) -> Result<Url, ()> {
    path_to_url(path).ok_or(())
}

pub fn from_directory_path(path: &Path) -> Result<Url, ()> {
    path_to_url(path).ok_or(())
}

pub fn path_to_url(path: &Path) -> Option<Url> {
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    // Absolute Unix paths begin with `/`, so `file://` + path yields `file:///...`.
    let s = format!("file://{}", path.to_string_lossy());
    Url::from_str(&s).ok()
}

pub fn to_file_path(uri: &Url) -> Result<PathBuf, ()> {
    let s = uri.as_str();
    let rest = s.strip_prefix("file://").ok_or(())?;
    let path = if rest.starts_with('/') {
        rest
    } else if let Some(idx) = rest.find('/') {
        &rest[idx..]
    } else {
        return Err(());
    };
    // Percent-decoding is intentionally minimal; ALS workspace paths are local ASCII.
    Ok(PathBuf::from(path))
}

pub fn path_str(uri: &Url) -> &str {
    uri.path().as_str()
}

pub fn scheme_str(uri: &Url) -> &str {
    uri.scheme().map(|s| s.as_str()).unwrap_or("")
}

pub fn authority_str(uri: &Url) -> String {
    uri.authority()
        .map(|a| a.as_str().to_string())
        .unwrap_or_default()
}

/// Extension methods mirroring the old `lsp_types::Url` helpers.
pub trait UriExt {
    fn to_file_path(&self) -> Result<PathBuf, ()>;
}

impl UriExt for lsp_types::Uri {
    fn to_file_path(&self) -> Result<PathBuf, ()> {
        to_file_path(self)
    }
}
