//! Android torrent filesystem primitive.
//!
//! Android is a Unix target, so this reuses the shared implementation
//! in `safe_storage_linux.rs` verbatim — specifically its macOS-style
//! component walk (`openat` + `O_NOFOLLOW` per component), selected by
//! the `target_os = "android"` cfgs in that file. Android kernels do
//! expose `openat2` on newer API levels, but `RESOLVE_BENEATH`
//! availability is not uniform across the API 24+ range Getrix
//! supports, so the walk is the portable confinement primitive.
//! Same accepted same-user rename/hard-link race as Linux/macOS; see
//! the shared file's header. Torrent payloads are expected to live in
//! app-private storage (SAF trees cannot serve random-access piece
//! writes); finished files are exported by the shell layer.
//!
//! The `include!` sits in a private module so the shared file's
//! inner doc comments stay legal; its public surface is re-exported
//! unchanged (`SafeFiles`, `SafeFactory`, `SafeStorage`,
//! `RootIdentity`), matching the Linux/macOS/Windows modules.

mod imp {
    include!("safe_storage_linux.rs");
}

pub use imp::{RootIdentity, SafeFactory, SafeFiles, SafeStorage};
