//! File storage on disk: the only place where the server writes file bytes.
//!
//! A file is at `<data>/files/<first 2 characters of id>/<id>`, where `id` is the SHA-256 of its
//! content (hex). Equal bytes are stored once. An upload is streamed to a temporary file and
//! renamed only after the size check.

use std::path::{Path, PathBuf};

use axum::body::Bytes;
use futures_util::{Stream, StreamExt};
use koksha_proto::files::is_file_id;
use sha2::{Digest, Sha256};
use tokio::fs;
use tokio::io::AsyncWriteExt;

use crate::crypto::random_bytes;

#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error("the file is larger than allowed")]
    TooLarge,
    #[error("the server is out of disk space")]
    NoSpace,
    #[error("empty file")]
    Empty,
    #[error("upload interrupted: {0}")]
    Body(String),
    #[error("file system: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone)]
pub struct FileStore {
    root: PathBuf,
    /// Disk space files never take: the database needs it to keep working.
    reserve: u64,
}

const SPACE_CHECK_EVERY: u64 = 8 * 1024 * 1024;

/// Space of the disk with a directory, bytes.
#[derive(Debug, Clone, Copy)]
pub struct DiskSpace {
    pub free: u64,
    pub total: u64,
}

pub fn disk_space(dir: &Path) -> Result<DiskSpace, std::io::Error> {
    let s = fs4::statvfs(dir)?;
    Ok(DiskSpace {
        free: s.available_space(),
        total: s.total_space(),
    })
}

/// An uploaded file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    pub id: String,
    pub size: u64,
}

impl FileStore {
    pub fn new(data_dir: &Path, reserve: u64) -> Self {
        Self {
            root: data_dir.join("files"),
            reserve,
        }
    }

    /// Path of a file by `id` (only for a valid `id`).
    pub fn path(&self, id: &str) -> Option<PathBuf> {
        is_file_id(id).then(|| self.root.join(&id[..2]).join(id))
    }

    /// Accepts a stream of bytes, at most `max`.
    pub async fn put<S, E>(&self, mut body: S, max: u64) -> Result<Stored, FileError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
        E: std::fmt::Display,
    {
        let tmp_dir = self.root.join("tmp");
        fs::create_dir_all(&tmp_dir).await?;
        self.check_space().await?;
        let tmp = tmp_dir.join(hex(&random_bytes::<12>()));
        let result = self.write_tmp(&tmp, &mut body, max).await;
        let (id, size) = match result {
            Ok(v) => v,
            Err(e) => {
                let _ = fs::remove_file(&tmp).await;
                return Err(e);
            }
        };
        let dest = self.root.join(&id[..2]).join(&id);
        if fs::try_exists(&dest).await? {
            fs::remove_file(&tmp).await?;
        } else {
            fs::create_dir_all(self.root.join(&id[..2])).await?;
            fs::rename(&tmp, &dest).await?;
        }
        Ok(Stored { id, size })
    }

    async fn check_space(&self) -> Result<(), FileError> {
        if self.reserve == 0 {
            return Ok(());
        }
        let root = self.root.clone();
        let free = tokio::task::spawn_blocking(move || disk_space(&root))
            .await
            .map_err(std::io::Error::other)??
            .free;
        (free > self.reserve)
            .then_some(())
            .ok_or(FileError::NoSpace)
    }

    async fn write_tmp<S, E>(
        &self,
        tmp: &Path,
        body: &mut S,
        max: u64,
    ) -> Result<(String, u64), FileError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
        E: std::fmt::Display,
    {
        let mut file = fs::File::create(tmp).await?;
        let mut hasher = Sha256::new();
        let mut size: u64 = 0;
        let mut checked: u64 = 0;
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(|e| FileError::Body(e.to_string()))?;
            size += chunk.len() as u64;
            if size > max {
                return Err(FileError::TooLarge);
            }
            // Others upload at the same time, so the space is looked at again along the way.
            if size - checked > SPACE_CHECK_EVERY {
                self.check_space().await?;
                checked = size;
            }
            hasher.update(&chunk);
            file.write_all(&chunk).await?;
        }
        if size == 0 {
            return Err(FileError::Empty);
        }
        file.flush().await?;
        file.sync_all().await?;
        Ok((hex(&hasher.finalize()), size))
    }

    /// Erases a file (if it exists).
    pub async fn remove(&self, id: &str) -> Result<(), std::io::Error> {
        let Some(path) = self.path(id) else {
            return Ok(());
        };
        match fs::remove_file(path).await {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Removes abandoned temporary files (interrupted uploads).
    pub async fn clean_tmp(&self) -> Result<usize, std::io::Error> {
        let mut removed = 0;
        let Ok(mut dir) = fs::read_dir(self.root.join("tmp")).await else {
            return Ok(0);
        };
        while let Some(entry) = dir.next_entry().await? {
            let old = entry
                .metadata()
                .await?
                .modified()?
                .elapsed()
                .is_ok_and(|age| age.as_secs() > 3600);
            if old {
                fs::remove_file(entry.path()).await?;
                removed += 1;
            }
        }
        Ok(removed)
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunks(parts: &[&'static [u8]]) -> impl Stream<Item = Result<Bytes, String>> + Unpin {
        futures_util::stream::iter(
            parts
                .iter()
                .map(|p| Ok(Bytes::from_static(p)))
                .collect::<Vec<_>>(),
        )
    }

    #[tokio::test]
    async fn stores_by_hash_once() {
        let dir = std::env::temp_dir().join(format!("koksha-files-{}", hex(&random_bytes::<6>())));
        let store = FileStore::new(&dir, 0);
        let a = store
            .put(chunks(&[b"abc", b"def"]), 100)
            .await
            .expect("put");
        let b = store.put(chunks(&[b"abcdef"]), 100).await.expect("put");
        assert_eq!(a, b);
        assert_eq!(a.size, 6);
        assert_eq!(
            a.id,
            "bef57ec7f53a6d40beb640a780a639c83bc29ac8a9816f1fc6c5c6dcd93c4721"
        );
        let path = store.path(&a.id).expect("path");
        assert_eq!(std::fs::read(path).expect("read"), b"abcdef");
        assert!(matches!(
            store.put(chunks(&[b"0123456789"]), 5).await,
            Err(FileError::TooLarge)
        ));
        assert!(matches!(
            store.put(chunks(&[]), 5).await,
            Err(FileError::Empty)
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn keeps_the_reserve() {
        let dir = std::env::temp_dir().join(format!("koksha-files-{}", hex(&random_bytes::<6>())));
        let store = FileStore::new(&dir, u64::MAX);
        assert!(matches!(
            store.put(chunks(&[b"abc"]), 100).await,
            Err(FileError::NoSpace)
        ));
        let _ = std::fs::remove_dir_all(dir);
    }
}
