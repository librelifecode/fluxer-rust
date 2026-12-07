// SPDX-License-Identifier: AGPL-3.0-or-later

//! The signed-in session, kept in `~/.config/fluxer-native/session.json`
//! (readable only by the user).

use crate::api::Instance;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Saved {
    pub instance: Instance,
    pub token: String,
    pub user_id: String,
}

fn path() -> Option<PathBuf> {
    let base = std::env::var_os("FLUXER_NATIVE_CONFIG_DIR").map(PathBuf::from).or_else(|| dirs::config_dir().map(|d| d.join("fluxer-native")))?;
    Some(base.join("session.json"))
}

pub fn load() -> Option<Saved> {
    let text = std::fs::read_to_string(path()?).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn save(saved: &Saved) {
    let Some(path) = path() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let Ok(text) = serde_json::to_string_pretty(saved) else { return };
    let tmp = path.with_extension("json.tmp");
    let written = {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .and_then(|mut file| file.write_all(text.as_bytes()))
    };
    if written.is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    } else {
        log::warn!("Could not save the session to {}", path.display());
    }
}

pub fn clear() {
    if let Some(path) = path() {
        let _ = std::fs::remove_file(path);
    }
}
