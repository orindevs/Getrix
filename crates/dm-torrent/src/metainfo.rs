//! Validate v1 layout before handing file names to an engine.
//! This is not a filesystem sandbox; the caller must prevent symlink races.
use crate::{
    security::{parse_bencode, parse_bencode_with_info, validate_component, Value},
    TorrentError,
};
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, BTreeSet};
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileInfo {
    pub path: Vec<String>,
    pub length: u64,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Metainfo {
    pub name: String,
    pub piece_length: u64,
    pub pieces: Vec<[u8; 20]>,
    pub total_size: u64,
    pub files: Vec<FileInfo>,
}
/// Max files a fresh torrent add will pre-create. Metainfo may
/// declare up to 100k files; pre-creating all of them is an inode
/// exhaustion vector, so fresh prepares are capped lower and also
/// checked against free space/inodes (Medium-7).
pub const MAX_PREPARE_FILES: usize = 50_000;

/// Check a fresh prepare against destination capacity before any
/// file is created or pre-sized: selected file count, declared
/// bytes vs free space, and files+directories vs free inodes.
/// `None` capacity means "unknown on this platform" and skips that
/// leg (the count cap still applies).
pub fn check_prepare_fits(
    layout: &Metainfo,
    selected: Option<&[bool]>,
    free_bytes: Option<u64>,
    free_inodes: Option<u64>,
) -> Result<(), TorrentError> {
    let mut files = 0usize;
    let mut bytes = 0u64;
    let mut dirs = std::collections::BTreeSet::new();
    for (index, info) in layout.files.iter().enumerate() {
        if selected.is_some_and(|sel| !sel.get(index).copied().unwrap_or(false)) {
            continue;
        }
        files += 1;
        bytes = bytes
            .checked_add(info.length)
            .ok_or_else(|| bad("torrent size overflow"))?;
        for n in 1..info.path.len() {
            dirs.insert(info.path[..n].join("/"));
        }
    }
    if files > MAX_PREPARE_FILES {
        return Err(bad(
            "this torrent has too many files to add safely; select fewer files",
        ));
    }
    if let Some(free) = free_bytes {
        if bytes > free {
            return Err(TorrentError::Failed(format!(
                "not enough free space for this torrent: it needs {} but only {} is free",
                bytes, free
            )));
        }
    }
    if let Some(free) = free_inodes {
        // Keep a small reserve so the torrent cannot take the
        // volume's last inodes.
        let need = (files + dirs.len()) as u64;
        if need > 0 && need.saturating_add(1024) > free {
            return Err(TorrentError::Failed(
                "not enough free file slots (inodes) on this drive for this torrent".into(),
            ));
        }
    }
    Ok(())
}

fn bad(s: &str) -> TorrentError {
    TorrentError::Rejected(s.into())
}
fn dict<'a>(v: &'a Value<'a>) -> Result<&'a [(&'a [u8], Value<'a>)], TorrentError> {
    match v {
        Value::Dict(d) => Ok(d),
        _ => Err(bad("expected dictionary")),
    }
}
fn field<'a>(d: &'a [(&'a [u8], Value<'a>)], k: &[u8]) -> Option<&'a Value<'a>> {
    d.iter().find(|(key, _)| *key == k).map(|(_, v)| v)
}
fn required<'a>(d: &'a [(&'a [u8], Value<'a>)], k: &[u8]) -> Result<&'a Value<'a>, TorrentError> {
    field(d, k).ok_or_else(|| bad("missing required torrent field"))
}
fn bytes<'a>(v: &'a Value<'a>) -> Result<&'a [u8], TorrentError> {
    match v {
        Value::Bytes(v) => Ok(v),
        _ => Err(bad("expected bytes")),
    }
}
fn uint(v: &Value<'_>) -> Result<u64, TorrentError> {
    match v {
        Value::Integer(n) if *n >= 0 => Ok(*n as u64),
        _ => Err(bad("expected nonnegative integer")),
    }
}
fn component(v: &Value<'_>) -> Result<String, TorrentError> {
    let name = std::str::from_utf8(bytes(v)?).map_err(|_| bad("path must be UTF-8"))?;
    validate_component(name)?;
    Ok(name.into())
}
fn reject_links(d: &[(&[u8], Value<'_>)]) -> Result<(), TorrentError> {
    // BEP 47 defines non-ordinary entries (including symlinks, padding,
    // hidden and executable files). Treat every nonempty attribute set as
    // unsupported instead of accidentally interpreting a special entry as a
    // regular writable file; reject unknown extensions too.
    if let Some(a) = field(d, b"attr") {
        if !bytes(a)?.is_empty() {
            return Err(bad("special file attributes unsupported"));
        }
    }
    if field(d, b"symlink path").is_some() {
        return Err(bad("symlinks unsupported"));
    }
    Ok(())
}
pub fn validate(data: &[u8]) -> Result<Metainfo, TorrentError> {
    validate_root(parse_bencode(data)?)
}
/// Validate v1 metadata and hash the exact original bencoded info dictionary.
/// This does not contact any peer, tracker, or filesystem.
pub fn validate_with_infohash(data: &[u8]) -> Result<(Metainfo, [u8; 20]), TorrentError> {
    let (root, info) = parse_bencode_with_info(data)?;
    let meta = validate_root(root)?;
    Ok((meta, Sha1::digest(info).into()))
}
fn validate_root(root: Value<'_>) -> Result<Metainfo, TorrentError> {
    let info = dict(required(dict(&root)?, b"info")?)?;
    if field(info, b"meta version").is_some() || field(info, b"file tree").is_some() {
        return Err(bad("v2 torrent unsupported"));
    }
    reject_links(info)?;
    let name = component(required(info, b"name")?)?;
    if field(info, b"name.utf-8").is_some() {
        return Err(bad("alternate names unsupported"));
    }
    let piece_length = uint(required(info, b"piece length")?)?;
    // Sanity bounds (C19): real torrents use 16 KiB..=64 MiB pieces.
    // An unbounded piece length lets one piece declare an exabyte
    // file that storage then pre-creates at full length.
    if !(16 * 1024..=64 * 1024 * 1024).contains(&piece_length) {
        return Err(bad("piece length out of supported range"));
    }
    let raw = bytes(required(info, b"pieces")?)?;
    if raw.len() % 20 != 0 {
        return Err(bad("invalid piece hashes"));
    }
    let pieces = raw.as_chunks::<20>().0.to_vec();
    let mut files = Vec::new();
    match (field(info, b"length"), field(info, b"files")) {
        (Some(n), None) => files.push(FileInfo {
            path: vec![name.clone()],
            length: uint(n)?,
        }),
        (None, Some(Value::List(entries))) if !entries.is_empty() && entries.len() <= 100_000 => {
            for entry in entries {
                let entry = dict(entry)?;
                reject_links(entry)?;
                if field(entry, b"path.utf-8").is_some() {
                    return Err(bad("alternate paths unsupported"));
                }
                let parts = match required(entry, b"path")? {
                    Value::List(p) if !p.is_empty() && p.len() <= 128 => p,
                    _ => return Err(bad("invalid torrent path")),
                };
                let mut path = vec![name.clone()];
                for part in parts {
                    path.push(component(part)?);
                }
                files.push(FileInfo {
                    path,
                    length: uint(required(entry, b"length")?)?,
                });
            }
        }
        _ => return Err(bad("invalid single/multifile layout")),
    }
    // Intern prefixes by node id rather than cloning every ancestor path.
    // Check file/directory conflicts during the same traversal: a file may
    // be encountered either before or after an existing descendant. This
    // avoids repeatedly comparing all prefix slices of every deep path.
    // Case/Unicode aliasing is rejected via a folded key (C23):
    // NFC/NFD twins, Kelvin-sign and Turkish-i folds, and common
    // Latin decompositions collide here before any file is created.
    // This is not a storage confinement mechanism.
    let mut spellings = BTreeMap::<(usize, String), (usize, String)>::new();
    let mut file_nodes = BTreeSet::<usize>::new();
    let mut parents_with_children = BTreeSet::<usize>::new();
    let mut next_node = 1usize;
    let mut total_size = 0u64;
    for f in &files {
        total_size = total_size
            .checked_add(f.length)
            .ok_or_else(|| bad("total size overflow"))?;
        let mut parent = 0usize;
        for component in &f.path {
            if file_nodes.contains(&parent) {
                return Err(bad("file/directory conflict"));
            }
            let key = (parent, crate::security::fold_component(component));
            parent = if let Some((node, previous)) = spellings.get(&key) {
                if previous != component {
                    return Err(bad("case-aliased path components"));
                }
                *node
            } else {
                let node = next_node;
                next_node = next_node
                    .checked_add(1)
                    .ok_or_else(|| bad("too many path components"))?;
                parents_with_children.insert(parent);
                spellings.insert(key, (node, component.clone()));
                node
            };
        }
        if parents_with_children.contains(&parent) {
            return Err(bad("file/directory conflict"));
        }
        if !file_nodes.insert(parent) {
            return Err(bad("duplicate file path"));
        }
    }
    if total_size.div_ceil(piece_length) != pieces.len() as u64 {
        return Err(bad("piece count mismatch"));
    }
    // Absolute total bound (C19): with the piece-length cap and the
    // 10 MiB metainfo cap this is already implied, but state it so a
    // future cap change cannot silently re-open exabyte layouts.
    if total_size > 64 * 1024 * 1024 * 1024 * 1024 {
        return Err(bad("total size exceeds supported limit"));
    }
    Ok(Metainfo {
        name,
        piece_length,
        pieces,
        total_size,
        files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn torrent(name: &str, piece_length: u64, files: &[(&[&str], u64)]) -> Vec<u8> {
        // Minimal bencode builder for layout tests.
        fn bytes(out: &mut Vec<u8>, value: &[u8]) {
            out.extend_from_slice(value.len().to_string().as_bytes());
            out.push(b':');
            out.extend_from_slice(value);
        }
        let total: u64 = files.iter().map(|(_, len)| len).sum();
        let pieces = total.div_ceil(piece_length.max(1)) as usize;
        let mut info = Vec::new();
        info.extend_from_slice(b"d5:filesl");
        for (path, len) in files {
            info.extend_from_slice(b"d6:lengthi");
            info.extend_from_slice(len.to_string().as_bytes());
            info.extend_from_slice(b"e4:pathl");
            for part in *path {
                bytes(&mut info, part.as_bytes());
            }
            info.extend_from_slice(b"ee");
        }
        info.extend_from_slice(b"e4:name");
        bytes(&mut info, name.as_bytes());
        info.extend_from_slice(b"12:piece lengthi");
        info.extend_from_slice(piece_length.to_string().as_bytes());
        info.extend_from_slice(b"e6:pieces");
        bytes(&mut info, &vec![0u8; pieces * 20]);
        info.push(b'e');
        let mut root = b"d4:info".to_vec();
        root.extend_from_slice(&info);
        root.push(b'e');
        root
    }

    #[test]
    fn prepare_fits_checks_space_and_count() {
        let layout = Metainfo {
            name: "root".into(),
            piece_length: 16 * 1024,
            pieces: vec![[0; 20]],
            total_size: 100,
            files: vec![FileInfo {
                path: vec!["root".into(), "a.bin".into()],
                length: 100,
            }],
        };
        assert!(check_prepare_fits(&layout, None, Some(100), Some(10_000)).is_ok());
        assert!(check_prepare_fits(&layout, None, Some(99), Some(10_000)).is_err());
        assert!(check_prepare_fits(&layout, None, Some(100), Some(100)).is_err());
        assert!(check_prepare_fits(&layout, Some(&[false]), Some(0), Some(0)).is_ok());
        let many = Metainfo {
            files: (0..=MAX_PREPARE_FILES)
                .map(|i| FileInfo {
                    path: vec!["root".into(), format!("f{i}")],
                    length: 0,
                })
                .collect(),
            ..layout.clone()
        };
        assert!(check_prepare_fits(&many, None, None, None).is_err());
    }

    #[test]
    fn piece_length_bounds() {
        let ok = torrent("root", 16 * 1024, &[(&["a.bin"], 100)]);
        assert!(validate(&ok).is_ok());
        let huge = torrent("root", 1 << 40, &[(&["a.bin"], 1 << 40)]);
        assert!(validate(&huge).is_err());
        let tiny = torrent("root", 512, &[(&["a.bin"], 100)]);
        assert!(validate(&tiny).is_err());
    }

    #[test]
    fn unicode_alias_paths_rejected() {
        // NFC vs NFD twins.
        let data = torrent(
            "root",
            16 * 1024,
            &[(&["caf\u{e9}.txt"], 1), (&["cafe\u{301}.txt"], 1)],
        );
        assert!(validate(&data).is_err());
        // Kelvin sign vs k.
        let data = torrent(
            "root",
            16 * 1024,
            &[(&["\u{212a}elvin.txt"], 1), (&["kelvin.txt"], 1)],
        );
        assert!(validate(&data).is_err());
        // Distinct names still pass.
        let data = torrent("root", 16 * 1024, &[(&["a.txt"], 1), (&["b.txt"], 1)]);
        assert!(validate(&data).is_ok());
    }
}
