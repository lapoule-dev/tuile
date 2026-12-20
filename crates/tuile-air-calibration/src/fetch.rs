// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Fetching the datasets the owner agreed to, into a cache outside the
//! repository, and reading them back by digest.
//!
//! Each file goes into a directory of its own, `<cache>/<id>/<n>/<name>`,
//! new and empty when it is first fetched. The download is `curl`'s, run
//! with its arguments and no shell; the file is untrusted data — read,
//! never run. A file with a recorded SHA-256 that does not match is
//! refused and removed; a file without one is kept and its digest
//! reported, to be recorded in the manifest.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::manifest::{DataFile, Dataset};

/// One file fetched or found.
#[derive(Debug, Clone, Serialize)]
pub struct Fetched {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    pub bytes: u64,
    pub sha256: String,
    /// `"verified"`, `"unrecorded"` (no digest in the manifest yet).
    pub status: &'static str,
}

/// The SHA-256 of a file, in hex.
pub fn sha256_of(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Where file `index` of `dataset` is kept under `cache`.
pub fn place(cache: &Path, dataset: &Dataset, index: usize, file: &DataFile) -> PathBuf {
    cache
        .join(&dataset.id)
        .join(index.to_string())
        .join(&file.name)
}

/// Refuse a cache inside the repository: raw data never enters it.
pub fn check_cache(cache: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(cache).map_err(|e| format!("{}: {e}", cache.display()))?;
    let cache = cache
        .canonicalize()
        .map_err(|e| format!("{}: {e}", cache.display()))?;
    let repository = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .map_err(|e| e.to_string())?;
    if cache.starts_with(&repository) {
        return Err(format!(
            "{}: inside the repository; the data stays outside it",
            cache.display()
        ));
    }
    Ok(cache)
}

/// A file name the cache may hold: no separators, no leading dot.
fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Fetch every file of `dataset` into `cache` (or find it there).
pub fn fetch(cache: &Path, dataset: &Dataset) -> Result<Vec<Fetched>, String> {
    if dataset.files.is_empty() {
        return Err(format!("{}: no file to fetch", dataset.id));
    }
    let mut out = Vec::new();
    for (i, file) in dataset.files.iter().enumerate() {
        if !plain_name(&file.name) || !file.url.starts_with("https://") {
            return Err(format!(
                "{}: refused file {:?} at {:?}",
                dataset.id, file.name, file.url
            ));
        }
        let path = place(cache, dataset, i, file);
        let dir = path.parent().ok_or("no directory")?;
        if !path.exists() {
            if dir.exists()
                && std::fs::read_dir(dir)
                    .map_err(|e| e.to_string())?
                    .next()
                    .is_some()
            {
                return Err(format!("{}: not empty", dir.display()));
            }
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            let status = Command::new("curl")
                .args([
                    "--fail",
                    "--location",
                    "--silent",
                    "--show-error",
                    "--proto",
                    "=https",
                ])
                .args(["--max-filesize", "600000000", "--output"])
                .arg(&path)
                .arg(&file.url)
                .status()
                .map_err(|e| format!("curl: {e}"))?;
            if !status.success() {
                let _ = std::fs::remove_file(&path);
                return Err(format!("{}: curl failed on {}", dataset.id, file.url));
            }
        }
        let sha = sha256_of(&path)?;
        let status = if file.sha256.is_empty() {
            "unrecorded"
        } else if file.sha256 == sha {
            "verified"
        } else {
            let _ = std::fs::remove_file(&path);
            return Err(format!(
                "{}/{}: SHA-256 {sha}, the manifest records {}",
                dataset.id, file.name, file.sha256
            ));
        };
        let bytes = std::fs::metadata(&path).map_err(|e| e.to_string())?.len();
        out.push(Fetched {
            id: dataset.id.clone(),
            name: file.name.clone(),
            path,
            bytes,
            sha256: sha,
            status,
        });
    }
    Ok(out)
}

/// The path of a file already fetched, its digest checked against the
/// manifest: what `derive` and `fit` read.
pub fn verified(cache: &Path, dataset: &Dataset, name: &str) -> Result<PathBuf, String> {
    let (i, file) = dataset
        .files
        .iter()
        .enumerate()
        .find(|(_, f)| f.name == name)
        .ok_or_else(|| format!("{}: no file {name}", dataset.id))?;
    let path = place(cache, dataset, i, file);
    let sha = sha256_of(&path)?;
    if file.sha256.len() != 64 || sha != file.sha256 {
        return Err(format!(
            "{}/{name}: digest {sha} against the manifest's {:?}",
            dataset.id, file.sha256
        ));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_caches_are_held() {
        assert!(plain_name("a_b-1.7z"));
        assert!(!plain_name("../x"));
        assert!(!plain_name(".hidden"));
        assert!(!plain_name("a/b"));
        let inside = Path::new(env!("CARGO_MANIFEST_DIR")).join("target-cache-test");
        assert!(check_cache(&inside).is_err());
        let _ = std::fs::remove_dir(&inside);
    }
}
