use std::path::{Path, PathBuf};

use crate::gh::{is_valid_hostname, verify_gh_identity};
use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Value, json};

mod config;
#[cfg(unix)]
mod confined;
mod git;
mod remote;
#[cfg(unix)]
mod snapshot;
mod ssh;
mod ssh_greeting;

pub use config::CheckoutPreflightConfig;
use config::ensure_expected_host_allowed;
use git::{canonical_directory, canonical_roots, ensure_authorized, read_git_path, select_remote};
use remote::{Remote, Transport};
use ssh::verify_ssh_identity;

#[derive(Clone, Copy, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SshConfigMode {
    #[default]
    Strict,
    System,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckoutPreflightInput {
    /// Absolute checkout or linked-worktree path.
    pub checkout_path: String,
    /// Expected GitHub hostname, such as github.com.
    pub expected_host: String,
    /// Expected GitHub login for both gh and SSH authentication.
    pub expected_login: String,
    /// strict (default) or system; system may execute configured commands and affect agent/Keychain.
    #[serde(default)]
    pub ssh_config_mode: SshConfigMode,
}

#[derive(Debug)]
pub struct CheckoutPreflightError {
    pub code: &'static str,
    pub message: String,
    pub evidence: Value,
}

impl CheckoutPreflightError {
    fn new(code: &'static str, message: impl Into<String>, evidence: Value) -> Self {
        Self {
            code,
            message: message.into(),
            evidence,
        }
    }

    pub fn as_value(&self) -> Value {
        json!({
            "code": self.code,
            "message": self.message,
            "evidence": self.evidence,
        })
    }
}

pub async fn checkout_preflight(
    input: CheckoutPreflightInput,
    config: &CheckoutPreflightConfig,
) -> Result<Value, CheckoutPreflightError> {
    let checkout = prepare_checkout(input, config).await?;
    let identity = verify_checkout_identities(&checkout, config).await?;
    Ok(checkout_result(checkout, identity))
}

struct CheckoutScope {
    expected_login: String,
    requested: PathBuf,
    git_root: PathBuf,
    common_dir: PathBuf,
    remote: Remote,
}

struct CheckoutIdentity {
    github: crate::gh::VerifiedGhIdentity,
    ssh: Value,
}

async fn prepare_checkout(
    input: CheckoutPreflightInput,
    config: &CheckoutPreflightConfig,
) -> Result<CheckoutScope, CheckoutPreflightError> {
    let (expected_host, expected_login) = validate_preflight_request(&input, config)?;
    let roots = canonical_roots(&config.allowed_roots)?;
    let (requested, git_root, common_dir) =
        resolve_checkout_paths(&config.git_bin, &roots, &input.checkout_path).await?;
    let remote = select_remote(
        &config.git_bin,
        &config.ssh_bin,
        match input.ssh_config_mode {
            SshConfigMode::Strict => Some(&config.ssh_config_paths),
            SshConfigMode::System => None,
        },
        &git_root,
        &expected_host,
    )
    .await?;
    Ok(CheckoutScope {
        expected_login,
        requested,
        git_root,
        common_dir,
        remote,
    })
}

fn validate_preflight_request(
    input: &CheckoutPreflightInput,
    config: &CheckoutPreflightConfig,
) -> Result<(String, String), CheckoutPreflightError> {
    let expected_host = input.expected_host.trim().to_ascii_lowercase();
    let expected_login = input.expected_login.trim().to_owned();
    validate_expected_identity(&expected_host, &expected_login)?;
    ensure_expected_host_allowed(&expected_host, &config.allowed_github_hosts)?;
    Ok((expected_host, expected_login))
}

async fn resolve_checkout_paths(
    git_bin: &Path,
    roots: &[PathBuf],
    checkout_path: &str,
) -> Result<(PathBuf, PathBuf, PathBuf), CheckoutPreflightError> {
    let requested = canonical_directory(Path::new(checkout_path), "checkout_path")?;
    ensure_authorized(&requested, roots, "checkout_path")?;
    let git_root = read_git_path(git_bin, &requested, roots, "--show-toplevel").await?;
    let common_dir = read_git_path(git_bin, &requested, roots, "--git-common-dir").await?;
    Ok((requested, git_root, common_dir))
}

async fn verify_checkout_identities(
    checkout: &CheckoutScope,
    config: &CheckoutPreflightConfig,
) -> Result<CheckoutIdentity, CheckoutPreflightError> {
    let github =
        verify_expected_gh_identity(&checkout.remote, &checkout.expected_login, &config.gh_bin)
            .await?;
    let ssh = match checkout.remote.transport {
        Transport::Https => json!({ "status": "not_required" }),
        Transport::Ssh => {
            verify_ssh_identity(
                &config.ssh_bin,
                &checkout.git_root,
                &checkout.remote,
                &checkout.expected_login,
            )
            .await?
        }
    };
    Ok(CheckoutIdentity { github, ssh })
}

fn checkout_result(checkout: CheckoutScope, identity: CheckoutIdentity) -> Value {
    json!({
        "status": "verified",
        "checkout": {
            "canonicalCheckoutPath": checkout.requested,
            "gitRoot": checkout.git_root,
            "gitCommonDir": checkout.common_dir,
        },
        "remote": checkout.remote.evidence(),
        "githubIdentity": {
            "host": identity.github.host,
            "activeGhLogin": identity.github.active_login,
            "apiViewer": identity.github.api_viewer,
            "expectedLogin": checkout.expected_login,
            "matchesExpected": true,
        },
        "sshIdentity": identity.ssh,
    })
}

async fn verify_expected_gh_identity(
    remote: &Remote,
    expected_login: &str,
    gh_bin: &Path,
) -> Result<crate::gh::VerifiedGhIdentity, CheckoutPreflightError> {
    let identity = verify_gh_identity(
        crate::gh::WhoamiInput {
            host: Some(remote.effective_host.clone()),
        },
        gh_bin,
    )
    .await
    .map_err(|error| {
        CheckoutPreflightError::new(
            error.code,
            error.message,
            json!({
                "host": error.host,
                "activeGhLogin": error.active_login,
                "apiViewer": error.api_viewer,
            }),
        )
    })?;
    verify_expected_login(
        expected_login,
        &identity.api_viewer,
        "expected_github_login_mismatch",
    )?;
    Ok(identity)
}

fn validate_expected_identity(host: &str, login: &str) -> Result<(), CheckoutPreflightError> {
    let valid_login = !login.is_empty()
        && login.len() <= 39
        && login
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        && !login.starts_with('-')
        && !login.ends_with('-');
    if !is_valid_hostname(host) || !valid_login {
        return Err(CheckoutPreflightError::new(
            "invalid_expected_identity",
            "Supply a valid GitHub hostname and login.",
            json!({}),
        ));
    }
    Ok(())
}

fn verify_expected_login(
    expected: &str,
    observed: &str,
    code: &'static str,
) -> Result<(), CheckoutPreflightError> {
    if expected.eq_ignore_ascii_case(observed) {
        return Ok(());
    }
    Err(CheckoutPreflightError::new(
        code,
        "The observed GitHub login does not match the expected login.",
        json!({ "expectedLogin": expected, "observedLogin": observed }),
    ))
}
