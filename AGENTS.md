# AGENTS

Entry point for all AIs working in `streamo` (formerly `midulive`, macOS 14+ / Linux / Windows Rust 2024 streaming app + `web/` Cloudflare Worker).
Aliases (`CLAUDE.md`, `GEMINI.md`, `.cursorrules`, `.clinerules`) symlink here.

## Start Here
1. Read `.agents/rules/project.md` (safety invariants + token rules).
2. Read `docs/STATUS.md` (current focus, blockers, last handoff).
3. Read `docs/AI_WORKFLOW.md` before claiming work or handing off.
4. Claim a task in `docs/BACKLOG.md` before editing code.

## Docs
- [Project Rules](.agents/rules/project.md) — safety invariants, token budgets, macOS/Linux limits
- [Status](docs/STATUS.md) — current focus, blockers, recent decisions, last handoff, next 3 actions
- [Architecture Map](docs/ARCHITECTURE_MAP.md) — modules, data flow, `config.json` schema, deps
- [AI Workflow](docs/AI_WORKFLOW.md) — onboarding, `BACKLOG.md` claim protocol, handoff checklist
- [Backlog](docs/BACKLOG.md) — shared multi-AI task queue
- [Cross-Platform Plan](docs/CROSS_PLATFORM_PLAN.md) — AI-executable roadmap for Windows & Linux builds
- [Design Bible](docs/DESIGN_BIBLE.md) — Obsidian Studio Telemetry visual language & GPUI tokens
- [UI Rework Plan](docs/UI_REWORK_PLAN.md) — phased GPUI interface modernization roadmap
- [Development Guide](docs/DEVELOPMENT.md) — existing human contributor build/test notes

## Skills
Load only the skill matching your task; run its verify script before handoff.
- [Backend](.agents/skills/backend/SKILL.md) — `src/engine/`, `src/twitch/`, `src/youtube/`, `src/config.rs`, `crates/platform/` FFI (`python3 .agents/skills/backend/verify.py`)
- [Design](.agents/skills/design/SKILL.md) — `src/ui/` GPUI views, `resources/` l10n, `web/` static site (`python3 .agents/skills/design/verify.py`)
- [UI Design System](.agents/skills/ui-design-system/SKILL.md) — Obsidian Studio Telemetry tokens, Bento cards, GPUI audit (`python3 .agents/skills/ui-design-system/audit_ui.py`)
- [Structure](.agents/skills/structure/SKILL.md) — repo layout, harness budgets, link/hop integrity (`python3 .agents/skills/structure/verify.py`)
- [Debug](.agents/skills/debug/SKILL.md) — cross-OS triage, `scripts/*.sh`, toolchain & repo checks (`python3 .agents/skills/debug/verify.py`)
- [Release](.agents/skills/release/SKILL.md) — version bump, push & cross-platform GitHub Release (`python3 .agents/skills/release/verify.py`)

## Session Rules
- macOS-only Rust build (`cargo test`, `cargo clippy`); on Linux, use static checks and `verify.py`.
- Never re-read files already summarized in `docs/STATUS.md` unless editing them.
- Always complete the Session-End Handoff checklist in `docs/AI_WORKFLOW.md`.
