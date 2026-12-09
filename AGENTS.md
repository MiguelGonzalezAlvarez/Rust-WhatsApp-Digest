# AGENTS.md — AI Software Factory Context & Guardrails

This repository is operated as an **AI Software Factory** inspired by Mastra's staged-automation + learning-infrastructure model (`Intake → Triage → Planning → Building → Review → Done`).

## Mission
Build and maintain **Rust-WhatsApp-Digest**, a lightweight, privacy-first Rust desktop background app (with future mobile & 24/7 server deployment support) that monitors chosen WhatsApp groups, strips noise locally at **0 token cost**, detects polls natively, and sends a daily email digest **only** when something matches the user's tracking criteria.

## Workspace Architecture
- `crates/core`: Platform-agnostic Rust library (models, SQLite storage, zero-token pre-filter, pluggable LLM analyzer, SMTP notifier, `whatsapp-rust` bridge, daily digest pipeline). **Must never depend on desktop UI or HTTP frameworks** so it stays reusable for mobile (UniFFI/Tauri) and headless servers.
- `crates/app`: Thin desktop/server runner (`axum` embedded local UI on `127.0.0.1:3742` or `0.0.0.0` in `--server` mode, live QR SSE stream, background scheduler).
- `.factory/`: Factory workflow rules (`FACTORY.md`), unattended guardrails (`POLICY.md`), ADRs (`DECISIONS.md`), accumulated lessons (`LEARNINGS.md`), role & scheduled loop prompts (`prompts/`, including `prompts/autonomous-loop.md`), and deterministic scripts (`scripts/factory-preflight.sh`, `scripts/factory-check.sh`).
- `.env.example` & `CONTRIBUTING.md`: Safe SMTP environment template (never commit `.env`) and human contributor/reviewer guide.

## Non-Negotiable Engineering Rules
1. **Zero Broken State**: Every change MUST pass `.factory/scripts/factory-check.sh` (Gate 0/4 secret & hygiene scan, Gate 1/4 `cargo fmt --check`, Gate 2/4 `cargo clippy --all-targets -- -D warnings`, Gate 3/4 `cargo test --workspace`).
2. **Unattended Safety Policy**: Scheduled / unattended runs MUST start with `.factory/scripts/factory-preflight.sh` and strictly obey `.factory/POLICY.md` (1 issue per run, `factory/issue-<N>-<slug>` branch + PR only, circuit breaker at 2 failures → `stage:blocked`, auto-merge only when all gates pass and no `.github/workflows/` or `.factory/POLICY.md` files changed). See `.factory/prompts/autonomous-loop.md` for the scheduled runbook.
3. **Token Efficiency First**: Never bypass `crates/core/src/filter.rs`. Native polls and empty/noise-only days must be handled deterministically at **0 LLM tokens**.
4. **Strict Separation of Concerns**: Keep `crates/core` independent of `axum` or browser concerns. All external integrations (WhatsApp, LLM, SMTP) must be mockable via traits for deterministic testing.
5. **Security & Privacy**: Never touch or commit `.env` (use `.env.example` for placeholders) and never log SMTP passwords, API keys, or raw WhatsApp session secrets. Bind the local UI to `127.0.0.1` by default; only bind `0.0.0.0` when `--server` is explicitly passed.
6. **Independent Review**: A change authored in one session must be reviewed in a separate review pass (or PR review) against acceptance criteria before moving to `Done`.
7. **Learning Loop**: Whenever a bug, clippy lint, or design lesson is discovered, append a concise entry to `.factory/LEARNINGS.md` so future agent iterations never repeat it.
