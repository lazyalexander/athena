use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Lightweight file metadata fingerprint used to detect concurrent external edits
/// between reading a file and atomically replacing it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileFingerprint {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
}

impl FileFingerprint {
    pub fn capture(path: &Path) -> io::Result<Self> {
        let meta = fs::metadata(path)?;
        Ok(Self::from_metadata(&meta))
    }

    fn from_metadata(meta: &fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self {
                len: meta.len(),
                modified: meta.modified().ok(),
                ino: meta.ino(),
                ctime: meta.ctime(),
                ctime_nsec: meta.ctime_nsec(),
            }
        }
        #[cfg(not(unix))]
        {
            Self {
                len: meta.len(),
                modified: meta.modified().ok(),
            }
        }
    }
}

/// Atomically writes `content` to `target`:
/// 1. Creates a unique hidden temp file in `target`'s parent directory via `create_new(true)`.
/// 2. Writes all bytes and calls `sync_data()`.
/// 3. Preserves existing file permissions if `target` already exists.
/// 4. Renames the temp file over `target` (atomic within the same filesystem).
/// 5. Best-effort `sync_all()` on the parent directory so the directory entry is durable.
///
/// If any step fails, the temporary file is removed and `target` remains untouched.
pub fn atomic_write_file(target: &Path, content: &[u8]) -> Result<(), String> {
    atomic_write_file_checked(target, content, None)
}

/// Same as `atomic_write_file`, but verifies `target`'s metadata still matches `expected`
/// immediately before the atomic rename so concurrent external edits are never silently clobbered.
pub fn atomic_write_file_checked(
    target: &Path,
    content: &[u8],
    expected: Option<&FileFingerprint>,
) -> Result<(), String> {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| {
        format!(
            "failed to create parent directory {}: {e}",
            parent.display()
        )
    })?;

    let existing_perms = fs::metadata(target).ok().map(|m| m.permissions());
    let (tmp_path, mut tmp_file) = create_unique_tmp_file(parent)?;

    let write_res = (|| -> Result<(), String> {
        tmp_file
            .write_all(content)
            .map_err(|e| format!("failed to write temp file {}: {e}", tmp_path.display()))?;
        tmp_file
            .sync_data()
            .map_err(|e| format!("failed to sync temp file {}: {e}", tmp_path.display()))?;
        if let Some(perms) = existing_perms {
            let _ = tmp_file.set_permissions(perms);
        }
        drop(tmp_file);

        if let Some(expected_fp) = expected {
            let current_fp = FileFingerprint::capture(target).map_err(|e| {
                format!(
                    "target file {} changed or vanished during edit: {e}",
                    target.display()
                )
            })?;
            if &current_fp != expected_fp {
                return Err(format!(
                    "file '{}' was modified externally during edit; re-read the file and retry",
                    target.display()
                ));
            }
        }

        fs::rename(&tmp_path, target)
            .map_err(|e| format!("failed to atomically replace {}: {e}", target.display()))?;
        sync_parent_dir(parent);
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

fn create_unique_tmp_file(parent: &Path) -> Result<(PathBuf, File), String> {
    let pid = std::process::id();
    for _ in 0..32 {
        let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path = parent.join(format!(".athena-tmp-{pid}-{seq}.tmp"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        {
            Ok(file) => return Ok((tmp_path, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(format!(
                    "failed to create temp file in {}: {err}",
                    parent.display()
                ));
            }
        }
    }
    Err(format!(
        "failed to allocate unique temp file in {} after 32 attempts",
        parent.display()
    ))
}

fn sync_parent_dir(parent: &Path) {
    if let Ok(dir) = File::open(parent) {
        let _ = dir.sync_all();
    }
}

/// Removes orphaned Athena temporary files (`.athena-tmp-*.tmp` and legacy `.*.meta.json.tmp`)
/// in `dir` that are regular files (never symlinks) and at least `max_age` old.
/// Returns the number of removed files.
pub fn cleanup_stale_tmp_files(dir: &Path, max_age: Duration) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let now = SystemTime::now();
    let mut removed = 0usize;

    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !is_athena_tmp_filename(name) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let is_stale = if max_age.is_zero() {
            true
        } else {
            meta.modified()
                .ok()
                .and_then(|m| now.duration_since(m).ok())
                .is_some_and(|age| age >= max_age)
        };
        if is_stale && fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

fn is_athena_tmp_filename(name: &str) -> bool {
    (name.starts_with(".athena-tmp-") && name.ends_with(".tmp"))
        || (name.starts_with('.') && name.ends_with(".meta.json.tmp"))
}
