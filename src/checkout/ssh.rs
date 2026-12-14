use std::{
    collections::HashSet,
    env,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::{Output, Stdio},
};

use crate::gh::is_valid_hostname;
use serde_json::{Value, json};
use tokio::process::Command;

use super::remote::Remote;
use super::{
    CheckoutPreflightError,
    git::{run_git, run_output_with_stdin, ssh_config_stdin_path},
};

pub(super) async fn ensure_default_git_ssh(
    git_bin: &Path,
    checkout: &Path,
) -> Result<(), CheckoutPreflightError> {
    reject_custom_git_ssh_environment()?;
    ensure_default_git_ssh_command(git_bin, checkout).await?;
    let variant = configured_git_ssh_variant(git_bin, checkout).await?;
    validate_git_ssh_variant(variant.as_deref())
}

fn reject_custom_git_ssh_environment() -> Result<(), CheckoutPreflightError> {
    if env::var_os("GIT_SSH").is_some() || env::var_os("GIT_SSH_COMMAND").is_some() {
        return Err(custom_ssh_transport_error());
    }
    Ok(())
}

async fn ensure_default_git_ssh_command(
    git_bin: &Path,
    checkout: &Path,
) -> Result<(), CheckoutPreflightError> {
    if git_config_value(git_bin, checkout, "core.sshCommand")
        .await?
        .is_some()
    {
        return Err(custom_ssh_transport_error());
    }
    Ok(())
}

async fn configured_git_ssh_variant(
    git_bin: &Path,
    checkout: &Path,
) -> Result<Option<String>, CheckoutPreflightError> {
    match env::var_os("GIT_SSH_VARIANT") {
        Some(value) => value
            .into_string()
            .map(Some)
            .map_err(|_| custom_ssh_transport_error()),
        None => git_config_value(git_bin, checkout, "ssh.variant").await,
    }
}

fn validate_git_ssh_variant(variant: Option<&str>) -> Result<(), CheckoutPreflightError> {
    if variant.is_some_and(|value| !value.eq_ignore_ascii_case("ssh")) {
        return Err(custom_ssh_transport_error());
    }
    Ok(())
}

async fn git_config_value(
    git_bin: &Path,
    checkout: &Path,
    key: &str,
) -> Result<Option<String>, CheckoutPreflightError> {
    let output = run_git(
        git_bin,
        checkout,
        &["config".to_owned(), "--get".to_owned(), key.to_owned()],
    )
    .await?;
    parse_git_config_output(output)
}

fn parse_git_config_output(output: Output) -> Result<Option<String>, CheckoutPreflightError> {
    if output.status.success() {
        return Ok(Some(
            String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        ));
    }
    if output.status.code() == Some(1) && output.stderr.is_empty() {
        return Ok(None);
    }
    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    let (code, message) = if stderr.contains("permission denied") {
        (
            "git_access_denied",
            "Access to Git configuration was denied.",
        )
    } else {
        (
            "git_configuration_unavailable",
            "Git SSH configuration could not be verified.",
        )
    };
    Err(CheckoutPreflightError::new(code, message, json!({})))
}

fn custom_ssh_transport_error() -> CheckoutPreflightError {
    CheckoutPreflightError::new(
        "git_ssh_transport_unsupported",
        "A custom Git SSH command or variant prevents verifying the configured SSH identity safely.",
        json!({}),
    )
}

pub(super) fn ensure_ssh_home_known() -> Result<(), CheckoutPreflightError> {
    let home = env::var_os("HOME").map(PathBuf::from);
    if home.is_some_and(|path| path.is_absolute()) {
        return Ok(());
    }
    Err(CheckoutPreflightError::new(
        "ssh_config_unverifiable",
        "The SSH home directory is not available as an absolute path.",
        json!({}),
    ))
}

/// Snapshot safe SSH config once so alias resolution and authentication use identical settings.
pub(super) fn load_safe_ssh_config(paths: &[PathBuf]) -> Result<String, CheckoutPreflightError> {
    let mut snapshot = String::new();
    let mut loaded = HashSet::new();
    for path in paths {
        let Some(canonical) = canonical_ssh_config_path(path)? else {
            continue;
        };
        if loaded.insert(canonical.clone()) {
            let contents = read_ssh_config(&canonical)?;
            snapshot.push_str(&sanitize_ssh_config(&contents)?);
        }
    }
    Ok(snapshot)
}

fn canonical_ssh_config_path(path: &Path) -> Result<Option<PathBuf>, CheckoutPreflightError> {
    match std::fs::canonicalize(path) {
        Ok(canonical) => Ok(Some(canonical)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) if error.kind() == ErrorKind::PermissionDenied => {
            Err(CheckoutPreflightError::new(
                "ssh_config_access_denied",
                "Access to SSH client configuration was denied.",
                json!({}),
            ))
        }
        Err(_) => Err(CheckoutPreflightError::new(
            "ssh_config_unverifiable",
            "SSH client configuration could not be inspected safely.",
            json!({}),
        )),
    }
}

fn read_ssh_config(path: &Path) -> Result<String, CheckoutPreflightError> {
    std::fs::read_to_string(path).map_err(|error| {
        let (code, message) = if error.kind() == ErrorKind::PermissionDenied {
            (
                "ssh_config_access_denied",
                "Access to SSH client configuration was denied.",
            )
        } else {
            (
                "ssh_config_unverifiable",
                "SSH client configuration could not be read consistently.",
            )
        };
        CheckoutPreflightError::new(code, message, json!({}))
    })
}

fn sanitize_ssh_config(contents: &str) -> Result<String, CheckoutPreflightError> {
    let mut safe = String::new();
    for line in contents.lines() {
        if is_ssh_environment_directive(line) {
            continue;
        }
        if has_unsafe_ssh_directive(line) {
            return Err(CheckoutPreflightError::new(
                "ssh_config_unsupported",
                "SSH configuration contains command or include directives that cannot be safely verified by this tool.",
                json!({}),
            ));
        }
        safe.push_str(line);
        safe.push('\n');
    }
    Ok(safe)
}

fn is_ssh_environment_directive(line: &str) -> bool {
    let line = line.split('#').next().unwrap_or_default().trim();
    let first = line.split_whitespace().next().unwrap_or_default();
    let name = first.split_once('=').map_or(first, |(name, _)| name);
    matches!(name.to_ascii_lowercase().as_str(), "sendenv" | "setenv")
}

fn has_unsafe_ssh_directive(line: &str) -> bool {
    let Some((directive, value)) = ssh_directive_parts(line) else {
        return false;
    };
    let directive = directive.to_ascii_lowercase();
    is_unconditionally_unsafe_ssh_directive(&directive) || is_enabled_ssh_command(&directive, value)
}

fn ssh_directive_parts(line: &str) -> Option<(&str, &str)> {
    let line = line.split('#').next().unwrap_or_default().trim();
    let first = line.split_whitespace().next()?;
    let (directive, inline_value) = first.split_once('=').unwrap_or((first, ""));
    let value = if inline_value.is_empty() {
        line.split_whitespace().nth(1).unwrap_or_default()
    } else {
        inline_value
    };
    Some((directive, value))
}

fn is_unconditionally_unsafe_ssh_directive(directive: &str) -> bool {
    matches!(
        directive,
        "include" | "match" | "pkcs11provider" | "securitykeyprovider" | "remotecommand"
    )
}

fn is_enabled_ssh_command(directive: &str, value: &str) -> bool {
    match directive {
        "proxycommand" | "proxyjump" | "knownhostscommand" => !value.eq_ignore_ascii_case("none"),
        "localcommand" => !value.is_empty(),
        "permitlocalcommand" => value.eq_ignore_ascii_case("yes"),
        "addkeystoagent" => !value.eq_ignore_ascii_case("no"),
        _ => false,
    }
}

pub(super) async fn resolve_ssh_alias(
    ssh_bin: &Path,
    checkout: &Path,
    remote: &Remote,
    ssh_config: &str,
) -> Result<(String, String), CheckoutPreflightError> {
    let destination = format!(
        "{}@{}",
        remote.ssh_user.as_deref().unwrap_or("git"),
        remote.configured_host
    );
    let mut args = vec![
        "-F".to_owned(),
        ssh_config_stdin_path()?.to_owned(),
        "-G".to_owned(),
        "-o".to_owned(),
        "BatchMode=yes".to_owned(),
        "-o".to_owned(),
        "PermitLocalCommand=no".to_owned(),
        "-o".to_owned(),
        "ProxyCommand=none".to_owned(),
        "-o".to_owned(),
        "ProxyJump=none".to_owned(),
        "-o".to_owned(),
        "KnownHostsCommand=none".to_owned(),
        "-o".to_owned(),
        "ControlMaster=no".to_owned(),
        "-o".to_owned(),
        "ControlPath=none".to_owned(),
        "-o".to_owned(),
        "AddKeysToAgent=no".to_owned(),
        "-o".to_owned(),
        "ClearAllForwardings=yes".to_owned(),
        "-o".to_owned(),
        "ForwardAgent=no".to_owned(),
    ];
    if let Some(port) = &remote.ssh_port {
        args.extend(["-p".to_owned(), port.clone()]);
    }
    args.push(destination);
    let mut command = Command::new(ssh_bin);
    command
        .args(args)
        .current_dir(checkout)
        .stdin(Stdio::piped())
        .env("SSH_ASKPASS_REQUIRE", "never")
        .kill_on_drop(true);
    let output = run_output_with_stdin(command, "SSH configuration resolution", ssh_config).await?;
    if !output.status.success() {
        return Err(CheckoutPreflightError::new(
            "ssh_config_unverifiable",
            "OpenSSH could not resolve the configured host alias.",
            json!({ "configuredHost": remote.configured_host }),
        ));
    }
    parse_ssh_config(&output.stdout)
}

fn parse_ssh_config(output: &[u8]) -> Result<(String, String), CheckoutPreflightError> {
    let (host, user) = parse_ssh_config_values(output);
    Ok((
        require_effective_ssh_host(host)?,
        require_effective_ssh_user(user)?,
    ))
}

fn parse_ssh_config_values(output: &[u8]) -> (Option<String>, Option<String>) {
    let text = String::from_utf8_lossy(output);
    let mut host = None;
    let mut user = None;
    for line in text.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        if key.eq_ignore_ascii_case("hostname") {
            host = Some(value.trim().to_ascii_lowercase());
        }
        if key.eq_ignore_ascii_case("user") {
            user = Some(value.trim().to_owned());
        }
    }
    (host, user)
}

fn require_effective_ssh_host(host: Option<String>) -> Result<String, CheckoutPreflightError> {
    host.filter(|host| is_valid_hostname(host)).ok_or_else(|| {
        CheckoutPreflightError::new(
            "ssh_hostname_unverifiable",
            "OpenSSH did not provide a valid effective hostname.",
            json!({}),
        )
    })
}

fn require_effective_ssh_user(user: Option<String>) -> Result<String, CheckoutPreflightError> {
    user.filter(|user| !user.is_empty()).ok_or_else(|| {
        CheckoutPreflightError::new(
            "ssh_user_unverifiable",
            "OpenSSH did not provide an effective SSH user.",
            json!({}),
        )
    })
}

pub(super) async fn verify_ssh_identity(
    ssh_bin: &Path,
    checkout: &Path,
    remote: &Remote,
    expected_login: &str,
) -> Result<Value, CheckoutPreflightError> {
    let ssh_config = remote.ssh_config.as_deref().ok_or_else(|| {
        CheckoutPreflightError::new(
            "ssh_config_unverifiable",
            "The resolved SSH configuration snapshot is unavailable.",
            json!({}),
        )
    })?;
    let mut args = ssh_auth_args(remote)?;
    args.push(ssh_destination(remote));
    let mut command = Command::new(ssh_bin);
    command
        .args(args)
        .current_dir(checkout)
        .stdin(Stdio::piped())
        .env("SSH_ASKPASS_REQUIRE", "never")
        .kill_on_drop(true);
    let output = run_output_with_stdin(command, "SSH identity verification", ssh_config).await?;
    ssh_identity_evidence(output, remote, expected_login)
}

fn ssh_destination(remote: &Remote) -> String {
    format!(
        "{}@{}",
        remote.ssh_user.as_deref().unwrap_or("git"),
        remote.configured_host
    )
}

fn ssh_auth_args(remote: &Remote) -> Result<Vec<String>, CheckoutPreflightError> {
    let mut args = vec![
        "-F".to_owned(),
        ssh_config_stdin_path()?.to_owned(),
        "-T".to_owned(),
        "-o".to_owned(),
        "BatchMode=yes".to_owned(),
        "-o".to_owned(),
        "StrictHostKeyChecking=yes".to_owned(),
        "-o".to_owned(),
        "UpdateHostKeys=no".to_owned(),
        "-o".to_owned(),
        "ConnectTimeout=10".to_owned(),
        "-o".to_owned(),
        "PermitLocalCommand=no".to_owned(),
        "-o".to_owned(),
        "ProxyCommand=none".to_owned(),
        "-o".to_owned(),
        "ProxyJump=none".to_owned(),
        "-o".to_owned(),
        "KnownHostsCommand=none".to_owned(),
        "-o".to_owned(),
        "ControlMaster=no".to_owned(),
        "-o".to_owned(),
        "ControlPath=none".to_owned(),
        "-o".to_owned(),
        "AddKeysToAgent=no".to_owned(),
        "-o".to_owned(),
        "ClearAllForwardings=yes".to_owned(),
        "-o".to_owned(),
        "ForwardAgent=no".to_owned(),
    ];
    if let Some(port) = &remote.ssh_port {
        args.extend(["-p".to_owned(), port.clone()]);
    }
    Ok(args)
}

fn ssh_identity_evidence(
    output: Output,
    remote: &Remote,
    expected_login: &str,
) -> Result<Value, CheckoutPreflightError> {
    let login = ssh_authenticated_login(&output).ok_or_else(|| ssh_auth_error(&output))?;
    if !login.eq_ignore_ascii_case(expected_login) {
        return Err(CheckoutPreflightError::new(
            "ssh_identity_mismatch",
            "The authenticated SSH login does not match the expected GitHub login.",
            json!({
                "configuredAlias": remote.configured_host,
                "effectiveHost": remote.effective_host,
                "expectedLogin": expected_login,
                "authenticatedLogin": login,
            }),
        ));
    }
    Ok(json!({
        "status": "verified",
        "configuredAlias": remote.configured_host,
        "effectiveHost": remote.effective_host,
        "authenticatedLogin": login,
        "expectedLogin": expected_login,
        "matchesExpected": true,
        "exitCode": output.status.code(),
        "strictHostKeyChecking": "yes",
        "promptsDisabled": true,
    }))
}

fn ssh_authenticated_login(output: &Output) -> Option<String> {
    if output.status.code() != Some(1) {
        return None;
    }
    let greeting = single_nonempty_stdout_line(&output.stdout)?;
    let login = github_login_from_greeting(&greeting)?;
    valid_github_login(login).then(|| login.to_owned())
}

fn single_nonempty_stdout_line(stdout: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(stdout);
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let greeting = lines.next()?;
    lines.next().is_none().then(|| greeting.to_owned())
}

fn github_login_from_greeting(greeting: &str) -> Option<&str> {
    greeting.strip_prefix("Hi ")?.strip_suffix(
        "! You've successfully authenticated, but GitHub does not provide shell access.",
    )
}

fn valid_github_login(login: &str) -> bool {
    !login.is_empty()
        && login.len() <= 39
        && login
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        && !login.starts_with('-')
        && !login.ends_with('-')
}

fn ssh_auth_error(output: &Output) -> CheckoutPreflightError {
    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    let (code, message) = if stderr.contains("host key verification failed") {
        (
            "ssh_host_key_unverified",
            "SSH host-key verification failed; no prompt or trust downgrade was attempted.",
        )
    } else if stderr.contains("permission denied") || stderr.contains("publickey") {
        (
            "ssh_authentication_failed",
            "SSH did not authenticate an account for this remote.",
        )
    } else {
        (
            "ssh_identity_unverified",
            "SSH completed without a verifiable GitHub authentication greeting.",
        )
    };
    CheckoutPreflightError::new(code, message, json!({ "exitCode": output.status.code() }))
}
