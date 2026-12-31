#!/usr/bin/env bash
set -euo pipefail

# Ensure Rust toolchain is on PATH in non-interactive shells (cron / scheduled agents).
if [[ -f "$HOME/.cargo/env" ]]; then
  # shellcheck source=/dev/null
  source "$HOME/.cargo/env"
fi

REPO_ROOT="$(git rev-parse --show-toplevel)"
cd "$REPO_ROOT"

echo "==> [Factory Gate 0/4] Secret & repository hygiene scan"

# 1. Fail if .env (other than .env.example) or any SQLite *.db file is tracked in git.
tracked_forbidden="$(git ls-files | grep -E '(^|/)\.env($|\..+)|\.db(-shm|-wal)?$' | grep -vE '(^|/)\.env\.example$' || true)"
if [[ -n "$tracked_forbidden" ]]; then
  echo "ERROR: Forbidden sensitive or database file(s) are tracked in git:" >&2
  echo "$tracked_forbidden" >&2
  echo "Remove them from git tracking (e.g. 'git rm --cached <file>') before continuing." >&2
  exit 1
fi

# 2. Fail if any tracked file matches common API key / token prefixes.
# Exclude this script itself so the regex definitions do not self-trigger,
# and allow explicit synthetic test fixtures prefixed with 're_test_'.
SECRET_REGEX='re_[A-Za-z0-9_]{16,}|AIza[0-9A-Za-z_-]{30,}|gho_[A-Za-z0-9]{20,}|ghp_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|xsmtpsib-[A-Za-z0-9_-]{20,}|sk-[A-Za-z0-9]{20,}|BEGIN .* PRIVATE KEY'
secret_hits="$(git grep -n -E "$SECRET_REGEX" -- . ':!.factory/scripts/factory-check.sh' | grep -vE 're_test_[A-Za-z0-9_]+' || true)"
if [[ -n "$secret_hits" ]]; then
  echo "ERROR: Potential hardcoded secret detected in tracked files:" >&2
  echo "$secret_hits" >&2
  exit 1
fi

echo "==> [Factory Gate 1/4] Formatting check (cargo fmt)"
cargo fmt --all -- --check

echo "==> [Factory Gate 2/4] Static analysis (cargo clippy -D warnings)"
cargo clippy --workspace --all-targets -- -D warnings

echo "==> [Factory Gate 3/4] Automated test suite (cargo test)"
cargo test --workspace

echo "==> All AI Software Factory quality gates (0/4 through 3/4) passed!"
