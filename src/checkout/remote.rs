use std::path::{Path, PathBuf};

use crate::gh::{is_valid_hostname, is_valid_repo_segment};
use serde_json::{Value, json};

use super::CheckoutPreflightError;
use super::ssh::{
    SafeSshConfig, ensure_default_git_ssh, ensure_ssh_home_known, load_safe_ssh_config,
    resolve_ssh_alias,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Transport {
    Https,
    Ssh,
}

impl Transport {
    fn as_str(self) -> &'static str {
        match self {
            Self::Https => "https",
            Self::Ssh => "ssh",
        }
    }
}

pub(super) struct Remote {
    pub(super) name: String,
    pub(super) configured_host: String,
    pub(super) effective_host: String,
    pub(super) owner: String,
    pub(super) repository: String,
    pub(super) transport: Transport,
    pub(super) ssh_user: Option<String>,
    pub(super) ssh_port: Option<String>,
    pub(super) ssh_config: Option<SafeSshConfig>,
}

impl Remote {
    pub(super) fn evidence(&self) -> Value {
        let fetch_url = match self.transport {
            Transport::Https => format!(
                "https://{}/{}/{}.git",
                self.configured_host, self.owner, self.repository
            ),
            Transport::Ssh => format!(
                "ssh://{}@{}{}/{}/{}.git",
                self.ssh_user.as_deref().unwrap_or("git"),
                self.configured_host,
                self.ssh_port
                    .as_ref()
                    .map(|port| format!(":{port}"))
                    .unwrap_or_default(),
                self.owner,
                self.repository
            ),
        };
        json!({
            "name": self.name,
            "fetchUrl": fetch_url,
            "transport": self.transport.as_str(),
            "configuredHost": self.configured_host,
            "effectiveHost": self.effective_host,
            "owner": self.owner,
            "repo": self.repository,
        })
    }
}

pub(super) fn is_definitely_unrelated_remote_url(url: &str, expected_host: &str) -> bool {
    if is_local_remote_url(url) {
        return true;
    }
    let Some(host) = direct_remote_hostname(url) else {
        return false;
    };
    !host.eq_ignore_ascii_case(expected_host)
}

fn is_local_remote_url(url: &str) -> bool {
    url.starts_with("file:")
        || Path::new(url).is_absolute()
        || url.starts_with("./")
        || url.starts_with("../")
        || !url.contains(':')
}

fn direct_remote_hostname(url: &str) -> Option<&str> {
    let (scheme, rest) = url.split_once("://")?;
    if !["http", "https", "git"]
        .iter()
        .any(|supported| scheme.eq_ignore_ascii_case(supported))
    {
        return None;
    }
    let authority = rest.split('/').next()?;
    let hostname = authority.rsplit('@').next()?.split(':').next()?;
    is_valid_hostname(hostname).then_some(hostname)
}

pub(super) fn validate_remote_name(name: &str) -> Result<(), CheckoutPreflightError> {
    let valid = !name.is_empty()
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte));
    if !valid {
        return Err(CheckoutPreflightError::new(
            "remote_name_invalid",
            "Git returned an unsupported remote name.",
            json!({}),
        ));
    }
    Ok(())
}

pub(super) fn ambiguous_remote() -> CheckoutPreflightError {
    CheckoutPreflightError::new(
        "remote_ambiguous",
        "The fetch remote is ambiguous; configure one origin URL or one unique GitHub remote.",
        json!({}),
    )
}

pub(super) async fn resolve_remote(
    git_bin: &Path,
    ssh_bin: &Path,
    ssh_config_paths: Option<&[PathBuf]>,
    checkout: &Path,
    name: &str,
    url: &str,
) -> Result<Remote, CheckoutPreflightError> {
    let remote = parse_remote_url(name, url)?;
    if remote.transport == Transport::Ssh {
        return resolve_ssh_remote(remote, git_bin, ssh_bin, ssh_config_paths, checkout).await;
    }
    Ok(remote)
}

async fn resolve_ssh_remote(
    mut remote: Remote,
    git_bin: &Path,
    ssh_bin: &Path,
    ssh_config_paths: Option<&[PathBuf]>,
    checkout: &Path,
) -> Result<Remote, CheckoutPreflightError> {
    ensure_default_git_ssh(git_bin, checkout).await?;
    ensure_ssh_home_known()?;
    let ssh_config = ssh_config_paths.map(load_safe_ssh_config).transpose()?;
    let (host, user) = resolve_ssh_alias(ssh_bin, checkout, &remote, ssh_config.as_ref()).await?;
    ensure_git_ssh_user(&remote.name, &user)?;
    remote.ssh_config = ssh_config;
    remote.effective_host = host;
    Ok(remote)
}

fn ensure_git_ssh_user(name: &str, user: &str) -> Result<(), CheckoutPreflightError> {
    if user == "git" {
        return Ok(());
    }
    Err(CheckoutPreflightError::new(
        "ssh_user_mismatch",
        "The effective SSH user is not git.",
        json!({ "remoteName": name, "effectiveUser": user }),
    ))
}

fn parse_remote_url(name: &str, url: &str) -> Result<Remote, CheckoutPreflightError> {
    validate_remote_name(name)?;
    let parsed = if let Some(rest) = url.strip_prefix("https://") {
        parse_https_remote(name, rest)?
    } else if let Some(rest) = url.strip_prefix("ssh://") {
        parse_ssh_url(name, rest)?
    } else {
        parse_scp_remote(name, url)?
    };
    Ok(parsed)
}

fn parse_https_remote(name: &str, value: &str) -> Result<Remote, CheckoutPreflightError> {
    let (authority, path) = value.split_once('/').ok_or_else(unsupported_remote)?;
    if authority.contains('@') || authority.contains(':') || authority.is_empty() {
        return Err(unsupported_remote());
    }
    let host = authority.to_ascii_lowercase();
    validate_remote_host(&host)?;
    let (owner, repository) = parse_repository_path(path)?;
    Ok(Remote {
        name: name.to_owned(),
        configured_host: host.clone(),
        effective_host: host,
        owner,
        repository,
        transport: Transport::Https,
        ssh_user: None,
        ssh_port: None,
        ssh_config: None,
    })
}

fn parse_ssh_url(name: &str, value: &str) -> Result<Remote, CheckoutPreflightError> {
    let (authority, path) = value.split_once('/').ok_or_else(unsupported_remote)?;
    let (user, host_port) = authority.split_once('@').ok_or_else(unsupported_remote)?;
    if user != "git" || host_port.contains('@') {
        return Err(unsupported_remote());
    }
    let (host, port) = parse_host_port(host_port)?;
    let (owner, repository) = parse_repository_path(path)?;
    Ok(Remote {
        name: name.to_owned(),
        configured_host: host.clone(),
        effective_host: host,
        owner,
        repository,
        transport: Transport::Ssh,
        ssh_user: Some(user.to_owned()),
        ssh_port: port,
        ssh_config: None,
    })
}

fn parse_scp_remote(name: &str, value: &str) -> Result<Remote, CheckoutPreflightError> {
    let (user, host, path) = parse_scp_target(value)?;
    validate_ssh_alias(host)?;
    let (owner, repository) = parse_repository_path(path)?;
    Ok(Remote {
        name: name.to_owned(),
        configured_host: host.to_ascii_lowercase(),
        effective_host: host.to_ascii_lowercase(),
        owner,
        repository,
        transport: Transport::Ssh,
        ssh_user: Some(user.to_owned()),
        ssh_port: None,
        ssh_config: None,
    })
}

fn parse_scp_target(value: &str) -> Result<(&str, &str, &str), CheckoutPreflightError> {
    let (user, target) = value.split_once('@').ok_or_else(unsupported_remote)?;
    let (host, path) = target.split_once(':').ok_or_else(unsupported_remote)?;
    if user != "git" || host.is_empty() || path.starts_with('/') {
        return Err(unsupported_remote());
    }
    Ok((user, host, path))
}

fn parse_host_port(value: &str) -> Result<(String, Option<String>), CheckoutPreflightError> {
    let (host, port) = match value.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|byte| byte.is_ascii_digit()) => {
            let number = port.parse::<u16>().map_err(|_| unsupported_remote())?;
            if number == 0 {
                return Err(unsupported_remote());
            }
            (host, Some(number.to_string()))
        }
        _ => (value, None),
    };
    validate_ssh_alias(host)?;
    Ok((host.to_ascii_lowercase(), port))
}

fn parse_repository_path(path: &str) -> Result<(String, String), CheckoutPreflightError> {
    let path = path
        .strip_suffix(".git")
        .unwrap_or(path)
        .trim_end_matches('/');
    let mut parts = path.split('/');
    let owner = parts.next().unwrap_or_default();
    let repository = parts.next().unwrap_or_default();
    if parts.next().is_some() || !is_valid_repo_segment(owner) || !is_valid_repo_segment(repository)
    {
        return Err(unsupported_remote());
    }
    Ok((owner.to_owned(), repository.to_owned()))
}

fn validate_remote_host(host: &str) -> Result<(), CheckoutPreflightError> {
    if is_valid_hostname(host) {
        Ok(())
    } else {
        Err(unsupported_remote())
    }
}

pub(super) fn validate_ssh_alias(host: &str) -> Result<(), CheckoutPreflightError> {
    let valid = !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        && !host.starts_with('-')
        && !host.ends_with('-');
    if valid {
        Ok(())
    } else {
        Err(unsupported_remote())
    }
}

pub(super) fn unsupported_remote() -> CheckoutPreflightError {
    CheckoutPreflightError::new(
        "remote_url_unsupported",
        "The effective fetch URL is not a supported HTTPS or SSH GitHub remote.",
        json!({}),
    )
}
