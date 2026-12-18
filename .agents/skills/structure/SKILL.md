---
name: structure
description: Use when updating the AI harness, docs/STATUS.md, docs/BACKLOG.md, docs/ARCHITECTURE_MAP.md, or skill definitions.
---

# Skill: Structure

## Scope
- AI harness files: `AGENTS.md`, AI symlinks, `.agents/rules/project.md`, `.agents/skills/*`.
- Living docs: `docs/STATUS.md`, `docs/ARCHITECTURE_MAP.md`, `docs/AI_WORKFLOW.md`, `docs/BACKLOG.md`.

## Guardrails
- Enforce line budgets: `AGENTS.md` ≤60, `project.md` ≤80, `STATUS.md` ≤150, `ARCHITECTURE_MAP.md` ≤200, `AI_WORKFLOW.md` ≤120, each `SKILL.md` ≤50.
- Keep all docs and skills reachable from `AGENTS.md` in ≤3 link hops.
- Keep `STATUS.md` decisions append-only and prune entries >30 days old.
- Keep `BACKLOG.md` table columns strictly `id | title | assignee | status | notes`.
- Keep AI aliases (`CLAUDE.md`, `GEMINI.md`, `.cursorrules`, `.clinerules`) symlinked to `AGENTS.md`.

## Verify
- Cross-platform (Linux & macOS):
  ```sh
  python3 .agents/skills/structure/verify.py
  ```
  Expected: `OK structure: budgets ok, aliases ok, backlog ok, <=3 hops verified` (exit `0`).
