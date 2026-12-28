//! Durable store for the application preferences.
//!
//! The store owns one [`Preferences`] value, persisted as a single JSON document
//! under the daemon data directory and written atomically. A patch is applied to
//! a candidate copy, persisted, and only then committed in memory under one lock,
//! so a failed write leaves the previous preferences intact. An absent document
//! yields the defaults, so the daemon always serves a usable value.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use a2a_core::preferences::{Preferences, PreferencesPatch};

const STORE_FILE: &str = "preferences.json";

/// Why a preferences store operation failed.
#[derive(Debug)]
pub enum StoreError {
    /// The candidate state could not be persisted; memory is unchanged.
    Io(io::Error),
}

/// The preferences registry with durable persistence.
pub struct PreferencesStore {
    path: Option<PathBuf>,
    data: Mutex<Preferences>,
}

impl PreferencesStore {
    /// Open the store under `dir`, loading an existing document or defaulting.
    pub fn open(dir: &Path) -> io::Result<Self> {
        let path = dir.join(STORE_FILE);
        let data = if path.exists() {
            load(&path)?
        } else {
            Preferences::default()
        };
        Ok(Self {
            path: Some(path),
            data: Mutex::new(data),
        })
    }

    /// Build an in-memory store that persists nothing.
    pub fn in_memory() -> Self {
        Self {
            path: None,
            data: Mutex::new(Preferences::default()),
        }
    }

    /// The current preferences.
    pub fn get(&self) -> Preferences {
        *self.lock()
    }

    /// Apply a partial update, persist it, and commit it in memory.
    pub fn update(&self, patch: PreferencesPatch) -> Result<Preferences, StoreError> {
        let mut guard = self.lock();
        let mut candidate = *guard;
        candidate.apply_patch(patch);
        self.persist(&candidate).map_err(StoreError::Io)?;
        *guard = candidate;
        Ok(candidate)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Preferences> {
        self.data.lock().expect("preferences store mutex poisoned")
    }

    fn persist(&self, data: &Preferences) -> io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let bytes = serde_json::to_vec_pretty(data)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, &bytes)?;
        std::fs::rename(&tmp, path)
    }
}

/// Load a stored preferences document, rejecting malformed data on reload.
fn load(path: &Path) -> io::Result<Preferences> {
    let bytes = std::fs::read(path)?;
    serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use a2a_core::preferences::Appearance;
    use uuid::Uuid;

    fn tempdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("a2a-prefs-store-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn an_absent_document_yields_defaults() {
        let store = PreferencesStore::in_memory();
        assert_eq!(store.get(), Preferences::default());
    }

    #[test]
    fn an_update_persists_and_survives_reload() {
        let dir = tempdir();
        {
            let store = PreferencesStore::open(&dir).unwrap();
            store
                .update(PreferencesPatch {
                    appearance: Some(Appearance::Dark),
                    ..PreferencesPatch::default()
                })
                .unwrap();
        }
        let reopened = PreferencesStore::open(&dir).unwrap();
        assert_eq!(reopened.get().appearance, Appearance::Dark);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_failed_write_leaves_the_previous_state_intact() {
        let dir = tempdir();
        let store = PreferencesStore::open(&dir).unwrap();
        store
            .update(PreferencesPatch {
                appearance: Some(Appearance::Light),
                ..PreferencesPatch::default()
            })
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(matches!(
            store.update(PreferencesPatch {
                appearance: Some(Appearance::Dark),
                ..PreferencesPatch::default()
            }),
            Err(StoreError::Io(_))
        ));
        // The in-memory value is the last successful one, not the failed update.
        assert_eq!(store.get().appearance, Appearance::Light);
    }
}
