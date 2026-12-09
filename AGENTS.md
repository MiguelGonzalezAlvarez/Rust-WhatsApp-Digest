# AGENTS.md — AI Software Factory Context & Guardrails

This repository is operated as an **AI Software Factory** inspired by Mastra's staged-automation + learning-infrastructure model (`Intake → Triage → Planning → Building → Review → Done`).

## Mission
Build and maintain **Rust-WhatsApp-Digest**, a lightweight, privacy-first Rust desktop background app (with future mobile & 24/7 server deployment support) that monitors chosen WhatsApp groups, strips noise locally at **0 token cost**, detects polls natively, and sends a daily email digest **only** when something matches the user's tracking criteria.

## Workspace Architecture
- `crates/core`: Platform-agnostic Rust library (models, SQLite storage, zero-token pre-filter, pluggable LLM analyzer, SMTP notifier, `whatsapp-rust` bridge, daily digest pipeline). **Must never depend on desktop UI or HTTP frameworks** so it stays reusable for mobile (UniFFI/Tauri) and headless servers.
- `crates/app`: Thin desktop/server runner (`axum` embedded local UI on `127.0.0.1:3742` or `0.0.0.0` in `--server` mode, live QR SSE stream, background scheduler).
- `.factory/`: Factory workflow rules, ADRs (`DECISIONS.md`), accumulated lessons (`LEARNINGS.md`), and role prompts (`prompts/`).

## Non-Negotiable Engineering Rules
1. **Zero Broken State**: Every change MUST pass `.factory/scripts/factory-check.sh` (`cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test --workspace`).
2. **Token Efficiency First**: Never bypass `crates/core/src/filter.rs`. Native polls and empty/noise-only days must be handled deterministically at **0 LLM tokens**.
3. **Strict Separation of Concerns**: Keep `crates/core` independent of `axum` or browser concerns. All external integrations (WhatsApp, LLM, SMTP) must be mockable via traits for deterministic testing.
4. **Security & Privacy**: Never log SMTP passwords, API keys, or raw WhatsApp session secrets. Bind the local UI to `127.0.0.1` by default; only bind `0.0.0.0` when `--server` is explicitly passed.
5. **Independent Review**: A change authored in one session must be reviewed in a separate review pass (or PR review) against acceptance criteria before moving to `Done`.
6. **Learning Loop**: Whenever a bug, clippy lint, or design lesson is discovered, append a concise entry to `.factory/LEARNINGS.md` so future agent iterations never repeat it.
