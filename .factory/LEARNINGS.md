# Factory Learnings Log

Accumulated technical lessons and conventions discovered during builds and reviews. Every agent working in this repository MUST read this file before planning or coding.

- **2026-12-09 (Setup)**: `whatsapp-rust` 0.8.0 uses `Bot::builder().with_backend(SqliteStore::open(...).await?)` and typed event registrars (`on_qr_code`, `on_message`, `on_connected`, `on_logged_out`). Group listing uses `client.groups().list_participating().await?` (`group.subject` is `Option<String>`). `ctx.info.id` and `ctx.info.push_name` are `CompactString` (use `.to_string()`), `bot.run().await` returns `RunCompletionReason`, and protobuf types live at `whatsapp_rust::waproto::whatsapp::*`.
- **2026-12-09 (Dependencies)**: `whatsapp-rust` 0.8.0 links `libsqlite3-sys 0.40.0`, so `rusqlite` must be `0.43` with `bundled` enabled to avoid duplicate `links = "sqlite3"` conflicts and system `libsqlite3-dev` requirements.
- **2026-12-09 (Security)**: Never return raw `smtp_password` or `llm_api_key` in GET `/api/settings` responses; return a boolean `has_smtp_password` / `has_llm_api_key` mask instead. Always redact secrets in `AppSettings`'s `Debug` impl, and escape all dynamic WhatsApp/LLM strings in `ui.html` to prevent Stored XSS.
- **2026-12-09 (Reliability)**: Propagate transient LLM errors as `Err(...)` when no native polls exist so the daily scheduler retries instead of marking the day done. Avoid `.expect()` on SQLite `Mutex::lock()` — return `Result` via `lock_conn()`.
