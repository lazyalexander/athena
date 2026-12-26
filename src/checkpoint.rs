use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::fs_atomic::atomic_write_file;
use crate::history::now_millis;

const MAX_CHECKPOINTS: usize = 20;
const MAX_BACKUP_FILE_BYTES: u64 = 2 * 1024 * 1024;

pub type SharedCheckpoints = Arc<Mutex<TurnCheckpointManager>>;

#[derive(Debug, Clone)]
enum FileBackup {
    Existed(Vec<u8>),
    DidNotExist,
}

#[derive(Debug, Clone)]
struct TurnCheckpoint {
    id: usize,
    label: String,
    #[allow(dead_code)]
    timestamp_ms: u64,
    files: BTreeMap<PathBuf, FileBackup>,
}

/// Summary metadata for a stored turn checkpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointSummary {
    pub id: usize,
    pub label: String,
    pub file_count: usize,
    pub files: Vec<String>,
}

/// Result returned after reverting the most recent turn checkpoint via `/undo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoSummary {
    pub checkpoint_id: usize,
    pub label: String,
    pub restored_files: Vec<String>,
    pub removed_files: Vec<String>,
}

/// Tracks per-turn original file states inside a workspace so edits can be reverted atomically with `/undo`.
#[derive(Debug)]
pub struct TurnCheckpointManager {
    workspace_root: PathBuf,
    next_id: usize,
    active: Option<TurnCheckpoint>,
    stack: Vec<TurnCheckpoint>,
}

impl TurnCheckpointManager {
    pub fn new(workspace_root: impl AsRef<Path>) -> Self {
        let raw = workspace_root.as_ref();
        let workspace_root = fs::canonicalize(raw).unwrap_or_else(|_| raw.to_path_buf());
        Self {
            workspace_root,
            next_id: 1,
            active: None,
            stack: Vec::new(),
        }
    }

    pub fn shared(self) -> SharedCheckpoints {
        Arc::new(Mutex::new(self))
    }

    pub fn begin_turn(&mut self, label: &str) {
        let truncated = label
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(80)
            .collect::<String>();
        let id = self.next_id;
        self.next_id += 1;
        self.active = Some(TurnCheckpoint {
            id,
            label: truncated,
            timestamp_ms: now_millis(),
            files: BTreeMap::new(),
        });
    }

    /// Captures the original contents of `target_abs` (or `DidNotExist`) on its FIRST mutation
    /// within the active turn so multiple edits to the same file roll back cleanly to pre-turn state.
    pub fn record_before_write(&mut self, target_abs: &Path) {
        let Some(active) = self.active.as_mut() else {
            return;
        };
        if !target_abs.starts_with(&self.workspace_root) {
            return;
        }
        if active.files.contains_key(target_abs) {
            return;
        }

        let backup = match fs::symlink_metadata(target_abs) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_BACKUP_FILE_BYTES {
                    return;
                }
                match fs::read(target_abs) {
                    Ok(bytes) => FileBackup::Existed(bytes),
                    Err(_) => return,
                }
            }
            Err(_) => FileBackup::DidNotExist,
        };
        active.files.insert(target_abs.to_path_buf(), backup);
    }

    /// Commits the active turn checkpoint if at least one file was recorded as modified/created/deleted.
    pub fn finish_turn(&mut self) {
        let Some(done) = self.active.take() else {
            return;
        };
        if done.files.is_empty() {
            return;
        }
        self.stack.push(done);
        if self.stack.len() > MAX_CHECKPOINTS {
            let overflow = self.stack.len() - MAX_CHECKPOINTS;
            self.stack.drain(0..overflow);
        }
    }

    pub fn list(&self) -> Vec<CheckpointSummary> {
        self.stack
            .iter()
            .rev()
            .map(|cp| CheckpointSummary {
                id: cp.id,
                label: cp.label.clone(),
                file_count: cp.files.len(),
                files: cp
                    .files
                    .keys()
                    .map(|p| self.rel_display(p))
                    .collect(),
            })
            .collect()
    }

    /// Reverts the most recent committed turn checkpoint atomically.
    pub fn undo_last(&mut self) -> Result<UndoSummary, String> {
        let Some(cp) = self.stack.pop() else {
            return Err("no checkpoints available to undo".to_string());
        };

        let mut restored_files = Vec::new();
        let mut removed_files = Vec::new();
        for (abs_path, backup) in &cp.files {
            if !abs_path.starts_with(&self.workspace_root) {
                continue;
            }
            let rel = self.rel_display(abs_path);
            match backup {
                FileBackup::Existed(bytes) => {
                    if let Some(parent) = abs_path.parent() {
                        fs::create_dir_all(parent).map_err(|e| {
                            format!("failed to create parent dir for {rel}: {e}")
                        })?;
                    }
                    atomic_write_file(abs_path, bytes)
                        .map_err(|e| format!("failed to restore {rel}: {e}"))?;
                    restored_files.push(rel);
                }
                FileBackup::DidNotExist => {
                    if abs_path.exists() {
                        fs::remove_file(abs_path)
                            .map_err(|e| format!("failed to remove {rel}: {e}"))?;
                        removed_files.push(rel);
                    }
                }
            }
        }

        Ok(UndoSummary {
            checkpoint_id: cp.id,
            label: cp.label,
            restored_files,
            removed_files,
        })
    }

    fn rel_display(&self, abs: &Path) -> String {
        abs.strip_prefix(&self.workspace_root)
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| abs.display().to_string())
    }
}
