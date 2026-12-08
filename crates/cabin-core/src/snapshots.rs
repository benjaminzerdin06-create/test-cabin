//! Saved states of the test disk. The VM has to be off, because a disk copied
//! while Debian writes to it would be damaged.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

use crate::vm::{Disk, Vm};

impl Vm {
    pub(crate) fn snapshot_dir(&self) -> PathBuf {
        self.dir.join("snapshots")
    }

    fn snapshot(&self, name: &str) -> Result<PathBuf> {
        ensure!(
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "the name {name:?} may only use letters, digits, - and _"
        );
        Ok(self.snapshot_dir().join(format!("{name}.qcow2")))
    }

    /// Names and sizes in MB.
    pub fn snapshots(&self) -> Result<Vec<(String, u64)>> {
        let dir = self.snapshot_dir();
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut list = Vec::new();
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == "qcow2") {
                let name = path.file_stem().unwrap_or_default().to_string_lossy();
                list.push((name.into_owned(), fs::metadata(&path)?.len() >> 20));
            }
        }
        list.sort();
        Ok(list)
    }

    pub fn save_snapshot(&self, name: &str) -> Result<()> {
        let file = self.snapshot(name)?;
        let _lock = self.lock()?;
        ensure!(!self.is_running(), "run `cabin down` first");
        ensure!(!file.exists(), "a snapshot called {name} already exists");
        fs::create_dir_all(self.snapshot_dir())?;
        copy(&self.disk(Disk::Work), &file)
    }

    /// Replaces the test disk. Its current state is lost.
    pub fn restore_snapshot(&self, name: &str) -> Result<()> {
        let file = self.snapshot(name)?;
        let _lock = self.lock()?;
        ensure!(!self.is_running(), "run `cabin down` first");
        ensure!(file.is_file(), "there is no snapshot called {name}");
        copy(&file, &self.disk(Disk::Work))
    }

    pub fn delete_snapshot(&self, name: &str) -> Result<()> {
        let file = self.snapshot(name)?;
        fs::remove_file(file).with_context(|| format!("there is no snapshot called {name}"))
    }
}

/// Copies under another name first, so a full drive cannot leave half a disk.
fn copy(from: &Path, to: &Path) -> Result<()> {
    let partial = to.with_extension("partial");
    let copied = fs::copy(from, &partial)
        .and_then(|_| fs::rename(&partial, to))
        .with_context(|| format!("could not copy {}", from.display()));
    if copied.is_err() {
        let _ = fs::remove_file(partial);
    }
    copied
}
