# AI Software Factory Operating Manual

This project implements the **AI Software Factory** methodology (staged automation + learning infrastructure) so that features, bug fixes, and evolutions (like mobile support or cloud multi-tenant hosting) can be iterated autonomously by AI agents with human oversight at key checkpoints.

## The 6 Lifecycle Stages

| Stage | GitHub Label | Owner | Exit Criteria |
|---|---|---|---|
| **1. Intake** | `stage:intake` | Human / Issue Form | Structured issue with goal, user scenario, and acceptance criteria |
| **2. Triage** | `stage:triage` | Triage Agent | Scope classified (`bug` / `feature` / `chore`), unknowns listed, impact/effort scored |
| **3. Planning** | `stage:planning` | Planner Agent | Concrete file-level implementation plan + test plan approved |
| **4. Building** | `stage:building` | Builder Agent | Code implemented in a feature branch; `.factory/scripts/factory-check.sh` passes 100% |
| **5. Review** | `stage:review` | **Independent** Reviewer Agent | Separate session reviews diff, tests, security, and acceptance criteria; PR opened |
| **6. Done** | `stage:done` | Human (Merge) | PR merged, acceptance criteria verified, learnings appended to `.factory/LEARNINGS.md` |

## Factory Principles Applied Here
1. **Context Follows the Task**: Every issue, plan, PR, and decision lives in the repo (`.factory/DECISIONS.md`, `.factory/LEARNINGS.md`, GitHub Issues/PRs) — never trapped in ephemeral chat history.
2. **Independent Authoring vs. Review**: The Builder agent and Reviewer agent use separate prompts (`.factory/prompts/builder.md` vs `.factory/prompts/reviewer.md`) and separate sessions.
3. **Deterministic Quality Gates**: No PR advances to Review unless `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test --workspace` all exit 0.
4. **Learning Infrastructure**: Recurring failures update `.factory/LEARNINGS.md` and `AGENTS.md` so the factory improves with every iteration.
