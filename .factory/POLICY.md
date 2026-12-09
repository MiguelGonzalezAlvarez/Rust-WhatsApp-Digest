# AI Software Factory — Unattended Execution Policy

This policy defines mandatory, non-negotiable guardrails for **unattended / scheduled agent runs** operating on `Rust-WhatsApp-Digest`. Every scheduled automation tick MUST obey these rules without exception.

---

## 1. Concurrency & Scope Cap (1 Issue Per Run)
- **Maximum 1 issue per scheduled run.** Pick at most one eligible GitHub issue (`stage:intake`, `stage:triage`, or `stage:planning`, excluding `stage:blocked`).
- **Single-flight PR lock:** Before starting any new issue, check open PRs via `.factory/scripts/factory-preflight.sh`. If an open Factory PR already exists (`open_pr_count > 0` for a `factory/*` branch), **do NOT start a new issue** — either finish/monitor that existing PR if safe or exit cleanly until it is merged or closed.
- **Clean workspace requirement:** Never run if tracked files have uncommitted changes. If `factory-preflight.sh` exits non-zero, abort immediately without modifying the working tree.

---

## 2. Branching & Git Hygiene
- **Branch + PR only:** Every change MUST be made on a dedicated branch named:
  ```text
  factory/issue-<N>-<slug>
  ```
  branched cleanly from up-to-date `origin/main`.
- **NEVER push directly to `main`.**
- **NEVER force-push (`git push --force` / `--force-with-lease`)** to `main` or any shared branch.
- **No history rewriting** on merged commits or other contributors' branches.

---

## 3. Circuit Breaker (Anti-Loop Protection)
- **Maximum 2 failed attempts per issue.** An attempt counts as failed if quality gates (`.factory/scripts/factory-check.sh`), CI, or independent review fail and cannot be resolved within the run.
- When an issue reaches **2 failed attempts**:
  1. Apply the `stage:blocked` label to the GitHub issue.
  2. Post a concise diagnostic comment on the issue summarizing the exact failing gate, error output (with zero secrets), and what human decision or fix is needed.
  3. **Stop retrying that issue** on all future scheduled runs until a human removes `stage:blocked`.
- Never spin in unbounded fix loops within a single run: if a failing gate cannot be resolved after 2 focused fix attempts in the same tick, record diagnostics and exit cleanly.

---

## 4. Auto-Merge Policy
An unattended agent may execute `gh pr merge --squash --delete-branch` **ONLY** when **ALL** of the following conditions hold simultaneously:
1. **Local Quality Gates Pass:** `.factory/scripts/factory-check.sh` exits `0` (Gate 0/4 secret & hygiene scan, Gate 1/4 `cargo fmt`, Gate 2/4 `cargo clippy -D warnings`, Gate 3/4 `cargo test --workspace`).
2. **GitHub CI Is Green:** All required GitHub Actions checks on the PR head commit have completed with status `SUCCESS`.
3. **Independent Review Approved:** A separate review pass (following `.factory/prompts/reviewer.md`, distinct from the authoring pass) has explicitly returned `APPROVE` with no unresolved blocking findings.
4. **No Self-Modifying Policy or CI Changes:** The PR diff touches **ZERO** files under:
   - `.github/workflows/**`
   - `.factory/POLICY.md`

> **Mandatory Human Merge Rule:** Any PR that modifies `.github/workflows/**` or `.factory/POLICY.md` MUST NEVER be auto-merged. Leave the PR open, label/comment that human approval is required due to policy/CI changes, and exit cleanly.

---

## 5. Token Budget, Architecture & Security Safety
- **Never touch `.env`:** Never read, modify, stage, commit, or print `.env` or any `*.db` files. Use `.env.example` for documentation and placeholder values only.
- **Zero secret leaks:** Never log, echo, commit, or post SMTP passwords, Resend/LLM API keys, GitHub tokens, or WhatsApp session secrets in code, tests, PR descriptions, or issue comments.
- **Preserve architectural boundaries:** Keep `crates/core` strictly UI-agnostic and HTTP-framework-agnostic (no `axum` or browser dependencies in `crates/core`).
- **Preserve zero-token pre-filter:** Never bypass `crates/core/src/filter.rs`. Native WhatsApp polls and noise-only/empty days must remain handled deterministically at **0 LLM tokens**.
- **Learning loop:** Whenever a run uncovers a reusable technical lesson, lint rule, or edge case, append a concise entry to `.factory/LEARNINGS.md`.
