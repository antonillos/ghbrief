#![cfg(unix)]

#[path = "../src/checkout/confined.rs"]
mod confined;

use std::{
    fs,
    os::unix::{fs::symlink, net::UnixListener},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

use confined::{ConfinedDirectory, ReadError};

static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "ghbrief-confined-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn root(&self) -> ConfinedDirectory {
        ConfinedDirectory::open_root(&self.0).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn reads_relative_files_and_opened_directories() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.0.join("nested")).unwrap();
    fs::write(fixture.0.join("nested/config"), b"Host example\n").unwrap();
    let root = fixture.root();
    let nested = root.open_directory(Path::new("nested")).unwrap();
    assert_eq!(
        root.read_file(Path::new("nested/config")).unwrap(),
        b"Host example\n"
    );
    assert_eq!(
        nested.read_file(Path::new("config")).unwrap(),
        b"Host example\n"
    );
}

#[test]
fn holds_directory_descriptor_across_path_replacement() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.0.join("nested")).unwrap();
    fs::write(fixture.0.join("nested/config"), b"original").unwrap();
    let nested = fixture.root().open_directory(Path::new("nested")).unwrap();
    fs::rename(fixture.0.join("nested"), fixture.0.join("old")).unwrap();
    fs::create_dir(fixture.0.join("nested")).unwrap();
    fs::write(fixture.0.join("nested/config"), b"replacement").unwrap();
    fs::write(fixture.0.join("nested/extra"), b"new entry").unwrap();
    let names = nested.names().unwrap();
    assert!(names.iter().any(|name| name == "config"));
    assert!(!names.iter().any(|name| name == "extra"));
    assert_eq!(nested.read_file(Path::new("config")).unwrap(), b"original");
}

#[test]
fn rejects_symlinks_at_root_intermediate_and_leaf() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.0.join("real")).unwrap();
    fs::write(fixture.0.join("real/config"), b"secret").unwrap();
    symlink("real", fixture.0.join("link")).unwrap();
    symlink("real/config", fixture.0.join("leaf")).unwrap();
    let root = fixture.root();
    assert!(matches!(
        ConfinedDirectory::open_root(&fixture.0.join("link")),
        Err(ReadError::Unavailable)
    ));
    assert!(matches!(
        root.open_directory(Path::new("link")),
        Err(ReadError::Unavailable)
    ));
    assert_eq!(
        root.read_file(Path::new("link/config")),
        Err(ReadError::Unavailable)
    );
    assert_eq!(
        root.read_file(Path::new("leaf")),
        Err(ReadError::Unavailable)
    );
}

#[test]
fn rejects_invalid_paths_and_excess_depth_without_disclosing_paths() {
    let fixture = Fixture::new();
    let root = fixture.root();
    for path in ["", "/etc/ssh/config", "../private", "a/../secret"] {
        assert_eq!(root.read_file(Path::new(path)), Err(ReadError::InvalidPath));
    }
    assert!(matches!(
        ConfinedDirectory::open_root(Path::new("relative")),
        Err(ReadError::InvalidPath)
    ));
    assert_eq!(
        root.read_file(Path::new(&vec!["a"; 65].join("/"))),
        Err(ReadError::LimitExceeded)
    );
    let error = root.read_file(Path::new("sensitive-name")).unwrap_err();
    assert_eq!(format!("{error:?}"), "Unavailable");
}

#[test]
fn enforces_depth_across_opened_directory_descriptors() {
    let fixture = Fixture::new();
    let mut path = fixture.0.clone();
    for _ in 0..64 {
        path.push("a");
        fs::create_dir(&path).unwrap();
    }
    let mut directory = fixture.root();
    for _ in 0..64 {
        directory = directory.open_directory(Path::new("a")).unwrap();
    }
    assert!(matches!(
        directory.open_directory(Path::new("a")),
        Err(ReadError::LimitExceeded)
    ));
    assert_eq!(
        directory.read_file(Path::new("file")),
        Err(ReadError::LimitExceeded)
    );
}

#[test]
fn bounds_file_size_and_rejects_nonregular_files() {
    let fixture = Fixture::new();
    fs::write(fixture.0.join("limit"), vec![0; 1024 * 1024]).unwrap();
    fs::write(fixture.0.join("large"), vec![0; 1024 * 1024 + 1]).unwrap();
    fs::create_dir(fixture.0.join("directory")).unwrap();
    let _socket = UnixListener::bind(fixture.0.join("socket")).unwrap();
    let root = fixture.root();
    assert_eq!(
        root.read_file(Path::new("limit")).unwrap().len(),
        1024 * 1024
    );
    assert_eq!(
        root.read_file(Path::new("large")),
        Err(ReadError::LimitExceeded)
    );
    assert_eq!(
        root.read_file(Path::new("directory")),
        Err(ReadError::NotRegular)
    );
    assert!(root.read_file(Path::new("socket")).is_err());
}
