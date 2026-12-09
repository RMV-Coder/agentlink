//! Same-user local IPC: a named pipe on Windows, a 0600 Unix socket inside the
//! data dir elsewhere. One broker per home, enforced by an exclusive lock on
//! `broker.lock` that the listener holds for its lifetime.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;

use interprocess::local_socket::prelude::*;
use interprocess::local_socket::{ListenerNonblockingMode, ListenerOptions, Name, Stream};

use crate::paths::Home;

pub use interprocess::local_socket::Stream as IpcStream;

pub struct Listener {
    pub inner: interprocess::local_socket::Listener,
    _lock: File,
    #[cfg(unix)]
    socket_path: std::path::PathBuf,
}

#[cfg(unix)]
impl Drop for Listener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

fn name(home: &Home) -> io::Result<Name<'static>> {
    #[cfg(windows)]
    {
        use interprocess::local_socket::GenericNamespaced;
        home.socket_name()
            .to_ns_name::<GenericNamespaced>()
            .map(|n| n.into_owned())
    }
    #[cfg(not(windows))]
    {
        use interprocess::local_socket::GenericFilePath;
        home.root
            .join("broker.sock")
            .to_fs_name::<GenericFilePath>()
            .map(|n| n.into_owned())
    }
}

/// Become the broker for `home`. `ErrorKind::AddrInUse` if one already is.
/// The listener's `accept` is nonblocking; accepted streams are blocking.
pub fn listen(home: &Home) -> io::Result<Listener> {
    std::fs::create_dir_all(&home.root)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&home.root, std::fs::Permissions::from_mode(0o700))?;
    }
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(home.root.join("broker.lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "a broker is already running",
            ));
        }
        Err(TryLockError::Error(e)) => return Err(e),
    }
    #[cfg(unix)]
    let socket_path = home.root.join("broker.sock");
    #[cfg(unix)]
    {
        // We hold the lock, so any socket file left behind is stale.
        let _ = std::fs::remove_file(&socket_path);
    }
    let inner = ListenerOptions::new()
        .name(name(home)?)
        .nonblocking(ListenerNonblockingMode::Accept)
        .create_sync()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(Listener {
        inner,
        _lock: lock,
        #[cfg(unix)]
        socket_path,
    })
}

/// Connect to the broker for `home` (no spawn).
pub fn connect(home: &Home) -> io::Result<Stream> {
    Stream::connect(name(home)?)
}
