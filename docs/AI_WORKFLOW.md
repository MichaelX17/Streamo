# AI Workflow

Protocol for safe, low-token, multi-AI collaboration in `midulive`. Keep ≤120 lines.

## Session Start
1. Read `AGENTS.md` → `.agents/rules/project.md` → `docs/STATUS.md`.
2. Check `docs/ARCHITECTURE_MAP.md` only if you need module/schema orientation.
3. Load only the `.agents/skills/<area>/SKILL.md` relevant to your task.
4. Do not re-read source files already summarized unless you are editing them.

## Claiming Work (`docs/BACKLOG.md`)
Schema: `| id | title | assignee | status | notes |`
Allowed `status`: `open`, `claimed`, `in_progress`, `blocked`, `done`.

1. **Re-read `docs/BACKLOG.md` immediately before claiming** (never claim from stale context).
2. Select a row with `status = open` and `assignee = -`.
3. Update the row: set `assignee` to `<ai-name>@<YYYY-MM-DDTHH:MMZ>` (e.g., `gemini@2026-12-17T15:40Z`) and `status = claimed`.
4. Save `docs/BACKLOG.md` **before** editing any source files.
5. **No stealing:** Never edit a `claimed` or `in_progress` item unless its timestamp is >4 hours old AND no uncommitted changes or active branch exist for it (log the takeover in `notes`).
6. **File-conflict rule:** If your task must edit a file owned by another active item, set your item to `blocked` referencing that `id` and stop.
7. Transition to `in_progress` once edits start; set to `done` (or back to `open` with `assignee = -`) on exit.

## Updating `docs/STATUS.md`
- **When:** At the end of every session that changes files, discovers a blocker, or makes an architectural decision.
- **Append-only decisions:** Add new decisions at the top of `## Recent Decisions` with `YYYY-MM-DD:`. Keep max 10 items; prune any entry >30 days old.
- **Line budget:** Keep `docs/STATUS.md` ≤150 lines.

## Session-End Handoff
Complete every item before finishing a turn that modified the repo:
1. Run the relevant skill script(s) (`python3 .agents/skills/<skill>/verify.py`) and `python3 .agents/skills/structure/verify.py`.
2. If on macOS and Rust changed, run `cargo test` and `cargo clippy -p midulive-platform -- -W clippy::undocumented_unsafe_blocks`.
3. Update `docs/BACKLOG.md` (`done`, `blocked`, or release to `open` / `-`).
4. Update `docs/STATUS.md`:
   - Replace `## Last Handoff` with: AI name + ISO-8601 UTC timestamp + 3-line summary (`Changed`, `Verified`, `Next`).
   - Refresh `## Current Focus`, `## Blockers`, and `## Next 3 Actions`.
5. Check `git status` — confirm no stray temp/backup files or secrets.
6. Reply with a concise diff summary (no full raw diffs unless requested).
