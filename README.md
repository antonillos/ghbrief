# ghbrief

A local Rust MCP server for compact GitHub pull request review, dispatch, issue triage, verdict reconciliation and CI failure diagnosis.

Install Rust, GitHub CLI and Python 3. Authenticate with `gh auth login`, then run `./install.sh` (or build with `cargo build --release` and configure your MCP client to launch the absolute path to `target/release/ghbrief` over stdio). The client must have `gh` on its PATH. The installer preserves existing OpenCode and Codex `ghbrief` registrations, including their environment and command; if an existing registration points elsewhere, update it explicitly. Use `./install.sh --bin-only` to update the binary without checking or changing client registrations; this mode does not require Python 3.

GitHub access is read-only except for `verdict_reconcile`, which synchronizes review-status reactions and updates the visibility of superseded verdict comments. Use GitHub MCP for other authorized writes, such as editing issues, posting comments or opening PRs. Use `gh` as a fallback when GitHub MCP cannot perform the operation. Verify the account before any write.

## Choose the first call

Use `{"owner":"octocat","repo":"example","number":42}` for a PR or issue. Set `host` for GitHub Enterprise. Successful reads report the active `gh` login as `viewer` in `structuredContent`. GraphQL calls verify it against the API viewer. Bot logins use the canonical `<login>[bot]` form.

| Operation | Tool |
| --- | --- |
| Verify the active GitHub API account | ghbrief `whoami` with optional `host` |
| Verify an authorized local checkout before scheduled dispatch | `checkout_preflight` with checkout path, expected host and login |
| Acquire or release the persistent serial dispatcher lock | ghbrief `dispatch_lock` with `action` and owner credentials |
| Scan open PRs or issues | `pr_dispatch_scan` or `issue_dispatch_scan` |
| Assess one issue | `issue_triage_bundle` |
| Screen a project for overlapping work | `board_scan` with `org` and project `number` |
| Apply an authorized review verdict | `verdict_reconcile` with `expected_login` |
| Poll CI across the PR head or a Git ref | ghbrief `ci_status` |
| Read review context and merge state together | ghbrief `pr_review_bundle` |
| Diagnose failed jobs on a PR head | ghbrief `ci_failures` |
| Read evidence for a specific job, including a successful one | ghbrief `ci_logs` with `job_id` |
| Include successful jobs in a run digest | ghbrief `ci_logs` with `workflow_run_id` and `include_successful_jobs: true` |
| Find runs by commit or branch | ghbrief `ci_runs` with `head_sha` or `branch` and optional `event` and `workflow` |
| Inspect jobs and active steps in a known run | ghbrief `ci_run_status` |
| List workflow artifacts | ghbrief `ci_artifacts` |
| Download a ZIP by artifact ID | ghbrief `ci_artifact_download` |
| Rerun a workflow or inspect raw logs | GitHub MCP when available |

For agent setup, see the [shared ghbrief skill](https://github.com/antonillos/antonillos-skills/blob/HEAD/skills/ghbrief/SKILL.md). Check the connected server's tool list after rebuilding and restarting the client.

For reads covered by a bundle or scan, reuse its response before issuing another GitHub query. Compare ghbrief's `viewer` with the expected account for the repository. When using the GitHub MCP connection, verify its account separately and reuse that verification for subsequent reads in the same session while the host, connection, and expected account stay the same. Reverify if any of them changes, if authentication becomes uncertain, or before publishing through that connection.

## Verify the account

Call `whoami` with `{}` for GitHub.com or with `{"host":"github.example.com"}` for GitHub Enterprise. Compare the returned `viewer` with the expected login. The tool checks the active `gh` account against GitHub's API viewer without requiring a repository. For an older server without `whoami`, check `gh auth status --active --hostname github.com`.

For a Git remote using SSH, run `ssh -T git@github.com` or use the SSH host alias from the remote. Compare the login in GitHub's greeting with the expected SSH account. GitHub returns exit code 1 after successful authentication because it does not offer shell access. The SSH login and the API login are separate checks.

For MCP-only dispatch, `whoami` checks the active `gh` login in the **ghbrief server environment** against the GitHub API viewer. Verify the official GitHub MCP connection separately with `get_me`. Neither check establishes the checkout root, effective fetch remote, Git common directory, SSH identity, or exclusive dispatch lock. If the dispatcher requires any of those checks and cannot verify it with an authorized tool, stop before calling `pr_dispatch_scan`; do not open a shell as a fallback in an MCP-only profile.

## `checkout_preflight`

`checkout_preflight` checks a local checkout without modifying its Git or SSH configuration. The server must be launched with `GHBRIEF_ALLOWED_CHECKOUT_ROOTS` set to one or more existing absolute directories (separated with the platform path separator). The expected host is restricted to `github.com` by default; configure `GHBRIEF_ALLOWED_GITHUB_HOSTS` as a comma-separated hostname allowlist for GitHub Enterprise. The input cannot grant itself access: the requested checkout, canonical Git root and canonical Git common directory must all remain under an authorized root. Missing, inaccessible or unconfigured roots fail closed.

Input example:

```json
{
  "checkout_path": "/absolute/authorized-root/app-icbcmed",
  "expected_host": "github.com",
  "expected_login": "antonio-soft-itx"
}
```

A successful structured result has this shape (the actual paths and remote fields are derived from the checkout):

```json
{
  "status": "verified",
  "checkout": {
    "canonicalCheckoutPath": "/authorized/worktree",
    "gitRoot": "/authorized/worktree",
    "gitCommonDir": "/authorized/main/.git"
  },
  "remote": {
    "name": "origin",
    "fetchUrl": "ssh://git@github-work/inditex/app-icbcmed.git",
    "transport": "ssh",
    "configuredHost": "github-work",
    "effectiveHost": "github.com",
    "owner": "inditex",
    "repo": "app-icbcmed"
  },
  "githubIdentity": {
    "host": "github.com",
    "activeGhLogin": "antonio-soft-itx",
    "apiViewer": "antonio-soft-itx",
    "expectedLogin": "antonio-soft-itx",
    "matchesExpected": true
  },
  "sshIdentity": {
    "status": "verified",
    "configuredAlias": "github-work",
    "effectiveHost": "github.com",
    "authenticatedLogin": "antonio-soft-itx",
    "expectedLogin": "antonio-soft-itx",
    "matchesExpected": true,
    "exitCode": 1,
    "strictHostKeyChecking": "yes",
    "promptsDisabled": true
  }
}
```

Failures use MCP `structured_error` content `{code, message, evidence}`; raw command output is never included. For HTTPS remotes, `sshIdentity.status` is `not_required`.

The operation uses fixed, non-interactive `git`, `gh` and (for SSH remotes) `ssh` invocations; it does not accept a command or shell text. It reads the effective fetch URL using Git, preferring `origin`; without `origin`, exactly one GitHub fetch remote must match `expected_host`. It supports HTTPS, `ssh://` and scp-style SSH URLs, resolves SSH aliases with `ssh -G`, and verifies the actual GitHub SSH greeting with `ssh -T`. SSH authentication uses batch mode and `StrictHostKeyChecking=yes`; acceptance requires OpenSSH exit status 1 and the exact GitHub authentication greeting as the only nonempty line on either stdout or stderr, with the other stream empty or whitespace-only. Other status codes, extra output and conflicting greetings are rejected. It never accepts new host keys or returns raw process output, URLs containing credentials, key material or SSH configuration contents. In the default `ssh_config_mode: "strict"`, alias resolution and authentication use the same validated SSH-config snapshot passed through `/dev/stdin`; servers without that mechanism return a structured unsupported error. On Unix, `Include` accepts a single absolute literal path or one `*` in the final component under `~/.ssh`, `~/.colima` or `/etc/ssh`. Included files are read through directory descriptors without following symlinks, and copied into a private temporary directory with generated absolute `Include` paths. Nested includes and glob matches preserve separate OpenSSH `Host` scopes and glob order. A glob with no matches in a verified directory is a no-op. Cycles, symlinks, relative paths, other glob forms, quoting and multiple arguments fail closed. Capture is limited to 12 nested files, 32 materialized files, 128 include directives, 4,096 entries per listed directory and one MiB per included file. `SendEnv` and `SetEnv` directives are removed from the snapshot so no client environment values are forwarded. Custom Git SSH commands/variants are rejected in both modes. In strict mode, SSH configurations using `Match`, command hooks, proxy commands/jumps, provider-loading directives, enabled `AddKeysToAgent`, or enabled `UseKeychain` are rejected as not safely verifiable.

Set `"ssh_config_mode": "system"` on an individual call to use normal OpenSSH configuration without a snapshot or `-F`. Only use it with trusted configuration: includes, `Match` (including `Match exec` during `ssh -G`), proxy commands, hooks and providers may execute commands; configured agent or Keychain behavior can change their state. The effective host and SSH user are checked before authentication, but configuration can change between `-G` and `-T`: the same snapshot is not guaranteed. The key used is not guaranteed to match Git, and security options enforced by this preflight can differ from Git. Batch mode, strict host-key checking, disabled SSH prompts and timeouts are enforced for the preflight; configured commands may themselves have side effects or prompt independently. In system mode, configured commands can write to stderr (or stdout) and imitate a greeting, so its presence alone cannot authenticate its origin; trust in those commands is required. The operation does not edit the user configuration.

The result reports canonical checkout paths, selected remote identity, effective host, active `gh` login, GraphQL API viewer and (for SSH) the authenticated login. `whoami` keeps its existing `{host, viewer}` result shape. A dispatcher must verify the official GitHub MCP connection separately with `get_me`; it must require `checkout_preflight.status == "verified"` before `pr_dispatch_scan` and stop on every structured error. This tool does not acquire a dispatch lock or verify session capacity.

Example flow for the scheduled dispatcher:

1. Verify the ghbrief account with `whoami` and the separate GitHub MCP account with `get_me`.
2. Call `checkout_preflight` with the authorized checkout path, expected host and expected login.
3. Acquire and verify the persistent dispatcher lock with `dispatch_lock`; `checkout_preflight` does neither. Call `pr_dispatch_scan` only when the preflight result is `verified`, the lock is held, and capacity is confirmed. Never infer checkout, SSH, lock or capacity evidence from API identity.

## `dispatch_lock`

`dispatch_lock` is a persistent per-repository serial lock for scheduled dispatch. It first runs the existing `checkout_preflight`, then stores state below `<git-common-dir>/ghbrief-dispatch-lock/`. All linked worktrees backed by the same canonical Git common directory intentionally share this lock. State has no TTL. The lock is not portable to an unrelated clone: that clone has a different git-common-dir and therefore a separate lock namespace. Storage rejects symlinks and non-regular files, uses random exclusive temporary files, and fails closed on inaccessible or ambiguous state.

The available actions are:

- `acquire`: requires `dispatcher_id`. The winner receives a unique 64-character token from the OS RNG. A retry or a different owner sees `held: true` but receives no token and cannot create a new grant.
- `status`: optional `dispatcher_id`; reports free/held state and whether the caller matches the owner, plus any bound reviewer and creation state.
- `bind_reviewer`: requires exact `dispatcher_id`, `token`, and `reviewer_id`. The reviewer is fixed on the first binding. An identical repeat is idempotent; a different reviewer or post-`begin_creation` binding is rejected.
- `begin_creation`: requires exact owner credentials and bound `reviewer_id`. It may be granted only once; before the external creation call. Repeating the same action is an idempotent observation, not a second grant.
- `release`: requires exact owner credentials. After `begin_creation`, `reviewer_id` must match exactly and `terminal_confirmed: true` must come explicitly from the caller. Before `begin_creation`, cancellation is possible only while no reviewer is bound and with `cancel_confirmed: true`. ghbrief does not inspect or verify OpenChamber.

- `recover`: administrator-only recovery of an orphaned, unbound reservation before creation. Disabled by default.

For ordinary cancellation use the latest acquisition token, omit `reviewer_id` and `terminal_confirmed`, and set `cancel_confirmed: true` only after confirming cancellation. If the token is uncertain, consult the original private acquisition result. Never guess tokens or delete lock files.

#### Administrative recovery

1. Stop all dispatchers and reviewers sharing the Git common directory and resolve uncertain deliveries. Only a human operator can confirm this. Scheduled jobs must never recover automatically.
2. Repeat the verified preflight arguments on every call. Inspect `status` with the original dispatcher ID. Require `held: true`, `ownerMatches: true`, `reviewerId: null` and `creationStarted: false`. Record the exact `reservationId`. This public fingerprint covers the common storage path, dispatcher and acquisition token, including existing locks. Matching a dispatcher ID alone proves no authority.
3. Obtain explicit operator approval for this exact reservation. Start a private maintenance MCP process with `GHBRIEF_RECOVER_RESERVATION` set to that fingerprint only. Any client with access to that process can submit confirmations. Never configure a shared server or let scheduled clients set the variable.
4. Recheck status and stop on any change. Example request using the same verified checkout and identity:

```json
{
  "action": "recover",
  "checkout_path": "/absolute/path/to/checkout",
  "expected_host": "github.com",
  "expected_login": "operator",
  "ssh_config_mode": "strict",
  "dispatcher_id": "original-dispatcher",
  "expected_reservation_id": "r1-<exact fingerprint from status>",
  "all_stopped_confirmed": true,
  "recovery_confirmed": true
}
```

5. Require `status: recovered`, the same fingerprint and `held: false`. Shut down the maintenance process even on failure. Check `status: free` and `held: false` on the normal server before resuming. On errors or uncertain responses inspect status and stop for reconciliation. Never retry against a replacement reservation. Resume with a fresh acquisition and preserve review limits.

#### Normal reservation lifecycle

Before starting a review-session creation, bind the dispatcher and reviewer and reserve the lock. If creation status becomes uncertain, report `creation_started: true`; ghbrief retains the lock and never infers or releases it automatically. If no creation was started and the caller explicitly confirms cancellation with `cancel_confirmed: true`, the owner may cancel without a reviewer ID.

Example:

```json
{"action":"acquire","checkout_path":"/authorized/app","expected_login":"reviewer-login","dispatcher_id":"dispatcher-42"}
```

```json
{"action":"bind_reviewer","checkout_path":"/authorized/app","expected_login":"reviewer-login","dispatcher_id":"dispatcher-42","token":"<64-character token>","reviewer_id":"reviewer-42"}
```

```json
{"action":"begin_creation","checkout_path":"/authorized/app","expected_host":"github.com","expected_login":"reviewer-login","dispatcher_id":"dispatcher-42","token":"<64-character token>","reviewer_id":"reviewer-42"}
```

```json
{"action":"release","checkout_path":"/authorized/app","expected_host":"github.com","expected_login":"reviewer-login","dispatcher_id":"dispatcher-42","token":"<64-character token>","reviewer_id":"reviewer-42","terminal_confirmed":true}
```

The `checkout_path` is accepted only after successful `checkout_preflight` against configured authorized roots, canonical Git top-level/common-dir and authenticated identities. This MVP does not itself run GitHub operations, infer an OpenChamber terminal state, or verify that a process is still alive.

## `pr_review_bundle`

Every page includes the top-level `viewerPermission` from GitHub GraphQL (for example `READ`, or `null` if unavailable). Read it alongside `viewer` to diagnose repository access. This field describes repository permission. Token scope and endpoint restrictions can still affect individual calls.

On the initial page, `pr_review_bundle` returns:

- **PR metadata:** number, title, body, URL, state, `isDraft`, `mergeable`, `isMergeable`, `mergeStateStatus`, `reviewDecision`, author login, `baseRefName`, `baseRefOid`, `headRefName`, `headRefOid`, and `viewerReactions`.
- **`branchComparison`:** `aheadBy`, `behindBy`, `compareStatus` (`ahead`, `behind`, `identical`, or `diverged`), and `mergeBaseSha` against the live base branch tip.
- **Reviews:** the active viewer's latest submitted review (`viewerReview`) and GitHub Copilot's latest review (`copilotReview`, with reviewed commit SHA).
- **`viewerComments`:** human PR conversation comments authored by or mentioning the active viewer, quoting/linking prior comments or reviews, or involving Dependabot (excluding automated bot chatter other than Dependabot, single-line slash commands, and bounding minimized comment bodies to 500 characters with `bodyTruncated: true`).
- **`closingIssuesReferences`:** linked closing issues (`number`, `url`, `state`).
- **`reviewThreads`:** unresolved inline review threads with thread metadata and up to 10 comments (`databaseId`, `url`, `author`, `body`, `createdAt`).
- **`checks`:** head-commit rollup state with `SKIPPED` and `SUCCESS` contexts aggregated in `contexts.summary`, keeping failed or pending contexts expanded in `contexts.nodes`.
- **`changedFiles`:** per-file list (`filename`, `status` (`modified`/`added`/`removed`/`renamed`), `additions`, `deletions`, `changes`) sorted by path, clamped to 200 entries with `filesHaveMore: true` plus `omittedFiles` when more exist. GitHub exposes up to 3,000 files for sorting. The omitted count uses the PR total.
- **`diff`:** the unified diff compacted inside the binary, never streamed whole: patches up to 4 KB per file are included verbatim; larger files keep up to 15 patch lines from each end within the byte budget with `bodyTruncated: true` and an `omittedLines` count; once the section reaches its overall byte budget, remaining files collapse to stats-only entries (`filename`, `totalLines`, `patchOmitted: true`). `diffTruncated` and `diffOmittedLines` summarize the whole section. On fetch failure the section reports `status: "unavailable"` with a `message` instead of failing the bundle. To read more of a truncated file, fetch that file's full patch separately (for example `gh api repos/<owner>/<repo>/pulls/<number>/files` per file).

### Pagination (`pr_review_bundle`)

Each paginated connection exposes `pageInfo`:

- Forward sections (`reviewThreads`, `checks.contexts`, `closingIssuesReferences`): while `hasNextPage` is `true`, pass `endCursor` as `threads_cursor`, `checks_cursor`, or `issues_cursor`. Follow `threads_cursor` even when a page contains no unresolved threads.
- Backward section (`viewerComments`): while `hasPreviousPage` is `true`, pass `startCursor` as `comments_cursor` to read older conversation comments.

Always pass the original `headRefOid` as `expected_head_sha` with any continuation cursor. Continuation requests fetch only the requested section(s) plus `headRefOid` verification; `changedFiles` and `diff` are returned only on the initial page. If the base or head changes while the initial page reads its additional sections, retry the initial page.

## `pr_dispatch_scan`

Scans open pull requests in ascending creation order (`CREATED_AT`) for queue selection and scheduled review dispatch:

- Excludes draft PRs by default (`include_drafts: true` includes them) and reports `summary` counts (`bump`, `code`, `draftSkipped`).
- Classifies `dependabot[bot]` PRs as `kind: "bump"` and all other authors as `kind: "code"`.
- Returns `branchComparison` (`aheadBy`, `behindBy`, `compareStatus`, `mergeBaseSha`) concurrently against each PR's live base branch tip.
- Includes `viewerReview`, `viewerApprovedCurrentHead`, `activeViewerReactions` (reaction names currently set by the active viewer), and `checksState` for `headRefOid`.
- Paginate with `cursor` set to `pullRequests.pageInfo.endCursor` while `hasNextPage` is `true`, even if all entries on a page were skipped drafts.

## `issue_dispatch_scan`

Scans open issues in descending creation order with a stable per-issue fingerprint for scheduled triage dedup — the dispatcher decides which issues changed without reading any title, body or comment into the chat:

- **`fingerprint`:** FNV-1a 64-bit hex (`016x`) over `JSON.stringify` of the canonical object `{title, body, issueEditRevision: null, comments: [{id, updatedAt, body}]}`. The server reads all comment pages, excludes the reviewer’s comments (`reviewer_login`, default: the active gh account), retains bot comments, and orders them by numeric ID. If comment pagination fails, the scan returns an error.
- Each node returns `number`, `createdAt`, `issueType` (name or null), `labels` (up to 10 names, with `labelsHaveMore` when more exist), `commentCount`, `commentsHaveNextPage` and `commentsCursor` for the first page of up to 100 comments, and the complete `fingerprint`. The metadata supports skip classification (for example deployment or release tickets) without reading bodies.
- `changedFingerprint` semantics unchanged: same fingerprint after completed publication means skip; different fingerprint means dispatch.
- Paginate with `cursor` set to `issues.pageInfo.endCursor` while `hasNextPage` is `true`.

## `issue_triage_bundle`

Collects issue specification readiness context in a single GraphQL request:

- **Core metadata & planning state:** `number`, `title`, `body`, `url`, `state`, `stateReason`, `updatedAt`, `author`, `issueType`, native planning `status` (`name` and `category`), `labels`, `assignees`, and `duplicateOf`.
- **Hierarchy & native dependencies:** `parent` (up to two levels for Epic/Initiative), `subIssues`, `blockedBy`, `blocking`, `relatesTo`, and `closedByPullRequestsReferences` (including closed and merged PRs).
- **`projectItems`:** linked `ProjectV2` boards with field values compacted into a flat `fields` map (`Status`, iteration `Sprint`, etc.).
- **`comments`:** issue conversation comments with `id` (`IC_...`), `databaseId`, `isMinimized`, `minimizedReason`, and `viewerCanMinimize` (filtering single-line slash commands and bounding minimized bodies to 500 characters).
- **`timelineReferences`:** incoming and outgoing `CrossReferencedEvent`, `ConnectedEvent`, `DisconnectedEvent`, and `MarkedAsDuplicateEvent` items deduplicated by `owner/repo#number` with `willCloseTarget`, `events`, and `latestEventAt`.
- Paginate forward with `comments_cursor`, `timeline_cursor`, or `sub_issues_cursor` while the corresponding `pageInfo.hasNextPage` is `true`.

## `verdict_reconcile`

Idempotently reconciles review-status reactions and superseded verdict comment visibility on an issue or pull request after verifying `viewer == expected_login`:

- **`status_reaction`:** `"eyes"`, `"+1"` (`"thumbs_up"`), `"-1"` (`"thumbs_down"`), `"confused"`, or `"clear"`. Adds the target reaction if missing, then removes conflicting reactions in the managed status set (`EYES`, `THUMBS_UP`, `THUMBS_DOWN`, `CONFUSED`). If the add fails, removal is skipped. The result reports `reactions.status` (`synced`, `partial`, `failed`, or `unchanged`) and individual mutation outcomes in `reactions.changes` when a status is requested.
- **`minimize_comment_ids` / `unminimize_comment_ids`:** GraphQL comment node IDs (`IC_...`). Verifies the comment belongs to the target `owner/repo#number` and was authored by `viewer`. Checks `viewerCanMinimize` or `viewerCanUnminimize` when a change is needed. It minimizes with the `OUTDATED` classifier and restores only comments minimized as `outdated`.

## `ci_failures`

Workflow runs that conclude with `startup_failure` before producing any job checks are outside this job-based result. An empty `failingJobs` list can coexist with a workflow startup failure. Use `ci_runs` on the same head SHA and inspect each run's `conclusion` to find these cases.

Pull request scoped. Replaces the check-run hunting and full tail dumps of failed CI jobs with one call. Groups head-commit checks, selects jobs whose latest attempt failed (including completed suites whose aggregated check carries the suite `FAILURE`), and downloads only those jobs' logs, extracting evidence inside the binary (never the full log into the chat):

- **`failingJobs`:** check runs grouped by source and job name, newest attempts first (`attempts`, default 3). The source is the workflow when available, with the check suite or integration as fallbacks. Each run includes `conclusion`, `status`, `completedAt`, `workflowRunId`, `runAttempt`, and `suiteConclusion`.
- **`summary`:** the last `features:`/`scenarios:` pair of the log (Karate, Surefire and similar runners), trimmed of Actions timestamps.
- **`failureBlock`:** the last delimited block such as `>>> failed features:` ... `<<<` (or any `>>> ...` marker), clamped to a 12 KB budget.
- **`exceptions`:** up to 6 recent exception blocks — a class-qualified `foo.BarException: message` header (or `Caused by:` chain) through its stack frames — carrying the full untruncated message, such as a complete topic or consumer-group name that single-line signature matches would cut off.
- **`errorMatches`:** up to 10 matches of substring filters against timestamp-less log lines, each with line number, matched pattern and 2 lines of context on either side. `error_patterns` replaces the default set (`Cannot decode`, `Expected field name not found`, `BUILD FAILURE`, `Failing scenarios`, `>>> failed features`, `<<< FAILURE`, `AssertionFailedError`, `[ERROR]`, `Process completed with exit code`).
- **`logAvailability`:** `"available"` or `"unavailable"` per job; aggregated checks without their own log report `unavailable` with the error reason.
- **`hasMoreSuites`** and **`hasMoreCheckRuns`** indicate when results cover only the first 50 suites or the first 50 checks of a returned suite.
- **`omittedLogLines`:** count of earlier log lines omitted when extracting evidence from the final 40,000 lines. Evidence keeps original line numbers.

## `ci_logs`

Same extracted evidence shape as `ci_failures` (summary, failureBlock, errorMatches, exceptions, omittedLogLines — same 12 KB block, 10 matches, 6 exceptions, 40,000-line cap defaults), for any workflow run or job, including push, scheduled and workflow_dispatch runs with no pull request. Supply `owner`, `repo`, and exactly one of:

- **`workflow_run_id`:** a run id, optionally `run_id/attempt` to read a specific attempt (a specific attempt reads its own run metadata and jobs; a nonexistent attempt returns a structured error). The run digest resolves the run, lists its jobs across up to 3 pages of 100, and extracts evidence for every failed job — grouped by job name, newest attempt first, capped at 10 attempts. With `include_successful_jobs: true` the digest also extracts one entry per non-failed job. The reply carries `run` metadata (`id`, `name`, `event`, `headBranch`, `headSha`, `status`, `conclusion`, `runAttempt`, `htmlUrl`), per-job entries (`jobId`, `jobName`, `runAttempt`, `conclusion`, `logExpiresAt`, `logAvailability`, `evidence`, plus `resolvedFromDetailsUrl` when an aggregate check resolved through its details URL) and `counts` distinguishing `totalJobsRecorded` (API record count) from `jobsFetched` (pages read) with `jobsHaveMore`, `failingJobs`, `jobsSelected`, `evidencedJobs` and `logsUnavailable` (records kept as `unavailable` entries — never silently dropped).
- **`job_id`:** a single job. The reply carries `job` metadata (`jobId`, `jobName`, `runId`, `runAttempt`, `status`, `conclusion`, `startedAt`, `completedAt`, `htmlUrl`) and `log` with `logAvailability`, `conclusion`, `logExpiresAt` and `evidence`. `run_attempt` downloads that attempt's log instead, resolving one unique same-named job there (`resolvedFromAttempt: true`). A missing or ambiguous match returns a structured error. `head_lines` (1–2000) adds an evidence `head` section with the log's first lines and original line numbers.

Optional on both paths: `error_patterns` (1–10 entries replacing the default set), `log_line_limit` (1000–40000, default 40000) and `error_context_lines` (0–10, default 2). A completed run with no failed jobs reports `message: "No failed jobs found in the workflow run."`; an in-progress run reports that it has not completed yet. When a job's log cannot be downloaded (expired, protected, permission error), the entry stays in `jobs` with `logAvailability: "unavailable"` and the `evidence.error` reason while the rest of the digest proceeds.

## `ci_status`

Poll a pull request's current head with `{"owner":"octocat","repo":"example","number":42}`. Pass `expected_head_sha` to reject a snapshot after the head changes. The response includes `host`, `viewer`, `headSha`, GitHub's `mergeable` and `mergeStateStatus` enums, and the head's combined check rollup.

`checks.rollupState` comes from GitHub’s GraphQL `statusCheckRollup`. `checks.total` counts its check runs and commit statuses, so it can differ from the REST check-run count. `checks.completed` includes cancelled checks. For example, GitHub can retain a cancellation from an earlier suite after a same-name check succeeds in another suite. If the rollup reports `FAILURE`, ghbrief reports `failing` even at 38/38 completed.

Both `ci_status` and `pr_review_bundle` expose this additional assessment for up to 100 contexts. Use `checks.effectiveState` for the CI verdict. If it is absent or null, use `checks.state` and interpret it according to the tool’s schema. Treat `noChecks` as inconclusive. Before merging, verify branch protection and required checks separately, even when the effective verdict is `passing`.

The effective verdict follows the rollup verdict, except that a complete page with only superseded cancellations and otherwise successful, skipped or neutral checks can report `passing`. Each cancellation needs a successful higher run number for the same commit, app, workflow ID, event and check name. `checks.supersededCancellations` counts those matches or is null for incomplete pages.

`checks.state` is `pending`, `passing`, `failing`, or `noChecks`. A failing rollup can still have outstanding checks. Workflows that have yet to publish checks are outside these counts. Check the merge state separately when deciding whether to merge.

Supply exactly one of `number` or `ref`. A branch, tag or SHA returns commit progress with null merge fields. For PRs, both `ci_status` and the initial `pr_review_bundle` include `isMergeable` (true, false or null while unknown) alongside the merge enums. Retained checks with an Actions run URL include `runId`.

## Actions artifacts

Call `ci_artifacts` with `owner`, `repo` and optionally `name`, for example `crap-reports`. Use `workflow_run_id` for one run or `workflow` (ID or filename) for its latest run matching optional `branch` and `head_sha`. Omit both selectors to search across the repository. The latest run may still be uploading reports.

`limit` sets the page size (1–100, default 30). Branch and SHA filters apply to each returned artifact page using workflow metadata. Follow `nextPage` as `page` even after an empty filtered page. When starting with `workflow`, replace it with the returned `runId` as `workflow_run_id` for subsequent pages. Keep the remaining filters and page size. Counts distinguish API records, fetched artifacts and returned matches.

Call `ci_artifact_download` with `owner`, `repo`, `artifact_id` and an absolute `dest` such as `/tmp/crap-reports.zip`. The server uses the active gh account, checks expiry, streams to a sibling temporary file and checks the byte count and ZIP signature before publishing through a hard link. The destination directory must exist and support hard links. Existing files are preserved. Both tools accept `host` and report `viewer`.

## Follow a PR from push to report

1. Poll `ci_status` with `{"owner":"octocat","repo":"example","number":42}`. On subsequent calls pass the returned `headSha` as `expected_head_sha`. Back off between calls. If the SHA changes, discard the previous progress and confirm the new target.
2. For a failed PR, inspect `ci_failures`. If a review already identified the relevant `runId`, use it directly. For successful jobs use `ci_logs` with the known `job_id`.
3. To retrieve a report, call `ci_artifacts` with `{"owner":"octocat","repo":"example","workflow_run_id":123,"name":"crap-reports"}`. Check the returned SHA and expiry. Download the selected artifact with `{"owner":"octocat","repo":"example","artifact_id":456,"dest":"/tmp/pr-42-crap.zip"}`. Artifact listings cover the run across attempts.

A 403 may indicate permissions or rate limits. A 404 can also indicate restricted visibility. Verify the host, account and resource before retrying.

## CI after a direct push

1. Call `ci_runs` with `owner`, `repo` and the full `head_sha`. Optionally narrow the query with `event: "push"`, `branch` or `workflow` (ID or file name). Follow `nextPage` with the same filters. An empty complete result means no matches are currently visible. After a push, retry with increasing delays until a caller-defined deadline. Multiple results identify separate runs. If `hasMore` is true and `nextPage` is null, GitHub's search limit has been reached.
2. Call `ci_run_status` with `workflow_run_id: "id/attempt"` from the chosen result and pass its `headSha` as `expected_head_sha`. Each call returns one snapshot, with status, conclusion and any reported active step per job. Poll in the caller until the attempt completes. With only a run ID, each call resolves the latest attempt before reading jobs.
3. For a failed job, call `ci_logs` with the reported `jobId` as `job_id`, or request evidence for the entire attempt using the same `workflow_run_id`.

These tools report `host` and `viewer`. Compare the viewer with the expected GitHub login. Status returns up to 300 jobs and reports API, fetched and returned counts plus `jobsHaveMore`.

For PR workflow discovery, combine the full `head_sha`, `event: "pull_request"` and a workflow ID or filename, for example `{"owner":"octocat","repo":"example","head_sha":"0123456789abcdef0123456789abcdef01234567","event":"pull_request","workflow":"ci.yml"}`. The event filter excludes `pull_request_target` runs. Inspect each returned `conclusion` for `startup_failure` and follow `nextPage` to check for additional matches. If multiple runs match, use the relevant check's `runId` when available.

### makevn feedback coverage

The makevn feedback exercise did not test `board_scan` or `verdict_reconcile`. It had no ProjectV2 board or verdicts to reconcile.

## `board_scan`

Scans a ProjectV2 board (organization-owned) for conflict screening without pulling the whole board into the chat:

- Each item returns `type` (`Issue` or `PullRequest`), `number`, `state`, `repository` (`nameWithOwner`), `status` (the item's `Status` single-select value, fetched independently of the compact fields) and `fields`: a compacted, sorted `[name, value]` list (single-select names, text values, iteration titles; the generated `Title` field is dropped).
- **Filters:** `repository` matches the full `nameWithOwner` or the short repo name. Use `status` for one Status value or `statuses` for any value in a non-empty list. `title_contains` matches a literal substring of the issue or pull request title. Matching is case-insensitive, and items must satisfy every supplied filter. Results include `title` when using `title_contains`.
- **Auto-pagination:** with any filter active, the binary follows `items.pageInfo` across up to 5 pages of 100 items per call, then returns `nextCursor` to continue sweeping the rest of the board. Without filters it returns one page plus `nextCursor` (`autoPaged: false`).
- `totalItems` reports the board's total item count either way.

