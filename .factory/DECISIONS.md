# Architecture Decision Records (ADRs)

## ADR-001: Pure Rust Workspace (`core` + `app`) over Electron/Tauri for MVP
- **Status**: Accepted
- **Context**: The user wants a lightweight Rust desktop app that stays running in the background with minimal RAM, and can later expand to mobile and 24/7 server deployment.
- **Decision**: Split into `crates/core` (pure async Rust domain + `whatsapp-rust` + SQLite + `lettre` + LLM client) and `crates/app` (embedded `axum` localhost UI + background scheduler + `--server` mode + Docker support).
- **Consequences**: Single fast-compiling binary with zero WebKit/Electron runtime overhead; `crates/core` is immediately reusable for Tauri Mobile / UniFFI and Docker cloud hosting.

## ADR-002: Native `whatsapp-rust` (v0.8) instead of Node/Go Sidecar
- **Status**: Accepted
- **Context**: Running a Node or Go sidecar complicates packaging and increases memory footprint.
- **Decision**: Use `whatsapp-rust` 0.8.0 directly in `crates/core` with its built-in `SqliteStore` for persistent Multi-Device sessions and QR code pairing.
- **Consequences**: 100% Rust stack, end-to-end encrypted linked device, native access to group overviews and protobuf poll messages.

## ADR-003: Zero-Token Pre-Filter Pipeline
- **Status**: Accepted
- **Context**: Daily WhatsApp groups contain mostly chatter ("ok", "jaja", stickers) and occasional polls or dinner plans.
- **Decision**: Run a deterministic local pre-filter before any LLM call:
  1. Skip days with 0 relevant messages (**0 tokens**).
  2. Detect native WhatsApp poll messages (`pollCreationMessage*`) directly in Rust (**0 tokens**).
  3. Strip noise/short acknowledgements and compact remaining messages into `[Author]: text` lines before calling a lightweight model (Gemini Flash / Ollama / OpenAI-compatible).
- **Consequences**: Drastically reduces token cost while never missing a native WhatsApp poll.

## ADR-004: Zero-Config `ntfy.sh` Default + Free SMTP Presets
- **Status**: Accepted
- **Context**: Requiring users to set up Gmail App Passwords or SMTP credentials before receiving their first alert adds onboarding friction.
- **Decision**:
  1. Default `AppSettings::notification_channel` to `ntfy` (`https://ntfy.sh`) with an automatically generated, persisted, unguessable `rwd-<12hex>` topic so push alerts work out-of-the-box with zero accounts or passwords.
  2. Dispatch notifications through `MultiNotifier` supporting `ntfy`, `email`, or `both`, and make `recipient_email` optional when creating rules in `ntfy` mode.
  3. Keep full SMTP support with 1-click UI presets for free tiers (Brevo, Resend, Gmail App Password, custom) and optional `RWD_SMTP_*` environment variable fallbacks for headless/24x7 server deployments.
- **Consequences**: First-run time-to-alert drops to seconds with zero credential setup, while power users and cloud deployments retain full email and dual-channel delivery.

## ADR-005: Resend-First Onboarding Flow
- **Status**: Accepted (supersedes the default channel in ADR-004 while retaining `ntfy.sh` and all SMTP presets)
- **Context**: Most users expect daily digests in their email inbox out-of-the-box, and Resend's free tier (3,000 emails/month, no credit card, pre-verified `onboarding@resend.dev` sender for self-delivery) provides a low-friction email setup when paired with guided instructions.
- **Decision**:
  1. Default `NotificationChannel` and SQLite `app_settings.notification_channel` to `email` with Resend SMTP defaults (`smtp.resend.com:587`, username `resend`, from `onboarding@resend.dev`), while preserving the auto-generated `rwd-<12hex>` `ntfy.sh` topic for seamless channel switching.
  2. Expose `POST /api/settings/resend-setup` accepting `{"api_key": "re_...", "from_email": optional}` to configure Resend in one step and return masked `PublicSettings` without ever echoing the plaintext key.
  3. Surface a prominent Spanish **Paso 1** onboarding card at the top of `ui.html` walking the user through creating a Resend API key, with a one-click secondary option to switch to `ntfy.sh` push notifications without registration; once configured, collapse Step 1 into a compact green status banner and reveal Steps 2–4.
- **Consequences**: Email delivery is ready in under a minute with Resend's free tier, while `ntfy.sh`, Brevo, Gmail, custom SMTP, and `RWD_SMTP_*` env fallbacks remain first-class options.

## ADR-006: Unattended AI Software Factory Guardrails & Circuit Breaker
- **Status**: Accepted
- **Context**: Running the AI Software Factory on a recurring schedule (`/schedule` / `/automation`) without human supervision introduces risks of broken `main`, secret leaks, concurrent PR collisions, runaway retry loops, and self-modifying CI/policy bypasses.
- **Decision**:
  1. **Preflight & Hygiene Gate**: Require `.factory/scripts/factory-preflight.sh` before any unattended tick (verifying `git`/`cargo`/`gh`, `gh auth status`, clean tracked working tree, untracked `.env`, open PR count, and next eligible issue) and upgrade `.factory/scripts/factory-check.sh` with Gate 0/4 (blocking tracked `.env`/`*.db` files and common API key prefixes, while auto-sourcing `$HOME/.cargo/env` for non-interactive shells).
  2. **Strict Unattended Policy (`.factory/POLICY.md`)**: Enforce 1 issue per tick with a single-flight PR lock, `factory/issue-<N>-<slug>` branch + PR workflow (never push directly to `main`, never force-push), a **2-failure Circuit Breaker** that applies `stage:blocked` and halts retries until a human intervenes, and an auto-merge policy that strictly forbids auto-merging any PR touching `.github/workflows/**` or `.factory/POLICY.md`.
  3. **Reusable Runbook & Human Docs**: Provide `.factory/prompts/autonomous-loop.md` for scheduled ticks, `.env.example` for safe SMTP templates, and `CONTRIBUTING.md` for human issue intake and Factory PR review.
- **Consequences**: Scheduled autonomous runs stay bounded, deterministic, and safe against infinite loops, credential leaks, and self-approved policy changes.
