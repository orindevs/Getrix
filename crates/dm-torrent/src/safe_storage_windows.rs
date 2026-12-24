//! Windows torrent storage, not yet tested on a real Windows filesystem.
//! Every untrusted component is opened relative to a pinned directory handle;
//! reparse points and multiple-link files are refused on their opened handles.
//! As on Linux, the owner accepts races by a local attacker with the same UID.
use crate::{metainfo::Metainfo, security::validate_component, TorrentError};
use fs_at::{OpenOptions, OpenOptionsWriteMode};
use std::{
    collections::HashSet,
    fs::File,
    os::windows::{
        ffi::OsStrExt,
        fs::{FileExt, OpenOptionsExt},
    },
    path::{Component, Path, PathBuf},
};

const REPARSE: u64 = 0x400; // FILE_ATTRIBUTE_REPARSE_POINT
const OPEN_REPARSE: u32 = 0x0020_0000; // FILE_FLAG_OPEN_REPARSE_POINT
const BACKUP_SEMANTICS: u32 = 0x0200_0000; // FILE_FLAG_BACKUP_SEMANTICS
/// Free bytes on the volume holding `path` (GetDiskFreeSpaceExW).
fn free_bytes_of(path: &Path) -> Option<u64> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(
            directory: *const u16,
            free_available: *mut u64,
            total: *mut u64,
            total_free: *mut u64,
        ) -> i32;
    }
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut available: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(available)
}

fn fail(e: impl std::fmt::Display) -> TorrentError {
    TorrentError::Failed(e.to_string())
}
fn reject(s: &str) -> TorrentError {
    TorrentError::Rejected(s.to_owned())
}

fn check_dir(file: &File) -> Result<(), TorrentError> {
    let info = winapi_util::file::information(file)
        .map_err(|e| fail(format!("query torrent directory: {e}")))?;
    if info.file_attributes() & REPARSE != 0
        || !file
            .metadata()
            .map_err(|e| fail(format!("query torrent directory: {e}")))?
            .is_dir()
    {
        return Err(reject("torrent directory must be a non-reparse directory"));
    }
    Ok(())
}
fn check_file(file: &File) -> Result<(), TorrentError> {
    let info = winapi_util::file::information(file)
        .map_err(|e| fail(format!("query torrent file: {e}")))?;
    if info.file_attributes() & REPARSE != 0
        || info.number_of_links() != 1
        || !file
            .metadata()
            .map_err(|e| fail(format!("query torrent file: {e}")))?
            .is_file()
    {
        return Err(reject(
            "torrent file must be regular, non-reparse, and have exactly one hard link",
        ));
    }
    Ok(())
}
fn child_dir(parent: &File, name: &std::ffi::OsStr) -> Result<File, TorrentError> {
    let file = OpenOptions::default()
        .read(true)
        .follow(false)
        .open_dir_at(parent, name)
        .map_err(|e| fail(format!("open directory {:?}: {e}", name)))?;
    check_dir(&file)?;
    Ok(file)
}
fn create_dir(parent: &File, name: &std::ffi::OsStr) -> Result<File, TorrentError> {
    // W15: fs_at's mkdir_at handle is opened with
    // DELETE|FILE_LIST_DIRECTORY|FILE_TRAVERSE|FILE_WRITE_ATTRIBUTES
    // (and ignores desired_access overrides), so it lacks
    // FILE_READ_ATTRIBUTES and GetFileInformationByHandle/metadata on
    // it fails with ERROR_ACCESS_DENIED (os error 5). Reopen the new
    // directory relative to the pinned parent -- mirroring the Linux
    // mkdirat+open sequence -- while holding the mkdir handle, and
    // validate the reopened (read-attributes) handle instead. The
    // reopen refuses reparse points (child_dir), so a swapped-in link
    // is still rejected; a same-user directory swap is the accepted
    // race documented at the top of this file.
    let _created = OpenOptions::default()
        .follow(false)
        .mkdir_at(parent, name)
        .map_err(|e| fail(format!("create directory {:?}: {e}", name)))?;
    child_dir(parent, name)
}

#[derive(Default)]
struct RemovalProgress {
    files: HashSet<usize>,
    dirs: HashSet<String>,
    root_removed: bool,
}

/// Filesystem identity of an already opened torrent root (parity
/// with the Linux `RootIdentity`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RootIdentity {
    pub volume_serial: u64,
    pub file_index: u64,
}

pub struct SafeFiles {
    root: File,
    parent: File,
    root_name: std::ffi::OsString,
    layout: Metainfo,
    recovery_removal: bool,
    removal: std::sync::Mutex<RemovalProgress>,
}
impl SafeFiles {
    /// `resume` is only valid for a previously recorded job; provenance must
    /// be established by the caller, not by the directory name.
    pub fn open(path: &Path, layout: Metainfo, resume: bool) -> Result<Self, TorrentError> {
        Self::open_inner(path, layout, resume, true, None)
    }

    /// Open preparing only `selected` files (C19 parity with Linux).
    pub fn open_selected(
        path: &Path,
        layout: Metainfo,
        resume: bool,
        selected: &[bool],
    ) -> Result<Self, TorrentError> {
        Self::open_inner(path, layout, resume, true, Some(selected))
    }

    /// Open an existing root without creating/resizing files, only
    /// for an explicit recorded deletion intent (C22 parity).
    pub fn open_for_removal(
        path: &Path,
        layout: Metainfo,
        expected: RootIdentity,
    ) -> Result<Self, TorrentError> {
        let mut files = Self::open_inner(path, layout, true, false, None)?;
        if files.root_identity()? != expected {
            return Err(reject("torrent root identity changed"));
        }
        files.recovery_removal = true;
        Ok(files)
    }

    pub fn root_identity(&self) -> Result<RootIdentity, TorrentError> {
        let info = winapi_util::file::information(&self.root).map_err(fail)?;
        Ok(RootIdentity {
            volume_serial: info.volume_serial_number(),
            file_index: info.file_index(),
        })
    }

    fn open_inner(
        path: &Path,
        layout: Metainfo,
        resume: bool,
        prepare: bool,
        selected: Option<&[bool]>,
    ) -> Result<Self, TorrentError> {
        if layout.files.is_empty() {
            return Err(reject("empty file layout"));
        }
        for file in &layout.files {
            if file.path.is_empty() {
                return Err(reject("empty file path"));
            }
            for part in &file.path {
                validate_component(part)?;
            }
        }
        if !path.is_absolute() {
            return Err(reject("destination must be an absolute Windows path"));
        }
        let mut parts = path.components();
        let prefix = match parts.next() {
            Some(Component::Prefix(p)) => p.as_os_str(),
            _ => return Err(reject("invalid Windows destination")),
        };
        if !matches!(parts.next(), Some(Component::RootDir)) {
            return Err(reject("invalid Windows destination root"));
        }
        let mut root_path = PathBuf::from(prefix);
        root_path.push("\\");
        let anchor = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE)
            .open(&root_path)
            .map_err(|e| {
                fail(format!(
                    "open destination root {}: {e}",
                    root_path.display()
                ))
            })?;
        check_dir(&anchor)?;
        let mut names = Vec::new();
        for component in parts {
            match component {
                Component::Normal(n) => names.push(n),
                Component::CurDir => (),
                _ => return Err(reject("invalid Windows destination path")),
            }
        }
        let name = names
            .pop()
            .ok_or_else(|| reject("missing destination folder"))?;
        let mut parent = anchor;
        for name in names {
            parent = child_dir(&parent, name)?;
        }
        let root_name = name.to_os_string();
        let root = if resume {
            child_dir(&parent, name)?
        } else {
            create_dir(&parent, name)?
        };
        let this = Self {
            root,
            parent,
            root_name,
            layout,
            recovery_removal: false,
            removal: std::sync::Mutex::new(RemovalProgress::default()),
        };
        if prepare {
            if !resume {
                crate::metainfo::check_prepare_fits(
                    &this.layout,
                    selected,
                    free_bytes_of(path),
                    None,
                )?;
            }
            this.prepare(resume, selected)?;
        }
        Ok(this)
    }
    fn parent_for(&self, parts: &[String]) -> Result<File, TorrentError> {
        let mut parent = self.root.try_clone().map_err(fail)?;
        for part in parts {
            parent = child_dir(&parent, part.as_ref())?;
        }
        Ok(parent)
    }
    fn prepare(&self, resume: bool, selected: Option<&[bool]>) -> Result<(), TorrentError> {
        let mut created = HashSet::new();
        for (index, info) in self.layout.files.iter().enumerate() {
            if selected.is_some_and(|sel| !sel.get(index).copied().unwrap_or(false)) {
                continue;
            }
            let mut parent = self.root.try_clone().map_err(fail)?;
            let mut prefix = Vec::new();
            for name in &info.path[..info.path.len() - 1] {
                prefix.push(name.clone());
                if created.insert(prefix.clone()) {
                    match create_dir(&parent, name.as_ref()) {
                        Ok(dir) => {
                            parent = dir;
                            continue;
                        }
                        Err(TorrentError::Failed(_)) if resume => (),
                        Err(e) => return Err(e),
                    }
                }
                parent = child_dir(&parent, name.as_ref())?;
            }
            let mut options = OpenOptions::default();
            options
                .read(true)
                .write(OpenOptionsWriteMode::Write)
                .follow(false);
            if resume {
                options.create(true);
            } else {
                options.create_new(true);
            }
            let file = options
                .open_at(&parent, info.path.last().expect("validated path"))
                .map_err(|e| fail(format!("open torrent file: {e}")))?;
            check_file(&file)?;
            prepare_length(&file, info.length, resume)?;
        }
        Ok(())
    }
    fn file(&self, index: usize, offset: u64, size: usize) -> Result<File, TorrentError> {
        let info = self
            .layout
            .files
            .get(index)
            .ok_or_else(|| reject("unknown file"))?;
        if offset
            .checked_add(size as u64)
            .is_none_or(|end| end > info.length)
        {
            return Err(reject("file access outside declared length"));
        }
        // Lazily create a skipped file (and parents) the engine
        // writes a boundary piece into (C19 parity).
        let mut parent = self.root.try_clone().map_err(fail)?;
        for part in &info.path[..info.path.len() - 1] {
            parent = match child_dir(&parent, part.as_ref()) {
                Ok(dir) => dir,
                Err(_) => create_dir(&parent, part.as_ref())?,
            };
        }
        let name = info.path.last().expect("validated path");
        let mut options = OpenOptions::default();
        options
            .read(true)
            .write(OpenOptionsWriteMode::Write)
            .follow(false);
        let file = match options.open_at(&parent, name) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let mut create = OpenOptions::default();
                create
                    .read(true)
                    .write(OpenOptionsWriteMode::Write)
                    .follow(false)
                    .create(true);
                let file = create.open_at(&parent, name).map_err(fail)?;
                check_file(&file)?;
                prepare_length(&file, info.length, true)?;
                return Ok(file);
            }
            Err(e) => return Err(fail(e)),
        };
        check_file(&file)?;
        Ok(file)
    }
    pub fn read_exact(
        &self,
        index: usize,
        offset: u64,
        mut out: &mut [u8],
    ) -> Result<(), TorrentError> {
        let file = self.file(index, offset, out.len())?;
        let mut pos = offset;
        while !out.is_empty() {
            let n = file.seek_read(out, pos).map_err(fail)?;
            if n == 0 {
                return Err(fail("short torrent file read"));
            }
            pos += n as u64;
            out = &mut out[n..];
        }
        Ok(())
    }
    pub fn write_all(
        &self,
        index: usize,
        offset: u64,
        mut data: &[u8],
    ) -> Result<(), TorrentError> {
        let file = self.file(index, offset, data.len())?;
        let mut pos = offset;
        while !data.is_empty() {
            let n = file.seek_write(data, pos).map_err(fail)?;
            if n == 0 {
                return Err(fail("short torrent file write"));
            }
            pos += n as u64;
            data = &data[n..];
        }
        Ok(())
    }
    pub fn ensure_length(&self, index: usize, length: u64) -> Result<(), TorrentError> {
        let info = self
            .layout
            .files
            .get(index)
            .ok_or_else(|| reject("unknown file"))?;
        if info.length != length {
            return Err(reject("unexpected file length"));
        }
        let file = self.file(index, 0, 0)?;
        if file.metadata().map_err(fail)?.len() != length {
            return Err(reject("file length changed"));
        }
        Ok(())
    }
    /// Open a layout file only if it already exists (no creation,
    /// no length preparation). `Ok(None)` = missing.
    fn file_existing(&self, index: usize) -> Result<Option<File>, TorrentError> {
        let info = self
            .layout
            .files
            .get(index)
            .ok_or_else(|| reject("unknown file"))?;
        let mut parent = self.root.try_clone().map_err(fail)?;
        for part in &info.path[..info.path.len() - 1] {
            parent = match child_dir(&parent, part.as_ref()) {
                Ok(dir) => dir,
                Err(e) => {
                    // Missing parent directory = file cannot exist.
                    let text = e.to_string();
                    if text.contains("os error 2") || text.contains("os error 3") {
                        return Ok(None);
                    }
                    return Err(e);
                }
            };
        }
        let name = info.path.last().expect("validated path");
        let mut options = OpenOptions::default();
        options
            .read(true)
            .write(OpenOptionsWriteMode::Write)
            .follow(false);
        match options.open_at(&parent, name) {
            Ok(file) => {
                check_file(&file)?;
                Ok(Some(file))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(fail(e)),
        }
    }

    pub fn remove_known_files(&self) -> Result<(), TorrentError> {
        // Missing files are already removed (C22 parity with Linux).
        self.remove_known_files_impl()
    }

    /// Resume an explicitly intended deletion (open_for_removal only).
    pub fn resume_known_file_removal(&self) -> Result<(), TorrentError> {
        if !self.recovery_removal {
            return Err(reject("removal recovery requires a verified root"));
        }
        self.remove_known_files_impl()
    }

    fn remove_known_files_impl(&self) -> Result<(), TorrentError> {
        fn missing(error: &TorrentError) -> bool {
            matches!(error, TorrentError::Failed(text) if text.contains("os error 2"))
        }
        let mut progress = self.removal.lock().unwrap_or_else(|e| e.into_inner());
        let mut dirs = HashSet::new();
        for (i, info) in self.layout.files.iter().enumerate() {
            for n in 1..info.path.len() {
                dirs.insert(info.path[..n].to_vec());
            }
            if progress.files.contains(&i) {
                continue;
            }
            // Medium-8: deletion must never create the file it is
            // about to delete (the old path lazily created skipped
            // files at full declared length first). Open existing
            // only; a missing file is already removed.
            match self.file_existing(i) {
                Ok(Some(checked)) => drop(checked),
                Ok(None) => {
                    progress.files.insert(i);
                    continue;
                }
                Err(e) if missing(&e) => {
                    progress.files.insert(i);
                    continue;
                }
                Err(e) => return Err(e),
            }
            let parent = match self.parent_for(&info.path[..info.path.len() - 1]) {
                Ok(parent) => parent,
                Err(e) if missing(&e) => {
                    progress.files.insert(i);
                    continue;
                }
                Err(e) => return Err(e),
            };
            match OpenOptions::default()
                .unlink_at(&parent, info.path.last().expect("validated path"))
            {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(fail(e)),
            }
            progress.files.insert(i);
        }
        let mut dirs: Vec<_> = dirs.into_iter().collect();
        dirs.sort_by_key(|s| std::cmp::Reverse(s.len()));
        for parts in dirs {
            let key = parts.join("/");
            if progress.dirs.contains(&key) {
                continue;
            }
            let parent = match self.parent_for(&parts[..parts.len() - 1]) {
                Ok(parent) => parent,
                Err(e) if missing(&e) => {
                    progress.dirs.insert(key);
                    continue;
                }
                Err(e) => return Err(e),
            };
            match OpenOptions::default()
                .rmdir_at(&parent, parts.last().expect("nonempty directory"))
            {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                // ERROR_DIR_NOT_EMPTY: unknown files remain; leave it.
                Err(e) if e.raw_os_error() == Some(145) => (),
                Err(e) => return Err(fail(e)),
            }
            progress.dirs.insert(key);
        }
        if !progress.root_removed {
            match OpenOptions::default().rmdir_at(&self.parent, &self.root_name) {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) if e.raw_os_error() == Some(145) => (),
                Err(e) => return Err(fail(e)),
            }
            progress.root_removed = true;
        }
        Ok(())
    }
}

/// Length policy (C24 parity): resume refuses longer/shorter
/// non-empty foreign files instead of truncating them.
fn prepare_length(file: &File, length: u64, resume: bool) -> Result<(), TorrentError> {
    let current = file
        .metadata()
        .map_err(|e| fail(format!("query torrent file length: {e}")))?
        .len();
    if resume && current != 0 && current != length {
        return Err(reject(
            "existing torrent file length differs from declared length",
        ));
    }
    if current != length {
        file.set_len(length)
            .map_err(|e| fail(format!("set torrent file length: {e}")))?;
    }
    Ok(())
}

/// Adapter for librqbit's custom synchronous storage callbacks. Validated
/// layout is bound before the engine is allowed to create or write files.
#[derive(Clone)]
pub struct SafeFactory {
    files: std::sync::Arc<SafeFiles>,
}
impl SafeFactory {
    pub fn new(files: SafeFiles) -> Self {
        Self {
            files: std::sync::Arc::new(files),
        }
    }
    pub fn files(&self) -> &SafeFiles {
        &self.files
    }
}
pub struct SafeStorage {
    files: std::sync::Arc<SafeFiles>,
}
impl librqbit::storage::StorageFactory for SafeFactory {
    type Storage = SafeStorage;
    fn create(
        &self,
        _: &librqbit::ManagedTorrentShared,
        metadata: &librqbit::TorrentMetadata,
    ) -> anyhow::Result<SafeStorage> {
        let mut torrent = b"d4:info".to_vec();
        torrent.extend_from_slice(&metadata.info_bytes);
        torrent.push(b'e');
        let actual = crate::metainfo::validate(&torrent)?;
        if actual != self.files.layout {
            anyhow::bail!("engine metadata differs from validated layout");
        }
        Ok(SafeStorage {
            files: self.files.clone(),
        })
    }
    fn clone_box(&self) -> librqbit::storage::BoxStorageFactory {
        use librqbit::storage::StorageFactoryExt;
        self.clone().boxed()
    }
}
impl librqbit::storage::TorrentStorage for SafeStorage {
    fn init(
        &mut self,
        _: &librqbit::ManagedTorrentShared,
        _: &librqbit::TorrentMetadata,
    ) -> anyhow::Result<()> {
        Ok(())
    }
    fn pread_exact(&self, id: usize, offset: u64, buf: &mut [u8]) -> anyhow::Result<()> {
        self.files.read_exact(id, offset, buf).map_err(Into::into)
    }
    fn pwrite_all(&self, id: usize, offset: u64, buf: &[u8]) -> anyhow::Result<()> {
        self.files.write_all(id, offset, buf).map_err(Into::into)
    }
    fn ensure_file_length(&self, id: usize, length: u64) -> anyhow::Result<()> {
        self.files.ensure_length(id, length).map_err(Into::into)
    }
    fn remove_file(&self, _: usize, _: &Path) -> anyhow::Result<()> {
        anyhow::bail!("safe deletion not yet implemented")
    }
    fn remove_directory_if_empty(&self, _: &Path) -> anyhow::Result<()> {
        anyhow::bail!("safe deletion not yet implemented")
    }
    fn take(&self) -> anyhow::Result<Box<dyn librqbit::storage::TorrentStorage>> {
        Ok(Box::new(SafeStorage {
            files: self.files.clone(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metainfo::FileInfo;

    fn layout() -> Metainfo {
        Metainfo {
            name: "root".into(),
            piece_length: 16 * 1024,
            pieces: vec![[0; 20]],
            total_size: 8,
            files: vec![
                FileInfo {
                    path: vec!["root".into(), "a.bin".into()],
                    length: 4,
                },
                FileInfo {
                    path: vec!["root".into(), "sub".into(), "b.bin".into()],
                    length: 4,
                },
            ],
        }
    }

    // W15 regression: a fresh add creates the root (and payload
    // subdirectories) via fs_at mkdir_at, whose handle lacks
    // FILE_READ_ATTRIBUTES; querying it failed with os error 5 and
    // no torrent could be added on Windows. Fresh open, identity
    // query, write/read and removal must all succeed.
    #[test]
    fn fresh_open_creates_tree_and_root_identity() {
        let base =
            std::env::temp_dir().join(format!("getrix-safe-windows-fresh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let root = base.join("job");
        let files = SafeFiles::open(&root, layout(), false).unwrap();
        assert!(root.join("root").join("a.bin").exists());
        assert!(root.join("root").join("sub").join("b.bin").exists());
        files.root_identity().unwrap();
        files.write_all(0, 0, b"data").unwrap();
        let mut out = [0u8; 4];
        files.read_exact(0, 0, &mut out).unwrap();
        assert_eq!(&out, b"data");
        files.remove_known_files().unwrap();
        drop(files);
        assert!(!root.exists(), "root directory should be removed");
        let _ = std::fs::remove_dir_all(&base);
    }
}
