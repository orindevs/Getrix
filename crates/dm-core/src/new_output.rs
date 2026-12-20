//! Experimental create-new output primitive for research capture/FTP jobs.
//! It rejects symlink ancestors and never replaces a leaf. Open directory
//! handles pin lookups, but do not stop a same-user actor from moving a held
//! directory; callers must use a trusted destination. Windows implementation
//! is unverified on native Windows.
use std::{fs::File, io, path::Path};

#[cfg(unix)]
pub fn create_new(path: &Path) -> io::Result<File> {
    use rustix::fs::{open, openat, Mode, OFlags};
    use std::path::Component;
    let parts = path.components().peekable();
    let root = if path.is_absolute() { "/" } else { "." };
    let mut directory = open(
        root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let mut names = Vec::new();
    for part in parts {
        match part {
            Component::RootDir if path.is_absolute() && names.is_empty() => (),
            Component::CurDir => (),
            Component::Normal(name) => names.push(name.to_os_string()),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid output path",
                ))
            }
        }
    }
    let (leaf, parents) = names
        .split_last()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "output needs a filename"))?;
    for component in parents {
        directory = openat(
            &directory,
            component.as_os_str(),
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
    }
    let file = openat(
        &directory,
        leaf.as_os_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?;
    // Best-effort directory fsync so the new name survives power loss.
    let _ = rustix::fs::fsync(&directory);
    Ok(File::from(file))
}

/// Open an existing partial for experimental resume, rejecting symbolic-link
/// ancestors, non-regular files and hard links. This pins the opened file but
/// does not prevent another actor with access from modifying it or moving an
/// ancestor. Callers must use a trusted directory and exclusive access. Only
/// Unix is implemented; other platforms fail closed.
#[cfg(unix)]
pub fn open_existing_partial(path: &Path) -> io::Result<File> {
    use rustix::fs::{open, openat, Mode, OFlags};
    use std::os::unix::fs::MetadataExt;
    use std::path::Component;
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "partial path must be absolute",
        ));
    }
    let mut names = Vec::new();
    for part in path.components() {
        match part {
            Component::RootDir if names.is_empty() => (),
            Component::CurDir => (),
            Component::Normal(name) => names.push(name.to_os_string()),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid partial path",
                ))
            }
        }
    }
    let (leaf, parents) = names
        .split_last()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "partial needs a filename"))?;
    let mut directory = open(
        "/",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    for name in parents {
        directory = openat(
            &directory,
            name.as_os_str(),
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
    }
    // NONBLOCK prevents accidentally blocking on a FIFO; metadata rejects all
    // non-regular files before any reads or writes happen.
    let file = File::from(openat(
        &directory,
        leaf.as_os_str(),
        OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )?);
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "partial must be a singly-linked regular file",
        ));
    }
    // O_NONBLOCK was only needed to avoid blocking on a FIFO during open;
    // do not leak nonblocking semantics to the caller (C36).
    let flags = rustix::fs::fcntl_getfl(&file)?;
    rustix::fs::fcntl_setfl(&file, flags & !OFlags::NONBLOCK)?;
    Ok(file)
}

#[cfg(not(unix))]
pub fn open_existing_partial(_path: &Path) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "safe partial opening is not implemented for this platform",
    ))
}

#[cfg(not(any(unix, windows)))]
pub fn create_new(_path: &Path) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "safe output creation is not implemented for this platform",
    ))
}

#[cfg(windows)]
fn valid_windows_component(name: &std::ffi::OsStr) -> bool {
    let Some(s) = name.to_str() else { return false };
    if s.is_empty()
        || s.ends_with(['.', ' '])
        || s.chars().any(|c| {
            c.is_control() || matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*' | '/' | '\\')
        })
    {
        return false;
    }
    let base = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    if ["CON", "PRN", "AUX", "NUL"].contains(&base.as_str()) {
        return false;
    }
    if base.len() == 4
        && (base.starts_with("COM") || base.starts_with("LPT"))
        && matches!(base.as_bytes()[3], b'0'..=b'9')
    {
        return false;
    }
    // Superscript device forms COM\u{00b9}..COM\u{00b3} / LPT\u{00b9}..LPT\u{00b3}.
    let stem = s.split('.').next().unwrap_or("");
    let mut chars = stem.chars();
    let head: String = chars
        .by_ref()
        .take(3)
        .collect::<String>()
        .to_ascii_uppercase();
    if (head == "COM" || head == "LPT")
        && matches!(chars.next(), Some('\u{00b9}' | '\u{00b2}' | '\u{00b3}'))
        && chars.next().is_none()
    {
        return false;
    }
    true
}

#[cfg(windows)]
pub fn create_new(path: &Path) -> io::Result<File> {
    use fs_at::{OpenOptions, OpenOptionsWriteMode};
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::{Component, PathBuf, Prefix};
    const REPARSE: u64 = 0x400;
    const OPEN_REPARSE: u32 = 0x0020_0000;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "invalid Windows output path");
    let check_directory = |file: &File| -> io::Result<()> {
        let info = winapi_util::file::information(file)?;
        if info.file_attributes() & REPARSE != 0 || !file.metadata()?.is_dir() {
            return Err(invalid());
        }
        Ok(())
    };
    if !path.is_absolute() {
        return Err(invalid());
    }
    let mut parts = path.components();
    let prefix = match parts.next() {
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)) => p.as_os_str(),
        _ => return Err(invalid()),
    };
    if !matches!(parts.next(), Some(Component::RootDir)) {
        return Err(invalid());
    }
    let mut root = PathBuf::from(prefix);
    root.push("\\");
    let mut directory = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE)
        .open(root)?;
    check_directory(&directory)?;
    let mut names = Vec::new();
    for part in parts {
        match part {
            Component::Normal(name) if valid_windows_component(name) => names.push(name),
            Component::CurDir => (),
            _ => return Err(invalid()),
        }
    }
    let (leaf, parents) = names.split_last().ok_or_else(invalid)?;
    for name in parents {
        directory = OpenOptions::default()
            .read(true)
            .follow(false)
            .open_dir_at(&directory, name)?;
        check_directory(&directory)?;
    }
    let file = OpenOptions::default()
        .write(OpenOptionsWriteMode::Write)
        .create_new(true)
        .follow(false)
        .open_at(&directory, leaf)?;
    let info = winapi_util::file::information(&file)?;
    if info.file_attributes() & REPARSE != 0
        || info.number_of_links() != 1
        || !file.metadata()?.is_file()
    {
        return Err(invalid());
    }
    Ok(file)
}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn open_existing_partial_clears_nonblock() {
        let dir = std::env::temp_dir().join(format!("getrix-new-output-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("partial.bin");
        std::fs::write(&path, b"x").unwrap();
        let file = super::open_existing_partial(&path).unwrap();
        let flags = rustix::fs::fcntl_getfl(&file).unwrap();
        assert!(!flags.contains(rustix::fs::OFlags::NONBLOCK));
        drop(file);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
