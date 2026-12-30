//! GC roots that keep a queued path in the store until it is uploaded: a symlink
//! `<gcroots_dir>/<hash>-<name>` to the store path.

use std::io;
use std::path::{Path, PathBuf};

use speichr_protocol::StorePath;

#[derive(Debug, Clone)]
pub struct GcRoots {
    dir: PathBuf,
}

impl GcRoots {
    pub const fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn link(&self, path: &StorePath) -> PathBuf {
        self.dir.join(path.basename())
    }

    /// Creates the directory and the root of every path. Fails when `path` is not in the store.
    pub async fn add(&self, paths: &[StorePath]) -> io::Result<()> {
        tokio::fs::create_dir_all(&self.dir).await.map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("cannot create {}: {e}", self.dir.display()),
            )
        })?;
        for path in paths {
            let target = PathBuf::from(path.to_string());
            tokio::fs::symlink_metadata(&target).await.map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("{} is not in the store: {e}", target.display()),
                )
            })?;
            let link = self.link(path);
            remove_link(&link).await?;
            tokio::fs::symlink(&target, &link).await.map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("cannot create the GC root {}: {e}", link.display()),
                )
            })?;
        }
        Ok(())
    }

    /// Removes the roots of the paths. Roots that are gone already are fine.
    pub async fn remove(&self, paths: &[StorePath]) -> io::Result<()> {
        for path in paths {
            remove_link(&self.link(path)).await?;
        }
        Ok(())
    }
}

/// Removes a link; one that does not exist is fine.
async fn remove_link(link: &Path) -> io::Result<()> {
    match tokio::fs::remove_file(link).await {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(io::Error::new(
            e.kind(),
            format!("cannot remove the GC root {}: {e}", link.display()),
        )),
        _ => Ok(()),
    }
}
