//! Check a whole file selection before publishing any of its destinations.

use crate::EngineError;
use gamel10n_translation::files::hash_bytes;
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    fs::{self, File},
    io::{Read, Write},
    path::Path,
};
use tempfile::{NamedTempFile, TempPath};

const STAGE_BYTES: u64 = 1024 * 1024;
const BUFFER_BYTES: usize = 64 * 1024;

fn conflict(target: &Path) -> EngineError {
    EngineError::Rejected(format!(
        "目标已有不同内容，请先检查现有实现：{}",
        target.display()
    ))
}

fn existing_parent(target: &Path) -> Result<&Path, EngineError> {
    for parent in target.ancestors().skip(1) {
        if parent.is_dir() {
            return Ok(parent);
        }
        if parent.is_file() {
            return Err(EngineError::Rejected(format!(
                "目标目录被文件占用：{}",
                parent.display()
            )));
        }
    }
    Ok(Path::new("."))
}

pub(super) fn preflight_unmodified(target: &Path, bytes: &[u8]) -> Result<bool, EngineError> {
    existing_parent(target)?;
    if !target.try_exists()? {
        return Ok(false);
    }
    if !target.is_file() || target.metadata()?.len() != bytes.len() as u64 {
        return Err(conflict(target));
    }
    let mut existing = Vec::with_capacity(bytes.len());
    File::open(target)?
        .take(bytes.len() as u64 + 1)
        .read_to_end(&mut existing)?;
    if existing != bytes {
        return Err(conflict(target));
    }
    Ok(true)
}

/// Keep the checked snapshot until every input and destination has passed preflight.
pub(super) enum PreparedCopy {
    Bytes(Cow<'static, [u8]>),
    Staged(TempPath, String),
    Reused(String),
}

impl PreparedCopy {
    pub(super) fn bytes(
        content: impl Into<Cow<'static, [u8]>>,
        target: &Path,
    ) -> Result<Self, EngineError> {
        let bytes = content.into();
        if preflight_unmodified(target, &bytes)? {
            Ok(Self::Reused(hash_bytes(&bytes)))
        } else {
            Ok(Self::Bytes(bytes))
        }
    }

    pub(super) fn read(source: &Path, target: &Path) -> Result<Self, EngineError> {
        let file = File::open(source)?;
        let size = file.metadata()?.len();
        Self::from_file(file, size, target)
    }

    pub(super) fn from_file(file: File, size: u64, target: &Path) -> Result<Self, EngineError> {
        let mut source = file.take(size.saturating_add(1));
        if size < STAGE_BYTES {
            let mut bytes = Vec::with_capacity(size as usize);
            source.read_to_end(&mut bytes)?;
            if bytes.len() as u64 != size {
                return Err(EngineError::Rejected("复制时源文件大小发生变化。".into()));
            }
            return Self::bytes(bytes, target);
        }

        // Stage on the destination volume so publication is a rename. If the
        // target already exists, compare it directly without writing a copy.
        let parent = existing_parent(target)?;
        if target.try_exists()? {
            if !target.is_file() || target.metadata()?.len() != size {
                return Err(conflict(target));
            }
            let mut existing = File::open(target)?;
            let mut other = vec![0; BUFFER_BYTES];
            let digest = hash_chunks(source, size, |chunk| {
                existing.read_exact(&mut other[..chunk.len()])?;
                if other[..chunk.len()] != *chunk {
                    return Err(conflict(target));
                }
                Ok(())
            })?;
            if existing.read(&mut other[..1])? != 0 {
                return Err(conflict(target));
            }
            return Ok(Self::Reused(digest));
        }
        let mut staged = NamedTempFile::new_in(parent)?;
        let digest = hash_chunks(source, size, |chunk| {
            staged.write_all(chunk)?;
            Ok(())
        })?;
        Ok(Self::Staged(staged.into_temp_path(), digest))
    }

    pub(super) fn sha256(&self) -> String {
        match self {
            Self::Bytes(bytes) => hash_bytes(bytes),
            Self::Staged(_, hash) | Self::Reused(hash) => hash.clone(),
        }
    }

    pub(super) fn write(self, target: &Path) -> Result<(), EngineError> {
        if let Some(parent) = target.parent()
            && !matches!(self, Self::Reused(_))
        {
            fs::create_dir_all(parent)?;
        }
        match self {
            Self::Bytes(bytes) => File::create_new(target)?.write_all(&bytes)?,
            Self::Staged(file, _) => file.persist_noclobber(target).map_err(|e| e.error)?,
            Self::Reused(_) => {}
        }
        Ok(())
    }
}

fn hash_chunks(
    mut source: impl Read,
    size: u64,
    mut consume: impl FnMut(&[u8]) -> Result<(), EngineError>,
) -> Result<String, EngineError> {
    let mut hash = Sha256::new();
    let mut buffer = vec![0; BUFFER_BYTES];
    let mut total = 0;
    loop {
        let count = source.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        consume(&buffer[..count])?;
        hash.update(&buffer[..count]);
        total += count as u64;
    }
    if total != size {
        return Err(EngineError::Rejected("复制时源文件大小发生变化。".into()));
    }
    Ok(format!("{:x}", hash.finalize()))
}

pub(super) fn copy_unmodified(source: &Path, target: &Path) -> Result<(), EngineError> {
    PreparedCopy::read(source, target)?.write(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepared_copies_publish_the_checked_bytes_and_reuse_equal_targets() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        for size in [32, STAGE_BYTES as usize, STAGE_BYTES as usize + 17] {
            let target = dir.path().join(format!("tools/{size}"));
            let mut bytes = vec![1; size];
            fs::write(&source, &bytes).unwrap();
            let copy = PreparedCopy::read(&source, &target).unwrap();
            assert_eq!(
                matches!(copy, PreparedCopy::Staged(..)),
                size >= STAGE_BYTES as usize
            );
            assert_eq!(copy.sha256(), hash_bytes(&bytes));
            assert!(!target.exists());
            fs::write(&source, b"replaced").unwrap();
            copy.write(&target).unwrap();
            assert_eq!(fs::read(&target).unwrap(), bytes);

            fs::write(&source, &bytes).unwrap();
            let copy = PreparedCopy::read(&source, &target).unwrap();
            assert!(matches!(copy, PreparedCopy::Reused(_)));
            assert_eq!(copy.sha256(), hash_bytes(&bytes));
            bytes[size - 1] = 2;
            fs::write(&source, &bytes).unwrap();
            assert!(matches!(
                PreparedCopy::read(&source, &target),
                Err(EngineError::Rejected(_))
            ));
        }
    }

    #[test]
    fn aborted_staging_leaves_no_files_and_never_overwrites_a_new_target() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let target = dir.path().join("tools/font");
        fs::write(&source, vec![1; STAGE_BYTES as usize]).unwrap();
        let copy = PreparedCopy::read(&source, &target).unwrap();
        assert!(!target.parent().unwrap().exists());
        drop(copy);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        let copy = PreparedCopy::read(&source, &target).unwrap();
        fs::create_dir(target.parent().unwrap()).unwrap();
        fs::write(&target, b"local edit").unwrap();
        assert!(copy.write(&target).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"local edit");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }
}
