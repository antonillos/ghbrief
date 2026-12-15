#!/usr/bin/env bash
set -euo pipefail

case "${1:-}" in
  -h|--help)
    printf '%s\n' 'Usage: ./install.sh [--bin-only]' \
      'Rebuild and install ghbrief for the current user.' \
      'Register the binary with installed Codex and OpenCode clients by default.' \
      'Set GHBRIEF_INSTALL_ROOT to override the default root (~/.local).'
    exit 0
    ;;
  ""|--bin-only) ;;
  *) printf 'Unknown option: %s\n' "$1" >&2; exit 2 ;;
esac
if (( $# > 1 )); then
  printf '%s\n' 'Expected at most one option.' >&2
  exit 2
fi

for dependency in cargo gh; do
  if ! command -v "$dependency" >/dev/null 2>&1; then
    printf 'Required executable not found on PATH: %s\n' "$dependency" >&2
    exit 1
  fi
done

if [[ "${1:-}" != --bin-only ]] && ! command -v python3 >/dev/null 2>&1; then
  printf '%s\n' 'Required executable not found on PATH: python3' >&2
  exit 1
fi

source_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
install_root=${GHBRIEF_INSTALL_ROOT:-"$HOME/.local"}
if [[ "$install_root" != /* ]]; then
  printf '%s\n' 'GHBRIEF_INSTALL_ROOT must be an absolute path.' >&2
  exit 2
fi

cargo install --path "$source_dir" --locked --force --root "$install_root"
binary="$install_root/bin/ghbrief"
printf 'Installed %s\n' "$binary"

if [[ "${1:-}" == --bin-only ]]; then
  exit 0
fi

failed=0
check="$source_dir/install-config-check.py"
if command -v codex >/dev/null 2>&1; then
  if ! codex_list=$(codex mcp list --json); then
    printf '%s\n' 'Cannot list Codex registrations; configuration unchanged.' >&2
    failed=1
  elif printf '%s' "$codex_list" | python3 "$check" codex; then
    codex mcp add ghbrief -- "$binary" || failed=1
  else
    status=$?
    if [[ "$status" == 3 ]]; then
      printf '%s\n' 'Existing Codex ghbrief registration preserved.'
    else
      printf '%s\n' 'Cannot verify Codex registration; configuration unchanged.' >&2
      failed=1
    fi
  fi
else
  printf '%s\n' 'Codex CLI not found. Skipping Codex registration.'
fi

if command -v opencode >/dev/null 2>&1; then
  if ! config_dir=$(opencode debug paths config); then
    printf '%s\n' 'Cannot locate OpenCode config; configuration unchanged.' >&2
    failed=1
  elif python3 "$check" opencode "$config_dir"; then
    opencode mcp add ghbrief --global -- "$binary" || failed=1
  else
    status=$?
    if [[ "$status" == 3 ]]; then
      printf '%s\n' 'Existing OpenCode ghbrief registration preserved.'
    else
      printf '%s\n' 'Cannot verify OpenCode global registration; configuration unchanged.' >&2
      failed=1
    fi
  fi
else
  printf '%s\n' 'OpenCode CLI not found. Skipping OpenCode registration.'
fi

exit "$failed"
