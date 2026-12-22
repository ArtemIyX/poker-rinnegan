//! Bounded immutable payloads for runtime inference. Codec validation must precede use.
use std::{
    fmt,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

use crate::codec::BlueprintError;

pub(crate) enum Payload {
    Resident(Vec<u8>),
    #[cfg(windows)]
    Mapped(windows::GuardedMapping),
}

fn checked_length(file_bytes: u64, budget: usize) -> Result<usize, BlueprintError> {
    let length = usize::try_from(file_bytes)
        .map_err(|_| BlueprintError::Capacity("runtime payload length"))?;
    if length > budget || length > isize::MAX as usize {
        return Err(BlueprintError::Capacity("runtime payload"));
    }
    if length == 0 {
        return Err(BlueprintError::Invalid("empty runtime payload"));
    }
    Ok(length)
}

impl Payload {
    /// Reserve exactly one owned buffer before reading. The same bytes must be
    /// validated and used for all resident lookups by the codec.
    pub(crate) fn resident(
        file: &mut File,
        file_bytes: u64,
        budget: usize,
    ) -> Result<Self, BlueprintError> {
        let length = checked_length(file_bytes, budget)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() != file_bytes {
            return Err(BlueprintError::Invalid("resident source length or type"));
        }
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(length)
            .map_err(|_| BlueprintError::Capacity("resident payload allocation"))?;
        if bytes.capacity() > budget {
            return Err(BlueprintError::Capacity("resident payload allocation"));
        }
        bytes.resize(length, 0);
        file.seek(SeekFrom::Start(0))?;
        file.read_exact(&mut bytes)?;
        if file.metadata()?.len() != file_bytes {
            return Err(BlueprintError::Invalid("resident source length changed"));
        }
        Ok(Self::Resident(bytes))
    }

    pub(crate) fn mapped(
        original: &File,
        path: &Path,
        file_bytes: u64,
        budget: usize,
    ) -> Result<Self, BlueprintError> {
        let length = checked_length(file_bytes, budget)?;
        #[cfg(windows)]
        {
            Ok(Self::Mapped(windows::GuardedMapping::open(
                original, path, length,
            )?))
        }
        #[cfg(not(windows))]
        {
            let _ = (original, path, length);
            Err(BlueprintError::Incompatible(
                "mapping requires enforceable file immutability on this platform",
            ))
        }
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        match self {
            Self::Resident(bytes) => bytes,
            #[cfg(windows)]
            Self::Mapped(view) => view.bytes(),
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.bytes().len()
    }

    /// Charge the entire mapped view conservatively: all pages may become
    /// resident during strict startup validation. Sample actual RSS separately.
    pub(crate) fn memory_bytes(&self) -> usize {
        match self {
            Self::Resident(bytes) => bytes.capacity(),
            #[cfg(windows)]
            Self::Mapped(view) => view.length,
        }
    }
}

impl fmt::Debug for Payload {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self {
            Self::Resident(_) => "Resident",
            #[cfg(windows)]
            Self::Mapped(_) => "Mapped",
        };
        formatter
            .debug_struct(kind)
            .field("length", &self.len())
            .field("memory_bytes", &self.memory_bytes())
            .finish()
    }
}

/// Compare live handles, never just filenames or lengths.
pub(crate) fn same_file_identity(original: &File, reopened: &File) -> Result<(), BlueprintError> {
    #[cfg(unix)]
    let matches = {
        use std::os::unix::fs::MetadataExt;
        let left = original.metadata()?;
        let right = reopened.metadata()?;
        (left.dev(), left.ino()) == (right.dev(), right.ino())
    };
    #[cfg(windows)]
    let matches = windows::identity(original)? == windows::identity(reopened)?;
    #[cfg(not(any(unix, windows)))]
    let matches = {
        let _ = (original, reopened);
        false
    };
    if !matches {
        return Err(BlueprintError::Invalid("reopened file identity"));
    }
    Ok(())
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::{
        fs::OpenOptions,
        io,
        os::windows::{
            fs::{MetadataExt, OpenOptionsExt},
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
        },
        ptr::{NonNull, null, null_mut},
    };
    use windows_sys::Win32::{
        Storage::FileSystem::{
            FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_ID_INFO, FILE_SHARE_READ, FileIdInfo, GetDriveTypeW, GetFileInformationByHandleEx,
            GetFinalPathNameByHandleW, GetVolumeInformationByHandleW, VOLUME_NAME_GUID,
        },
        System::Memory::{
            CreateFileMappingW, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
            PAGE_READONLY, UnmapViewOfFile,
        },
    };

    pub(super) fn identity(file: &File) -> io::Result<(u64, [u8; 16])> {
        let mut info = FILE_ID_INFO::default();
        // SAFETY: the live file handle and correctly sized output structure
        // remain valid throughout the call.
        if unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileIdInfo,
                (&mut info as *mut FILE_ID_INFO).cast(),
                size_of::<FILE_ID_INFO>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok((info.VolumeSerialNumber, info.FileId.Identifier))
    }

    fn require_local_ntfs(file: &File) -> Result<(), BlueprintError> {
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || metadata.file_attributes() & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_REPARSE_POINT)
                != 0
        {
            return Err(BlueprintError::Incompatible(
                "mapping requires a regular local file",
            ));
        }

        // Query the actual opened handle's volume GUID, not the user-supplied
        // path (drive aliases, junctions and network shares can conceal origin).
        let mut path = [0u16; 32_768];
        // SAFETY: valid handle and writable array of the declared length.
        let written = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                path.as_mut_ptr(),
                path.len() as u32,
                VOLUME_NAME_GUID,
            )
        } as usize;
        let prefix: Vec<_> = r"\\?\Volume{".encode_utf16().collect();
        if written == 0 || written >= path.len() || !path[..written].starts_with(&prefix) {
            return Err(BlueprintError::Incompatible(
                "mapping requires a local volume GUID",
            ));
        }
        let root_end = path[..written]
            .iter()
            .position(|&unit| unit == b'}' as u16)
            .filter(|&end| path.get(end + 1) == Some(&(b'\\' as u16)))
            .ok_or(BlueprintError::Incompatible("mapping volume root"))?;
        // GetDriveTypeW requires a NUL-terminated root including its final slash.
        path[root_end + 2] = 0;
        // SAFETY: path contains the complete NUL-terminated volume root.
        if unsafe { GetDriveTypeW(path.as_ptr()) } != 3 {
            return Err(BlueprintError::Incompatible(
                "mapping requires a fixed local volume",
            ));
        }

        let mut filesystem = [0u16; 32];
        // SAFETY: valid file handle and output array; other outputs are optional.
        if unsafe {
            GetVolumeInformationByHandleW(
                file.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                filesystem.as_mut_ptr(),
                filesystem.len() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        if filesystem[..5] != [b'N' as u16, b'T' as u16, b'F' as u16, b'S' as u16, 0] {
            return Err(BlueprintError::Incompatible("mapping requires local NTFS"));
        }
        Ok(())
    }

    pub(crate) struct GuardedMapping {
        address: NonNull<u8>,
        pub(super) length: usize,
        // Keep this read-only sharing lease alive until after unmapping.
        _lease: File,
    }

    // SAFETY: the unnamed section and view are read-only; the retained local
    // NTFS FILE_SHARE_READ lease prevents write/delete handles and existing
    // writable sections. The pointer is private, and Drop unmaps only after
    // all borrows end. The Windows API permits access by multiple threads.
    unsafe impl Send for GuardedMapping {}
    // SAFETY: see Send. The mapping can issue only shared immutable borrows.
    unsafe impl Sync for GuardedMapping {}

    impl GuardedMapping {
        pub(super) fn open(
            original: &File,
            path: &Path,
            length: usize,
        ) -> Result<Self, BlueprintError> {
            // CreateFile FILE_SHARE_READ refuses conflicting write/delete access,
            // including outstanding writable mappings, and prevents new ones.
            let lease = OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path)?;
            require_local_ntfs(&lease)?;
            same_file_identity(original, &lease)?;
            if lease.metadata()?.len() != length as u64 {
                return Err(BlueprintError::Invalid("mapping source length changed"));
            }

            // SAFETY: read-only local file leased against writes/truncation,
            // unnamed read-only section, size zero means current file length.
            let mapping = unsafe {
                CreateFileMappingW(lease.as_raw_handle(), null(), PAGE_READONLY, 0, 0, null())
            };
            if mapping.is_null() {
                return Err(io::Error::last_os_error().into());
            }
            // SAFETY: the mapping handle was just returned and has one owner.
            let mapping = unsafe { OwnedHandle::from_raw_handle(mapping) };
            // SAFETY: section is read-only and has at least length bytes.
            let view =
                unsafe { MapViewOfFile(mapping.as_raw_handle(), FILE_MAP_READ, 0, 0, length) };
            let address =
                NonNull::new(view.Value.cast::<u8>()).ok_or_else(io::Error::last_os_error)?;
            Ok(Self {
                address,
                length,
                _lease: lease,
            })
        }

        pub(super) fn bytes(&self) -> &[u8] {
            // SAFETY: address is valid for length bytes, length <= isize::MAX,
            // and the live lease enforces immutable contents. The returned
            // borrow cannot outlive this mapping.
            unsafe { std::slice::from_raw_parts(self.address.as_ptr(), self.length) }
        }
    }

    impl Drop for GuardedMapping {
        fn drop(&mut self) {
            // SAFETY: exactly this object owns the view; all borrows have ended.
            let unmapped = unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.address.as_ptr().cast(),
                })
            };
            debug_assert_ne!(unmapped, 0, "mapped payload unmap failed");
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows_sys::Win32::System::Memory::{FILE_MAP_WRITE, PAGE_READWRITE};

        #[test]
        fn mapping_guard_refuses_writers_and_writable_sections() {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("payload.bin");
            std::fs::write(&path, [1, 2, 3]).unwrap();
            let original = File::open(&path).unwrap();
            if require_local_ntfs(&original).is_err() {
                assert!(Payload::mapped(&original, &path, 3, 3).is_err());
                return;
            }
            let writer = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .unwrap();
            assert!(Payload::mapped(&original, &path, 3, 3).is_err());

            // SAFETY: private fixture, intentionally create a writable section.
            let section = unsafe {
                CreateFileMappingW(writer.as_raw_handle(), null(), PAGE_READWRITE, 0, 0, null())
            };
            assert!(!section.is_null());
            // SAFETY: unique section handle.
            let section = unsafe { OwnedHandle::from_raw_handle(section) };
            // SAFETY: valid fixture section of three bytes.
            let view = unsafe { MapViewOfFile(section.as_raw_handle(), FILE_MAP_WRITE, 0, 0, 3) };
            assert!(!view.Value.is_null());
            drop(section);
            drop(writer);
            let result = Payload::mapped(&original, &path, 3, 3);
            // SAFETY: the view is uniquely owned by the test and has no borrows.
            assert_ne!(unsafe { UnmapViewOfFile(view) }, 0);
            assert!(result.is_err());

            let mapped = Payload::mapped(&original, &path, 3, 3).unwrap();
            assert_eq!(mapped.bytes(), [1, 2, 3]);
            assert!(OpenOptions::new().write(true).open(&path).is_err());
            assert!(std::fs::rename(&path, directory.path().join("renamed")).is_err());
            drop(mapped);
            OpenOptions::new().write(true).open(&path).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resident_snapshot_is_owned_and_capacity_checked() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("payload.bin");
        std::fs::write(&path, [1, 2, 3]).unwrap();
        let mut file = File::open(&path).unwrap();
        assert!(matches!(
            Payload::resident(&mut file, 3, 2),
            Err(BlueprintError::Capacity(_))
        ));
        assert!(matches!(
            Payload::resident(&mut file, 4, 4),
            Err(BlueprintError::Invalid(_))
        ));
        let snapshot = Payload::resident(&mut file, 3, 3).unwrap();
        assert_eq!(snapshot.memory_bytes(), 3);
        drop(file);
        std::fs::write(&path, [9, 8, 7]).unwrap();
        assert_eq!(snapshot.bytes(), [1, 2, 3]);
    }

    #[test]
    fn independent_handle_identity() {
        let directory = tempfile::tempdir().unwrap();
        let first = directory.path().join("first");
        let second = directory.path().join("second");
        std::fs::write(&first, [1]).unwrap();
        std::fs::write(&second, [1]).unwrap();
        let original = File::open(&first).unwrap();
        same_file_identity(&original, &File::open(&first).unwrap()).unwrap();
        assert!(same_file_identity(&original, &File::open(&second).unwrap()).is_err());
    }

    #[cfg(not(windows))]
    #[test]
    fn mapping_guard_refuses_ordinary_files() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("ordinary");
        std::fs::write(&path, [1, 2, 3]).unwrap();
        let file = File::open(&path).unwrap();
        assert!(matches!(
            Payload::mapped(&file, &path, 3, 3),
            Err(BlueprintError::Incompatible(_))
        ));
    }
}
