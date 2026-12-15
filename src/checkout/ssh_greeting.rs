use std::process::Output;

pub(super) fn ssh_authenticated_login(output: &Output) -> Option<String> {
    if output.status.code() != Some(1) {
        return None;
    }
    let (greeting, other) = if output.stdout.iter().all(u8::is_ascii_whitespace) {
        (&output.stderr, &output.stdout)
    } else {
        (&output.stdout, &output.stderr)
    };
    if !other.iter().all(u8::is_ascii_whitespace) {
        return None;
    }
    let greeting = single_nonempty_line(greeting)?;
    let login = github_login_from_greeting(&greeting)?;
    valid_github_login(login).then(|| login.to_owned())
}

fn single_nonempty_line(output: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(output);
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
