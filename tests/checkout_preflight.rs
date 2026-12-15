#![cfg(unix)]

use std::{
    fs,
    io::Write,
    os::unix::{ffi::OsStringExt, fs::PermissionsExt, fs::symlink},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
};

use ghbrief::{
    Ghbrief, checkout::CheckoutPreflightConfig, checkout::CheckoutPreflightInput,
    checkout::checkout_preflight,
};
use rmcp::handler::server::wrapper::Parameters;
use serde_json::json;

static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
const EXPECTED_LOGIN: &str = "antonio-soft-itx";
const EXPECTED_HOST: &str = "github.com";
const GIT_REDIRECT_CHILD_ENV: &str = "GHBRIEF_TEST_GIT_REDIRECT_CHILD";
const GIT_REDIRECT_ROOT_ENV: &str = "GHBRIEF_TEST_GIT_REDIRECT_ROOT";
const NON_UNICODE_HOSTS_CHILD_ENV: &str = "GHBRIEF_TEST_NON_UNICODE_HOSTS_CHILD";

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "ghbrief-checkout-{label}-{}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct MockProgram(PathBuf);

impl MockProgram {
    fn new(label: &str, body: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("ghbrief-{label}-{}-{id}", std::process::id()));
        fs::write(&path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for MockProgram {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn gh_mock(active_login: &str, api_login: &str) -> MockProgram {
    let body = format!(
        r#"case "$*" in
  'auth status --active --hostname github.com --json hosts')
    printf '%s\n' '{{"hosts":{{"github.com":[{{"active":true,"login":"{active_login}"}}]}}}}'
    ;;
  *'graphql --hostname github.com'*)
    printf '%s\n' '{{"data":{{"viewer":{{"login":"{api_login}"}}}}}}'
    ;;
  *) exit 73 ;;
esac"#
    );
    MockProgram::new("gh", &body)
}

fn ssh_mock(configured_host: &str, effective_host: &str, authenticated_login: &str) -> MockProgram {
    ssh_mock_with_response(
        configured_host,
        effective_host,
        authenticated_login,
        1,
        false,
    )
}

fn ssh_mock_with_response(
    configured_host: &str,
    effective_host: &str,
    authenticated_login: &str,
    exit_code: i32,
    to_stderr: bool,
) -> MockProgram {
    ssh_mock_with_resolution(
        configured_host,
        effective_host,
        authenticated_login,
        effective_host,
        "git",
        exit_code,
        to_stderr,
    )
}

fn ssh_mock_with_resolution(
    configured_host: &str,
    configured_hostname: &str,
    authenticated_login: &str,
    resolved_hostname: &str,
    resolved_user: &str,
    exit_code: i32,
    to_stderr: bool,
) -> MockProgram {
    let stream = if to_stderr { " >&2" } else { "" };
    let body = format!(
        r#"config=""
while IFS= read -r line; do config="${{config}}|${{line}}"; done
case " $* " in *" -F /dev/stdin "*) ;; *) exit 75 ;; esac
case "$config" in *"Host {configured_host}"*"HostName {configured_hostname}"*"User git"*) ;; *) exit 76 ;; esac
case "$config" in *"GITHUB_TOKEN"*|*"API_TOKEN"*) exit 77 ;; esac
case " $* " in *" git@{configured_host} "*) ;; *) exit 74 ;; esac
case " $* " in *" AddKeysToAgent=no "*) ;; *) exit 78 ;; esac
case " $* " in *" IgnoreUnknown=UseKeychain "*" UseKeychain=no "*) ;; *) exit 79 ;; esac
case " $* " in
  *" -G "*) printf '%s\n' 'hostname {resolved_hostname}' 'user {resolved_user}'; exit 0 ;;
esac
case " $* " in *' BatchMode=yes '*) ;; *) exit 71 ;; esac
case " $* " in *' StrictHostKeyChecking=yes '*) ;; *) exit 72 ;; esac
case " $* " in *' UpdateHostKeys=no '*) ;; *) exit 73 ;; esac
printf '%s\n' "Hi {authenticated_login}! You've successfully authenticated, but GitHub does not provide shell access."{stream}
exit {exit_code}"#
    );
    MockProgram::new("ssh", &body)
}

fn run_git(directory: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(directory)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn create_repo(root: &Path, remote: Option<&str>) -> PathBuf {
    let repo = root.join("repo");
    fs::create_dir_all(&repo).unwrap();
    run_git(&repo, &["init", "--quiet"]);
    if let Some(remote) = remote {
        run_git(&repo, &["remote", "add", "origin", remote]);
    }
    repo
}

fn config(root: &Path, gh: &MockProgram, ssh: Option<&MockProgram>) -> CheckoutPreflightConfig {
    CheckoutPreflightConfig {
        allowed_roots: vec![root.to_path_buf()],
        git_bin: PathBuf::from("git"),
        gh_bin: gh.path().to_path_buf(),
        ssh_bin: ssh
            .map(|program| program.path().to_path_buf())
            .unwrap_or_else(|| PathBuf::from("missing-ssh-for-https-test")),
        ssh_config_paths: Vec::new(),
        allowed_github_hosts: vec![EXPECTED_HOST.to_owned()],
    }
}

#[tokio::test]
async fn ignores_git_repository_selection_environment() {
    if std::env::var_os(GIT_REDIRECT_CHILD_ENV).is_some() {
        let temp = TempDir::new("git-redirect-target");
        let repo = create_repo(
            temp.path(),
            Some("https://github.com/inditex/app-icbcmed.git"),
        );
        let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
        let mut config = config(temp.path(), &gh, None);
        config.allowed_roots.push(PathBuf::from(
            std::env::var_os(GIT_REDIRECT_ROOT_ENV).expect("foreign root is provided"),
        ));

        let result = checkout_preflight(input(&repo), &config).await.unwrap();
        let expected_root = fs::canonicalize(&repo)
            .unwrap()
            .to_string_lossy()
            .into_owned();

        assert_eq!(result["checkout"]["gitRoot"], expected_root);
        assert_eq!(result["remote"]["repo"], "app-icbcmed");
        return;
    }

    let foreign = TempDir::new("git-redirect-foreign");
    let foreign_repo = create_repo(
        foreign.path(),
        Some("https://github.com/attacker/wrong.git"),
    );
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "ignores_git_repository_selection_environment",
            "--nocapture",
        ])
        .env(GIT_REDIRECT_CHILD_ENV, "1")
        .env(GIT_REDIRECT_ROOT_ENV, foreign.path())
        .env("GIT_DIR", foreign_repo.join(".git"))
        .env("GIT_WORK_TREE", &foreign_repo)
        .env("GIT_COMMON_DIR", foreign_repo.join(".git"))
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "child test failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn rejects_nonunicode_allowed_host_environment() {
    if std::env::var_os(NON_UNICODE_HOSTS_CHILD_ENV).is_some() {
        let error = CheckoutPreflightConfig::from_env().unwrap_err();
        assert_eq!(error.code, "github_hosts_configuration_invalid");
        return;
    }

    let temp = TempDir::new("nonunicode-hosts-env");
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "rejects_nonunicode_allowed_host_environment",
            "--nocapture",
        ])
        .env(NON_UNICODE_HOSTS_CHILD_ENV, "1")
        .env("GHBRIEF_ALLOWED_CHECKOUT_ROOTS", temp.path())
        .env(
            "GHBRIEF_ALLOWED_GITHUB_HOSTS",
            std::ffi::OsString::from_vec(vec![0xff]),
        )
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "child test failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn mcp_wrapper_returns_structured_error_for_invalid_request() {
    let server = Ghbrief::new(1);
    let result = server
        .checkout_preflight(Parameters(CheckoutPreflightInput {
            checkout_path: "/does/not/matter".to_owned(),
            expected_host: "invalid host".to_owned(),
            expected_login: EXPECTED_LOGIN.to_owned(),
            ssh_config_mode: Default::default(),
        }))
        .await;

    assert_eq!(result.is_error, Some(true));
}

#[test]
fn builds_config_from_explicit_values_with_safe_defaults() {
    let root = PathBuf::from("/authorized/checkouts");
    let home = PathBuf::from("/home/preflight");

    let config = CheckoutPreflightConfig::from_values(
        vec![root.clone()],
        Some(" GitHub.com, ghe.example "),
        Some(&home),
    )
    .unwrap();

    assert_eq!(config.allowed_roots, vec![root]);
    assert_eq!(
        config.allowed_github_hosts,
        vec!["github.com", "ghe.example"]
    );
    assert_eq!(config.git_bin, PathBuf::from("git"));
    assert_eq!(config.gh_bin, PathBuf::from("gh"));
    assert_eq!(config.ssh_bin, PathBuf::from("ssh"));
    assert_eq!(
        config.ssh_config_paths,
        vec![
            home.join(".ssh/config"),
            PathBuf::from("/etc/ssh/ssh_config")
        ]
    );
}

#[test]
fn rejects_empty_or_invalid_explicit_config_values() {
    let empty_roots = CheckoutPreflightConfig::from_values(Vec::new(), None, None).unwrap_err();
    let invalid_hosts = CheckoutPreflightConfig::from_values(
        vec![PathBuf::from("/authorized/checkouts")],
        Some("github.com,not a host"),
        None,
    )
    .unwrap_err();
    let empty_hosts = CheckoutPreflightConfig::from_values(
        vec![PathBuf::from("/authorized/checkouts")],
        Some(" , "),
        None,
    )
    .unwrap_err();

    assert_eq!(empty_roots.code, "checkout_roots_not_configured");
    assert_eq!(invalid_hosts.code, "github_hosts_configuration_invalid");
    assert_eq!(empty_hosts.code, "github_hosts_configuration_invalid");
}

fn ssh_alias_config(root: &Path, alias: &str, hostname: &str) -> PathBuf {
    let path = root.join("ssh_config");
    fs::write(
        &path,
        format!(
            "Host {alias}\n  HostName {hostname}\n  User git\n  SendEnv GITHUB_TOKEN\n  SetEnv API_TOKEN=test-value\n"
        ),
    )
    .unwrap();
    path
}

fn input(checkout: &Path) -> CheckoutPreflightInput {
    CheckoutPreflightInput {
        checkout_path: checkout.to_string_lossy().into_owned(),
        expected_host: EXPECTED_HOST.to_owned(),
        expected_login: EXPECTED_LOGIN.to_owned(),
        ssh_config_mode: Default::default(),
    }
}

#[test]
fn checkout_preflight_metadata_warns_about_system_side_effects() {
    use std::io::{BufRead, BufReader};

    let mut child = Command::new(env!("CARGO_BIN_EXE_ghbrief"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, "{}", json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"metadata-test","version":"1"}}})).unwrap();
    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}})
    )
    .unwrap();
    stdin.flush().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut response = String::new();
    let tools = loop {
        response.clear();
        assert_ne!(
            reader.read_line(&mut response).unwrap(),
            0,
            "server exited before tools/list"
        );
        let value: serde_json::Value = serde_json::from_str(&response).unwrap();
        if value["id"] == 2 {
            break value;
        }
    };
    child.kill().unwrap();
    child.wait().unwrap();
    let tool = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "checkout_preflight")
        .unwrap();
    assert_eq!(tool["annotations"]["readOnlyHint"], false);
    let schema = tool["inputSchema"].to_string();
    for value in ["ssh_config_mode", "strict", "system"] {
        assert!(schema.contains(value), "missing schema value: {value}");
    }
    let description = tool["description"].as_str().unwrap();
    for warning in ["Match exec", "proxy", "local commands", "agent", "keychain"] {
        assert!(description.contains(warning), "missing warning: {warning}");
    }
}

#[test]
fn ssh_config_mode_is_optional_and_rejects_invalid_values() {
    let base = json!({"checkout_path": "/tmp/repo", "expected_host": EXPECTED_HOST, "expected_login": EXPECTED_LOGIN});
    let default: CheckoutPreflightInput = serde_json::from_value(base.clone()).unwrap();
    assert!(matches!(
        default.ssh_config_mode,
        ghbrief::checkout::SshConfigMode::Strict
    ));
    for value in [json!("other"), json!(null), json!(1), json!("SYSTEM")] {
        let mut request = base.clone();
        request["ssh_config_mode"] = value;
        assert!(serde_json::from_value::<CheckoutPreflightInput>(request).is_err());
    }
}

#[tokio::test]
async fn system_mode_uses_normal_ssh_arguments_and_validates_identity() {
    for (host, user, login, failure, expected) in [
        (EXPECTED_HOST, "git", EXPECTED_LOGIN, false, "verified"),
        (
            "other.example",
            "git",
            EXPECTED_LOGIN,
            false,
            "remote_host_mismatch",
        ),
        (
            EXPECTED_HOST,
            "deploy",
            EXPECTED_LOGIN,
            false,
            "ssh_user_mismatch",
        ),
        (
            EXPECTED_HOST,
            "git",
            "other-account",
            false,
            "ssh_identity_mismatch",
        ),
        (
            EXPECTED_HOST,
            "git",
            EXPECTED_LOGIN,
            true,
            "ssh_host_key_unverified",
        ),
    ] {
        let temp = TempDir::new("system-mode");
        let repo = create_repo(temp.path(), Some("git@github-work:inditex/app-icbcmed.git"));
        let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
        let marker = temp.path().join("authentication-attempted");
        let body = format!(
            r#"case " $* " in *" -F "*) exit 75 ;; esac
case " $* " in *" BatchMode=yes "*) ;; *) exit 76 ;; esac
case " $* " in *" ProxyCommand=none "*|*" AddKeysToAgent=no "*|*" UseKeychain=no "*) exit 77 ;; esac
case " $* " in
  *" -G "*) printf '%s\n' 'hostname {host}' 'user {user}'; exit 0 ;;
  *" -T "*)
    case " $* " in *" StrictHostKeyChecking=yes "*" UpdateHostKeys=no "*" ConnectTimeout=10 "*) ;; *) exit 78 ;; esac
    : > '{marker}'
    if {failure}; then printf '%s\n' 'Host key verification failed. secret-output' >&2; exit 255; fi
    printf '%s\n' "Hi {login}! You've successfully authenticated, but GitHub does not provide shell access."
    exit 1 ;;
esac
exit 79"#,
            marker = marker.display()
        );
        let ssh = MockProgram::new("system-ssh", &body);
        let mut config = config(temp.path(), &gh, Some(&ssh));
        config.ssh_config_paths = vec![temp.path().join("not-a-valid-config-directory\0")];
        let mut request = input(&repo);
        request.ssh_config_mode = ghbrief::checkout::SshConfigMode::System;
        let result = checkout_preflight(request, &config).await;
        if expected == "verified" {
            let value = result.unwrap();
            assert_eq!(value["status"], "verified");
            assert_eq!(value["sshIdentity"]["strictHostKeyChecking"], "yes");
            assert_eq!(value["sshIdentity"]["promptsDisabled"], true);
        } else {
            let error = result.unwrap_err();
            assert_eq!(error.code, expected);
            assert!(!error.as_value().to_string().contains("secret-output"));
        }
        assert_eq!(marker.exists(), host == EXPECTED_HOST && user == "git");
    }
}

#[test]
fn openssh_config_resolution_can_execute_match_exec() {
    let temp = TempDir::new("match-exec");
    let config = temp.path().join("config");
    let marker = temp.path().join("executed");
    fs::write(
        &config,
        format!(
            "Match exec \"touch {}\"\n  HostName github.com\n",
            marker.display()
        ),
    )
    .unwrap();
    let output = Command::new("/usr/bin/ssh")
        .args(["-G", "-F"])
        .arg(&config)
        .arg("git@fixture")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(marker.exists());
}

#[tokio::test]
async fn rejects_unallowlisted_host_before_identity_lookup() {
    let temp = TempDir::new("untrusted-host");
    let repo = create_repo(
        temp.path(),
        Some("https://github.com/inditex/app-icbcmed.git"),
    );
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let config = config(temp.path(), &gh, None);
    let mut request = input(&repo);
    request.expected_host = "untrusted.example".to_owned();

    let error = checkout_preflight(request, &config).await.unwrap_err();

    assert_eq!(error.code, "github_host_not_authorized");
}

#[tokio::test]
async fn rejects_missing_checkout_path() {
    let temp = TempDir::new("missing-checkout");
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let config = config(temp.path(), &gh, None);
    let missing = temp.path().join("not-created");

    let error = checkout_preflight(input(&missing), &config)
        .await
        .unwrap_err();

    assert_eq!(error.code, "path_not_found");
}

#[tokio::test]
async fn maps_invalid_absolute_path_to_unverifiable() {
    let temp = TempDir::new("invalid-checkout-path");
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let config = config(temp.path(), &gh, None);
    let mut request = input(temp.path());
    request.checkout_path.push('\0');

    let error = checkout_preflight(request, &config).await.unwrap_err();

    assert_eq!(error.code, "path_unverifiable");
}

#[tokio::test]
async fn maps_missing_git_executable_to_operation_unavailable() {
    let temp = TempDir::new("missing-git");
    let repo = create_repo(
        temp.path(),
        Some("https://github.com/inditex/app-icbcmed.git"),
    );
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let mut config = config(temp.path(), &gh, None);
    config.git_bin = temp.path().join("missing-git");

    let error = checkout_preflight(input(&repo), &config).await.unwrap_err();

    assert_eq!(error.code, "operation_unavailable");
}

#[tokio::test]
async fn rejects_canonical_checkout_outside_authorized_root() {
    let temp = TempDir::new("unauthorized");
    let allowed = temp.path().join("allowed");
    let outside = temp.path().join("outside");
    fs::create_dir_all(&allowed).unwrap();
    fs::create_dir_all(&outside).unwrap();
    let repo = create_repo(&outside, Some("https://github.com/inditex/app-icbcmed.git"));
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let config = config(&allowed, &gh, None);

    let error = checkout_preflight(input(&repo), &config).await.unwrap_err();

    assert_eq!(error.code, "path_outside_authorized_roots");
}

#[tokio::test]
async fn rejects_symlink_that_resolves_outside_authorized_root() {
    let temp = TempDir::new("symlink");
    let allowed = temp.path().join("allowed");
    let outside = temp.path().join("outside");
    fs::create_dir_all(&allowed).unwrap();
    fs::create_dir_all(&outside).unwrap();
    let repo = create_repo(&outside, Some("https://github.com/inditex/app-icbcmed.git"));
    let link = allowed.join("checkout-link");
    symlink(&repo, &link).unwrap();
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let config = config(&allowed, &gh, None);

    let error = checkout_preflight(input(&link), &config).await.unwrap_err();

    assert_eq!(error.code, "path_outside_authorized_roots");
}

#[tokio::test]
async fn resolves_linked_worktree_root_and_common_directory() {
    let temp = TempDir::new("worktree");
    let repo = create_repo(
        temp.path(),
        Some("https://github.com/inditex/app-icbcmed.git"),
    );
    run_git(
        &repo,
        &[
            "-c",
            "user.name=Checkout Test",
            "-c",
            "user.email=checkout@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "initial",
        ],
    );
    let worktree = temp.path().join("linked-review");
    let worktree_text = worktree.to_string_lossy().into_owned();
    run_git(
        &repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "review",
            &worktree_text,
            "HEAD",
        ],
    );
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let config = config(temp.path(), &gh, None);

    let result = checkout_preflight(input(&worktree), &config).await.unwrap();

    assert_eq!(result["status"], "verified");
    assert_eq!(
        result["checkout"]["gitRoot"],
        worktree.canonicalize().unwrap().to_string_lossy().as_ref()
    );
    assert_eq!(
        result["checkout"]["gitCommonDir"],
        repo.join(".git")
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .as_ref()
    );
    assert_eq!(result["remote"]["name"], "origin");
    assert_eq!(result["sshIdentity"]["status"], "not_required");
}

#[tokio::test]
async fn rejects_linked_worktree_whose_common_directory_is_unauthorized() {
    let temp = TempDir::new("worktree-common-outside");
    let allowed = temp.path().join("allowed");
    let outside = temp.path().join("outside");
    fs::create_dir_all(&allowed).unwrap();
    fs::create_dir_all(&outside).unwrap();
    let repo = create_repo(&outside, Some("https://github.com/inditex/app-icbcmed.git"));
    run_git(
        &repo,
        &[
            "-c",
            "user.name=Checkout Test",
            "-c",
            "user.email=checkout@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "initial",
        ],
    );
    let worktree = allowed.join("linked-review");
    let worktree_text = worktree.to_string_lossy().into_owned();
    run_git(
        &repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "review",
            &worktree_text,
            "HEAD",
        ],
    );
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let config = config(&allowed, &gh, None);

    let error = checkout_preflight(input(&worktree), &config)
        .await
        .unwrap_err();

    assert_eq!(error.code, "path_outside_authorized_roots");
}

#[tokio::test]
async fn rejects_multiple_fetch_urls_on_origin() {
    let temp = TempDir::new("ambiguous-origin-urls");
    let repo = create_repo(
        temp.path(),
        Some("https://github.com/inditex/app-icbcmed.git"),
    );
    run_git(
        &repo,
        &[
            "remote",
            "set-url",
            "--add",
            "origin",
            "https://github.com/inditex/mirror.git",
        ],
    );
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let config = config(temp.path(), &gh, None);

    let error = checkout_preflight(input(&repo), &config).await.unwrap_err();

    assert_eq!(error.code, "remote_ambiguous");
}

#[tokio::test]
async fn uses_effective_fetch_url_rewritten_by_git_config() {
    let temp = TempDir::new("rewrite");
    let repo = create_repo(temp.path(), Some("git@github.com:inditex/app-icbcmed.git"));
    run_git(
        &repo,
        &[
            "config",
            "url.https://github.com/.insteadOf",
            "git@github.com:",
        ],
    );
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let config = config(temp.path(), &gh, None);

    let result = checkout_preflight(input(&repo), &config).await.unwrap();

    assert_eq!(result["remote"]["transport"], "https");
    assert_eq!(
        result["remote"]["fetchUrl"],
        "https://github.com/inditex/app-icbcmed.git"
    );
}

#[test]
fn openssh_resolves_alias_from_the_validated_stdin_snapshot() {
    let mut child = Command::new("ssh")
        .args(["-F", "/dev/stdin", "-G", "git@github-work"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"Host github-work\n  HostName github.com\n  User git\n")
        .unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();

    assert!(
        output.status.success(),
        "ssh -G failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let resolved = String::from_utf8_lossy(&output.stdout);
    assert!(resolved.lines().any(|line| line == "hostname github.com"));
    assert!(resolved.lines().any(|line| line == "user git"));
}

#[tokio::test]
async fn captures_nested_macos_includes_in_openssh_order() {
    let temp = TempDir::new("nested-macos-includes");
    let root = temp.path().canonicalize().unwrap();
    let user_config = root.join(".ssh/config");
    let colima_config = root.join(".colima/ssh_config");
    let parts = root.join(".ssh/ssh_config.d");
    let crypto = root.join(".ssh/crypto.conf");
    fs::create_dir_all(colima_config.parent().unwrap()).unwrap();
    fs::create_dir_all(&parts).unwrap();
    fs::write(&user_config, format!(
        "Host github-work\n  Include {}\n  Include {}/missing*.conf\n  Port 2222\n  IdentityFile /fixture/identity\n",
        colima_config.display(), parts.display(),
    )).unwrap();
    fs::write(
        &colima_config,
        format!("Include {}/*.conf\nHost unrelated\n", parts.display()),
    )
    .unwrap();
    fs::write(
        parts.join("20-fallback.conf"),
        "Host *\n  HostName fallback.invalid\n",
    )
    .unwrap();
    fs::write(
        parts.join("10-crypto.conf"),
        format!("Include {}\n", crypto.display()),
    )
    .unwrap();
    fs::write(parts.join(".00-hidden.conf"), "HostName hidden.invalid\n").unwrap();
    fs::write(
        &crypto,
        "Host github-work\n  HostName github.com\nHost unrelated\n",
    )
    .unwrap();

    let output = Command::new("/usr/bin/ssh")
        .args(["-G", "-F"])
        .arg(&user_config)
        .arg("git@github-work")
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output);
    let original = String::from_utf8_lossy(&output.stdout);
    for value in [
        "hostname github.com",
        "port 2222",
        "identityfile /fixture/identity",
    ] {
        assert!(original.lines().any(|line| line == value), "{value}");
    }

    let repo = create_repo(&root, Some("git@github-work:inditex/app-icbcmed.git"));
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let ssh = literal_include_ssh_mock(&root, &crypto);
    let mut config = config(&root, &gh, Some(&ssh));
    config.ssh_config_paths = vec![user_config];
    let result = checkout_preflight(input(&repo), &config).await.unwrap();
    assert_eq!(result["remote"]["effectiveHost"], EXPECTED_HOST);
    assert_eq!(result["sshIdentity"]["authenticatedLogin"], EXPECTED_LOGIN);
    assert_snapshot_removed(&root);
}

#[tokio::test]
async fn reuses_confined_literal_include_for_resolution_and_authentication() {
    let temp = TempDir::new("literal-include");
    let root = temp.path().canonicalize().unwrap();
    let user_config = root.join(".ssh/config");
    let included = root.join(".colima/ssh_config");
    let second_config = root.join("other-config");
    fs::create_dir_all(user_config.parent().unwrap()).unwrap();
    fs::create_dir_all(included.parent().unwrap()).unwrap();
    fs::write(
        &user_config,
        format!(
            "Host github-work\n  Include {}\n  Port 2222\nHost unrelated\n",
            included.display()
        ),
    )
    .unwrap();
    fs::write(
        &included,
        "Host github-work\n  HostName github.com\nHost unrelated\n",
    )
    .unwrap();
    fs::write(&second_config, "IdentityFile /fixture/identity\n").unwrap();
    let repo = create_repo(&root, Some("git@github-work:inditex/app-icbcmed.git"));
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let ssh = literal_include_ssh_mock(&root, &included);
    let mut config = config(&root, &gh, Some(&ssh));
    config.ssh_config_paths = vec![user_config, second_config];

    let result = checkout_preflight(input(&repo), &config).await.unwrap();

    assert_eq!(result["remote"]["effectiveHost"], EXPECTED_HOST);
    assert_eq!(result["sshIdentity"]["authenticatedLogin"], EXPECTED_LOGIN);
    assert_snapshot_removed(&root);
}

#[tokio::test]
async fn rejects_unsafe_include_graphs_before_ssh() {
    let temp = TempDir::new("unsafe-include-graphs");
    let root = temp.path().canonicalize().unwrap();
    let ssh_dir = root.join(".ssh");
    let user_config = ssh_dir.join("config");
    let parts = ssh_dir.join("parts");
    fs::create_dir_all(&parts).unwrap();
    let outside = root.join("outside.conf");
    fs::write(&outside, "HostName github.com\n").unwrap();
    symlink(&outside, parts.join("link.conf")).unwrap();
    symlink(&parts, ssh_dir.join("linked-dir")).unwrap();
    let cycle = ssh_dir.join("cycle.conf");
    fs::write(&cycle, format!("Include {}\n", user_config.display())).unwrap();
    let repo = create_repo(&root, Some("git@github-work:inditex/app-icbcmed.git"));
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let mut config = config(&root, &gh, None);
    config.ssh_config_paths = vec![user_config.clone()];
    for (target, code) in [
        (cycle, "ssh_config_unsupported"),
        (outside, "ssh_config_unsupported"),
        (ssh_dir.join("../outside.conf"), "ssh_config_unsupported"),
        (ssh_dir.join("*/link.conf"), "ssh_config_unsupported"),
        (parts.join("**.conf"), "ssh_config_unsupported"),
        (parts.join("*.conf"), "ssh_config_snapshot_unavailable"),
        (
            ssh_dir.join("linked-dir/*.conf"),
            "ssh_config_snapshot_unavailable",
        ),
    ] {
        fs::write(&user_config, format!("Include {}\n", target.display())).unwrap();
        let error = checkout_preflight(input(&repo), &config).await.unwrap_err();
        assert_eq!(error.code, code, "{}", target.display());
    }
}

#[tokio::test]
async fn bounds_nested_include_capture() {
    let temp = TempDir::new("include-limits");
    let root = temp.path().canonicalize().unwrap();
    let ssh_dir = root.join(".ssh");
    let user_config = ssh_dir.join("config");
    fs::create_dir_all(&ssh_dir).unwrap();
    for id in 0..33 {
        let next = ssh_dir.join(format!("part-{}.conf", id + 1));
        fs::write(
            ssh_dir.join(format!("part-{id}.conf")),
            format!("Include {}\n", next.display()),
        )
        .unwrap();
    }
    let large = ssh_dir.join("large.conf");
    fs::write(&large, vec![b'#'; 1024 * 1024 + 1]).unwrap();
    let leaf = ssh_dir.join("leaf.conf");
    fs::write(&leaf, "HostName github.com\n").unwrap();
    let repo = create_repo(&root, Some("git@github-work:inditex/app-icbcmed.git"));
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let mut config = config(&root, &gh, None);
    config.ssh_config_paths = vec![user_config.clone()];
    for (target, count, code) in [
        (ssh_dir.join("part-0.conf"), 1, "ssh_config_unsupported"),
        (large, 1, "ssh_config_snapshot_unavailable"),
        (leaf, 33, "ssh_config_snapshot_unavailable"),
        (
            ssh_dir.join("missing*.conf"),
            129,
            "ssh_config_snapshot_unavailable",
        ),
    ] {
        fs::write(
            &user_config,
            format!("Include {}\n", target.display()).repeat(count),
        )
        .unwrap();
        let error = checkout_preflight(input(&repo), &config).await.unwrap_err();
        assert_eq!(error.code, code, "{}", target.display());
    }
}

fn assert_snapshot_removed(root: &Path) {
    let record = fs::read_to_string(root.join("snapshot-record")).unwrap();
    for line in record.lines() {
        let generated_path = Path::new(line.strip_prefix("Include ").unwrap());
        assert!(generated_path.is_absolute());
        assert!(
            !generated_path.exists(),
            "snapshot should be removed after preflight"
        );
    }
}

fn literal_include_ssh_mock(root: &Path, included: &Path) -> MockProgram {
    MockProgram::new(
        "literal-include",
        &format!(
            r#"snapshot=$(cat)
case " $* " in
  *' -G '*)
    printf '%s\n' "$snapshot" > '{record}'
    printf '%s\n' "$snapshot" | /usr/bin/ssh "$@"
    printf '%s\n' 'HostName changed.invalid' > '{included}'
    ;;
  *' -T '*)
    case " $* " in *' -F /dev/stdin '*) ;; *) exit 75 ;; esac
    test "$snapshot" = "$(cat '{record}')"
    case " $* " in *' AddKeysToAgent=no '*' UseKeychain=no '*) ;; *) exit 72 ;; esac
    resolved=$(printf '%s\n' "$snapshot" | /usr/bin/ssh -q -G -F /dev/stdin git@github-work)
    printf '%s\n' "$resolved" | grep -Fx 'hostname github.com' >/dev/null
    printf '%s\n' "$resolved" | grep -Fx 'port 2222' >/dev/null
    printf '%s\n' "$resolved" | grep -Fx 'identityfile /fixture/identity' >/dev/null
    printf '%s\n' "Hi {EXPECTED_LOGIN}! You've successfully authenticated, but GitHub does not provide shell access."
    exit 1
    ;;
  *) exit 73 ;;
esac"#,
            record = root.join("snapshot-record").display(),
            included = included.display(),
        ),
    )
}

#[tokio::test]
async fn resolves_scp_style_alias_and_checks_real_ssh_greeting() {
    let temp = TempDir::new("ssh-alias");
    let repo = create_repo(temp.path(), Some("git@github-work:inditex/app-icbcmed.git"));
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let ssh = ssh_mock("github-work", EXPECTED_HOST, EXPECTED_LOGIN);
    let mut config = config(temp.path(), &gh, Some(&ssh));
    let ssh_config = ssh_alias_config(temp.path(), "github-work", EXPECTED_HOST);
    config.ssh_config_paths = vec![
        temp.path().join("missing-ssh-config"),
        ssh_config.clone(),
        ssh_config,
    ];

    let result = checkout_preflight(input(&repo), &config).await.unwrap();

    assert_eq!(result["remote"]["configuredHost"], "github-work");
    assert_eq!(result["remote"]["effectiveHost"], EXPECTED_HOST);
    assert_eq!(result["sshIdentity"]["authenticatedLogin"], EXPECTED_LOGIN);
    assert_eq!(result["sshIdentity"]["strictHostKeyChecking"], "yes");
    assert_eq!(result["sshIdentity"]["promptsDisabled"], true);
}

#[tokio::test]
async fn supports_ssh_url_form_with_explicit_port() {
    let temp = TempDir::new("ssh-url");
    let repo = create_repo(temp.path(), None);
    run_git(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            "ssh://git@github-work:2222/inditex/app-icbcmed.git",
        ],
    );
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let ssh = ssh_mock("github-work", EXPECTED_HOST, EXPECTED_LOGIN);
    let mut config = config(temp.path(), &gh, Some(&ssh));
    config.ssh_config_paths = vec![ssh_alias_config(temp.path(), "github-work", EXPECTED_HOST)];

    let result = checkout_preflight(input(&repo), &config).await.unwrap();

    assert_eq!(
        result["remote"]["fetchUrl"],
        "ssh://git@github-work:2222/inditex/app-icbcmed.git"
    );
    assert_eq!(result["sshIdentity"]["authenticatedLogin"], EXPECTED_LOGIN);
}

#[tokio::test]
async fn selects_one_unique_github_remote_when_origin_is_absent() {
    let temp = TempDir::new("unique-remote");
    let repo = create_repo(temp.path(), None);
    run_git(
        &repo,
        &[
            "remote",
            "add",
            "upstream",
            "https://github.com/inditex/app-icbcmed.git",
        ],
    );
    run_git(
        &repo,
        &[
            "remote",
            "add",
            "mirror",
            "https://gitlab.com/inditex/app-icbcmed.git",
        ],
    );
    run_git(
        &repo,
        &[
            "remote",
            "add",
            "legacy-http",
            "http://gitlab.com/inditex/app-icbcmed.git",
        ],
    );
    let local_mirror = format!("file://{}", temp.path().join("mirror.git").display());
    run_git(&repo, &["remote", "add", "local-mirror", &local_mirror]);
    run_git(&repo, &["remote", "add", "at-local", "cache@mirror"]);
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let config = config(temp.path(), &gh, None);

    let result = checkout_preflight(input(&repo), &config).await.unwrap();

    assert_eq!(result["remote"]["name"], "upstream");
}

#[tokio::test]
async fn does_not_ignore_ssh_alias_that_could_match_expected_host() {
    let temp = TempDir::new("unverifiable-ssh-remote");
    let repo = create_repo(temp.path(), None);
    run_git(
        &repo,
        &[
            "remote",
            "add",
            "upstream",
            "https://github.com/inditex/app-icbcmed.git",
        ],
    );
    run_git(
        &repo,
        &[
            "remote",
            "add",
            "ssh-mirror",
            "git@github-work:inditex/app-icbcmed.git",
        ],
    );
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let ssh = ssh_mock("github-work", EXPECTED_HOST, EXPECTED_LOGIN);
    let mut config = config(temp.path(), &gh, Some(&ssh));
    config.ssh_config_paths = vec![ssh_alias_config(temp.path(), "github-work", EXPECTED_HOST)];

    let error = checkout_preflight(input(&repo), &config).await.unwrap_err();

    assert_eq!(error.code, "remote_ambiguous");
}

#[tokio::test]
async fn rejects_multiple_github_remotes_when_origin_is_absent() {
    let temp = TempDir::new("ambiguous-remotes");
    let repo = create_repo(temp.path(), None);
    run_git(
        &repo,
        &[
            "remote",
            "add",
            "upstream",
            "https://github.com/inditex/app-icbcmed.git",
        ],
    );
    run_git(
        &repo,
        &[
            "remote",
            "add",
            "mirror",
            "https://github.com/inditex/app-icbcmed.git",
        ],
    );
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let config = config(temp.path(), &gh, None);

    let error = checkout_preflight(input(&repo), &config).await.unwrap_err();

    assert_eq!(error.code, "remote_ambiguous");
}

#[tokio::test]
async fn rejects_mismatched_expected_github_login() {
    let temp = TempDir::new("gh-identity");
    let repo = create_repo(
        temp.path(),
        Some("https://github.com/inditex/app-icbcmed.git"),
    );
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let config = config(temp.path(), &gh, None);
    let mut request = input(&repo);
    request.expected_login = "other-account".to_owned();

    let error = checkout_preflight(request, &config).await.unwrap_err();

    assert_eq!(error.code, "expected_github_login_mismatch");
    assert_eq!(
        error.evidence,
        json!({
            "expectedLogin": "other-account",
            "observedLogin": EXPECTED_LOGIN,
        })
    );
}

#[tokio::test]
async fn rejects_gh_active_login_that_disagrees_with_api_viewer() {
    let temp = TempDir::new("gh-viewer-mismatch");
    let repo = create_repo(
        temp.path(),
        Some("https://github.com/inditex/app-icbcmed.git"),
    );
    let gh = gh_mock(EXPECTED_LOGIN, "other-account");
    let config = config(temp.path(), &gh, None);

    let error = checkout_preflight(input(&repo), &config).await.unwrap_err();

    assert_eq!(error.code, "active_gh_api_identity_mismatch");
    assert_eq!(error.evidence["activeGhLogin"], EXPECTED_LOGIN);
    assert_eq!(error.evidence["apiViewer"], "other-account");
    assert!(!error.message.contains("other-account"));
}

#[tokio::test]
async fn rejects_ssh_login_that_disagrees_with_expected_account() {
    let temp = TempDir::new("ssh-identity-mismatch");
    let repo = create_repo(temp.path(), Some("git@github-work:inditex/app-icbcmed.git"));
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let ssh = ssh_mock("github-work", EXPECTED_HOST, "other-account");
    let mut config = config(temp.path(), &gh, Some(&ssh));
    config.ssh_config_paths = vec![ssh_alias_config(temp.path(), "github-work", EXPECTED_HOST)];

    let error = checkout_preflight(input(&repo), &config).await.unwrap_err();

    assert_eq!(error.code, "ssh_identity_mismatch");
    assert_eq!(error.evidence["authenticatedLogin"], "other-account");
}

#[tokio::test]
async fn rejects_unverifiable_ssh_alias_and_user_values() {
    let cases = [
        ("missing-host", "", "git", "ssh_hostname_unverifiable"),
        (
            "invalid-host",
            "not a hostname",
            "git",
            "ssh_hostname_unverifiable",
        ),
        ("missing-user", EXPECTED_HOST, "", "ssh_user_unverifiable"),
        ("wrong-user", EXPECTED_HOST, "deploy", "ssh_user_mismatch"),
    ];

    for (label, resolved_host, resolved_user, expected_error) in cases {
        let temp = TempDir::new(label);
        let repo = create_repo(temp.path(), Some("git@github-work:inditex/app-icbcmed.git"));
        let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
        let ssh = ssh_mock_with_resolution(
            "github-work",
            EXPECTED_HOST,
            EXPECTED_LOGIN,
            resolved_host,
            resolved_user,
            1,
            false,
        );
        let mut config = config(temp.path(), &gh, Some(&ssh));
        config.ssh_config_paths = vec![ssh_alias_config(temp.path(), "github-work", EXPECTED_HOST)];

        let error = checkout_preflight(input(&repo), &config).await.unwrap_err();

        assert_eq!(error.code, expected_error, "{label}");
    }
}

#[tokio::test]
async fn rejects_ssh_greeting_with_invalid_login_characters() {
    let temp = TempDir::new("ssh-invalid-login");
    let repo = create_repo(temp.path(), Some("git@github-work:inditex/app-icbcmed.git"));
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let ssh = ssh_mock("github-work", EXPECTED_HOST, "invalid_login");
    let mut config = config(temp.path(), &gh, Some(&ssh));
    config.ssh_config_paths = vec![ssh_alias_config(temp.path(), "github-work", EXPECTED_HOST)];

    let error = checkout_preflight(input(&repo), &config).await.unwrap_err();

    assert_eq!(error.code, "ssh_identity_unverified");
}

#[tokio::test]
async fn rejects_ssh_greeting_with_multiple_lines() {
    let temp = TempDir::new("ssh-multiline-greeting");
    let repo = create_repo(temp.path(), Some("git@github-work:inditex/app-icbcmed.git"));
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let ssh = ssh_mock("github-work", EXPECTED_HOST, "antonio\nextra");
    let mut config = config(temp.path(), &gh, Some(&ssh));
    config.ssh_config_paths = vec![ssh_alias_config(temp.path(), "github-work", EXPECTED_HOST)];

    let error = checkout_preflight(input(&repo), &config).await.unwrap_err();

    assert_eq!(error.code, "ssh_identity_unverified");
}

#[tokio::test]
async fn rejects_success_greeting_when_ssh_exits_with_failure_status() {
    let temp = TempDir::new("ssh-exit-status");
    let repo = create_repo(temp.path(), Some("git@github-work:inditex/app-icbcmed.git"));
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let ssh = ssh_mock_with_response("github-work", EXPECTED_HOST, EXPECTED_LOGIN, 255, false);
    let mut config = config(temp.path(), &gh, Some(&ssh));
    config.ssh_config_paths = vec![ssh_alias_config(temp.path(), "github-work", EXPECTED_HOST)];

    let error = checkout_preflight(input(&repo), &config).await.unwrap_err();

    assert_eq!(error.code, "ssh_identity_unverified");
}

#[tokio::test]
async fn accepts_greeting_written_only_to_stderr() {
    let temp = TempDir::new("ssh-stderr-greeting");
    let repo = create_repo(temp.path(), Some("git@github-work:inditex/app-icbcmed.git"));
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let ssh = ssh_mock_with_response("github-work", EXPECTED_HOST, EXPECTED_LOGIN, 1, true);
    let mut config = config(temp.path(), &gh, Some(&ssh));
    config.ssh_config_paths = vec![ssh_alias_config(temp.path(), "github-work", EXPECTED_HOST)];

    let result = checkout_preflight(input(&repo), &config).await.unwrap();

    assert_eq!(result["sshIdentity"]["authenticatedLogin"], EXPECTED_LOGIN);
}

#[tokio::test]
async fn verifies_ssh_streams_in_strict_and_system_modes() {
    let greeting = "Hi antonio-soft-itx! You've successfully authenticated, but GitHub does not provide shell access.";
    let other = "Hi other-account! You've successfully authenticated, but GitHub does not provide shell access.";
    let cases = [
        ("stderr", "", greeting, 1, "verified"),
        ("mismatch", "", other, 1, "ssh_identity_mismatch"),
        ("exit-zero", "", greeting, 0, "ssh_identity_unverified"),
        ("exit-255", "", greeting, 255, "ssh_identity_unverified"),
        (
            "substring",
            "",
            "prefix Hi antonio-soft-itx! You've successfully authenticated, but GitHub does not provide shell access.",
            1,
            "ssh_identity_unverified",
        ),
        (
            "contradiction",
            greeting,
            other,
            1,
            "ssh_identity_unverified",
        ),
        (
            "host-key",
            greeting,
            "Host key verification failed. secret-output",
            1,
            "ssh_host_key_unverified",
        ),
        (
            "permission",
            greeting,
            "Permission denied (publickey). secret-output",
            1,
            "ssh_authentication_failed",
        ),
    ];
    for system in [false, true] {
        for (label, stdout, stderr, status, expected) in cases {
            let temp = TempDir::new(label);
            let repo = create_repo(temp.path(), Some("git@github-work:inditex/app-icbcmed.git"));
            let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
            let body = format!(
                r#"while IFS= read -r line; do :; done
case " $* " in
  *" -G "*) printf '%s\n' 'hostname github.com' 'user git'; exit 0 ;;
  *" -T "*) printf '%s' "{stdout}"; printf '%s' "{stderr}" >&2; exit {status} ;;
esac
exit 79"#
            );
            let ssh = MockProgram::new("ssh-streams", &body);
            let mut config = config(temp.path(), &gh, Some(&ssh));
            config.ssh_config_paths =
                vec![ssh_alias_config(temp.path(), "github-work", EXPECTED_HOST)];
            let mut request = input(&repo);
            if system {
                request.ssh_config_mode = ghbrief::checkout::SshConfigMode::System;
            }
            let result = checkout_preflight(request, &config).await;
            if expected == "verified" {
                assert_eq!(
                    result.unwrap()["sshIdentity"]["authenticatedLogin"],
                    EXPECTED_LOGIN,
                    "{label}"
                );
            } else {
                let error = result.unwrap_err();
                assert_eq!(error.code, expected, "{label}, system={system}");
                assert!(!error.as_value().to_string().contains("secret-output"));
            }
        }
    }
}

#[tokio::test]
async fn maps_git_configuration_errors_without_returning_raw_stderr() {
    let cases = [
        (
            "permission-denied",
            "permission denied: private-config-path",
            "git_access_denied",
        ),
        (
            "unavailable",
            "fatal: malformed Git configuration",
            "git_configuration_unavailable",
        ),
    ];

    for (label, git_stderr, expected_error) in cases {
        let temp = TempDir::new(label);
        let repo = create_repo(temp.path(), Some("git@github-work:inditex/app-icbcmed.git"));
        let repo_path = repo.display().to_string();
        let body = format!(
            r#"case "$*" in
  'rev-parse --show-toplevel') printf '%s\n' '{repo_path}' ;;
  'rev-parse --path-format=absolute --git-common-dir') printf '%s\n' '{repo_path}/.git' ;;
  'remote') printf '%s\n' 'origin' ;;
  'remote get-url --all origin') printf '%s\n' 'git@github-work:inditex/app-icbcmed.git' ;;
  'config --get core.sshCommand') printf '%s\n' '{git_stderr}' >&2; exit 2 ;;
  *) exit 92 ;;
esac"#
        );
        let git = MockProgram::new("git-config-error", &body);
        let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
        let ssh = ssh_mock("github-work", EXPECTED_HOST, EXPECTED_LOGIN);
        let mut config = config(temp.path(), &gh, Some(&ssh));
        config.git_bin = git.path().to_path_buf();

        let error = checkout_preflight(input(&repo), &config).await.unwrap_err();

        assert_eq!(error.code, expected_error, "{label}");
        assert!(!error.as_value().to_string().contains(git_stderr));
    }
}

#[tokio::test]
async fn refuses_non_ssh_git_variant_instead_of_checking_a_different_identity() {
    let temp = TempDir::new("custom-git-ssh-variant");
    let repo = create_repo(temp.path(), Some("git@github-work:inditex/app-icbcmed.git"));
    run_git(&repo, &["config", "ssh.variant", "simple"]);
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let ssh = ssh_mock("github-work", EXPECTED_HOST, EXPECTED_LOGIN);
    let config = config(temp.path(), &gh, Some(&ssh));

    let error = checkout_preflight(input(&repo), &config).await.unwrap_err();

    assert_eq!(error.code, "git_ssh_transport_unsupported");
}

#[tokio::test]
async fn refuses_custom_git_ssh_command_instead_of_checking_a_different_identity() {
    let temp = TempDir::new("custom-git-ssh");
    let repo = create_repo(temp.path(), Some("git@github-work:inditex/app-icbcmed.git"));
    run_git(
        &repo,
        &["config", "core.sshCommand", "ssh -i /tmp/custom-key"],
    );
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let ssh = ssh_mock("github-work", EXPECTED_HOST, EXPECTED_LOGIN);
    let config = config(temp.path(), &gh, Some(&ssh));

    let error = checkout_preflight(input(&repo), &config).await.unwrap_err();

    assert_eq!(error.code, "git_ssh_transport_unsupported");
}

#[tokio::test]
async fn rejects_ssh_config_directives_that_can_execute_or_redirect_commands() {
    let directives = [
        "Include other.conf",
        "Match all",
        "PKCS11Provider /provider.so",
        "SecurityKeyProvider /provider.so",
        "ProxyCommand touch should-not-run",
        "ProxyJump unexpected-host",
        "KnownHostsCommand lookup-host",
        "RemoteCommand run-command",
        "RemoteCommand none",
        "LocalCommand run-command",
        "PermitLocalCommand yes",
        "AddKeysToAgent yes",
        "UseKeychain yes",
    ];

    for directive in directives {
        let temp = TempDir::new("unsafe-ssh-config");
        let repo = create_repo(temp.path(), Some("git@github-work:inditex/app-icbcmed.git"));
        let ssh_config = temp.path().join("ssh_config");
        fs::write(&ssh_config, format!("Host github-work\n  {directive}\n")).unwrap();
        let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
        let ssh = ssh_mock("github-work", EXPECTED_HOST, EXPECTED_LOGIN);
        let mut config = config(temp.path(), &gh, Some(&ssh));
        config.ssh_config_paths = vec![ssh_config];

        let error = checkout_preflight(input(&repo), &config).await.unwrap_err();

        assert_eq!(error.code, "ssh_config_unsupported", "{directive}");
    }
}

#[tokio::test]
async fn accepts_disabled_ssh_command_directives() {
    let temp = TempDir::new("disabled-ssh-commands");
    let repo = create_repo(temp.path(), Some("git@github-work:inditex/app-icbcmed.git"));
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let ssh = ssh_mock("github-work", EXPECTED_HOST, EXPECTED_LOGIN);
    let ssh_config = temp.path().join("ssh_config");
    fs::write(
        &ssh_config,
        r#"Host github-work
  HostName github.com
  User git
  ProxyCommand=none # explicitly disabled
  ProxyJump none
  KnownHostsCommand none
  LocalCommand
  PermitLocalCommand no
  AddKeysToAgent no
"#,
    )
    .unwrap();
    let mut config = config(temp.path(), &gh, Some(&ssh));
    config.ssh_config_paths = vec![ssh_config];

    let result = checkout_preflight(input(&repo), &config).await.unwrap();

    assert_eq!(result["status"], "verified");
}

#[tokio::test]
async fn maps_uninspectable_ssh_config_path_to_structured_error() {
    let temp = TempDir::new("invalid-ssh-config-path");
    let repo = create_repo(temp.path(), Some("git@github-work:inditex/app-icbcmed.git"));
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let ssh = ssh_mock("github-work", EXPECTED_HOST, EXPECTED_LOGIN);
    let mut config = config(temp.path(), &gh, Some(&ssh));
    let invalid_config = format!("{}\0invalid", temp.path().display());
    config.ssh_config_paths = vec![PathBuf::from(invalid_config)];

    let error = checkout_preflight(input(&repo), &config).await.unwrap_err();

    assert_eq!(error.code, "ssh_config_unverifiable");
}

#[tokio::test]
async fn maps_ssh_config_read_errors_to_structured_error() {
    let temp = TempDir::new("ssh-config-read-error");
    let repo = create_repo(temp.path(), Some("git@github-work:inditex/app-icbcmed.git"));
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let ssh = ssh_mock("github-work", EXPECTED_HOST, EXPECTED_LOGIN);
    let mut config = config(temp.path(), &gh, Some(&ssh));
    config.ssh_config_paths = vec![temp.path().to_path_buf()];

    let error = checkout_preflight(input(&repo), &config).await.unwrap_err();

    assert_eq!(error.code, "ssh_config_unverifiable");
}

#[tokio::test]
async fn refuses_remote_urls_that_embed_credentials_without_echoing_them() {
    let temp = TempDir::new("remote-credential");
    let repo = create_repo(
        temp.path(),
        Some("https://private-token@github.com/inditex/app-icbcmed.git"),
    );
    let gh = gh_mock(EXPECTED_LOGIN, EXPECTED_LOGIN);
    let config = config(temp.path(), &gh, None);

    let error = checkout_preflight(input(&repo), &config).await.unwrap_err();
    let safe_error = error.as_value().to_string();

    assert_eq!(error.code, "remote_url_unsupported");
    assert!(!safe_error.contains("private-token"));
}
