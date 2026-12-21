//! What to copy to the user-visible destination when a download
//! completes on Android (SAF picked folder or MediaStore
//! `Download/Getrix`; the copy itself is Kotlin `PublishDownload`).
//!
//! Pure filesystem planning, compiled on every platform so it is
//! unit-testable on the host: a single finished file publishes as-is,
//! a finished directory (multi-file torrent) publishes every regular
//! file under it with its relative sub-folder preserved, and a media
//! file also publishes its same-stem sidecars (subtitles/thumbnail
//! yt-dlp wrote next to it). Symlinks are never followed — a torrent
//! payload must not be able to publish files outside its own tree.

use std::path::{Path, PathBuf};

/// Hard cap so a pathological torrent tree cannot queue an unbounded
/// copy burst; anything past the cap stays in the app folder.
pub const MAX_PUBLISH_FILES: usize = 1000;

/// Sidecar extensions yt-dlp may write next to a media file.
const SIDECAR_EXTS: &[&str] = &[
    "srt", "vtt", "ass", "ssa", "sbv", "ttml", "jpg", "jpeg", "png", "webp",
];

/// One file to publish: absolute source + relative sub-folder inside
/// the destination ("" = destination root, "/" separated).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishTarget {
    pub source: PathBuf,
    pub relative_dir: String,
}

/// Plan for a completed download root (file or directory).
pub fn publish_targets(root: &Path) -> Vec<PublishTarget> {
    let Ok(meta) = std::fs::symlink_metadata(root) else {
        return Vec::new();
    };
    if meta.file_type().is_symlink() {
        return Vec::new();
    }
    if meta.is_file() {
        let mut out = vec![PublishTarget {
            source: root.to_path_buf(),
            relative_dir: String::new(),
        }];
        out.extend(sidecars(root));
        return out;
    }
    if !meta.is_dir() {
        return Vec::new();
    }
    let root_name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut out = Vec::new();
    // Iterative walk, sorted per directory for a stable order.
    let mut stack: Vec<PathBuf> = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        // Push sub-dirs reversed so pop() visits them in sorted order;
        // files are collected in sorted order within each directory.
        let mut subdirs = Vec::new();
        for path in paths {
            if out.len() >= MAX_PUBLISH_FILES {
                return out;
            }
            let Ok(m) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if m.file_type().is_symlink() {
                continue;
            }
            if m.is_dir() {
                subdirs.push(path);
            } else if m.is_file() {
                let rel = path
                    .parent()
                    .and_then(|p| p.strip_prefix(root).ok())
                    .map(|p| {
                        p.components()
                            .map(|c| c.as_os_str().to_string_lossy().into_owned())
                            .collect::<Vec<_>>()
                            .join("/")
                    })
                    .unwrap_or_default();
                let relative_dir = if rel.is_empty() {
                    root_name.clone()
                } else {
                    format!("{root_name}/{rel}")
                };
                out.push(PublishTarget {
                    source: path,
                    relative_dir,
                });
            }
        }
        for dir in subdirs.into_iter().rev() {
            stack.push(dir);
        }
    }
    out
}

/// Same-stem subtitle/thumbnail files next to a media file
/// (`movie.en.srt` counts: yt-dlp names subs `<stem>.<lang>.<ext>`).
fn sidecars(file: &Path) -> Vec<PublishTarget> {
    let (Some(parent), Some(stem)) = (
        file.parent(),
        file.file_stem().map(|s| s.to_string_lossy().into_owned()),
    ) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut out: Vec<PublishTarget> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p != file)
        .filter(|p| {
            let ext = p
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if !SIDECAR_EXTS.contains(&ext.as_str()) {
                return false;
            }
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            // "<stem>.<ext>" or "<stem>.<lang>.<ext>", never a longer
            // stem that merely shares a prefix ("movie2.srt").
            name.strip_prefix(&stem)
                .is_some_and(|rest| rest.starts_with('.'))
        })
        .filter(|p| {
            std::fs::symlink_metadata(p)
                .is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
        })
        .map(|source| PublishTarget {
            source,
            relative_dir: String::new(),
        })
        .collect();
    out.sort_by(|a, b| a.source.cmp(&b.source));
    out
}

/// Parse Kotlin `PublishDownload.publishJson`'s reply. Returns
/// `(ok, published_uri, destination, error)`; malformed replies are a
/// publish failure, never a panic.
pub fn parse_publish_result(text: &str) -> (bool, Option<String>, Option<String>, Option<String>) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else {
        return (false, None, None, Some("unreadable publish reply".into()));
    };
    let s = |key: &str| {
        v.get(key)
            .and_then(|x| x.as_str())
            .filter(|x| !x.is_empty())
            .map(str::to_owned)
    };
    (
        v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false),
        s("uri"),
        s("destination"),
        s("error"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "getrix-publish-plan-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn single_file_with_sidecars() {
        let dir = temp_dir("single");
        let movie = dir.join("movie.mp4");
        std::fs::write(&movie, b"x").unwrap();
        std::fs::write(dir.join("movie.en.srt"), b"x").unwrap();
        std::fs::write(dir.join("movie.jpg"), b"x").unwrap();
        std::fs::write(dir.join("movie2.srt"), b"x").unwrap();
        std::fs::write(dir.join("other.mp4"), b"x").unwrap();
        let targets = publish_targets(&movie);
        let names: Vec<String> = targets
            .iter()
            .map(|t| t.source.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["movie.mp4", "movie.en.srt", "movie.jpg"]);
        assert!(targets.iter().all(|t| t.relative_dir.is_empty()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn directory_preserves_relative_folders() {
        let dir = temp_dir("tree");
        let root = dir.join("Album");
        std::fs::create_dir_all(root.join("Disc 1")).unwrap();
        std::fs::write(root.join("cover.jpg"), b"x").unwrap();
        std::fs::write(root.join("Disc 1/01.flac"), b"x").unwrap();
        std::fs::write(root.join("Disc 1/02.flac"), b"x").unwrap();
        let targets = publish_targets(&root);
        let got: Vec<(String, String)> = targets
            .iter()
            .map(|t| {
                (
                    t.source.file_name().unwrap().to_string_lossy().into_owned(),
                    t.relative_dir.clone(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                ("cover.jpg".into(), "Album".into()),
                ("01.flac".into(), "Album/Disc 1".into()),
                ("02.flac".into(), "Album/Disc 1".into()),
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_root_publishes_nothing() {
        assert!(publish_targets(Path::new("/nonexistent/getrix/nope.mp4")).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_not_followed() {
        let dir = temp_dir("links");
        let outside = dir.join("outside.txt");
        std::fs::write(&outside, b"secret").unwrap();
        let root = dir.join("Torrent");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("real.txt"), b"x").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link.txt")).unwrap();
        let targets = publish_targets(&root);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].source.file_name().unwrap(), "real.txt");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_publish_result_shapes() {
        let (ok, uri, dest, err) = parse_publish_result(
            r#"{"ok":true,"uri":"content://media/external/video/1","destination":"Downloads/Getrix","fallback":false,"error":null}"#,
        );
        assert!(ok);
        assert_eq!(uri.as_deref(), Some("content://media/external/video/1"));
        assert_eq!(dest.as_deref(), Some("Downloads/Getrix"));
        assert_eq!(err, None);

        let (ok, uri, _, err) =
            parse_publish_result(r#"{"ok":false,"uri":null,"error":"revoked"}"#);
        assert!(!ok && uri.is_none());
        assert_eq!(err.as_deref(), Some("revoked"));

        let (ok, _, _, err) = parse_publish_result("not json");
        assert!(!ok && err.is_some());
    }
}
