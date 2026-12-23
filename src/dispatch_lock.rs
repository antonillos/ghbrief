//! Persistent per-repository serial dispatcher locks.
//!
//! Storage is rooted at the canonical Git common directory from checkout
//! preflight, so linked worktrees intentionally share one repository lock.

use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

use rmcp::schemars::{self, JsonSchema};
use rustix::fs::{FlockOperation, flock};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::checkout::{CheckoutPreflightConfig, CheckoutPreflightInput, checkout_preflight};

const STATE_FILE: &str = "dispatch-lock.json";
const MUTEX_FILE: &str = "dispatch-lock.mutex";
const STORAGE_DIR: &str = "ghbrief-dispatch-lock";
const MAX_STATE_BYTES: u64 = 64 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DispatchLockAction {
    Acquire,
    Status,
    BindReviewer,
    BeginCreation,
    Release,
    Recover,
}

#[derive(Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DispatchLockInput {
    pub action: DispatchLockAction,
    pub checkout_path: String,
    pub expected_host: Option<String>,
    pub expected_login: Option<String>,
    pub ssh_config_mode: Option<String>,
    pub dispatcher_id: Option<String>,
    pub token: Option<String>,
    pub reviewer_id: Option<String>,
    pub terminal_confirmed: Option<bool>,
    pub cancel_confirmed: Option<bool>,
    /// Exact reservationId returned by status for administrative recovery.
    pub expected_reservation_id: Option<String>,
    /// Operator confirmed all dispatchers and reviewers stopped and no delivery is pending.
    pub all_stopped_confirmed: Option<bool>,
    /// Operator explicitly approved recovery of this reservation.
    pub recovery_confirmed: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct LockState {
    owner: String,
    token: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    reviewer_id: Option<String>,
    creation_started: bool,
}

pub async fn dispatch_lock(input: DispatchLockInput) -> Result<Value, String> {
    let config = CheckoutPreflightConfig::from_env()
        .map_err(|error| format!("{}: {}", error.code, error.message))?;
    let host = input
        .expected_host
        .clone()
        .unwrap_or_else(|| "github.com".to_owned());
    let login = input
        .expected_login
        .clone()
        .ok_or_else(|| "expected_login is required by dispatch_lock.".to_owned())?;
    let preflight_input = CheckoutPreflightInput {
        checkout_path: input.checkout_path.clone(),
        expected_host: host,
        expected_login: login,
        ssh_config_mode: parse_ssh_mode(input.ssh_config_mode.as_deref()),
    };
    let preflight = checkout_preflight(preflight_input, &config)
        .await
        .map_err(|error| format!("{}: {}", error.code, error.message))?;
    let common_dir = preflight["checkout"]["gitCommonDir"]
        .as_str()
        .ok_or_else(|| {
            "checkout_preflight did not return a canonical git common directory.".to_owned()
        })?;
    dispatch_lock_at_common_dir(input, Path::new(common_dir))
}

fn parse_ssh_mode(value: Option<&str>) -> crate::checkout::SshConfigMode {
    match value {
        Some("system") => crate::checkout::SshConfigMode::System,
        _ => crate::checkout::SshConfigMode::Strict,
    }
}

pub fn dispatch_lock_at_common_dir(
    input: DispatchLockInput,
    common_dir: &Path,
) -> Result<Value, String> {
    let common_dir = canonical_confined_directory(common_dir)?;
    let storage = common_dir.join(STORAGE_DIR);
    ensure_confined_storage_root(&common_dir, &storage)?;
    match input.action {
        DispatchLockAction::Acquire => acquire(&storage, input.dispatcher_id.as_deref()),
        DispatchLockAction::Status => status(&storage, input.dispatcher_id.as_deref()),
        DispatchLockAction::BindReviewer => bind_reviewer(&storage, &input),
        DispatchLockAction::BeginCreation => begin_creation(&storage, &input),
        DispatchLockAction::Release => release(&storage, &input),
        DispatchLockAction::Recover => recover(&storage, &input),
    }
}

fn canonical_confined_directory(raw: &Path) -> Result<PathBuf, String> {
    if !raw.is_absolute() {
        return Err("git common directory must be absolute.".into());
    }
    let canonical = fs::canonicalize(raw).map_err(|error| -> String {
        match error.kind() {
            std::io::ErrorKind::NotFound => "git common directory does not exist.".into(),
            std::io::ErrorKind::PermissionDenied => "git common directory is inaccessible.".into(),
            _ => "git common directory could not be canonicalized safely.".into(),
        }
    })?;
    if !canonical.is_dir() {
        return Err("git common directory is not a directory.".into());
    }
    reject_symlink_components(&canonical)?;
    Ok(canonical)
}

fn reject_symlink_components(path: &Path) -> Result<(), String> {
    let mut current = PathBuf::from("/");
    for component in path.components().skip(1) {
        let name = component.as_os_str();
        current.push(name);
        let metadata = fs::symlink_metadata(&current)
            .map_err(|_| "A dispatch lock path component was inaccessible.".to_owned())?;
        if metadata.file_type().is_symlink() {
            return Err("Symlinks are forbidden in dispatch lock storage.".into());
        }
    }
    Ok(())
}

fn ensure_confined_storage_root(common_dir: &Path, storage: &Path) -> Result<(), String> {
    if storage.parent() != Some(common_dir) {
        return Err("Dispatch lock storage escaped the Git common directory.".into());
    }
    match fs::create_dir(storage) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            ensure_directory_no_symlink(storage)?;
        }
        Err(error) => {
            return Err(format!(
                "Could not create dispatch lock storage: {}.",
                error.kind()
            ));
        }
    }
    reject_symlink_components(storage)
}

fn validate_dispatcher(id: Option<&str>) -> Result<&str, String> {
    let id = id.ok_or("dispatcher_id is required.")?.trim();
    if id.is_empty() || id.len() > 128 {
        return Err("dispatcher_id must contain between 1 and 128 characters.".into());
    }
    Ok(id)
}

fn validate_reviewer(id: Option<&str>) -> Result<&str, String> {
    let id = id.ok_or("reviewer_id is required.")?.trim();
    if id.is_empty() || id.len() > 128 {
        return Err("reviewer_id must contain between 1 and 128 characters.".into());
    }
    Ok(id)
}

fn validate_token(token: Option<&str>) -> Result<&str, String> {
    let token = token.ok_or("token is required.")?.trim();
    if token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("token must be a 64-character hexadecimal acquire token.".into());
    }
    Ok(token)
}

fn with_exclusive_lock<T>(
    storage: &Path,
    operation: impl FnOnce(&Path) -> Result<T, String>,
) -> Result<T, String> {
    ensure_directory_no_symlink(storage)?;
    let mutex = storage.join(MUTEX_FILE);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&mutex)
        .map_err(|error| lock_io_error("open dispatch lock mutex", error.kind()))?;
    ensure_regular_no_symlink(&mutex)?;
    flock(&file, FlockOperation::LockExclusive)
        .map_err(|_| "Could not acquire dispatch lock mutex.".to_owned())?;
    let result = operation(storage);
    let _ = flock(&file, FlockOperation::Unlock);
    result
}

fn ensure_directory_no_symlink(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err("Dispatch lock storage is a symlink.".into())
        }
        Ok(metadata) if !metadata.is_dir() => {
            Err("Dispatch lock storage is not a directory.".into())
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err("Dispatch lock storage disappeared; refusing mutation.".into())
        }
        Err(error) => Err(format!(
            "Could not inspect dispatch lock path: {}.",
            error.kind()
        )),
    }
}

fn ensure_regular_no_symlink(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err("Dispatch lock file is a symlink.".into())
        }
        Ok(metadata) if !metadata.is_file() => Err("Dispatch lock file is not regular.".into()),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "Could not inspect dispatch lock path: {}.",
            error.kind()
        )),
    }
}

fn state_path(storage: &Path) -> PathBuf {
    storage.join(STATE_FILE)
}

fn read_state(storage: &Path) -> Result<Option<LockState>, String> {
    let path = state_path(storage);
    ensure_regular_no_symlink(&path)?;
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(lock_io_error("read dispatch lock state", error.kind())),
    };
    let metadata = file
        .metadata()
        .map_err(|error| lock_io_error("inspect dispatch lock state", error.kind()))?;
    if metadata.len() > MAX_STATE_BYTES {
        return Err("Dispatch lock state is too large; refusing uncertain state.".into());
    }
    if !metadata.is_file() {
        return Err("Dispatch lock state is not a regular file.".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_STATE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| lock_io_error("read dispatch lock state", error.kind()))?;
    if bytes.len() as u64 > MAX_STATE_BYTES {
        return Err("Dispatch lock state is too large; refusing uncertain state.".into());
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| "Dispatch lock state is invalid; refusing mutation.".into())
}

fn write_state(storage: &Path, state: &LockState) -> Result<(), String> {
    let mut nonce = [0u8; 32];
    fill_os_random(&mut nonce)?;
    let suffix = nonce
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let temporary = storage.join(format!("dispatch-lock.tmp-{suffix}"));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|error| lock_io_error("create exclusive dispatch lock temp", error.kind()))?;
    let serialized = serde_json::to_vec(state)
        .map_err(|_| "Could not serialize dispatch lock state.".to_owned())?;
    if serialized.len() as u64 > MAX_STATE_BYTES {
        return Err("Dispatch lock state exceeds its size limit.".into());
    }
    file.write_all(serialized.as_slice())
        .and_then(|_| file.sync_all())
        .map_err(|error| lock_io_error("persist dispatch lock state", error.kind()))?;
    drop(file);
    fs::rename(&temporary, state_path(storage))
        .map_err(|error| lock_io_error("publish dispatch lock state", error.kind()))?;
    sync_directory(storage)?;
    Ok(())
}

fn fill_os_random(bytes: &mut [u8]) -> Result<(), String> {
    getrandom::fill(bytes).map_err(|error| format!("Could not obtain OS random bytes: {}.", error))
}

fn sync_directory(directory: &Path) -> Result<(), String> {
    let file = File::open(directory)
        .map_err(|error| lock_io_error("open dispatch lock directory for sync", error.kind()))?;
    file.sync_all()
        .map_err(|error| lock_io_error("sync dispatch lock directory", error.kind()))
}

fn remove_state(storage: &Path) -> Result<(), String> {
    let path = state_path(storage);
    match fs::remove_file(&path) {
        Ok(()) => sync_directory(storage),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(lock_io_error("remove dispatch lock state", error.kind())),
    }
}

fn lock_io_error(operation: &str, kind: std::io::ErrorKind) -> String {
    format!("Could not {operation}: {}.", kind)
}

fn acquire(storage: &Path, dispatcher_id: Option<&str>) -> Result<Value, String> {
    let dispatcher = validate_dispatcher(dispatcher_id)?;
    with_exclusive_lock(storage, |root| {
        if let Some(state) = read_state(root)? {
            return Ok(json!({
                "status":"held", "held":true,
                "ownerMatches":state.owner==dispatcher,
                "dispatcherId":state.owner,
                "reviewerId":state.reviewer_id,
                "creationStarted":state.creation_started,
                "permission":"existing_owner_only"
            }));
        }
        let token = unique_token()?;
        let state = LockState {
            owner: dispatcher.to_owned(),
            token: token.clone(),
            reviewer_id: None,
            creation_started: false,
        };
        write_state(root, &state)?;
        Ok(
            json!({"status":"acquired","held":true,"ownerMatches":true,"dispatcherId":dispatcher,"token":token,"reviewerId":null,"creationStarted":false,"permission":"owner"}),
        )
    })
}

fn unique_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    fill_os_random(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn reservation_id(root: &Path, state: &LockState) -> Result<String, String> {
    validate_token(Some(&state.token))?;
    let mut digest = Sha256::new();
    digest.update(b"ghbrief/dispatch-lock/v1\0");
    digest.update(root.as_os_str().as_encoded_bytes());
    digest.update([0]);
    digest.update(state.owner.as_bytes());
    digest.update(state.token.as_bytes());
    let bytes = digest.finalize();
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!("r1-{hex}"))
}

fn validate_recovery(input: &DispatchLockInput) -> Result<&str, String> {
    if input.token.is_some()
        || input.reviewer_id.is_some()
        || input.cancel_confirmed.is_some()
        || input.terminal_confirmed.is_some()
    {
        return Err("Do not mix recovery with release credentials or flags.".into());
    }
    if input.all_stopped_confirmed != Some(true) || input.recovery_confirmed != Some(true) {
        return Err("Explicit stop and administrative recovery confirmations are required.".into());
    }
    let expected = input
        .expected_reservation_id
        .as_deref()
        .ok_or("expected_reservation_id is required.")?;
    if std::env::var("GHBRIEF_RECOVER_RESERVATION").as_deref() != Ok(expected) {
        return Err("Administrative recovery is not enabled for this reservation.".into());
    }
    Ok(expected)
}

fn recover(storage: &Path, input: &DispatchLockInput) -> Result<Value, String> {
    let dispatcher = validate_dispatcher(input.dispatcher_id.as_deref())?;
    let expected = validate_recovery(input)?;
    with_exclusive_lock(storage, |root| {
        let state = read_state(root)?.ok_or("No held reservation to recover.")?;
        if state.owner != dispatcher || reservation_id(root, &state)? != expected {
            return Err("Reservation or dispatcher changed. Stop and inspect status.".into());
        }
        if state.reviewer_id.is_some() || state.creation_started {
            return Err("Recovery requires an unbound reservation before creation.".into());
        }
        remove_state(root)?;
        Ok(json!({"status":"recovered","held":false,"reservationId":expected}))
    })
}

fn status(storage: &Path, dispatcher_id: Option<&str>) -> Result<Value, String> {
    let dispatcher = dispatcher_id.map(str::trim).filter(|id| !id.is_empty());
    with_exclusive_lock(storage, |root| {
        let Some(state) = read_state(root)? else {
            return Ok(json!({"status":"free","held":false}));
        };
        Ok(
            json!({"status":"held","held":true,"reservationId":reservation_id(root, &state)?,"ownerMatches":dispatcher.is_some_and(|id| id==state.owner),"dispatcherId":state.owner,"reviewerId":state.reviewer_id,"creationStarted":state.creation_started}),
        )
    })
}

fn bind_reviewer(storage: &Path, input: &DispatchLockInput) -> Result<Value, String> {
    let dispatcher = validate_dispatcher(input.dispatcher_id.as_deref())?;
    let token = validate_token(input.token.as_deref())?;
    let reviewer = validate_reviewer(input.reviewer_id.as_deref())?;
    with_exclusive_lock(storage, |root| {
        let Some(mut state) = read_state(root)? else {
            return Err("Dispatch lock is not held.".into());
        };
        verify_owner(&state, dispatcher, token)?;
        if state.creation_started {
            return Err("Reviewer cannot change after begin_creation.".into());
        }
        match &state.reviewer_id {
            Some(existing) if existing == reviewer => {}
            Some(_) => return Err("Reviewer is already bound to a different ID.".into()),
            None => state.reviewer_id = Some(reviewer.to_owned()),
        }
        write_state(root, &state)?;
        Ok(
            json!({"status":"bound","held":true,"dispatcherId":dispatcher,"reviewerId":reviewer,"creationStarted":false}),
        )
    })
}

fn begin_creation(storage: &Path, input: &DispatchLockInput) -> Result<Value, String> {
    let dispatcher = validate_dispatcher(input.dispatcher_id.as_deref())?;
    let token = validate_token(input.token.as_deref())?;
    let reviewer = validate_reviewer(input.reviewer_id.as_deref())?;
    with_exclusive_lock(storage, |root| {
        let Some(mut state) = read_state(root)? else {
            return Err("Dispatch lock is not held.".into());
        };
        verify_owner(&state, dispatcher, token)?;
        if state.reviewer_id.as_deref() != Some(reviewer) {
            return Err("Reviewer ID does not match the bound reviewer.".into());
        }
        if state.creation_started {
            return Ok(
                json!({"status":"creation_already_started","held":true,"dispatcherId":dispatcher,"reviewerId":reviewer,"creationStarted":true}),
            );
        }
        state.creation_started = true;
        write_state(root, &state)?;
        Ok(
            json!({"status":"creation_started","held":true,"dispatcherId":dispatcher,"reviewerId":reviewer,"creationStarted":true}),
        )
    })
}

fn verify_owner(state: &LockState, dispatcher: &str, token: &str) -> Result<(), String> {
    if state.owner != dispatcher || state.token != token {
        return Err("Dispatcher identity or token does not own the held lock.".into());
    }
    Ok(())
}

fn release(storage: &Path, input: &DispatchLockInput) -> Result<Value, String> {
    let dispatcher = validate_dispatcher(input.dispatcher_id.as_deref())?;
    let token = validate_token(input.token.as_deref())?;
    with_exclusive_lock(storage, |root| {
        let Some(state) = read_state(root)? else {
            return Ok(json!({"status":"already_released","held":false}));
        };
        verify_owner(&state, dispatcher, token)?;
        if state.creation_started {
            return release_after_creation(root, input, dispatcher, &state);
        }
        release_before_creation(root, input, dispatcher, &state)
    })
}

fn release_after_creation(
    root: &Path,
    input: &DispatchLockInput,
    dispatcher: &str,
    state: &LockState,
) -> Result<Value, String> {
    let reviewer = state
        .reviewer_id
        .as_deref()
        .ok_or("A creation-started lock must have an exact bound reviewer.")?;
    let requested = match input.reviewer_id.as_deref() {
        Some(reviewer) => validate_reviewer(Some(reviewer))?,
        None => return Err("Reviewer ID is required for terminal release.".into()),
    };
    if requested != reviewer {
        return Err("Reviewer ID does not match the bound reviewer.".into());
    }
    if input.terminal_confirmed != Some(true) {
        return Err("Explicit caller terminal confirmation is required before release.".into());
    }
    remove_state(root)?;
    Ok(
        json!({"status":"released","held":false,"reason":"terminal_confirmed","dispatcherId":dispatcher,"reviewerId":reviewer}),
    )
}

fn release_before_creation(
    root: &Path,
    input: &DispatchLockInput,
    dispatcher: &str,
    state: &LockState,
) -> Result<Value, String> {
    if state.reviewer_id.is_some() {
        return Err("Cancellation is not allowed after reviewer binding; use begin_creation or terminal release.".into());
    }
    if input.reviewer_id.is_some() {
        return Err(
            "No reviewer is bound. To cancel, omit reviewer_id and set cancel_confirmed: true."
                .into(),
        );
    }
    if input.cancel_confirmed != Some(true) {
        return Err("Explicit caller cancellation confirmation is required.".into());
    }
    remove_state(root)?;
    Ok(
        json!({"status":"released","held":false,"reason":"cancel_confirmed","dispatcherId":dispatcher}),
    )
}
