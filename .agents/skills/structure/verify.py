#!/usr/bin/env python3
"""Zero-dep harness structure, budget, freshness, and <=3-hop verifier."""
from collections import deque
from datetime import date, timedelta
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[3]
BUDGETS = {
    "AGENTS.md": 60,
    ".agents/rules/project.md": 80,
    "docs/STATUS.md": 150,
    "docs/ARCHITECTURE_MAP.md": 200,
    "docs/AI_WORKFLOW.md": 120,
    ".agents/skills/backend/SKILL.md": 50,
    ".agents/skills/design/SKILL.md": 50,
    ".agents/skills/structure/SKILL.md": 50,
    ".agents/skills/debug/SKILL.md": 50,
    ".agents/skills/release/SKILL.md": 50,
}
ALIASES = ("CLAUDE.md", "GEMINI.md", ".cursorrules", ".clinerules")
REQUIRED_TARGETS = (
    "docs/STATUS.md",
    "docs/ARCHITECTURE_MAP.md",
    "docs/AI_WORKFLOW.md",
    "docs/BACKLOG.md",
    ".agents/skills/backend/SKILL.md",
    ".agents/skills/design/SKILL.md",
    ".agents/skills/structure/SKILL.md",
    ".agents/skills/debug/SKILL.md",
    ".agents/skills/release/SKILL.md",
)
LINK_RE = re.compile(r"\[[^\]]+\]\(([^)#]+)(?:#[^)]+)?\)")
DATE_RE = re.compile(r"^- `(\d{4}-\d{2}-\d{2})`:", re.MULTILINE)
VALID_STATUSES = {"open", "claimed", "in_progress", "blocked", "done"}


def bfs_hops(start: str) -> dict[str, int]:
    dist = {start: 0}
    queue = deque([start])
    while queue:
        cur = queue.popleft()
        cur_path = ROOT / cur
        if not cur_path.is_file():
            continue
        text = cur_path.read_text(encoding="utf-8", errors="replace")
        for target in LINK_RE.findall(text):
            if target.startswith(("http://", "https://", "mailto:")):
                continue
            resolved = (cur_path.parent / target).resolve()
            try:
                rel = resolved.relative_to(ROOT).as_posix()
            except ValueError:
                continue
            if resolved.is_file() and rel not in dist:
                dist[rel] = dist[cur] + 1
                queue.append(rel)
    return dist


def main() -> int:
    errors: list[str] = []

    # 1. Line budgets & SKILL.md YAML frontmatter
    for rel, limit in BUDGETS.items():
        path = ROOT / rel
        if not path.is_file():
            errors.append(f"Missing required file: {rel}")
            continue
        text = path.read_text(encoding="utf-8")
        count = len(text.splitlines())
        if count > limit:
            errors.append(f"{rel} exceeds line budget: {count} > {limit}")
        if rel.endswith("/SKILL.md"):
            if not re.match(r"^---\n(?=[\s\S]*?^name:\s*\S+)(?=[\s\S]*?^description:\s*\S+)[\s\S]*?\n---\n", text, re.MULTILINE):
                errors.append(f"{rel} missing valid YAML frontmatter (name + description)")

    # 2. Aliases resolve to AGENTS.md
    entry = (ROOT / "AGENTS.md").resolve()
    for alias in ALIASES:
        p = ROOT / alias
        if not p.exists() or p.resolve() != entry:
            errors.append(f"Alias {alias} missing or does not resolve to AGENTS.md")

    # 3. STATUS.md required headings and <=30d pruning
    status_text = (ROOT / "docs/STATUS.md").read_text(encoding="utf-8")
    for heading in (
        "## Current Focus",
        "## Blockers",
        "## Recent Decisions",
        "## Last Handoff",
        "## Next 3 Actions",
    ):
        if heading not in status_text:
            errors.append(f"docs/STATUS.md missing heading: {heading}")
    cutoff = date.today() - timedelta(days=30)
    for d_str in DATE_RE.findall(status_text):
        try:
            if date.fromisoformat(d_str) < cutoff:
                errors.append(f"docs/STATUS.md has decision older than 30 days: {d_str}")
        except ValueError:
            errors.append(f"Invalid date in docs/STATUS.md: {d_str}")

    # 4. BACKLOG.md schema check
    backlog_lines = (ROOT / "docs/BACKLOG.md").read_text(encoding="utf-8").splitlines()
    if "| id | title | assignee | status | notes |" not in backlog_lines:
        errors.append("docs/BACKLOG.md missing required table header")
    for line in backlog_lines:
        if line.startswith("| BL-"):
            cols = [c.strip() for c in line.strip("|").split("|")]
            if len(cols) != 5 or cols[3] not in VALID_STATUSES:
                errors.append(f"Invalid BACKLOG row: {line}")

    # 5. <=3 hops from AGENTS.md
    hops = bfs_hops("AGENTS.md")
    for target in REQUIRED_TARGETS:
        if target not in hops or hops[target] > 3:
            errors.append(f"Target unreachable in <=3 hops from AGENTS.md: {target} (hops={hops.get(target)})")

    if errors:
        for err in errors:
            print(f"FAIL structure: {err}", file=sys.stderr)
        return 1

    print("OK structure: budgets ok, aliases ok, backlog ok, <=3 hops verified")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
