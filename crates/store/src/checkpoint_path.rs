//! Handle-relative checkpoint paths. Every component is opened without
//! following links; callers keep the directory handle across related I/O.
use std::{
    ffi::OsStr,
    fs::{File, Metadata},
    io,
    path::{Component, Path},
};

use crate::codec::CodecError;

const MAX_DIRECTORY_COMPONENTS: usize = 128;

fn bounded_components(path: &Path) -> Result<usize, CodecError> {
    let count = path.components().take(MAX_DIRECTORY_COMPONENTS + 1).count();
    if count > MAX_DIRECTORY_COMPONENTS {
        return Err(CodecError::Invalid("checkpoint path component count"));
    }
    Ok(count)
}

fn child_name(name: &OsStr) -> Result<(), CodecError> {
    let mut components = Path::new(name).components();
    if !matches!(components.next(), Some(Component::Normal(_))) || components.next().is_some() {
        return Err(CodecError::Invalid("invalid checkpoint child name"));
    }
    Ok(())
}

pub(crate) fn is_regular(metadata: &Metadata, directory: bool) -> bool {
    let expected = if directory {
        metadata.is_dir()
    } else {
        metadata.is_file()
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        expected && metadata.file_attributes() & 0x400 == 0
    }
    #[cfg(not(windows))]
    {
        expected && !metadata.file_type().is_symlink()
    }
}

fn checked_file(file: File) -> Result<File, CodecError> {
    if !is_regular(&file.metadata()?, false) {
        return Err(CodecError::Invalid(
            "opened checkpoint component is not a regular file",
        ));
    }
    Ok(file)
}

#[cfg(unix)]
mod platform {
    use super::*;
    use rustix::fs::{AtFlags, Dir, Mode, OFlags, mkdirat, open, openat, renameat, unlinkat};
    use std::os::unix::ffi::OsStrExt;

    const DIRECTORY: OFlags = OFlags::RDONLY
        .union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);
    const FILE_FLAGS: OFlags = OFlags::NOFOLLOW
        .union(OFlags::NONBLOCK)
        .union(OFlags::CLOEXEC);

    pub(crate) struct PinnedDirectory {
        directory: File,
    }

    impl PinnedDirectory {
        pub(crate) fn open(path: &Path) -> Result<Self, CodecError> {
            bounded_components(path)?;
            // A relative path begins at the process's actual current directory.
            // Every subsequent lookup starts from a pinned, no-follow handle.
            let initial = if path.is_absolute() {
                Path::new("/")
            } else {
                Path::new(".")
            };
            let mut directory = open(initial, DIRECTORY, Mode::empty()).map_err(io::Error::from)?;
            for component in path.components() {
                let name = match component {
                    Component::RootDir | Component::CurDir => continue,
                    Component::Normal(name) => name,
                    Component::ParentDir => OsStr::new(".."),
                    Component::Prefix(_) => {
                        return Err(CodecError::Invalid("unsupported checkpoint path prefix"));
                    }
                };
                directory =
                    openat(&directory, name, DIRECTORY, Mode::empty()).map_err(io::Error::from)?;
            }
            Ok(Self {
                directory: File::from(directory),
            })
        }

        pub(crate) fn open_child_dir(&self, name: &OsStr) -> Result<Self, CodecError> {
            child_name(name)?;
            let fd =
                openat(&self.directory, name, DIRECTORY, Mode::empty()).map_err(io::Error::from)?;
            Ok(Self {
                directory: File::from(fd),
            })
        }

        pub(crate) fn open_file(&self, name: &OsStr) -> Result<File, CodecError> {
            child_name(name)?;
            let fd = openat(
                &self.directory,
                name,
                FILE_FLAGS | OFlags::RDONLY,
                Mode::empty(),
            )
            .map_err(io::Error::from)?;
            checked_file(File::from(fd))
        }

        pub(crate) fn open_file_write(&self, name: &OsStr) -> Result<File, CodecError> {
            child_name(name)?;
            let fd = openat(
                &self.directory,
                name,
                FILE_FLAGS | OFlags::RDWR,
                Mode::empty(),
            )
            .map_err(io::Error::from)?;
            checked_file(File::from(fd))
        }

        pub(crate) fn open_lock_file(&self, name: &OsStr) -> Result<(File, bool), CodecError> {
            child_name(name)?;
            let result = openat(
                &self.directory,
                name,
                FILE_FLAGS | OFlags::RDWR | OFlags::CREATE | OFlags::EXCL,
                Mode::RUSR | Mode::WUSR,
            );
            match result {
                Ok(fd) => Ok((checked_file(File::from(fd))?, true)),
                Err(rustix::io::Errno::EXIST) => {
                    let fd = openat(
                        &self.directory,
                        name,
                        FILE_FLAGS | OFlags::RDWR,
                        Mode::empty(),
                    )
                    .map_err(io::Error::from)?;
                    Ok((checked_file(File::from(fd))?, false))
                }
                Err(error) => Err(io::Error::from(error).into()),
            }
        }

        pub(crate) fn create_file(&self, name: &OsStr) -> Result<File, CodecError> {
            child_name(name)?;
            let fd = openat(
                &self.directory,
                name,
                FILE_FLAGS | OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
                Mode::RUSR | Mode::WUSR,
            )
            .map_err(io::Error::from)?;
            checked_file(File::from(fd))
        }

        pub(crate) fn create_child_dir(&self, name: &OsStr) -> Result<(), CodecError> {
            child_name(name)?;
            mkdirat(&self.directory, name, Mode::RUSR | Mode::WUSR | Mode::XUSR)
                .map_err(io::Error::from)?;
            Ok(())
        }

        pub(crate) fn unlink_file(&self, name: &OsStr) -> Result<(), CodecError> {
            child_name(name)?;
            unlinkat(&self.directory, name, AtFlags::empty()).map_err(io::Error::from)?;
            Ok(())
        }

        pub(crate) fn remove_child_dir(&self, name: &OsStr) -> Result<(), CodecError> {
            child_name(name)?;
            unlinkat(&self.directory, name, AtFlags::REMOVEDIR).map_err(io::Error::from)?;
            Ok(())
        }

        pub(crate) fn rename(&self, from: &OsStr, to: &OsStr) -> Result<(), CodecError> {
            child_name(from)?;
            child_name(to)?;
            renameat(&self.directory, from, &self.directory, to).map_err(io::Error::from)?;
            Ok(())
        }

        pub(crate) fn rename_generation_noreplace(
            &self,
            from: &OsStr,
            to: &OsStr,
        ) -> Result<(), CodecError> {
            child_name(from)?;
            child_name(to)?;
            #[cfg(target_os = "linux")]
            rustix::fs::renameat_with(
                &self.directory,
                from,
                &self.directory,
                to,
                rustix::fs::RenameFlags::NOREPLACE,
            )
            .map_err(io::Error::from)?;
            #[cfg(not(target_os = "linux"))]
            {
                use rustix::fs::statat;
                match statat(&self.directory, to, AtFlags::SYMLINK_NOFOLLOW) {
                    Err(rustix::io::Errno::NOENT) => self.rename(from, to)?,
                    Ok(_) => return Err(CodecError::Invalid("generation already exists")),
                    Err(error) => return Err(io::Error::from(error).into()),
                }
            }
            Ok(())
        }

        pub(crate) fn for_each_entry(
            &self,
            mut visit: impl FnMut(&OsStr) -> Result<(), CodecError>,
        ) -> Result<(), CodecError> {
            let entries = Dir::read_from(&self.directory).map_err(io::Error::from)?;
            for entry in entries {
                let entry = entry.map_err(io::Error::from)?;
                let name = OsStr::from_bytes(entry.file_name().to_bytes());
                if name != "." && name != ".." {
                    visit(name)?;
                }
            }
            Ok(())
        }

        pub(crate) fn sync(&self) -> Result<(), CodecError> {
            self.directory.sync_all()?;
            Ok(())
        }
    }
}

#[cfg(not(unix))]
mod platform {
    use super::*;
    use std::fs::{self, OpenOptions};
    #[cfg(windows)]
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::PathBuf;

    #[cfg(windows)]
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    #[cfg(windows)]
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    #[cfg(windows)]
    const SHARE_READ_WRITE: u32 = 3;

    fn directory_handle(path: &Path) -> Result<File, CodecError> {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        options
            .share_mode(SHARE_READ_WRITE)
            .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT);
        let file = options.open(path)?;
        if !is_regular(&file.metadata()?, true) {
            return Err(CodecError::Invalid(
                "opened checkpoint directory is not a regular directory",
            ));
        }
        Ok(file)
    }

    pub(crate) struct PinnedDirectory {
        path: PathBuf,
        // On Windows each handle denies delete/rename while pathname-based
        // operations resolve descendants. Hold the full chain, not just leaf.
        ancestors: Vec<File>,
    }

    impl PinnedDirectory {
        pub(crate) fn open(path: &Path) -> Result<Self, CodecError> {
            let absolute = std::path::absolute(path)?;
            let count = bounded_components(&absolute)?;
            let mut ancestors = Vec::new();
            ancestors
                .try_reserve_exact(count)
                .map_err(|_| crate::StoreError::Allocation)?;
            let mut pinned = Self {
                path: PathBuf::new(),
                ancestors,
            };
            for component in absolute.components() {
                match component {
                    Component::Prefix(_) => pinned.path.push(component.as_os_str()),
                    Component::RootDir | Component::Normal(_) => {
                        pinned.path.push(component.as_os_str());
                        pinned.ancestors.push(directory_handle(&pinned.path)?);
                    }
                    Component::CurDir => {}
                    Component::ParentDir => {
                        return Err(CodecError::Invalid("unnormalized checkpoint path"));
                    }
                }
            }
            Ok(pinned)
        }

        pub(crate) fn open_child_dir(&self, name: &OsStr) -> Result<Self, CodecError> {
            child_name(name)?;
            let path = self.path.join(name);
            let count = bounded_components(&path)?;
            let mut ancestors = Vec::new();
            ancestors
                .try_reserve_exact(count)
                .map_err(|_| crate::StoreError::Allocation)?;
            for handle in &self.ancestors {
                ancestors.push(handle.try_clone()?);
            }
            ancestors.push(directory_handle(&path)?);
            Ok(Self { path, ancestors })
        }

        fn file_options() -> OpenOptions {
            let mut options = OpenOptions::new();
            #[cfg(windows)]
            options
                .share_mode(SHARE_READ_WRITE)
                .custom_flags(OPEN_REPARSE_POINT);
            options
        }

        pub(crate) fn open_file(&self, name: &OsStr) -> Result<File, CodecError> {
            child_name(name)?;
            checked_file(Self::file_options().read(true).open(self.path.join(name))?)
        }

        pub(crate) fn open_file_write(&self, name: &OsStr) -> Result<File, CodecError> {
            child_name(name)?;
            checked_file(
                Self::file_options()
                    .read(true)
                    .write(true)
                    .open(self.path.join(name))?,
            )
        }

        pub(crate) fn open_lock_file(&self, name: &OsStr) -> Result<(File, bool), CodecError> {
            child_name(name)?;
            let path = self.path.join(name);
            let result = Self::file_options()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path);
            match result {
                Ok(file) => Ok((checked_file(file)?, true)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    let file = Self::file_options().read(true).write(true).open(path)?;
                    Ok((checked_file(file)?, false))
                }
                Err(error) => Err(error.into()),
            }
        }

        pub(crate) fn create_file(&self, name: &OsStr) -> Result<File, CodecError> {
            child_name(name)?;
            checked_file(
                Self::file_options()
                    .write(true)
                    .create_new(true)
                    .open(self.path.join(name))?,
            )
        }

        pub(crate) fn create_child_dir(&self, name: &OsStr) -> Result<(), CodecError> {
            child_name(name)?;
            fs::create_dir(self.path.join(name))?;
            Ok(())
        }

        pub(crate) fn unlink_file(&self, name: &OsStr) -> Result<(), CodecError> {
            child_name(name)?;
            fs::remove_file(self.path.join(name))?;
            Ok(())
        }

        pub(crate) fn remove_child_dir(&self, name: &OsStr) -> Result<(), CodecError> {
            child_name(name)?;
            fs::remove_dir(self.path.join(name))?;
            Ok(())
        }

        pub(crate) fn rename(&self, from: &OsStr, to: &OsStr) -> Result<(), CodecError> {
            child_name(from)?;
            child_name(to)?;
            fs::rename(self.path.join(from), self.path.join(to))?;
            Ok(())
        }

        pub(crate) fn rename_generation_noreplace(
            &self,
            from: &OsStr,
            to: &OsStr,
        ) -> Result<(), CodecError> {
            child_name(from)?;
            child_name(to)?;
            match fs::symlink_metadata(self.path.join(to)) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Ok(_) => return Err(CodecError::Invalid("generation already exists")),
                Err(error) => return Err(error.into()),
            }
            self.rename(from, to)
        }

        pub(crate) fn for_each_entry(
            &self,
            mut visit: impl FnMut(&OsStr) -> Result<(), CodecError>,
        ) -> Result<(), CodecError> {
            for entry in fs::read_dir(&self.path)? {
                visit(&entry?.file_name())?;
            }
            Ok(())
        }

        pub(crate) fn sync(&self) -> Result<(), CodecError> {
            // Windows std does not expose a supported directory durability
            // operation. File sync and process-crash evidence are separate.
            Ok(())
        }
    }
}

pub(crate) use platform::PinnedDirectory;

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        io::{Read, Write},
    };

    #[test]
    fn pinned_directory_confines_child_names() {
        let root = tempfile::tempdir().unwrap();
        let directory = PinnedDirectory::open(root.path()).unwrap();
        assert!(directory.create_file(OsStr::new("../outside")).is_err());
        assert!(directory.open_child_dir(OsStr::new("a/b")).is_err());
        let mut file = directory.create_file(OsStr::new("inside")).unwrap();
        file.write_all(b"local").unwrap();
        drop(file);
        let mut read = String::new();
        directory
            .open_file(OsStr::new("inside"))
            .unwrap()
            .read_to_string(&mut read)
            .unwrap();
        assert_eq!(read, "local");
        assert!(directory.create_file(OsStr::new("inside")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn pinned_directory_refuses_intermediate_link_swap() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let original = root.path().join("original");
        let replacement = root.path().join("replacement");
        fs::create_dir_all(original.join("generation")).unwrap();
        fs::create_dir_all(replacement.join("generation")).unwrap();
        fs::write(original.join("generation/data"), b"local").unwrap();
        fs::write(replacement.join("generation/data"), b"outside").unwrap();
        let pinned = PinnedDirectory::open(&original.join("generation")).unwrap();
        fs::rename(&original, root.path().join("moved")).unwrap();
        symlink(&replacement, &original).unwrap();
        assert!(PinnedDirectory::open(&original.join("generation")).is_err());
        let mut read = String::new();
        pinned
            .open_file(OsStr::new("data"))
            .unwrap()
            .read_to_string(&mut read)
            .unwrap();
        assert_eq!(read, "local");
    }

    #[cfg(windows)]
    #[test]
    fn pinned_directory_holds_ancestor_against_rename() {
        let root = tempfile::tempdir().unwrap();
        let parent = root.path().join("ancestor");
        let generation = parent.join("generation");
        fs::create_dir_all(&generation).unwrap();
        let pin = PinnedDirectory::open(&generation).unwrap();
        assert!(fs::rename(&parent, root.path().join("moved")).is_err());
        drop(pin);
        fs::rename(parent, root.path().join("moved")).unwrap();
    }
}
