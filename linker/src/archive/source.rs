//! A file remains open throughout extraction. Read only archive metadata and
//! selected members. Avoid mapping files that can be truncated during a build.
use crate::error::{ErrorCode, LinkError, LinkResult};
use std::borrow::Cow;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub(crate) trait MemberData {
    fn bytes(&self) -> LinkResult<Cow<'_, [u8]>>;
}

impl MemberData for Vec<u8> {
    fn bytes(&self) -> LinkResult<Cow<'_, [u8]>> {
        Ok(Cow::Borrowed(self))
    }
}

#[derive(Debug)]
pub(crate) struct ArchiveFile {
    path: PathBuf,
    file: Mutex<File>,
    len: usize,
}

impl ArchiveFile {
    fn read(&self, offset: usize, len: usize) -> LinkResult<Vec<u8>> {
        let mut data = Vec::with_capacity(len.min(1024 * 1024));
        // All ranges have been checked against the original file length.
        // Read in bounded chunks so truncation cannot force a huge allocation.
        let mut file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        let mut read = || -> std::io::Result<()> {
            file.seek(SeekFrom::Start(offset as u64))?;
            (&mut *file).take(len as u64).read_to_end(&mut data)?;
            if data.len() != len {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            Ok(())
        };
        read().map_err(|error| {
            LinkError::new(
                ErrorCode::IoError,
                format!(
                    "cannot read archive `{}` at {offset}: {error}",
                    self.path.display()
                ),
            )
        })?;
        Ok(data)
    }
}

pub(crate) enum InputFile {
    Bytes(Vec<u8>),
    Archive(Arc<ArchiveFile>),
}

impl InputFile {
    pub fn open(path: &Path, incremental: bool) -> std::io::Result<Self> {
        let mut file = File::open(path)?;
        let meta = file.metadata()?;
        if !incremental
            && meta.is_file()
            && meta.len() >= 1024 * 1024
            && let Ok(len) = usize::try_from(meta.len())
        {
            let mut magic = [0; 8];
            file.read_exact(&mut magic)?;
            if magic == super::AR_MAGIC {
                return Ok(Self::Archive(Arc::new(ArchiveFile {
                    path: path.into(),
                    file: Mutex::new(file),
                    len,
                })));
            }
            file.rewind()?;
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(Self::Bytes(bytes))
    }

    pub fn is_archive(&self) -> bool {
        match self {
            Self::Bytes(bytes) => bytes.starts_with(&super::AR_MAGIC),
            Self::Archive(_) => true,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum Member<'a> {
    Memory(Cow<'a, [u8]>),
    File(Arc<ArchiveFile>, usize, usize),
}

impl MemberData for Member<'_> {
    fn bytes(&self) -> LinkResult<Cow<'_, [u8]>> {
        match self {
            Self::Memory(bytes) => Ok(Cow::Borrowed(bytes)),
            Self::File(file, offset, len) => file.read(*offset, *len).map(Cow::Owned),
        }
    }
}

pub(crate) enum Source<'a> {
    Bytes(&'a [u8]),
    File(&'a Arc<ArchiveFile>),
}

impl Source<'_> {
    pub fn len(&self) -> usize {
        match self {
            Self::Bytes(bytes) => bytes.len(),
            Self::File(file) => file.len,
        }
    }

    pub fn read(&self, offset: usize, len: usize) -> LinkResult<Cow<'_, [u8]>> {
        match self {
            Self::Bytes(bytes) => Ok(Cow::Borrowed(&bytes[offset..offset + len])),
            Self::File(file) => file.read(offset, len).map(Cow::Owned),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn truncated_member_fails_and_incremental_input_is_a_snapshot() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&super::super::AR_MAGIC).unwrap();
        file.as_file().set_len(2 << 20).unwrap();
        let snapshot = InputFile::open(file.path(), true).unwrap();
        let InputFile::Archive(open) = InputFile::open(file.path(), false).unwrap() else {
            panic!("expected indexed access");
        };
        let last = Member::File(open, (2 << 20) - 8, 8);
        assert_eq!(&*last.bytes().unwrap(), &[0; 8]);
        file.as_file().set_len(8).unwrap();
        assert_eq!(last.bytes().unwrap_err().code, ErrorCode::IoError);
        assert!(matches!(snapshot, InputFile::Bytes(data) if data.len() == 2 << 20));
    }
}
