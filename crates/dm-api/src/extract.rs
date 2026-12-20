//! One-shot ZIP extraction for the `auto_extract` completion hook.
//!
//! The archive is always kept; entries unpack into a fresh sibling
//! folder named after the archive (`report.zip` → `report/`, or
//! `report-1/` when that already exists). A04: extraction never
//! writes into a pre-existing directory, never truncates an existing
//! file (`create_new`), skips symlink entries, rejects duplicate
//! entry paths, and caps entry count / total uncompressed size so a
//! zip bomb aborts before writing.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

const MAX_ENTRIES: usize = 20_000;
const MAX_TOTAL_BYTES: u64 = 20 * 1024 * 1024 * 1024;

/// Extracts `zip_path` into a fresh sibling folder. Returns the folder.
pub fn extract_zip(zip_path: &Path) -> Result<PathBuf, String> {
    let file = File::open(zip_path).map_err(|e| format!("open archive: {e}"))?;
    let archive_len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("read archive: {e}"))?;
    if archive.len() > MAX_ENTRIES {
        return Err(format!(
            "archive has too many entries ({} > {MAX_ENTRIES})",
            archive.len()
        ));
    }
    // Pre-scan metadata before writing anything: total size cap,
    // duplicate paths, and entry-name sanity.
    let mut total: u64 = 0;
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for i in 0..archive.len() {
        let entry = archive.by_index(i).map_err(|e| format!("entry {i}: {e}"))?;
        if entry.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000) {
            continue; // symlink entry: skipped at write time too
        }
        let Some(rel) = entry.enclosed_name() else {
            continue;
        };
        // Backslash/colon are separators/ADS on Windows even though
        // the zip spec uses forward slashes.
        let entry_name = entry
            .name()
            .map_err(|e| format!("entry name: {e}"))?
            .into_owned();
        if entry_name.contains('\\') || entry_name.contains(':') {
            return Err(format!("unsafe entry name: {entry_name}"));
        }
        if !entry.is_dir() {
            if !seen.insert(rel.to_path_buf()) {
                return Err(format!("duplicate entry path: {}", rel.display()));
            }
            total = total.saturating_add(entry.size());
            if total > MAX_TOTAL_BYTES {
                return Err("archive uncompressed size exceeds cap".into());
            }
        }
    }
    // Ratio guard against classic bombs, generous for legit archives.
    if archive_len > 0 && total > archive_len.saturating_mul(200).saturating_add(8 << 20) {
        return Err("archive compression ratio exceeds cap".into());
    }

    // Fresh, exclusively-created destination (never a pre-existing dir
    // that may contain planted symlinks/files).
    let base = zip_path.with_extension("");
    let mut dest = None;
    for n in 0..1000 {
        let candidate = if n == 0 {
            base.clone()
        } else {
            let mut os = base.clone().into_os_string();
            os.push(format!("-{n}"));
            PathBuf::from(os)
        };
        match fs::create_dir(&candidate) {
            Ok(()) => {
                dest = Some(candidate);
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("create folder: {e}")),
        }
    }
    let dest = dest.ok_or_else(|| "no free extraction folder name".to_string())?;

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| format!("entry {i}: {e}"))?;
        let Some(rel) = entry.enclosed_name() else {
            continue;
        };
        if entry.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000) {
            continue;
        }
        let out = dest.join(rel);
        if entry.is_dir() {
            fs::create_dir_all(&out).map_err(|e| format!("create folder: {e}"))?;
        } else {
            if let Some(parent) = out.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("create folder: {e}"))?;
                // No symlink components between dest and the file.
                let mut cur = dest.clone();
                if let Ok(rel_parent) = parent.strip_prefix(&dest) {
                    for comp in rel_parent.components() {
                        cur.push(comp);
                        let meta = fs::symlink_metadata(&cur)
                            .map_err(|e| format!("inspect folder: {e}"))?;
                        if meta.file_type().is_symlink() || !meta.is_dir() {
                            return Err("unsafe path component in archive".into());
                        }
                    }
                }
            }
            // create_new: never truncate/overwrite an existing file.
            let mut out_file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&out)
                .map_err(|e| format!("create file: {e}"))?;
            io::copy(&mut entry, &mut out_file).map_err(|e| format!("write file: {e}"))?;
        }
    }
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn make_zip(dir: &Path, entries: &[(&str, &[u8])]) -> PathBuf {
        let path = dir.join("archive.zip");
        let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        for (name, data) in entries {
            writer.start_file(*name, opts).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
        path
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "getrix-extract-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn extract_never_overwrites_preexisting_dir() {
        let dir = temp_dir("overwrite");
        // Pre-existing sibling folder with a file the zip also has.
        let existing = dir.join("archive");
        fs::create_dir_all(&existing).unwrap();
        fs::write(existing.join("keep.txt"), b"original").unwrap();
        let zip = make_zip(&dir, &[("keep.txt", b"attacker"), ("new.txt", b"new")]);
        let dest = extract_zip(&zip).unwrap();
        assert_ne!(dest, existing);
        assert_eq!(fs::read(existing.join("keep.txt")).unwrap(), b"original");
        assert_eq!(fs::read(dest.join("new.txt")).unwrap(), b"new");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn extract_skips_traversal_entries() {
        let dir = temp_dir("traversal");
        let zip = make_zip(&dir, &[("../evil.txt", b"evil"), ("ok.txt", b"ok")]);
        let dest = extract_zip(&zip).unwrap();
        assert!(!dir.join("evil.txt").exists());
        assert_eq!(fs::read(dest.join("ok.txt")).unwrap(), b"ok");
        let _ = fs::remove_dir_all(&dir);
    }
}
