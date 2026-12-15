//! The learned history as the engine holds it: the history in memory behind a
//! read/write lock, and where and how it is saved.
//!
//! Lock order: `store` is always taken before `history`. `store` serializes
//! everything that touches the file (saving, attaching, resetting); file I/O
//! happens with `store` held and `history` released, so a conversion or a
//! `learn` never waits for the disk.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard};

use crate::candidate::Candidate;
use crate::history::{
    HistoryCipher, UserHistory, encrypt_snapshot, is_sensitive_text, load_for_engine,
    remove_history_leftovers,
};

/// What [`crate::Engine::attach_history`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachedHistory {
    /// What happened loading the file, for the log (never history text).
    pub note: Option<String>,
    /// How many items learned before the history was attached were discarded.
    pub discarded: usize,
}

/// Where the history is saved, and whether it may be.
#[derive(Debug)]
struct HistoryStore {
    path: Option<PathBuf>,
    cipher: Option<Arc<dyn HistoryCipher>>,
    /// False when the file exists but could not be read for a reason other
    /// than corruption (no key, permissions): writing would destroy it.
    persist: bool,
}

impl HistoryStore {
    fn writable_path(&self) -> Option<&Path> {
        self.path.as_deref().filter(|_| self.persist)
    }

    /// Finishes `body` (checksum, then encryption if there is a cipher) and
    /// writes it. Call with the store locked and the history lock released.
    fn write(&self, body: Vec<u8>) -> std::io::Result<()> {
        let Some(path) = self.writable_path() else {
            return Ok(());
        };
        let snapshot = UserHistory::finish_snapshot(body);
        let snapshot = match &self.cipher {
            Some(cipher) => encrypt_snapshot(&snapshot, cipher.as_ref())?,
            None => snapshot,
        };
        UserHistory::write_snapshot(path, &snapshot)
    }
}

/// The engine's learned history and its file.
#[derive(Debug)]
pub(crate) struct Learning {
    history: RwLock<UserHistory>,
    /// Where and how the history is saved. The lock also serializes snapshot
    /// writes (and reset writes) without holding the history lock during file
    /// I/O. Always taken before `history`.
    store: Mutex<HistoryStore>,
    /// What went wrong loading the history, if anything.
    warning: Option<String>,
}

impl Learning {
    /// Loads the history at `path` (none: a history kept in memory only).
    /// Never fails: an unreadable history gives an empty one and a warning.
    pub(crate) fn open(path: Option<&Path>, cipher: Option<Arc<dyn HistoryCipher>>) -> Self {
        let (history, warning, persist) = match path {
            Some(path) => {
                let outcome = load_for_engine(path, cipher.as_deref());
                (outcome.history, outcome.note, outcome.persist)
            }
            None => (UserHistory::default(), None, true),
        };
        Self {
            history: RwLock::new(history),
            store: Mutex::new(HistoryStore {
                path: path.map(Path::to_path_buf),
                cipher,
                persist,
            }),
            warning,
        }
    }

    /// The history, for reading. Poisoning is ignored: a panic elsewhere must
    /// not stop conversions.
    pub(crate) fn read(&self) -> RwLockReadGuard<'_, UserHistory> {
        self.history.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, UserHistory> {
        self.history.write().unwrap_or_else(PoisonError::into_inner)
    }

    fn store(&self) -> std::sync::MutexGuard<'_, HistoryStore> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A problem met while loading the history, for the caller to log.
    pub(crate) fn warning(&self) -> Option<&str> {
        self.warning.as_deref()
    }

    /// Whether saves reach the history file.
    pub(crate) fn persisted(&self) -> bool {
        let store = self.store();
        store.path.is_some() && store.persist
    }

    /// See [`crate::Engine::attach_history`].
    pub(crate) fn attach(
        &self,
        path: PathBuf,
        cipher: Option<Arc<dyn HistoryCipher>>,
    ) -> AttachedHistory {
        let mut store = self.store();
        let outcome = load_for_engine(&path, cipher.as_deref());
        let interim = std::mem::replace(&mut *self.write(), outcome.history);
        let discarded = interim.total_len();
        drop(interim);
        *store = HistoryStore {
            path: Some(path),
            cipher,
            persist: outcome.persist,
        };
        AttachedHistory {
            note: outcome.note,
            discarded,
        }
    }

    /// See [`crate::Engine::apply_history_reset`].
    pub(crate) fn apply_reset(&self, seq: u64) -> std::io::Result<bool> {
        let store = self.store();
        let body = {
            let mut history = self.write();
            if !history.reset_if_newer(seq) {
                return Ok(false);
            }
            store
                .writable_path()
                .map(|_| history.encode_snapshot_body())
        };
        // Clearing the history also clears what it left beside the file
        // (backups of unreadable histories, a stale temp file): those hold
        // what the user typed, too.
        if let Some(path) = store.path.as_deref() {
            remove_history_leftovers(path);
        }
        if let Some(body) = body {
            store.write(body)?;
        }
        Ok(true)
    }

    /// Records a committed candidate and its words, unless it looks secret.
    pub(crate) fn learn(&self, candidate: &Candidate) {
        if is_sensitive_text(&candidate.surface) || is_sensitive_text(&candidate.reading) {
            return;
        }
        self.write().record_candidate(candidate);
    }

    /// Records the bigram `prev_surface -> next_surface`, unless either looks
    /// secret.
    pub(crate) fn learn_next_word(&self, prev_surface: &str, next_surface: &str) {
        if is_sensitive_text(prev_surface) || is_sensitive_text(next_surface) {
            return;
        }
        self.write().record_bigram(prev_surface, next_surface);
    }

    /// Records a segment-boundary edit, unless the reading looks secret.
    pub(crate) fn learn_boundaries(
        &self,
        reading: &str,
        initial_lengths: &[usize],
        final_lengths: &[usize],
    ) {
        if is_sensitive_text(reading) {
            return;
        }
        self.write()
            .record_boundary_edit(reading, initial_lengths, final_lengths);
    }

    /// Writes a snapshot of the history to its file, if there is one to write.
    ///
    /// The history read lock is held only while the snapshot is encoded (well
    /// under a millisecond for a full history); the file write and fsync happen
    /// after it is released, so a concurrent `learn` does not wait for disk I/O.
    /// `store` keeps concurrent saves and resets in order.
    pub(crate) fn save(&self) -> std::io::Result<()> {
        let store = self.store();
        if store.writable_path().is_none() {
            return Ok(());
        }
        let body = self.read().encode_snapshot_body();
        store.write(body)
    }
}
