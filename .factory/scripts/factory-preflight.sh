#!/usr/bin/env bash
set -euo pipefail

# Ensure Rust toolchain is on PATH in non-interactive shells (cron / scheduled agents).
if [[ -f "$HOME/.cargo/env" ]]; then
  # shellcheck source=/dev/null
  source "$HOME/.cargo/env"
fi

# 1. Verify required CLIs are installed.
for cmd in git cargo gh; do
  if ! command -v "$cmd" >/dev/null 2>&1; then
    echo "PREFLIGHT FAILED: required command '$cmd' not found on PATH." >&2
    exit 1
  fi
done

# 2. Verify GitHub CLI authentication.
if ! gh auth status >/dev/null 2>&1; then
  echo "PREFLIGHT FAILED: 'gh auth status' failed. Authenticate GitHub CLI before running unattended." >&2
  exit 1
fi

REPO_ROOT="$(git rev-parse --show-toplevel)"
cd "$REPO_ROOT"

# 3. Verify working tree has no tracked uncommitted changes.
dirty_tracked="$(git status --porcelain --untracked-files=no)"
if [[ -n "$dirty_tracked" ]]; then
  echo "PREFLIGHT FAILED: working tree has tracked uncommitted changes:" >&2
  echo "$dirty_tracked" >&2
  echo "Aborting so an unattended run does not clobber in-progress work." >&2
  exit 1
fi

# 4. Verify .env is NOT tracked in git.
if git ls-files | grep -Eq '(^|/)\.env$'; then
  echo "PREFLIGHT FAILED: '.env' is tracked in git! Untrack it immediately before running." >&2
  exit 1
fi

# 5. Fetch latest remote refs.
git fetch --prune origin

branch="$(git rev-parse --abbrev-ref HEAD)"
open_factory_pr_count="$(gh pr list --state open --json headRefName --jq '[.[] | select(.headRefName | startswith("factory/"))] | length')"
open_pr_count="$open_factory_pr_count"

# Find oldest open issue in stage:intake, stage:triage, or stage:planning (excluding stage:blocked).
next_issue_json="$(gh issue list --state open --limit 100 --json number,title,labels --jq '
  [
    .[]
    | select(
        (.labels | map(.name) | any(. == "stage:intake" or . == "stage:triage" or . == "stage:planning"))
        and (.labels | map(.name) | any(. == "stage:blocked") | not)
      )
  ]
  | sort_by(.number)
  | if length > 0 then
      {number: .[0].number, title: .[0].title, labels: (.[0].labels | map(.name))}
    else
      null
    end
')"

if [[ -z "$next_issue_json" ]]; then
  next_issue_json="null"
fi

cat <<EOF
{
  "status": "ok",
  "branch": "${branch}",
  "tracked_dirty": false,
  "env_tracked": false,
  "open_pr_count": ${open_pr_count},
  "open_factory_pr_count": ${open_factory_pr_count},
  "next_eligible_issue": ${next_issue_json}
}
EOF
