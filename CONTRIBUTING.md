# Contributing to Rust-WhatsApp-Digest

Thank you for contributing! This repository is operated as an **AI Software Factory** (`.factory/FACTORY.md`), meaning humans and autonomous agents collaborate through structured GitHub Issues, deterministic quality gates, and Pull Requests.

---

## 1. Opening an Issue (`stage:intake`)

Every feature request, bug fix, or chore starts as a GitHub Issue labeled `stage:intake`:
1. Use the repository's issue templates in `.github/ISSUE_TEMPLATE/` whenever possible.
2. Include a clear **goal**, **user scenario**, and concrete **acceptance criteria** (bulleted checklist).
3. Avoid vague requests — clear acceptance criteria allow both human contributors and scheduled Factory agents to triage, plan, implement, and test accurately without guessing.

---

## 2. Local Development Setup

### Prerequisites
- [Rust (stable)](https://rustup.rs/) with `rustfmt` and `clippy`
- `git` and (optionally) GitHub CLI (`gh`)

### Environment Variables (Optional)
For headless/Docker SMTP testing, copy `.env.example` to `.env` and fill in your local credentials:
```bash
cp .env.example .env
```
> **Security Note:** `.env` and `*.db` files are gitignored and actively blocked by `.factory/scripts/factory-check.sh`. Never commit secrets or local databases.

### Running the App Locally
```bash
cargo run --bin whatsapp-digest
```

---

## 3. Running Quality Gates Locally

Before opening or updating a Pull Request, run the full Factory quality gate script:
```bash
bash .factory/scripts/factory-check.sh
```
This runs 4 deterministic gates:
- **Gate 0/4:** Secret & repository hygiene scan (blocks tracked `.env` / `*.db` files and hardcoded API key prefixes).
- **Gate 1/4:** `cargo fmt --all -- --check`
- **Gate 2/4:** `cargo clippy --workspace --all-targets -- -D warnings`
- **Gate 3/4:** `cargo test --workspace`

To inspect repository readiness and the next eligible Factory issue (requires authenticated `gh`):
```bash
bash .factory/scripts/factory-preflight.sh
```

---

## 4. Architecture & Engineering Rules

Read [`AGENTS.md`](./AGENTS.md), [`.factory/DECISIONS.md`](./.factory/DECISIONS.md), and [`.factory/LEARNINGS.md`](./.factory/LEARNINGS.md) before making changes:
- Keep `crates/core` completely UI-agnostic and HTTP-framework-agnostic.
- Preserve the zero-token pre-filter (`crates/core/src/filter.rs`) and native WhatsApp poll detection.
- Never log or return raw SMTP passwords, LLM API keys, or WhatsApp session secrets.
- Add unit/integration tests for all behavioral changes.

---

## 5. Reviewing & Managing Factory PRs

Autonomous Factory runs follow strict guardrails defined in [`.factory/POLICY.md`](./.factory/POLICY.md):
- **Branch naming:** `factory/issue-<N>-<slug>` (never pushes directly to `main` or force-pushes).
- **Mandatory human merge:** Any PR touching `.github/workflows/**` or `.factory/POLICY.md` is never auto-merged and requires human review and merge.
- **What to check when reviewing a Factory PR:**
  1. Acceptance criteria from the linked issue are satisfied with real tests.
  2. No secrets are leaked in code, logs, UI templates, or fixtures.
  3. `crates/core` remains decoupled from `crates/app` / `axum`.
  4. Zero-token pre-filter behavior is intact.
  5. Any new reusable technical lessons are captured in `.factory/LEARNINGS.md`.
- **Unblocking `stage:blocked` issues:** If an issue hits the Circuit Breaker (2 failed attempts), the Factory applies `stage:blocked` and posts diagnostics. Clarify the requirement or fix the underlying blocker, then remove the `stage:blocked` label so the next run can pick it up.
