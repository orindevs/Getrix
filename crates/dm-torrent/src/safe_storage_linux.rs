// Unix torrent filesystem primitive (Linux; macOS/Android via the
// component walk below). The owner accepts same-user rename and
// hard-link races; every lookup still rejects symlinks and multiple-link files.
// This is not yet wired to the application or a complete torrent backend.
// (Plain comments, not //! module docs: safe_storage_android.rs
// include!s this file, and inner doc comments are illegal there.)
use crate::{metainfo::Metainfo, security::validate_component, TorrentError};
#[cfg(any(target_os = "macos", target_os = "android"))]
use rustix::fs::openat;
use rustix::fs::{mkdirat, open, unlinkat, AtFlags, Mode, OFlags};
#[cfg(target_os = "linux")]
use rustix::fs::{openat2, ResolveFlags};
use std::{
    collections::HashSet,
    fs::File,
    os::unix::fs::{FileExt, MetadataExt},
    path::{Component, Path},
};

/// Free bytes/inodes on the volume holding `dir`, when statvfs
/// answers. Unknown capacity skips that leg of the check.
fn capacity_of(dir: &File) -> (Option<u64>, Option<u64>) {
    match rustix::fs::fstatvfs(dir) {
        Ok(st) => (
            Some(st.f_bavail.saturating_mul(st.f_frsize)),
            Some(st.f_favail),
        ),
        Err(_) => (None, None),
    }
}

fn fail(e: impl std::fmt::Display) -> TorrentError {
    TorrentError::Failed(e.to_string())
}
fn fail_at(step: &str, e: impl std::fmt::Display) -> TorrentError {
    TorrentError::Failed(format!("{step}: {e}"))
}
fn reject(s: &str) -> TorrentError {
    TorrentError::Rejected(s.to_owned())
}
#[cfg(target_os = "linux")]
const RESOLVE: ResolveFlags = ResolveFlags::BENEATH
    .union(ResolveFlags::NO_SYMLINKS)
    .union(ResolveFlags::NO_MAGICLINKS);

#[cfg(target_os = "linux")]
fn open_beneath<P: AsRef<Path>>(
    root: &File,
    path: P,
    flags: OFlags,
    mode: Mode,
) -> rustix::io::Result<std::os::fd::OwnedFd> {
    openat2(root, path.as_ref(), flags, mode, RESOLVE)
}
#[cfg(any(target_os = "macos", target_os = "android"))]
fn open_beneath<P: AsRef<Path>>(
    root: &File,
    path: P,
    flags: OFlags,
    mode: Mode,
) -> rustix::io::Result<std::os::fd::OwnedFd> {
    open_beneath_walk(root, path.as_ref(), flags, mode)
}
// macOS has no openat2, and Android's openat2 RESOLVE_BENEATH support
// varies by kernel/API level, so neither relies on it. Open each
// component relative to a directory handle, rejecting links at each step.
#[cfg(any(target_os = "macos", target_os = "android"))]
fn open_beneath_walk(
    root: &File,
    path: &Path,
    flags: OFlags,
    mode: Mode,
) -> rustix::io::Result<std::os::fd::OwnedFd> {
    let mut parts = path.components().peekable();
    // Android: the walk may start at "/" (the torrent anchor), which
    // SELinux denies apps read access to; O_PATH reopens it as a
    // pure dirfd. Beneath an app-owned root this is equally fine.
    #[cfg(target_os = "android")]
    let root_flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    #[cfg(not(target_os = "android"))]
    let root_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut parent = openat(root, ".", root_flags, Mode::empty())?;
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            return Err(rustix::io::Errno::INVAL);
        };
        if parts.peek().is_none() {
            return openat(&parent, name, flags | OFlags::NOFOLLOW, mode);
        }
        // Android ancestors (/data, /data/data) are traverse-only
        // (no read permission): O_PATH dirfds still work for *at
        // lookups beneath them, RDONLY would fail EACCES.
        #[cfg(target_os = "android")]
        let dir_flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        #[cfg(not(target_os = "android"))]
        let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        parent = openat(&parent, name, dir_flags, Mode::empty())?;
    }
    Err(rustix::io::Errno::INVAL)
}

#[derive(Default)]
struct RemovalProgress {
    files: HashSet<usize>,
    dirs: HashSet<String>,
    root_removed: bool,
}

/// Filesystem identity of an already opened torrent root. This is not a
/// cryptographic ownership proof and can be reused after deletion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RootIdentity {
    pub device: u64,
    pub inode: u64,
}

pub struct SafeFiles {
    root: File,
    /// Parent directory handle + root name, so the (empty) root
    /// itself can be removed after known files (C22).
    parent: File,
    root_name: std::ffi::OsString,
    layout: Metainfo,
    recovery_removal: bool,
    removal: std::sync::Mutex<RemovalProgress>,
}

impl SafeFiles {
    /// `resume` may only be set by the caller for a previously recorded job;
    /// it does not authenticate an existing directory as belonging to a job.
    pub fn open(path: &Path, layout: Metainfo, resume: bool) -> Result<Self, TorrentError> {
        Self::open_inner(path, layout, resume, true, None)
    }

    /// Open preparing only `selected` files (C19): skipped files are
    /// not created (or truncated on resume) unless the engine later
    /// writes a boundary piece into them, which creates them lazily.
    pub fn open_selected(
        path: &Path,
        layout: Metainfo,
        resume: bool,
        selected: &[bool],
    ) -> Result<Self, TorrentError> {
        Self::open_inner(path, layout, resume, true, Some(selected))
    }

    /// Open an existing root without creating or resizing any files, only for
    /// an explicit recorded deletion intent. The caller must establish job
    /// provenance; device/inode comparisons can reject replacement but are not
    /// authentication and do not prevent inode reuse or accepted rename races.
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

    /// Current opened root identity, suitable only as an additional mismatch
    /// guard alongside durable intent and stronger provenance checks.
    pub fn root_identity(&self) -> Result<RootIdentity, TorrentError> {
        let metadata = self.root.metadata().map_err(fail)?;
        Ok(RootIdentity {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }

    fn open_inner(
        path: &Path,
        layout: Metainfo,
        resume: bool,
        prepare: bool,
        selected: Option<&[bool]>,
    ) -> Result<Self, TorrentError> {
        // Defend the primitive itself, even when used with a hand-built layout.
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
        // Resolve every ancestor from a trusted anchor without following any
        // symlink, then create/open the final directory relative to its parent.
        let absolute = path.is_absolute();
        let mut components = Vec::new();
        for part in path.components() {
            match part {
                Component::RootDir if absolute => (),
                Component::CurDir => (),
                Component::Normal(name) => components.push(name),
                _ => return Err(reject("invalid destination path")),
            }
        }
        let name = components
            .pop()
            .ok_or_else(|| reject("missing destination folder"))?;
        // Android: SELinux denies apps read access to "/" itself;
        // an O_PATH anchor still serves as the dirfd for the walk.
        #[cfg(target_os = "android")]
        let anchor_flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        #[cfg(not(target_os = "android"))]
        let anchor_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let anchor = File::from(
            open(
                if absolute { "/" } else { "." },
                anchor_flags,
                Mode::empty(),
            )
            .map_err(|e| fail_at("open torrent anchor", e))?,
        );
        let parent_path = components.iter().collect::<std::path::PathBuf>();
        // Android: /data/user/0 is a symlink to /data/data, so a
        // NOFOLLOW walk from "/" dies with EACCES before reaching
        // app-private storage. Canonicalise the (trusted, system)
        // ancestors first; the final root is still created/opened
        // NOFOLLOW relative to its parent.
        #[cfg(target_os = "android")]
        let parent_path = if absolute {
            std::fs::canonicalize(std::path::Path::new("/").join(&parent_path))
                .map(|p| p.strip_prefix("/").map(|s| s.to_path_buf()).unwrap_or(p))
                .unwrap_or(parent_path)
        } else {
            parent_path
        };
        let parent = if parent_path.as_os_str().is_empty() {
            anchor
        } else {
            File::from(
                open_beneath(
                    &anchor,
                    &parent_path,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(|e| fail_at("open torrent parent folder", e))?,
            )
        };
        if !resume {
            mkdirat(&parent, name, Mode::RUSR | Mode::WUSR | Mode::XUSR)
                .map_err(|e| fail_at("create torrent folder", e))?;
        }
        let root = File::from(
            open_beneath(
                &parent,
                name,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|e| fail_at("open torrent folder", e))?,
        );
        check_root(&root)?;
        let this = Self {
            root,
            parent,
            root_name: name.to_os_string(),
            layout,
            recovery_removal: false,
            removal: std::sync::Mutex::new(RemovalProgress::default()),
        };
        if prepare {
            if !resume {
                // Medium-7: refuse before creating/pre-sizing
                // anything when the declared layout cannot fit.
                let (free_bytes, free_inodes) = capacity_of(&this.root);
                crate::metainfo::check_prepare_fits(
                    &this.layout,
                    selected,
                    free_bytes,
                    free_inodes,
                )?;
            }
            this.prepare(resume, selected)?;
        }
        Ok(this)
    }
    fn lookup_dir(&self, path: &str) -> Result<File, TorrentError> {
        Ok(File::from(
            open_beneath(
                &self.root,
                path,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(fail)?,
        ))
    }
    fn prepare(&self, resume: bool, selected: Option<&[bool]>) -> Result<(), TorrentError> {
        let mut created = HashSet::new();
        for (index, info) in self.layout.files.iter().enumerate() {
            if selected.is_some_and(|sel| !sel.get(index).copied().unwrap_or(false)) {
                continue;
            }
            let mut parent = self.root.try_clone().map_err(fail)?;
            let mut prefix = String::new();
            for name in &info.path[..info.path.len() - 1] {
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(name);
                if created.insert(prefix.clone()) {
                    match mkdirat(&parent, name.as_str(), Mode::RUSR | Mode::WUSR | Mode::XUSR) {
                        Ok(()) => (),
                        Err(e) if resume && e == rustix::io::Errno::EXIST => (),
                        Err(e) => return Err(fail_at("create torrent subfolder", e)),
                    }
                }
                // Reopen from the root to keep every lookup beneath the root.
                parent = self.lookup_dir(&prefix)?;
            }
            let path = info.path.join("/");
            let mut flags = OFlags::RDWR
                | OFlags::CREATE
                | OFlags::NOFOLLOW
                | OFlags::CLOEXEC
                | OFlags::NONBLOCK;
            if !resume {
                flags |= OFlags::EXCL;
            }
            let file = File::from(
                open_beneath(&self.root, path.as_str(), flags, Mode::RUSR | Mode::WUSR)
                    .map_err(|e| fail_at("create torrent file", e))?,
            );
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
        let path = info.path.join("/");
        let opened = open_beneath(
            &self.root,
            path.as_str(),
            OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        );
        let file = match opened {
            Ok(fd) => File::from(fd),
            // Lazily create a skipped file the engine writes a
            // boundary piece into (C19), with its parent directories.
            Err(rustix::io::Errno::NOENT) => self.create_file_lazy(info)?,
            Err(error) => return Err(fail(error)),
        };
        check_file(&file)?;
        Ok(file)
    }
    fn create_file_lazy(&self, info: &crate::metainfo::FileInfo) -> Result<File, TorrentError> {
        let mut parent = self.root.try_clone().map_err(fail)?;
        let mut prefix = String::new();
        for name in &info.path[..info.path.len() - 1] {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(name);
            match mkdirat(&parent, name.as_str(), Mode::RUSR | Mode::WUSR | Mode::XUSR) {
                Ok(()) | Err(rustix::io::Errno::EXIST) => (),
                Err(e) => return Err(fail(e)),
            }
            parent = self.lookup_dir(&prefix)?;
        }
        let path = info.path.join("/");
        let file = File::from(
            open_beneath(
                &self.root,
                path.as_str(),
                OFlags::RDWR
                    | OFlags::CREATE
                    | OFlags::NOFOLLOW
                    | OFlags::CLOEXEC
                    | OFlags::NONBLOCK,
                Mode::RUSR | Mode::WUSR,
            )
            .map_err(fail)?,
        );
        check_file(&file)?;
        prepare_length(&file, info.length, true)?;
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
            let n = file.read_at(out, pos).map_err(fail)?;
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
            let n = file.write_at(data, pos).map_err(fail)?;
            if n == 0 {
                return Err(fail("short torrent file write"));
            }
            pos += n as u64;
            data = &data[n..];
        }
        Ok(())
    }
    /// Delete only known metadata files and empty metadata directories. Unknown
    /// extra files are never recursively removed. The accepted same-user race
    /// means the directory can be renamed after it was opened.
    pub fn remove_known_files(&self) -> Result<(), TorrentError> {
        // Missing files are already removed (C22): the identity and
        // confinement checks guard against deleting the wrong tree,
        // so ENOENT must not wedge cleanup forever.
        self.remove_known_files_impl(true)
    }

    /// Resume an explicitly intended deletion without recreating missing paths.
    /// Only available on roots opened through `open_for_removal`.
    pub fn resume_known_file_removal(&self) -> Result<(), TorrentError> {
        if !self.recovery_removal {
            return Err(reject("removal recovery requires a verified root"));
        }
        self.remove_known_files_impl(true)
    }

    fn lookup_dir_for_removal(
        &self,
        path: &str,
        missing_ok: bool,
    ) -> Result<Option<File>, TorrentError> {
        match open_beneath(
            &self.root,
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(dir) => Ok(Some(File::from(dir))),
            Err(rustix::io::Errno::NOENT) if missing_ok => Ok(None),
            Err(error) => Err(fail(error)),
        }
    }

    fn remove_known_files_impl(&self, missing_ok: bool) -> Result<(), TorrentError> {
        let mut progress = self.removal.lock().unwrap_or_else(|e| e.into_inner());
        let mut directories = HashSet::new();
        for (index, info) in self.layout.files.iter().enumerate() {
            for n in 1..info.path.len() {
                directories.insert(info.path[..n].join("/"));
            }
            if progress.files.contains(&index) {
                continue;
            }
            let file_path = info.path.join("/");
            let checked = match open_beneath(
                &self.root,
                &file_path,
                OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
                Mode::empty(),
            ) {
                Ok(fd) => File::from(fd),
                Err(rustix::io::Errno::NOENT) if missing_ok => {
                    progress.files.insert(index);
                    continue;
                }
                Err(error) => return Err(fail(error)),
            };
            check_file(&checked)?;
            let parent_path = info.path[..info.path.len() - 1].join("/");
            let parent = if parent_path.is_empty() {
                Some(self.root.try_clone().map_err(fail)?)
            } else {
                self.lookup_dir_for_removal(&parent_path, missing_ok)?
            };
            if let Some(parent) = parent {
                match unlinkat(
                    &parent,
                    info.path.last().expect("validated path").as_str(),
                    AtFlags::empty(),
                ) {
                    Ok(()) => (),
                    Err(rustix::io::Errno::NOENT) if missing_ok => (),
                    Err(error) => return Err(fail(error)),
                }
            }
            progress.files.insert(index);
        }
        let mut directories: Vec<_> = directories.into_iter().collect();
        directories.sort_by_key(|s| std::cmp::Reverse(s.len()));
        for path in directories {
            if progress.dirs.contains(&path) {
                continue;
            }
            let (parent, name) = match path.rsplit_once('/') {
                Some((p, n)) => (self.lookup_dir_for_removal(p, missing_ok)?, n),
                None => (Some(self.root.try_clone().map_err(fail)?), path.as_str()),
            };
            if let Some(parent) = parent {
                match unlinkat(&parent, name, AtFlags::REMOVEDIR) {
                    Ok(()) => (),
                    Err(rustix::io::Errno::NOENT) if missing_ok => (),
                    Err(error) => return Err(fail(error)),
                }
            }
            progress.dirs.insert(path);
        }
        // Remove the root itself last (C22). Unknown extra files keep
        // it non-empty; that is left in place, not an error.
        if !progress.root_removed {
            match unlinkat(&self.parent, self.root_name.as_os_str(), AtFlags::REMOVEDIR) {
                Ok(()) | Err(rustix::io::Errno::NOENT) => (),
                Err(rustix::io::Errno::NOTEMPTY) | Err(rustix::io::Errno::EXIST) => (),
                Err(error) if missing_ok => return Err(fail(error)),
                Err(error) => return Err(fail(error)),
            }
            progress.root_removed = true;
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
}
fn check_file(file: &File) -> Result<(), TorrentError> {
    let metadata = file.metadata().map_err(fail)?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(reject(
            "torrent file must be regular and have exactly one hard link",
        ));
    }
    check_owner_mode(&metadata)
}

fn check_root(root: &File) -> Result<(), TorrentError> {
    let metadata = root.metadata().map_err(fail)?;
    if !metadata.is_dir() {
        return Err(reject("torrent root must be a directory"));
    }
    check_owner_mode(&metadata)
}

/// Refuse other-owned or group/world-writable roots/files on resume
/// (C24): a pre-planted tree must not be adopted silently.
fn check_owner_mode(metadata: &std::fs::Metadata) -> Result<(), TorrentError> {
    let euid = rustix::process::geteuid().as_raw();
    if metadata.uid() != euid {
        return Err(reject("torrent path is owned by another user"));
    }
    if metadata.mode() & 0o022 != 0 {
        return Err(reject("torrent path is group/world writable"));
    }
    Ok(())
}

/// Length policy (C24): fresh files are sized to the declared
/// length; on resume a longer file is refused rather than silently
/// truncated, a shorter non-empty file is refused (foreign data),
/// and an empty/missing file is (re)created at full length.
fn prepare_length(file: &File, length: u64, resume: bool) -> Result<(), TorrentError> {
    let current = file.metadata().map_err(fail)?.len();
    if resume && current != 0 && current != length {
        return Err(reject(
            "existing torrent file length differs from declared length",
        ));
    }
    if current != length {
        file.set_len(length)
            .map_err(|e| fail_at("size torrent file", e))?;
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

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("getrix-safe-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn remove_with_missing_file_succeeds_and_root_gone() {
        let base = temp_dir("remove");
        let root = base.join("job");
        let files = SafeFiles::open(&root, layout(), false).unwrap();
        std::fs::remove_file(root.join("root/a.bin")).unwrap();
        files.remove_known_files().unwrap();
        assert!(!root.exists(), "root directory should be removed");
        // Idempotent retry.
        files.remove_known_files().unwrap();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn selected_prepare_skips_unselected() {
        let base = temp_dir("selected");
        let root = base.join("job");
        let files = SafeFiles::open_selected(&root, layout(), false, &[true, false]).unwrap();
        assert!(root.join("root/a.bin").exists());
        assert!(!root.join("root/sub/b.bin").exists());
        // Lazy creation on engine write to the skipped file.
        files.write_all(1, 0, b"data").unwrap();
        assert!(root.join("root/sub/b.bin").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn resume_refuses_longer_foreign_file() {
        let base = temp_dir("resume");
        let root = base.join("job");
        let files = SafeFiles::open(&root, layout(), false).unwrap();
        drop(files);
        std::fs::write(root.join("root/a.bin"), b"much longer than declared").unwrap();
        assert!(SafeFiles::open(&root, layout(), true).is_err());
        assert_eq!(
            std::fs::read(root.join("root/a.bin")).unwrap(),
            b"much longer than declared"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
