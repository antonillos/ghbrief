use std::{
    env,
    path::{Path, PathBuf},
};

use crate::gh::is_valid_hostname;
use serde_json::json;

use super::CheckoutPreflightError;

pub(super) const ALLOWED_ROOTS_ENV: &str = "GHBRIEF_ALLOWED_CHECKOUT_ROOTS";
const ALLOWED_HOSTS_ENV: &str = "GHBRIEF_ALLOWED_GITHUB_HOSTS";

#[derive(Clone, Debug)]
pub struct CheckoutPreflightConfig {
    pub allowed_roots: Vec<PathBuf>,
    pub git_bin: PathBuf,
    pub gh_bin: PathBuf,
    pub ssh_bin: PathBuf,
    pub ssh_config_paths: Vec<PathBuf>,
    pub allowed_github_hosts: Vec<String>,
}

impl CheckoutPreflightConfig {
    pub fn from_env() -> Result<Self, CheckoutPreflightError> {
        let roots = env::var_os(ALLOWED_ROOTS_ENV).ok_or_else(missing_roots_error)?;
        let allowed_roots = env::split_paths(&roots)
            .filter(|root| !root.as_os_str().is_empty())
            .collect();
        let allowed_hosts = match env::var(ALLOWED_HOSTS_ENV) {
            Ok(hosts) => Some(hosts),
            Err(env::VarError::NotPresent) => None,
            Err(env::VarError::NotUnicode(_)) => return Err(invalid_allowed_hosts_error()),
        };
        let home = env::var_os("HOME").map(PathBuf::from);
        Self::from_values(allowed_roots, allowed_hosts.as_deref(), home.as_deref())
    }

    /// Build the same safe defaults as `from_env` from explicit configuration values.
    pub fn from_values(
        allowed_roots: Vec<PathBuf>,
        allowed_hosts: Option<&str>,
        home: Option<&Path>,
    ) -> Result<Self, CheckoutPreflightError> {
        if allowed_roots.is_empty() {
            return Err(empty_roots_error());
        }
        let mut ssh_config_paths = home
            .map(|path| vec![path.join(".ssh/config")])
            .unwrap_or_default();
        ssh_config_paths.push(PathBuf::from("/etc/ssh/ssh_config"));
        let allowed_github_hosts = parse_allowed_github_hosts(allowed_hosts)?;
        Ok(Self {
            allowed_roots,
            git_bin: PathBuf::from("git"),
            gh_bin: PathBuf::from("gh"),
            ssh_bin: PathBuf::from("ssh"),
            ssh_config_paths,
            allowed_github_hosts,
        })
    }
}

fn missing_roots_error() -> CheckoutPreflightError {
    CheckoutPreflightError::new(
        "checkout_roots_not_configured",
        format!("Set {ALLOWED_ROOTS_ENV} to one or more authorized absolute paths."),
        json!({}),
    )
}

fn empty_roots_error() -> CheckoutPreflightError {
    CheckoutPreflightError::new(
        "checkout_roots_not_configured",
        format!("{ALLOWED_ROOTS_ENV} contains no authorized paths."),
        json!({}),
    )
}

fn invalid_allowed_hosts_error() -> CheckoutPreflightError {
    CheckoutPreflightError::new(
        "github_hosts_configuration_invalid",
        format!("{ALLOWED_HOSTS_ENV} must contain valid hostnames."),
        json!({}),
    )
}

pub(super) fn ensure_expected_host_allowed(
    expected_host: &str,
    allowed_hosts: &[String],
) -> Result<(), CheckoutPreflightError> {
    if allowed_hosts
        .iter()
        .any(|host| host.eq_ignore_ascii_case(expected_host))
    {
        return Ok(());
    }
    Err(CheckoutPreflightError::new(
        "github_host_not_authorized",
        "The expected GitHub host is not in the server allowlist.",
        json!({ "expectedHost": expected_host }),
    ))
}

fn parse_allowed_github_hosts(
    configured: Option<&str>,
) -> Result<Vec<String>, CheckoutPreflightError> {
    let hosts: Vec<_> = configured
        .unwrap_or("github.com")
        .split(',')
        .map(str::trim)
        .filter(|host| !host.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    if hosts.is_empty() || hosts.iter().any(|host| !is_valid_hostname(host)) {
        return Err(invalid_allowed_hosts_error());
    }
    Ok(hosts)
}
