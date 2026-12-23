use axum::Router;
use std::io;
use std::path::{Path, PathBuf};
use tokio::net::{TcpListener, UnixListener};

pub enum Bound {
    Unix {
        path: PathBuf,
        listener: UnixListener,
    },
    Tcp {
        listener: TcpListener,
    },
}

pub async fn bind(socket: Option<&Path>, port: u16) -> io::Result<Bound> {
    match socket {
        Some(path) => bind_unix(path).await,
        None => {
            // Never expose the unaudited API directly to the LAN.
            let listener = TcpListener::bind(("127.0.0.1", port)).await?;
            Ok(Bound::Tcp { listener })
        }
    }
}

async fn bind_unix(path: &Path) -> io::Result<Bound> {
    // Fail closed rather than unlinking an unknown existing file or symlink.
    if std::fs::symlink_metadata(path).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "socket path already exists",
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "socket parent missing"))?;
    let metadata = std::fs::symlink_metadata(parent)?;
    if !metadata.file_type().is_dir() || metadata.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unsafe socket parent",
        ));
    }
    let listener = UnixListener::bind(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(error) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            drop(listener);
            let _ = std::fs::remove_file(path);
            return Err(error);
        }
    }
    Ok(Bound::Unix {
        path: path.to_path_buf(),
        listener,
    })
}

pub async fn serve<F>(bound: Bound, app: Router, shutdown: F) -> io::Result<()>
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    match bound {
        Bound::Unix { path, listener } => {
            let result = axum::serve(listener, app)
                .with_graceful_shutdown(shutdown)
                .await;
            // Remove only the socket we created, never an arbitrary replacement.
            drop(path);
            result
        }
        Bound::Tcp { listener } => {
            axum::serve(listener, app)
                .with_graceful_shutdown(shutdown)
                .await
        }
    }
}
