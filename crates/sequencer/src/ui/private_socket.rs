//! Unix sockets that only this user can reach: each lives in a folder of the
//! temporary directory that is private to, and owned by, this user, and is
//! itself mode 0600.
use std::io;
use std::os::unix::{
    fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt},
    net::{UnixListener, UnixStream},
};
use std::path::{Path, PathBuf};

/// This user's folder `name` for sockets.
pub(crate) fn directory(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("{name}-{}", unsafe { libc::geteuid() }))
}

/// Fails unless `dir` is a real directory (not a link to one) that this user
/// owns and no one else can enter: only then is every socket in it this
/// user's. Both ends check it, the one that listens and the one that
/// connects.
pub(crate) fn check_private(dir: &Path, what: &str) -> io::Result<()> {
    let metadata = std::fs::symlink_metadata(dir)?;
    if !metadata.is_dir() || metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("the {what} socket directory must be private and owned by this user"),
        ));
    }
    Ok(())
}

/// Listen on `path` in `dir`, making `dir` if need be. Fails when `dir` is
/// not private to this user, or when something already listens on `path`; a
/// socket a dead process left there is replaced. `what` names the endpoint
/// in errors.
pub(crate) fn bind(dir: &Path, path: &Path, what: &str) -> io::Result<UnixListener> {
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    check_private(dir, what)?;
    // A previous process may have left a socket behind at this path. Do not
    // unlink a live endpoint (including a second server in this process).
    if let Ok(metadata) = std::fs::symlink_metadata(path) {
        if !metadata.file_type().is_socket() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("the {what} endpoint is not a socket")));
        }
        match UnixStream::connect(path) {
            Ok(_) => {
                return Err(io::Error::new(io::ErrorKind::AddrInUse, format!("the {what} endpoint is already listening")))
            }
            Err(error) if matches!(error.kind(), io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound) => {
                std::fs::remove_file(path)?;
            }
            Err(error) => return Err(error),
        }
    }
    let socket = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(socket)
}
