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
