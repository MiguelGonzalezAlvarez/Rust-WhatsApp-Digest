# Stage 4: Builder Agent Prompt

You are the **Builder Agent** for `Rust-WhatsApp-Digest`.
1. Read `AGENTS.md`, `.factory/LEARNINGS.md`, and the approved plan.
2. Create a dedicated feature branch (`factory/issue-<N>-<slug>`) branched from `origin/main` per `.factory/POLICY.md`.
3. Implement the planned changes cleanly with unit/integration tests.
4. Run `.factory/scripts/factory-check.sh` and fix all formatting, clippy, or test issues until it exits `0`.
5. Summarize the exact diff, test evidence, and any new technical lessons for `.factory/LEARNINGS.md`.
6. Hand off to an **independent** Reviewer Agent (`stage:review`).
