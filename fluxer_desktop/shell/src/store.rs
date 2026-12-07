// SPDX-License-Identifier: AGPL-3.0-or-later

//! The desktop app store (accounts, known instances, scoped key/value
//! storage and markers). The SQLite schema and all write rules come from the
//! `fluxer_app_store` native module, compiled into this binary, so the
//! database file is the same one the Electron shell uses.

use crate::accounts::{self, AccountCompareAndSwap, AccountEntry, KnownInstanceEntry};
use crate::import::{self, AccountImport, EntryImport, Marker, PruneRequest};
use crate::model::{Store, StoreError};
use crate::scoped_storage::{self, ScopedEntry};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const STORE_FILE_NAME: &str = "desktop-app-store.sqlite3";
const STORE_DERIVATION_VERSION: &str = "1";
const ENTRY_STORE: &str = "app";
const AUTHORITY_SENTINEL_FILE_NAME: &str = "desktop-app-authority-v1";
const LEGACY_AUTHORITY_MARKER_KEY: &str = "legacy_import.authority";
const LEGACY_AUTHORITY_MARKER_VALUE: &str = "committed.v1";
const LOOKUP_KEY_MAX_BYTES: usize = 1024;
const ENTRY_VALUE_MAX_BYTES: usize = 8 * 1024 * 1024;
const MARKER_VALUE_MAX_BYTES: usize = 64 * 1024;

struct Inner {
    store: Option<Store>,
    stamp: f64,
    authority_expected: bool,
    status: Value,
}

pub struct AppStorage {
    inner: Mutex<Inner>,
    sentinel_path: PathBuf,
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

fn lookup_key(value: &Value, what: &str) -> Result<String> {
    let key = value
        .as_str()
        .ok_or_else(|| anyhow!("{what} must be a string"))?;
    if key.is_empty() || key.len() > LOOKUP_KEY_MAX_BYTES {
        bail!("{what} is empty or too long");
    }
    Ok(key.to_owned())
}

fn bounded_string(value: &Value, what: &str, max: usize) -> Result<String> {
    let text = value
        .as_str()
        .ok_or_else(|| anyhow!("{what} must be a string"))?;
    if text.len() > max {
        bail!("{what} exceeds {max} bytes");
    }
    Ok(text.to_owned())
}

fn store_error(error: StoreError) -> anyhow::Error {
    anyhow!(error.to_string())
}

impl AppStorage {
    pub fn open(user_data: &Path) -> Self {
        let sentinel_path = user_data.join(AUTHORITY_SENTINEL_FILE_NAME);
        let authority_expected = sentinel_path.exists();
        let path = user_data.join(STORE_FILE_NAME);
        let (store, status) = match Store::open(path.clone(), Some(STORE_DERIVATION_VERSION)) {
            Ok(store) => {
                let outcome = store.outcome();
                let status = json!({
                    "available": true,
                    "authorityExpected": authority_expected,
                    "schemaVersion": outcome.schema_version,
                    "quarantined": outcome.quarantined_path.is_some(),
                    "quarantineReason": outcome.quarantine_reason,
                    "unavailableReason": Value::Null,
                });
                if let Some(quarantined) = &outcome.quarantined_path {
                    log::warn!("The app store was quarantined to {quarantined}");
                }
                (Some(store), status)
            }
            Err(error) => {
                log::error!("Failed to open the app store at {}: {error}", path.display());
                let status = json!({
                    "available": false,
                    "authorityExpected": authority_expected,
                    "schemaVersion": 0,
                    "quarantined": false,
                    "quarantineReason": Value::Null,
                    "unavailableReason": error.to_string(),
                });
                (None, status)
            }
        };
        Self {
            inner: Mutex::new(Inner {
                store,
                stamp: 0.0,
                authority_expected,
                status,
            }),
            sentinel_path,
        }
    }

    pub fn is_available(&self) -> bool {
        self.inner.lock().map(|inner| inner.store.is_some()).unwrap_or(false)
    }

    fn with_store<T>(&self, job: impl FnOnce(&mut Store, &mut f64) -> Result<T>) -> Result<T> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| anyhow!("app store lock was poisoned"))?;
        let Inner { store, stamp, .. } = &mut *inner;
        let store = store.as_mut().ok_or_else(|| anyhow!("the app store is unavailable"))?;
        job(store, stamp)
    }

    fn next_stamp(stamp: &mut f64) -> f64 {
        let now = now_ms();
        *stamp = if now > *stamp { now } else { *stamp + 1.0 };
        *stamp
    }

    fn observe_stamp(stamp: &mut f64, value: f64) {
        if value > *stamp {
            *stamp = value;
        }
    }

    pub fn status(&self) -> Value {
        let inner = self.inner.lock().expect("app store lock");
        let mut status = inner.status.clone();
        status["authorityExpected"] = Value::Bool(inner.authority_expected);
        status
    }

    // Accounts ---------------------------------------------------------------

    pub fn all_accounts(&self) -> Result<Value> {
        self.with_store(|store, _| {
            let entries = accounts::all_accounts(store.connection()).map_err(store_error)?;
            Ok(serde_json::to_value(entries)?)
        })
    }

    pub fn account(&self, key: &Value) -> Result<Value> {
        let key = lookup_key(key, "account storage key")?;
        self.with_store(|store, _| {
            let entry = accounts::account(store.connection(), &key).map_err(store_error)?;
            Ok(serde_json::to_value(entry)?)
        })
    }

    pub fn upsert_account(&self, value: &Value) -> Result<Value> {
        let entry: AccountEntry = serde_json::from_value(value.clone()).context("account record")?;
        lookup_key(&json!(entry.storage_key), "account storage key")?;
        self.with_store(|store, _| {
            accounts::upsert_account(store.connection(), &entry).map_err(store_error)?;
            Ok(Value::Null)
        })
    }

    pub fn compare_and_swap_account(&self, value: &Value) -> Result<Value> {
        let request: AccountCompareAndSwap =
            serde_json::from_value(value.clone()).context("account compare-and-swap request")?;
        self.with_store(|store, _| {
            let swapped =
                accounts::compare_and_swap_account(store.connection_mut(), &request).map_err(store_error)?;
            Ok(Value::Bool(swapped))
        })
    }

    pub fn delete_account(&self, key: &Value) -> Result<Value> {
        let key = lookup_key(key, "account storage key")?;
        self.with_store(|store, _| {
            accounts::delete_account(store.connection(), &key).map_err(store_error)?;
            Ok(Value::Null)
        })
    }

    pub fn import_accounts(&self, value: &Value) -> Result<Value> {
        let request: AccountImport = serde_json::from_value(value.clone()).context("account import request")?;
        self.with_store(|store, _| {
            let report = import::import_accounts(store, request).map_err(store_error)?;
            Ok(serde_json::to_value(report)?)
        })
    }

    pub fn prune_accounts(&self, value: &Value) -> Result<Value> {
        let request: PruneRequest = serde_json::from_value(value.clone()).context("account prune request")?;
        self.with_store(|store, _| {
            let report = import::prune(store, request).map_err(store_error)?;
            Ok(serde_json::to_value(report)?)
        })
    }

    // Known instances ----------------------------------------------------------

    pub fn all_known_instances(&self) -> Result<Value> {
        self.with_store(|store, _| {
            let entries = accounts::all_known_instances(store.connection()).map_err(store_error)?;
            let records: Vec<Value> = entries
                .into_iter()
                .filter_map(|entry| serde_json::from_str::<Value>(entry.record.get()).ok())
                .filter(|record| record.get("instanceKey").and_then(Value::as_str).is_some())
                .collect();
            Ok(Value::Array(records))
        })
    }

    pub fn upsert_known_instance(&self, value: &Value) -> Result<Value> {
        let key = lookup_key(
            value.get("instanceKey").unwrap_or(&Value::Null),
            "known instance key",
        )?;
        for field in ["domain", "displayName"] {
            if !value.get(field).is_some_and(Value::is_string) {
                bail!("known instance {field} must be a string");
            }
        }
        if !value.get("lastUsed").is_some_and(Value::is_number) {
            bail!("known instance lastUsed must be a number");
        }
        let record = serde_json::value::to_raw_value(value)?;
        self.with_store(|store, _| {
            accounts::upsert_known_instance(store.connection(), &KnownInstanceEntry { key, record })
                .map_err(store_error)?;
            Ok(Value::Null)
        })
    }

    pub fn delete_known_instance(&self, key: &Value) -> Result<Value> {
        let key = lookup_key(key, "known instance key")?;
        self.with_store(|store, _| {
            accounts::delete_known_instance(store.connection(), &key).map_err(store_error)?;
            Ok(Value::Null)
        })
    }

    // Scoped entries -----------------------------------------------------------

    fn entry_json(entry: &ScopedEntry) -> Value {
        json!({"key": entry.key, "value": entry.value, "updatedAt": entry.updated_at})
    }

    pub fn load_entries(&self, scope: &Value) -> Result<Value> {
        let scope = lookup_key(scope, "storage scope")?;
        self.with_store(|store, stamp| {
            let entries =
                scoped_storage::scope_entries(store.connection(), ENTRY_STORE, &scope).map_err(store_error)?;
            Ok(Value::Array(
                entries
                    .iter()
                    .map(|entry| {
                        Self::observe_stamp(stamp, entry.updated_at);
                        Self::entry_json(entry)
                    })
                    .collect(),
            ))
        })
    }

    pub fn get_entry(&self, scope: &Value, key: &Value) -> Result<Value> {
        let scope = lookup_key(scope, "storage scope")?;
        let key = lookup_key(key, "storage key")?;
        self.with_store(|store, stamp| {
            let entry =
                scoped_storage::entry(store.connection(), ENTRY_STORE, &scope, &key).map_err(store_error)?;
            Ok(match entry {
                Some(entry) => {
                    Self::observe_stamp(stamp, entry.updated_at);
                    Self::entry_json(&entry)
                }
                None => Value::Null,
            })
        })
    }

    pub fn set_entry(&self, scope: &Value, key: &Value, value: &Value) -> Result<Value> {
        let scope = lookup_key(scope, "storage scope")?;
        let key = lookup_key(key, "storage key")?;
        let value = bounded_string(value, "storage value", ENTRY_VALUE_MAX_BYTES)?;
        self.with_store(|store, stamp| {
            let entry = ScopedEntry {
                store: ENTRY_STORE.to_owned(),
                scope,
                key,
                value,
                updated_at: Self::next_stamp(stamp),
            };
            scoped_storage::set_entry(store.connection(), &entry).map_err(store_error)?;
            Ok(Value::Null)
        })
    }

    pub fn delete_entry(&self, scope: &Value, key: &Value) -> Result<Value> {
        let scope = lookup_key(scope, "storage scope")?;
        let key = lookup_key(key, "storage key")?;
        self.with_store(|store, _| {
            scoped_storage::delete_entry(store.connection(), ENTRY_STORE, &scope, &key).map_err(store_error)?;
            Ok(Value::Null)
        })
    }

    pub fn clear_scope(&self, scope: &Value) -> Result<Value> {
        let scope = lookup_key(scope, "storage scope")?;
        self.with_store(|store, _| {
            scoped_storage::clear_scope(store.connection(), &scope).map_err(store_error)?;
            Ok(Value::Null)
        })
    }

    pub fn clear_all_except(&self, keys: &Value) -> Result<Value> {
        let keys: Vec<String> = keys
            .as_array()
            .ok_or_else(|| anyhow!("storage retained keys must be an array"))?
            .iter()
            .map(|key| lookup_key(key, "storage retained key"))
            .collect::<Result<_>>()?;
        self.with_store(|store, _| {
            scoped_storage::clear_store_except(store.connection(), ENTRY_STORE, &keys).map_err(store_error)?;
            Ok(Value::Null)
        })
    }

    pub fn set_many(&self, writes: &Value) -> Result<Value> {
        let writes = writes
            .as_array()
            .ok_or_else(|| anyhow!("storage writes must be an array"))?;
        let mut requested = Vec::with_capacity(writes.len());
        for write in writes {
            let null = Value::Null;
            requested.push((
                lookup_key(write.get("scope").unwrap_or(&null), "storage write scope")?,
                lookup_key(write.get("key").unwrap_or(&null), "storage write key")?,
                bounded_string(write.get("value").unwrap_or(&null), "storage write value", ENTRY_VALUE_MAX_BYTES)?,
                write.get("ifAbsent").and_then(Value::as_bool).unwrap_or(false),
            ));
        }
        self.with_store(|store, stamp| {
            let mut present = HashSet::new();
            let scopes: HashSet<&str> = requested
                .iter()
                .filter(|(_, _, _, if_absent)| *if_absent)
                .map(|(scope, ..)| scope.as_str())
                .collect();
            for scope in scopes {
                for entry in
                    scoped_storage::scope_entries(store.connection(), ENTRY_STORE, scope).map_err(store_error)?
                {
                    present.insert((scope.to_owned(), entry.key));
                }
            }
            let entries: Vec<ScopedEntry> = requested
                .into_iter()
                .filter(|(scope, key, _, if_absent)| !(*if_absent && present.contains(&(scope.clone(), key.clone()))))
                .map(|(scope, key, value, _)| ScopedEntry {
                    store: ENTRY_STORE.to_owned(),
                    scope,
                    key,
                    value,
                    updated_at: Self::next_stamp(stamp),
                })
                .collect();
            if entries.is_empty() {
                return Ok(Value::Null);
            }
            let report = import::import_entries(store, EntryImport { entries, marker: None }).map_err(store_error)?;
            if !report.skipped.is_empty() {
                let reasons: Vec<String> = report
                    .skipped
                    .iter()
                    .map(|skipped| format!("{}: {}", skipped.key, skipped.reason))
                    .collect();
                bail!("the app store refused writes: {}", reasons.join("; "));
            }
            Ok(Value::Null)
        })
    }

    pub fn import_entries(&self, request: &Value) -> Result<Value> {
        let null = Value::Null;
        let raw_entries = request
            .get("entries")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("storage import entries must be an array"))?;
        let mut entries = Vec::with_capacity(raw_entries.len());
        for entry in raw_entries {
            entries.push(ScopedEntry {
                store: ENTRY_STORE.to_owned(),
                scope: lookup_key(entry.get("scope").unwrap_or(&null), "storage import scope")?,
                key: lookup_key(entry.get("key").unwrap_or(&null), "storage import key")?,
                value: bounded_string(entry.get("value").unwrap_or(&null), "storage import value", ENTRY_VALUE_MAX_BYTES)?,
                updated_at: entry
                    .get("updatedAt")
                    .and_then(Value::as_f64)
                    .filter(|value| value.is_finite())
                    .ok_or_else(|| anyhow!("storage import updatedAt must be a finite number"))?,
            });
        }
        let marker = match request.get("marker") {
            Some(Value::Object(marker)) => Some(Marker {
                key: lookup_key(marker.get("key").unwrap_or(&null), "storage import marker key")?,
                value: bounded_string(marker.get("value").unwrap_or(&null), "storage import marker value", MARKER_VALUE_MAX_BYTES)?,
            }),
            _ => None,
        };
        self.with_store(|store, stamp| {
            for entry in &entries {
                Self::observe_stamp(stamp, entry.updated_at);
            }
            let report = import::import_entries(store, EntryImport { entries, marker }).map_err(store_error)?;
            Ok(serde_json::to_value(report)?)
        })
    }

    pub fn get_marker(&self, key: &Value) -> Result<Value> {
        let key = lookup_key(key, "store marker key")?;
        self.with_store(|store, _| Ok(json!(store.metadata(&key).map_err(store_error)?)))
    }

    pub fn set_marker(&self, key: &Value, value: &Value) -> Result<Value> {
        let key = lookup_key(key, "store marker key")?;
        let value = bounded_string(value, "store marker value", MARKER_VALUE_MAX_BYTES)?;
        self.with_store(|store, _| store.set_metadata(&key, &value).map_err(store_error))?;
        if key == LEGACY_AUTHORITY_MARKER_KEY {
            let expected = if value == LEGACY_AUTHORITY_MARKER_VALUE {
                crate::config::write_atomically(&self.sentinel_path, b"1\n")?;
                Some(true)
            } else if value.is_empty() {
                let _ = std::fs::remove_file(&self.sentinel_path);
                Some(false)
            } else {
                None
            };
            if let Some(expected) = expected {
                self.inner.lock().expect("app store lock").authority_expected = expected;
            }
        }
        Ok(Value::Null)
    }

    /// Internal metadata used by this shell (remembered discovery documents).
    pub fn internal_metadata(&self, key: &str) -> Option<String> {
        self.with_store(|store, _| store.metadata(key).map_err(store_error)).ok().flatten()
    }

    pub fn set_internal_metadata(&self, key: &str, value: &str) {
        if let Err(error) = self.with_store(|store, _| store.set_metadata(key, value).map_err(store_error)) {
            log::warn!("Failed to write app store metadata {key}: {error}");
        }
    }
}
