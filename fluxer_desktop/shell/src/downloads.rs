// SPDX-License-Identifier: AGPL-3.0-or-later

//! `downloadFile` and the downloads list the renderer shows, plus copying
//! media to the clipboard.

use crate::platform::{self, EventSink};
use anyhow::{Result, anyhow, bail};
use futures_util::StreamExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio_util_lite::CancellationFlag;

const MAX_DOWNLOAD_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

mod tokio_util_lite {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Clone, Default)]
    pub struct CancellationFlag(Arc<AtomicBool>);

    impl CancellationFlag {
        pub fn cancel(&self) {
            self.0.store(true, Ordering::SeqCst);
        }
        pub fn is_cancelled(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
    }
}

#[derive(Clone)]
struct DownloadEntry {
    id: String,
    file_name: String,
    path: PathBuf,
    state: &'static str,
    received: u64,
    total: Option<u64>,
    cancel: CancellationFlag,
}

impl DownloadEntry {
    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "fileName": self.file_name,
            "state": self.state,
            "receivedBytes": self.received,
            "totalBytes": self.total,
            "fileExists": self.path.is_file(),
        })
    }
}

pub struct Downloads {
    http: reqwest::Client,
    events: EventSink,
    entries: Mutex<Vec<DownloadEntry>>,
    next_id: std::sync::atomic::AtomicU64,
}

fn sanitize_file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if c == '/' || c == '\\' || c.is_control() { '_' } else { c })
        .collect();
    let trimmed = cleaned.trim().trim_start_matches('.');
    if trimmed.is_empty() {
        "download".to_owned()
    } else {
        trimmed.chars().take(200).collect()
    }
}

fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let path = Path::new(name);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("download");
    let ext = path.extension().and_then(|s| s.to_str()).map(|e| format!(".{e}")).unwrap_or_default();
    (1..1000)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|candidate| !candidate.exists())
        .unwrap_or(candidate)
}

impl Downloads {
    pub fn new(http: reqwest::Client, events: EventSink) -> Arc<Self> {
        Arc::new(Self {
            http,
            events,
            entries: Mutex::new(Vec::new()),
            next_id: std::sync::atomic::AtomicU64::new(1),
        })
    }

    pub fn list(&self) -> Value {
        Value::Array(self.entries.lock().expect("downloads lock").iter().map(DownloadEntry::to_json).collect())
    }

    fn publish(&self) {
        (self.events)("downloads-changed", vec![self.list()]);
    }

    fn update(&self, id: &str, apply: impl FnOnce(&mut DownloadEntry)) {
        if let Some(entry) = self.entries.lock().expect("downloads lock").iter_mut().find(|e| e.id == id) {
            apply(entry);
        }
    }

    fn entry(&self, id: &str) -> Option<DownloadEntry> {
        self.entries.lock().expect("downloads lock").iter().find(|e| e.id == id).cloned()
    }

    pub fn cancel(&self, id: &str) {
        if let Some(entry) = self.entry(id) {
            entry.cancel.cancel();
        }
    }

    pub fn open(&self, id: &str) {
        if let Some(entry) = self.entry(id).filter(|e| e.path.is_file()) {
            let _ = open::that_detached(&entry.path);
        }
    }

    pub fn reveal(&self, id: &str) {
        if let Some(entry) = self.entry(id) {
            let _ = platform::reveal_in_folder(&entry.path);
        }
    }

    pub fn dismiss(&self, id: &str) {
        self.entries
            .lock()
            .expect("downloads lock")
            .retain(|e| e.id != id || matches!(e.state, "started" | "progressing"));
        self.publish();
    }

    pub fn clear(&self) {
        self.entries
            .lock()
            .expect("downloads lock")
            .retain(|e| matches!(e.state, "started" | "progressing"));
        self.publish();
    }

    /// Asks where to save `url`, downloads it there and verifies `sha256`.
    pub async fn download_file(self: &Arc<Self>, url: &str, default_path: &str, sha256: Option<&str>) -> Value {
        let parsed = match url::Url::parse(url) {
            Ok(parsed) if matches!(parsed.scheme(), "http" | "https") => parsed,
            _ => return json!({"success": false, "error": "Only http(s) downloads are supported"}),
        };
        let suggested = sanitize_file_name(
            Path::new(default_path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("download"),
        );
        let downloads_dir = dirs::download_dir().unwrap_or_else(|| dirs::home_dir().unwrap_or_default());
        let picked = rfd::AsyncFileDialog::new()
            .set_directory(&downloads_dir)
            .set_file_name(&suggested)
            .save_file()
            .await;
        let Some(destination) = picked.map(|handle| handle.path().to_path_buf()) else {
            return json!({"success": false, "canceled": true});
        };
        match self.fetch_to(parsed.as_str(), &destination, sha256).await {
            Ok(()) => json!({"success": true, "path": destination.to_string_lossy()}),
            Err(error) if error.to_string() == "checksum mismatch" => {
                json!({"success": false, "checksumMismatch": true, "error": error.to_string()})
            }
            Err(error) if error.to_string() == "canceled" => json!({"success": false, "canceled": true}),
            Err(error) => json!({"success": false, "error": error.to_string()}),
        }
    }

    async fn fetch_to(self: &Arc<Self>, url: &str, destination: &Path, sha256: Option<&str>) -> Result<()> {
        let id = format!("download-{}", self.next_id.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        let cancel = CancellationFlag::default();
        let file_name = destination
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "download".into());
        self.entries.lock().expect("downloads lock").push(DownloadEntry {
            id: id.clone(),
            file_name,
            path: destination.to_path_buf(),
            state: "started",
            received: 0,
            total: None,
            cancel: cancel.clone(),
        });
        self.publish();
        let result = self.stream_to(&id, url, destination, sha256, &cancel).await;
        let state = match &result {
            Ok(()) => "completed",
            Err(error) if error.to_string() == "canceled" => "canceled",
            Err(_) => "failed",
        };
        self.update(&id, |entry| entry.state = state);
        self.publish();
        result
    }

    async fn stream_to(
        &self,
        id: &str,
        url: &str,
        destination: &Path,
        sha256: Option<&str>,
        cancel: &CancellationFlag,
    ) -> Result<()> {
        let response = self.http.get(url).send().await?.error_for_status()?;
        let total = response.content_length();
        if total.is_some_and(|t| t > MAX_DOWNLOAD_BYTES) {
            bail!("the file is too large");
        }
        self.update(id, |entry| {
            entry.total = total;
            entry.state = "progressing";
        });
        let partial = destination.with_extension("part");
        let mut file = tokio::fs::File::create(&partial).await?;
        let mut hasher = Sha256::new();
        let mut received = 0u64;
        let mut last_report = Instant::now();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            if cancel.is_cancelled() {
                drop(file);
                let _ = tokio::fs::remove_file(&partial).await;
                bail!("canceled");
            }
            let chunk = chunk?;
            received += chunk.len() as u64;
            if received > MAX_DOWNLOAD_BYTES {
                bail!("the file is too large");
            }
            hasher.update(&chunk);
            file.write_all(&chunk).await?;
            if last_report.elapsed() >= PROGRESS_INTERVAL {
                last_report = Instant::now();
                self.update(id, |entry| entry.received = received);
                self.publish();
            }
        }
        file.flush().await?;
        drop(file);
        if let Some(expected) = sha256.filter(|s| !s.is_empty()) {
            let actual = hex::encode(hasher.finalize());
            if !actual.eq_ignore_ascii_case(expected) {
                let _ = tokio::fs::remove_file(&partial).await;
                bail!("checksum mismatch");
            }
        }
        tokio::fs::rename(&partial, destination).await?;
        self.update(id, |entry| entry.received = received);
        Ok(())
    }

    /// Downloads media into the cache and puts it on the clipboard. Images
    /// are copied as pixels; other media are copied as a file URI.
    pub async fn clipboard_write_file(&self, options: &Value, cache_dir: &Path) -> Value {
        match self.clipboard_write_file_inner(options, cache_dir).await {
            Ok(path) => json!({"success": true, "path": path.to_string_lossy()}),
            Err(error) => json!({"success": false, "error": error.to_string()}),
        }
    }

    async fn clipboard_write_file_inner(&self, options: &Value, cache_dir: &Path) -> Result<PathBuf> {
        let url = options.get("url").and_then(Value::as_str).ok_or_else(|| anyhow!("missing url"))?;
        let parsed = url::Url::parse(url)?;
        if !matches!(parsed.scheme(), "http" | "https") {
            bail!("only http(s) media can be copied");
        }
        let media_type = options.get("mediaType").and_then(Value::as_str).unwrap_or("image");
        let name = sanitize_file_name(
            options
                .get("suggestedName")
                .and_then(Value::as_str)
                .or_else(|| parsed.path_segments().and_then(|mut s| s.next_back()))
                .unwrap_or("media"),
        );
        let bytes = self.http.get(parsed.as_str()).send().await?.error_for_status()?.bytes().await?;
        let dir = cache_dir.join("clipboard");
        tokio::fs::create_dir_all(&dir).await?;
        let path = unique_path(&dir, &name);
        tokio::fs::write(&path, &bytes).await?;
        let path_for_clipboard = path.clone();
        let is_still_image = media_type == "image";
        tokio::task::spawn_blocking(move || -> Result<()> {
            let mut clipboard = arboard::Clipboard::new()?;
            if is_still_image {
                if let Ok(decoded) = image::load_from_memory(&bytes) {
                    let rgba = decoded.to_rgba8();
                    let (width, height) = rgba.dimensions();
                    clipboard.set_image(arboard::ImageData {
                        width: width as usize,
                        height: height as usize,
                        bytes: rgba.into_raw().into(),
                    })?;
                    return Ok(());
                }
            }
            let uri = url::Url::from_file_path(&path_for_clipboard)
                .map_err(|_| anyhow!("unusable cache path"))?;
            clipboard.set().html(
                format!("<a href=\"{uri}\">{uri}</a>"),
                Some(uri.to_string()),
            )?;
            Ok(())
        })
        .await??;
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_names() {
        assert_eq!(sanitize_file_name("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(sanitize_file_name("   "), "download");
        assert_eq!(sanitize_file_name("a.png"), "a.png");
    }
}
