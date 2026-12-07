// SPDX-License-Identifier: AGPL-3.0-or-later

//! One running copy per data directory. A second launch hands its arguments
//! (deep links included) to the first over a Unix socket and exits.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub enum Instance {
    /// This process is the primary one; arguments from later launches arrive
    /// through `listen`.
    Primary(Option<UnixListener>),
    /// Another process took the arguments.
    Forwarded,
}

pub fn socket_path(app_id: &str, user_data: &Path) -> PathBuf {
    use sha2::{Digest, Sha256};
    let digest = hex::encode(Sha256::digest(user_data.to_string_lossy().as_bytes()));
    let name = format!("{app_id}-{}.sock", &digest[..12]);
    match dirs::runtime_dir() {
        Some(dir) => dir.join(name),
        None => std::env::temp_dir().join(name),
    }
}

pub fn acquire(app_id: &str, user_data: &Path, args: &[String]) -> Instance {
    let path = socket_path(app_id, user_data);
    if let Ok(mut stream) = UnixStream::connect(&path) {
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        let payload = serde_json::to_string(args).unwrap_or_else(|_| "[]".into());
        if stream.write_all(payload.as_bytes()).and_then(|_| stream.write_all(b"\n")).is_ok() {
            return Instance::Forwarded;
        }
    }
    // Nobody answered: the socket is stale (or absent).
    let _ = std::fs::remove_file(&path);
    match UnixListener::bind(&path) {
        Ok(listener) => {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            Instance::Primary(Some(listener))
        }
        Err(error) => {
            log::warn!("Single-instance socket unavailable ({error}); continuing without it");
            Instance::Primary(None)
        }
    }
}

/// Calls `on_launch` with the argv of every later launch.
pub fn listen(listener: UnixListener, on_launch: impl Fn(Vec<String>) + Send + 'static) {
    std::thread::Builder::new()
        .name("single-instance".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut line = String::new();
                if BufReader::new(stream.take_limited()).read_line(&mut line).is_ok() {
                    if let Ok(args) = serde_json::from_str::<Vec<String>>(line.trim()) {
                        on_launch(args);
                    }
                }
            }
        })
        .expect("spawn single-instance listener");
}

trait TakeLimited {
    fn take_limited(self) -> std::io::Take<UnixStream>;
}

impl TakeLimited for UnixStream {
    fn take_limited(self) -> std::io::Take<UnixStream> {
        use std::io::Read;
        self.take(64 * 1024)
    }
}
