#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "ghbrief-install-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(root.join("config")).unwrap();
        let source = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        for file in ["install.sh", "install-config-check.py"] {
            fs::copy(source.join(file), root.join(file)).unwrap();
        }
        let fixture = Self { root };
        fixture.mock("cargo", "exit 0");
        fixture.mock("gh", "exit 0");
        fixture.mock(
            "codex",
            r#"if [ "$1 $2" = "mcp list" ]; then
  printf '%s' "$CODEX_LIST"
  exit "$CODEX_EXIT"
fi
printf '%s\n' codex >> "$CALLS"
exit "$ADD_EXIT""#,
        );
        fixture.mock(
            "opencode",
            r#"if [ "$1 $2 $3" = "debug paths config" ]; then
  printf '%s\n' "$CONFIG_DIR"
  exit "$OPENCODE_EXIT"
fi
printf '%s\n' opencode >> "$CALLS"
exit "$ADD_EXIT""#,
        );
        fixture
    }

    fn mock(&self, name: &str, body: &str) {
        let path = self.root.join("bin").join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn run(&self, args: &[&str], list: &str, codex_exit: &str, opencode_exit: &str) -> Output {
        let path = format!(
            "{}:{}",
            self.root.join("bin").display(),
            std::env::var("PATH").unwrap()
        );
        Command::new("/bin/bash")
            .arg(self.root.join("install.sh"))
            .args(args)
            .env("PATH", path)
            .env("HOME", &self.root)
            .env("GHBRIEF_INSTALL_ROOT", self.root.join("installed"))
            .env("CONFIG_DIR", self.root.join("config"))
            .env("CALLS", self.root.join("calls"))
            .env("CODEX_LIST", list)
            .env("CODEX_EXIT", codex_exit)
            .env("OPENCODE_EXIT", opencode_exit)
            .env("ADD_EXIT", "0")
            .output()
            .unwrap()
    }

    fn calls(&self) -> String {
        fs::read_to_string(self.root.join("calls")).unwrap_or_default()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

#[test]
fn install_registers_only_missing_entries() {
    let fixture = Fixture::new();
    let result = fixture.run(&[], "[]", "0", "0");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fixture.calls(), "codex\nopencode\n");
}

#[test]
fn reinstall_preserves_existing_entries_and_jsonc() {
    let fixture = Fixture::new();
    let config = r#"{
      // Preserve every setting, including URLs and escaped quotes.
      "mcp": {"servers": {"ghbrief": {"type":"local", "command":["custom", "--arg"],
      "environment":{"GHBRIEF_ALLOWED_CHECKOUT_ROOTS":"/example", "URL":"https://example"},
      "cwd":"/example", "disabled":true,},},},
    }"#;
    let path = fixture.root.join("config/opencode.jsonc");
    fs::write(&path, config).unwrap();
    let result = fixture.run(
        &[],
        r#"[{"name":"ghbrief","command":"custom","env":{"X":"Y"}}]"#,
        "0",
        "0",
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fixture.calls(), "");
    assert_eq!(fs::read_to_string(path).unwrap(), config);
}

#[test]
fn invalid_config_and_failed_listing_never_register() {
    let fixture = Fixture::new();
    fs::write(fixture.root.join("config/opencode.json"), "{broken").unwrap();
    let result = fixture.run(&[], "[]", "3", "0");
    assert!(!result.status.success());
    assert_eq!(fixture.calls(), "");
}

#[test]
fn invalid_codex_output_and_failed_path_never_register() {
    let fixture = Fixture::new();
    let result = fixture.run(&[], "{}", "0", "3");
    assert!(!result.status.success());
    assert_eq!(fixture.calls(), "");
}

#[test]
fn bin_only_skips_all_registration_checks() {
    let fixture = Fixture::new();
    let result = fixture.run(&["--bin-only"], "invalid", "3", "3");
    assert!(result.status.success());
    assert_eq!(fixture.calls(), "");
}

#[test]
fn registration_failure_is_reported_without_blocking_other_client() {
    let fixture = Fixture::new();
    fixture.mock(
        "codex",
        "if [ \"$2\" = list ]; then printf '[]'; exit 0; fi; exit 1",
    );
    let result = fixture.run(&[], "[]", "0", "0");
    assert!(!result.status.success());
    assert_eq!(fixture.calls(), "opencode\n");
}

#[test]
fn invalid_option_does_not_register() {
    let fixture = Fixture::new();
    let result = fixture.run(&["--unknown"], "[]", "0", "0");
    assert_eq!(result.status.code(), Some(2));
    assert_eq!(fixture.calls(), "");
}

#[test]
fn legacy_and_duplicate_config_are_safe() {
    let fixture = Fixture::new();
    let path = fixture.root.join("config/opencode.json");
    fs::write(&path, r#"{"mcp":{"ghbrief":{"command":["custom"]}}}"#).unwrap();
    let result = fixture.run(&[], r#"[{"name":"ghbrief"}]"#, "0", "0");
    assert!(result.status.success());
    assert_eq!(fixture.calls(), "");
    fs::write(&path, r#"{"mcp":{},"mcp":{}}"#).unwrap();
    let result = fixture.run(&[], r#"[{"name":"ghbrief"}]"#, "0", "0");
    assert!(!result.status.success());
    assert_eq!(fixture.calls(), "");
}
