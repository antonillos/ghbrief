#![cfg(unix)]

#[path = "../src/checkout/ssh_greeting.rs"]
mod ssh_greeting;

use std::{os::unix::process::ExitStatusExt, process::Output};

fn output(code: i32, stdout: &str, stderr: &str) -> Output {
    Output {
        status: std::process::ExitStatus::from_raw(code << 8),
        stdout: stdout.as_bytes().to_vec(),
        stderr: stderr.as_bytes().to_vec(),
    }
}

#[test]
fn authenticates_only_exact_single_stream_greetings() {
    let greeting =
        "Hi User-123! You've successfully authenticated, but GitHub does not provide shell access.";
    for (code, stdout, stderr, expected) in [
        (1, greeting, "", Some("User-123")),
        (1, "", greeting, Some("User-123")),
        (1, " \n", greeting, Some("User-123")),
        (0, "", greeting, None),
        (255, "", greeting, None),
        (1, "", "", None),
        (1, greeting, greeting, None),
        (
            1,
            greeting,
            "Hi other! You've successfully authenticated, but GitHub does not provide shell access.",
            None,
        ),
        (1, greeting, "Host key verification failed", None),
        (1, "noise", greeting, None),
        (
            1,
            "",
            "prefix Hi User-123! You've successfully authenticated, but GitHub does not provide shell access.",
            None,
        ),
        (
            1,
            "",
            "Hi User-123! You've successfully authenticated, but GitHub does not provide shell access. suffix",
            None,
        ),
        (
            1,
            "",
            "Hi User-123! You've successfully authenticated, but GitHub does not provide shell access.\nnoise",
            None,
        ),
        (
            1,
            "",
            "Hi invalid_name! You've successfully authenticated, but GitHub does not provide shell access.",
            None,
        ),
        (
            1,
            "",
            "Hi -invalid! You've successfully authenticated, but GitHub does not provide shell access.",
            None,
        ),
        (
            1,
            "",
            "Hi invalid-! You've successfully authenticated, but GitHub does not provide shell access.",
            None,
        ),
        (
            1,
            "",
            "Hi ! You've successfully authenticated, but GitHub does not provide shell access.",
            None,
        ),
        (
            1,
            "",
            "Hi abcdefghijklmnopqrstuvwxyzabcdefghijklmn! You've successfully authenticated, but GitHub does not provide shell access.",
            None,
        ),
    ] {
        assert_eq!(
            ssh_greeting::ssh_authenticated_login(&output(code, stdout, stderr)).as_deref(),
            expected,
            "code={code}, stdout={stdout:?}, stderr={stderr:?}"
        );
    }
}
