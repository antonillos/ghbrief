//! Descriptor-relative Unix reads for SSH configuration snapshots.
//! An open descriptor prevents pathname replacement, not concurrent in-place writes.

use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::Read,
    os::unix::ffi::OsStrExt,
    path::{Component, Path},
};

use rustix::fs::{Dir, Mode, OFlags, open, openat};

const MAX_COMPONENTS: usize = 64;
const MAX_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ReadError {
    InvalidPath,
    LimitExceeded,
    Unavailable,
    NotRegular,
}

pub(super) struct ConfinedDirectory {
    file: File,
    depth: usize,
}

impl ConfinedDirectory {
    /// Open an absolute root without following any component symlink.
    pub(super) fn open_root(path: &Path) -> Result<Self, ReadError> {
        let components = checked_components(path, true)?;
        let root =
            open("/", directory_flags(), Mode::empty()).map_err(|_| ReadError::Unavailable)?;
        let mut directory = File::from(root);
        for component in components {
            directory = open_child(&directory, component)?;
        }
        Ok(Self {
            file: directory,
            depth: 0,
        })
    }

    /// Open a directory relative to this descriptor for subsequent enumeration.
    pub(super) fn open_directory(&self, path: &Path) -> Result<Self, ReadError> {
        let components = checked_components(path, false)?;
        let depth = self.checked_depth(components.len())?;
        Ok(Self {
            file: descend(&self.file, &components)?,
            depth,
        })
    }

    /// Enumerate names on this descriptor, bounding even nonmatching entries.
    pub(super) fn names(&self) -> Result<Vec<OsString>, ReadError> {
        const MAX_ENTRIES: usize = 4096;
        let entries = Dir::read_from(&self.file).map_err(|_| ReadError::Unavailable)?;
        let mut names = Vec::new();
        for entry in entries.take(MAX_ENTRIES + 1) {
            let entry = entry.map_err(|_| ReadError::Unavailable)?;
            names.push(OsStr::from_bytes(entry.file_name().to_bytes()).to_owned());
        }
        if names.len() > MAX_ENTRIES {
            return Err(ReadError::LimitExceeded);
        }
        Ok(names)
    }

    /// Read at most one MiB from a regular file beneath this directory.
    pub(super) fn read_file(&self, path: &Path) -> Result<Vec<u8>, ReadError> {
        let components = checked_components(path, false)?;
        self.checked_depth(components.len())?;
        let (name, parents) = components.split_last().ok_or(ReadError::InvalidPath)?;
        let directory = descend(&self.file, parents)?;
        let fd = openat(
            &directory,
            *name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map_err(|_| ReadError::Unavailable)?;
        read_regular(File::from(fd))
    }

    fn checked_depth(&self, components: usize) -> Result<usize, ReadError> {
        let depth = self.depth + components;
        if depth > MAX_COMPONENTS {
            return Err(ReadError::LimitExceeded);
        }
        Ok(depth)
    }
}

fn descend(directory: &File, components: &[&std::ffi::OsStr]) -> Result<File, ReadError> {
    let mut current = directory.try_clone().map_err(|_| ReadError::Unavailable)?;
    for component in components {
        current = open_child(&current, component)?;
    }
    Ok(current)
}

fn open_child(directory: &File, name: &std::ffi::OsStr) -> Result<File, ReadError> {
    openat(directory, name, directory_flags(), Mode::empty())
        .map(File::from)
        .map_err(|_| ReadError::Unavailable)
}

fn directory_flags() -> OFlags {
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

fn checked_components(path: &Path, absolute: bool) -> Result<Vec<&std::ffi::OsStr>, ReadError> {
    let relative = if absolute {
        path.strip_prefix("/").map_err(|_| ReadError::InvalidPath)?
    } else {
        path
    };
    if !absolute && relative.as_os_str().is_empty() {
        return Err(ReadError::InvalidPath);
    }
    normal_components(relative)
}

fn normal_components(path: &Path) -> Result<Vec<&std::ffi::OsStr>, ReadError> {
    let mut names = Vec::new();
    for component in path.components() {
        let Component::Normal(name) = component else {
            return Err(ReadError::InvalidPath);
        };
        if names.len() == MAX_COMPONENTS {
            return Err(ReadError::LimitExceeded);
        }
        names.push(name);
    }
    Ok(names)
}

fn read_regular(file: File) -> Result<Vec<u8>, ReadError> {
    let metadata = file.metadata().map_err(|_| ReadError::Unavailable)?;
    if !metadata.is_file() {
        return Err(ReadError::NotRegular);
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err(ReadError::LimitExceeded);
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ReadError::Unavailable)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(ReadError::LimitExceeded);
    }
    Ok(bytes)
}
