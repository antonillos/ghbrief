use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    process::{Output, Stdio},
    time::Duration,
};

use serde_json::json;
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

use super::remote::{
    Remote, ambiguous_remote, is_definitely_unrelated_remote_url, resolve_remote,
    validate_remote_name,
};
use super::{CheckoutPreflightError, config::ALLOWED_ROOTS_ENV};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(20);

pub(super) fn canonical_roots(roots: &[PathBuf]) -> Result<Vec<PathBuf>, CheckoutPreflightError> {
    if roots.is_empty() {
        return Err(CheckoutPreflightError::new(
            "checkout_roots_not_configured",
            format!("Set {ALLOWED_ROOTS_ENV} to one or more authorized absolute paths."),
            json!({}),
        ));
    }
    roots
        .iter()
        .map(|root| canonical_directory(root, "authorized_root"))
        .collect()
}

pub(super) fn canonical_directory(
    path: &Path,
    label: &'static str,
) -> Result<PathBuf, CheckoutPreflightError> {
    if !path.is_absolute() {
        return Err(CheckoutPreflightError::new(
            "path_must_be_absolute",
            format!("{label} must be an absolute directory path."),
            json!({}),
        ));
    }
    let canonical = std::fs::canonicalize(path).map_err(|error| path_error(label, error.kind()))?;
    if !canonical.is_dir() {
        return Err(CheckoutPreflightError::new(
            "path_not_directory",
            format!("{label} is not a directory."),
            json!({}),
        ));
    }
    Ok(canonical)
}

fn path_error(label: &str, kind: ErrorKind) -> CheckoutPreflightError {
    let (code, message) = match kind {
        ErrorKind::PermissionDenied => {
            ("path_access_denied", format!("Access denied for {label}."))
        }
        ErrorKind::NotFound => ("path_not_found", format!("{label} does not exist.")),
        _ => (
            "path_unverifiable",
            format!("Could not canonicalize {label}."),
        ),
    };
    CheckoutPreflightError::new(code, message, json!({}))
}

pub(super) fn ensure_authorized(
    path: &Path,
    roots: &[PathBuf],
    label: &'static str,
) -> Result<(), CheckoutPreflightError> {
    if roots.iter().any(|root| path.starts_with(root)) {
        return Ok(());
    }
    Err(CheckoutPreflightError::new(
        "path_outside_authorized_roots",
        format!("{label} is outside the configured authorized checkout roots."),
        json!({}),
    ))
}

pub(super) async fn read_git_path(
    git_bin: &Path,
    checkout: &Path,
    roots: &[PathBuf],
    revision_arg: &str,
) -> Result<PathBuf, CheckoutPreflightError> {
    let args = if revision_arg == "--show-toplevel" {
        vec!["rev-parse".to_owned(), revision_arg.to_owned()]
    } else {
        vec![
            "rev-parse".to_owned(),
            "--path-format=absolute".to_owned(),
            revision_arg.to_owned(),
        ]
    };
    let output = run_git(git_bin, checkout, &args).await?;
    let text = successful_stdout(
        output,
        "git_metadata_unavailable",
        "Git could not resolve checkout metadata.",
    )?;
    let path = Path::new(&text);
    let canonical = canonical_directory(path, "git_metadata_path")?;
    ensure_authorized(&canonical, roots, "Git metadata path")?;
    Ok(canonical)
}

pub(super) async fn select_remote(
    git_bin: &Path,
    ssh_bin: &Path,
    ssh_config_paths: Option<&[PathBuf]>,
    checkout: &Path,
    expected_host: &str,
) -> Result<Remote, CheckoutPreflightError> {
    let names = git_lines(git_bin, checkout, &["remote".to_owned()]).await?;
    if names.iter().any(|name| name == "origin") {
        return select_origin_remote(git_bin, ssh_bin, ssh_config_paths, checkout, expected_host)
            .await;
    }
    select_matching_remote(
        names,
        git_bin,
        ssh_bin,
        ssh_config_paths,
        checkout,
        expected_host,
    )
    .await
}

async fn select_origin_remote(
    git_bin: &Path,
    ssh_bin: &Path,
    ssh_config_paths: Option<&[PathBuf]>,
    checkout: &Path,
    expected_host: &str,
) -> Result<Remote, CheckoutPreflightError> {
    let urls = fetch_urls(git_bin, checkout, "origin").await?;
    resolve_single_remote(
        git_bin,
        ssh_bin,
        ssh_config_paths,
        checkout,
        "origin",
        &urls,
        expected_host,
    )
    .await
}

async fn select_matching_remote(
    names: Vec<String>,
    git_bin: &Path,
    ssh_bin: &Path,
    ssh_config_paths: Option<&[PathBuf]>,
    checkout: &Path,
    expected_host: &str,
) -> Result<Remote, CheckoutPreflightError> {
    let mut candidates = Vec::new();
    for name in names {
        let Some(remote) = resolve_named_remote(
            git_bin,
            ssh_bin,
            ssh_config_paths,
            checkout,
            &name,
            expected_host,
        )
        .await?
        else {
            continue;
        };
        if remote.effective_host == expected_host {
            candidates.push(remote);
        }
    }
    choose_matching_remote(candidates, expected_host)
}

async fn resolve_named_remote(
    git_bin: &Path,
    ssh_bin: &Path,
    ssh_config_paths: Option<&[PathBuf]>,
    checkout: &Path,
    name: &str,
    expected_host: &str,
) -> Result<Option<Remote>, CheckoutPreflightError> {
    validate_remote_name(name)?;
    let urls = fetch_urls(git_bin, checkout, name).await?;
    if urls.len() != 1 {
        return Err(ambiguous_remote());
    }
    if is_definitely_unrelated_remote_url(&urls[0], expected_host) {
        return Ok(None);
    }
    resolve_remote(git_bin, ssh_bin, ssh_config_paths, checkout, name, &urls[0])
        .await
        .map(Some)
}

fn choose_matching_remote(
    mut candidates: Vec<Remote>,
    expected_host: &str,
) -> Result<Remote, CheckoutPreflightError> {
    match candidates.len() {
        1 => Ok(candidates.remove(0)),
        0 => Err(CheckoutPreflightError::new(
            "github_remote_not_found",
            "No unambiguous GitHub fetch remote matches the expected host.",
            json!({ "expectedHost": expected_host }),
        )),
        _ => Err(ambiguous_remote()),
    }
}

async fn resolve_single_remote(
    git_bin: &Path,
    ssh_bin: &Path,
    ssh_config_paths: Option<&[PathBuf]>,
    checkout: &Path,
    name: &str,
    urls: &[String],
    expected_host: &str,
) -> Result<Remote, CheckoutPreflightError> {
    if urls.len() != 1 {
        return Err(ambiguous_remote());
    }
    let remote =
        resolve_remote(git_bin, ssh_bin, ssh_config_paths, checkout, name, &urls[0]).await?;
    if remote.effective_host != expected_host {
        return Err(CheckoutPreflightError::new(
            "remote_host_mismatch",
            "The effective origin host does not match the expected GitHub host.",
            json!({
                "remoteName": name,
                "configuredHost": remote.configured_host,
                "effectiveHost": remote.effective_host,
                "expectedHost": expected_host,
            }),
        ));
    }
    Ok(remote)
}

pub(super) async fn fetch_urls(
    git_bin: &Path,
    checkout: &Path,
    remote: &str,
) -> Result<Vec<String>, CheckoutPreflightError> {
    validate_remote_name(remote)?;
    let urls = git_lines(
        git_bin,
        checkout,
        &[
            "remote".to_owned(),
            "get-url".to_owned(),
            "--all".to_owned(),
            remote.to_owned(),
        ],
    )
    .await?;
    if urls.is_empty() {
        return Err(CheckoutPreflightError::new(
            "remote_fetch_url_missing",
            "The selected Git remote has no effective fetch URL.",
            json!({ "remoteName": remote }),
        ));
    }
    Ok(urls)
}

pub(super) async fn git_lines(
    git_bin: &Path,
    checkout: &Path,
    args: &[String],
) -> Result<Vec<String>, CheckoutPreflightError> {
    let output = run_git(git_bin, checkout, args).await?;
    let text = successful_output_text(
        output,
        "git_metadata_unavailable",
        "Could not read effective Git metadata.",
    )?;
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect())
}

pub(super) async fn run_git(
    git_bin: &Path,
    checkout: &Path,
    args: &[String],
) -> Result<Output, CheckoutPreflightError> {
    let mut command = Command::new(git_bin);
    command
        .args(args)
        .current_dir(checkout)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    run_output(command, "git").await
}

pub(super) fn ssh_config_stdin_path() -> Result<&'static str, CheckoutPreflightError> {
    if cfg!(unix) {
        return Ok("/dev/stdin");
    }
    Err(CheckoutPreflightError::new(
        "ssh_config_snapshot_unsupported",
        "This platform cannot pass a validated SSH configuration snapshot without a temporary file.",
        json!({}),
    ))
}

pub(super) async fn run_output_with_stdin(
    mut command: Command,
    operation: &'static str,
    input: &str,
) -> Result<Output, CheckoutPreflightError> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| process_start_error(operation, error.kind()))?;
    let Some(mut stdin) = child.stdin.take() else {
        return Err(CheckoutPreflightError::new(
            "ssh_config_snapshot_unavailable",
            "OpenSSH did not accept the validated configuration snapshot.",
            json!({}),
        ));
    };
    timeout(COMMAND_TIMEOUT, stdin.write_all(input.as_bytes()))
        .await
        .map_err(|_| operation_timeout(operation))?
        .map_err(|_| {
            CheckoutPreflightError::new(
                "ssh_config_snapshot_unavailable",
                "OpenSSH could not read the validated configuration snapshot.",
                json!({}),
            )
        })?;
    drop(stdin);
    timeout(COMMAND_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| operation_timeout(operation))?
        .map_err(|error| process_start_error(operation, error.kind()))
}

async fn run_output(
    mut command: Command,
    operation: &'static str,
) -> Result<Output, CheckoutPreflightError> {
    timeout(COMMAND_TIMEOUT, command.output())
        .await
        .map_err(|_| operation_timeout(operation))?
        .map_err(|error| process_start_error(operation, error.kind()))
}

fn operation_timeout(operation: &str) -> CheckoutPreflightError {
    CheckoutPreflightError::new(
        "operation_timed_out",
        format!("The {operation} preflight operation timed out."),
        json!({}),
    )
}

fn process_start_error(operation: &str, kind: ErrorKind) -> CheckoutPreflightError {
    let code = match kind {
        ErrorKind::NotFound => "operation_unavailable",
        ErrorKind::PermissionDenied => "operation_access_denied",
        _ => "operation_could_not_start",
    };
    CheckoutPreflightError::new(
        code,
        format!("Could not start the {operation} preflight operation."),
        json!({}),
    )
}

fn successful_stdout(
    output: Output,
    code: &'static str,
    message: &'static str,
) -> Result<String, CheckoutPreflightError> {
    let text = successful_output_text(output, code, message)?;
    if text.is_empty() || text.lines().count() != 1 {
        return Err(CheckoutPreflightError::new(code, message, json!({})));
    }
    Ok(text)
}

fn successful_output_text(
    output: Output,
    code: &'static str,
    message: &'static str,
) -> Result<String, CheckoutPreflightError> {
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
        let (code, message) = if stderr.contains("permission denied") {
            ("git_access_denied", "Access to Git metadata was denied.")
        } else {
            (code, message)
        };
        return Err(CheckoutPreflightError::new(code, message, json!({})));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}
