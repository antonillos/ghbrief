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
if command -v codex >/dev/null 2>&1; then
  codex mcp add ghbrief -- "$binary" || failed=1
else
  printf '%s\n' 'Codex CLI not found. Skipping Codex registration.'
fi

if command -v opencode >/dev/null 2>&1; then
  if opencode mcp add --global ghbrief -- "$binary"; then
    printf 'Registered ghbrief in the OpenCode global config (%s)\n' \
      "$HOME/.config/opencode/opencode.json"
  else
    printf '%s\n' 'Failed to register ghbrief in the OpenCode global config.' >&2
    failed=1
  fi
else
  printf '%s\n' 'OpenCode CLI not found. Skipping OpenCode registration.'
fi

exit "$failed"
