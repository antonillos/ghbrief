//! Capture SSH Include graphs without handing source paths to OpenSSH.

use std::{
    env, fs,
    io::Write,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

use serde_json::json;

use super::{
    CheckoutPreflightError,
    confined::ConfinedDirectory,
    ssh::{SafeSshConfig, sanitize_ssh_config, unsupported_ssh_config},
};

const MAX_SNAPSHOT_FILES: usize = 32;
const MAX_INCLUDE_DEPTH: usize = 12;
const MAX_INCLUDE_DIRECTIVES: usize = 128;
static NEXT_DIRECTORY: AtomicUsize = AtomicUsize::new(0);

pub(super) struct IncludeSnapshot {
    roots: Vec<PathBuf>,
    directory: Option<PrivateDirectory>,
    file_count: usize,
    include_count: usize,
}

impl IncludeSnapshot {
    pub(super) fn new(config_paths: &[PathBuf]) -> Self {
        let mut roots = vec![PathBuf::from("/etc/ssh")];
        let homes = env::var_os("HOME")
            .map(PathBuf::from)
            .into_iter()
            .chain(config_paths.iter().filter_map(|path| ssh_config_home(path)));
        for home in homes.filter(|path| path.is_absolute()) {
            roots.extend([home.join(".ssh"), home.join(".colima")]);
        }
        Self {
            roots,
            directory: None,
            file_count: 0,
            include_count: 0,
        }
    }

    pub(super) fn capture(&mut self, line: &str) -> Result<String, CheckoutPreflightError> {
        self.capture_at(line, &mut Vec::new())
    }

    fn capture_at(
        &mut self,
        line: &str,
        ancestors: &mut Vec<PathBuf>,
    ) -> Result<String, CheckoutPreflightError> {
        self.count_include()?;
        let target = include_target(line)?;
        let parent = target.parent().ok_or_else(unsupported_ssh_config)?;
        let directory = self.open_parent(parent)?;
        let name = target
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(unsupported_ssh_config)?;
        let Some((prefix, suffix)) = name.split_once('*') else {
            return self.capture_file(&directory, parent, Path::new(name), ancestors);
        };
        self.capture_glob(&directory, parent, prefix, suffix, ancestors)
    }

    fn count_include(&mut self) -> Result<(), CheckoutPreflightError> {
        self.include_count += 1;
        if self.include_count > MAX_INCLUDE_DIRECTIVES {
            return Err(snapshot_unavailable());
        }
        Ok(())
    }

    fn capture_glob(
        &mut self,
        directory: &ConfinedDirectory,
        parent: &Path,
        prefix: &str,
        suffix: &str,
        ancestors: &mut Vec<PathBuf>,
    ) -> Result<String, CheckoutPreflightError> {
        let mut names = directory.names().map_err(|_| snapshot_unavailable())?;
        names.sort_unstable();
        let mut directives = Vec::new();
        for name in names
            .iter()
            .filter(|name| glob_matches(name.as_bytes(), prefix, suffix))
        {
            directives.push(self.capture_file(directory, parent, Path::new(name), ancestors)?);
        }
        Ok(directives.join("\n"))
    }

    fn capture_file(
        &mut self,
        directory: &ConfinedDirectory,
        parent: &Path,
        name: &Path,
        ancestors: &mut Vec<PathBuf>,
    ) -> Result<String, CheckoutPreflightError> {
        let path = parent.join(name);
        if ancestors.len() >= MAX_INCLUDE_DEPTH || ancestors.contains(&path) {
            return Err(unsupported_ssh_config());
        }
        let bytes = directory
            .read_file(name)
            .map_err(|_| snapshot_unavailable())?;
        let text = std::str::from_utf8(&bytes).map_err(|_| snapshot_unavailable())?;
        ancestors.push(path);
        let contents = sanitize_ssh_config(text, |line| self.capture_at(line, ancestors));
        ancestors.pop();
        self.write_document(&contents?)
    }

    fn open_parent(&self, parent: &Path) -> Result<ConfinedDirectory, CheckoutPreflightError> {
        let (root, relative) = self
            .roots
            .iter()
            .find_map(|root| {
                parent
                    .strip_prefix(root)
                    .ok()
                    .map(|relative| (root, relative))
            })
            .ok_or_else(unsupported_ssh_config)?;
        let mut directory = open_approved_root(descriptor_root(root))?;
        if !relative.as_os_str().is_empty() {
            directory = directory
                .open_directory(relative)
                .map_err(|_| snapshot_unavailable())?;
        }
        Ok(directory)
    }

    fn write_document(&mut self, contents: &str) -> Result<String, CheckoutPreflightError> {
        if self.file_count >= MAX_SNAPSHOT_FILES {
            return Err(snapshot_unavailable());
        }
        if self.directory.is_none() {
            self.directory = Some(PrivateDirectory::create()?);
        }
        let directory = self.directory.as_ref().ok_or_else(snapshot_unavailable)?;
        let path = directory.0.join(format!("config-{}", self.file_count));
        let directive = generated_include(&path)?;
        write_private_file(&path, contents)?;
        self.file_count += 1;
        Ok(directive)
    }

    pub(super) fn finish(
        mut self,
        documents: Vec<String>,
    ) -> Result<SafeSshConfig, CheckoutPreflightError> {
        if self.directory.is_none() && documents.len() <= 1 {
            return Ok(SafeSshConfig {
                input: documents.concat(),
                _files: None,
            });
        }
        let mut input = String::new();
        for document in documents {
            input.push_str(&self.write_document(&document)?);
            input.push('\n');
        }
        Ok(SafeSshConfig {
            input,
            _files: Some(self),
        })
    }
}

fn ssh_config_home(path: &Path) -> Option<PathBuf> {
    let directory = path.parent()?;
    if path.file_name()? != "config" || directory.file_name()? != ".ssh" {
        return None;
    }
    directory.parent().map(Path::to_path_buf)
}

fn descriptor_root(root: &Path) -> &Path {
    if cfg!(target_os = "macos") && root == Path::new("/etc/ssh") {
        return Path::new("/private/etc/ssh");
    }
    root
}

fn open_approved_root(root: &Path) -> Result<ConfinedDirectory, CheckoutPreflightError> {
    let parent = root.parent().ok_or_else(snapshot_unavailable)?;
    let name = root.file_name().ok_or_else(snapshot_unavailable)?;
    ConfinedDirectory::open_root(parent)
        .and_then(|directory| directory.open_directory(Path::new(name)))
        .map_err(|_| snapshot_unavailable())
}

fn include_target(line: &str) -> Result<&Path, CheckoutPreflightError> {
    let mut fields = line.split_ascii_whitespace();
    let name = fields.next().unwrap_or_default();
    let target = fields.next().unwrap_or_default();
    if !name.eq_ignore_ascii_case("include") || fields.next().is_some() {
        return Err(unsupported_ssh_config());
    }
    if is_literal_path(target) || is_final_glob(target) {
        return Ok(Path::new(target));
    }
    Err(unsupported_ssh_config())
}

fn is_final_glob(target: &str) -> bool {
    let Some((parent, name)) = target.rsplit_once('/') else {
        return false;
    };
    let Some((prefix, suffix)) = name.split_once('*') else {
        return false;
    };
    is_literal_path(parent) && literal_bytes(prefix) && literal_bytes(suffix)
}

fn glob_matches(name: &[u8], prefix: &str, suffix: &str) -> bool {
    if matches!(name, b"." | b"..") || (name.starts_with(b".") && !prefix.starts_with('.')) {
        return false;
    }
    name.strip_prefix(prefix.as_bytes())
        .is_some_and(|rest| rest.ends_with(suffix.as_bytes()))
}

fn literal_bytes(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

fn is_literal_path(path: &str) -> bool {
    let Some(relative) = path.strip_prefix('/') else {
        return false;
    };
    relative
        .split('/')
        .all(|part| !matches!(part, "" | "." | "..") && literal_bytes(part))
}

fn generated_include(path: &Path) -> Result<String, CheckoutPreflightError> {
    let path = path
        .to_str()
        .filter(|path| is_literal_path(path))
        .ok_or_else(snapshot_unavailable)?;
    Ok(format!("Include {path}"))
}

fn write_private_file(path: &Path, contents: &str) -> Result<(), CheckoutPreflightError> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut file| file.write_all(contents.as_bytes()))
        .map_err(|_| snapshot_unavailable())
}

struct PrivateDirectory(PathBuf);

impl PrivateDirectory {
    fn create() -> Result<Self, CheckoutPreflightError> {
        let parent = env::temp_dir()
            .canonicalize()
            .map_err(|_| snapshot_unavailable())?;
        let id = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!("ghbrief-ssh-{}-{id}", std::process::id()));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|_| snapshot_unavailable())?;
        Ok(Self(path))
    }
}

impl Drop for PrivateDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn snapshot_unavailable() -> CheckoutPreflightError {
    CheckoutPreflightError::new(
        "ssh_config_snapshot_unavailable",
        "Could not capture or materialize the confined SSH configuration snapshot.",
        json!({}),
    )
}
