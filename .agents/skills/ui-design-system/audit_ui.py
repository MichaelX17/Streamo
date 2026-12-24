#!/usr/bin/env python3
"""Zero-dependency GPUI design-system & module-health auditor for Streamo."""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
UI_DIR = ROOT / "src/ui"

COLOR_ALLOWED = {
    "src/ui/theme.rs",
    "src/ui/mod.rs",      # legacy palette::* until Phase 0 migration completes
    "src/ui/meters.rs",   # audio dB meter color stops
    "src/ui/chat.rs",     # platform/user chat badge & name colors
}

HARDCODED_COLOR_RE = re.compile(r"\b(?:rgb|rgba)\s*\(\s*0x[0-9A-Fa-f_]+")
FORBIDDEN_IMPORTS_RE = re.compile(
    r"(?:^\s*use\s+streamo_platform::(?:macos|linux|windows)\b|\bstreamo_platform::(?:macos|linux|windows)::)"
)
PLATFORM_CALL_RE = re.compile(r"::platform::")
RENDER_SCOPE_RE = re.compile(
    r"\b(?:impl(?:\s*<[^>]*>)?\s+Render\s+for\b|fn\s+(?:render\w*|[a-z0-9_]+_(?:tab|rows|panel)|status_bar)\s*\()"
)


def main() -> int:
    parser = argparse.ArgumentParser(description="Audit src/ui/ for design-system compliance.")
    parser.add_argument("--strict-colors", action="store_true", help="Fail on hardcoded rgb/rgba outside theme modules.")
    args = parser.parse_args()

    files = sorted(p for p in UI_DIR.rglob("*.rs") if "ui_tests" not in p.parts and p.name != "mouse_tests.rs")
    color_hits: list[str] = []
    boundary_hits: list[str] = []
    render_platform_hits: list[str] = []
    large_files: list[tuple[str, int]] = []

    for path in files:
        rel = path.relative_to(ROOT).as_posix()
        lines = path.read_text(encoding="utf-8").splitlines()
        if len(lines) > 600:
            large_files.append((rel, len(lines)))

        brace_depth = 0
        render_scope_depth: int | None = None
        pending_render_scope = False

        for idx, line in enumerate(lines, start=1):
            code = line.split("//", 1)[0]
            if rel not in COLOR_ALLOWED and HARDCODED_COLOR_RE.search(code):
                color_hits.append(f"{rel}:{idx}: {code.strip()}")
            if FORBIDDEN_IMPORTS_RE.search(code):
                boundary_hits.append(f"{rel}:{idx}: {code.strip()}")

            if render_scope_depth is None and RENDER_SCOPE_RE.search(code):
                pending_render_scope = True

            opens = code.count("{")
            closes = code.count("}")
            if pending_render_scope and opens > 0:
                render_scope_depth = brace_depth
                pending_render_scope = False

            if render_scope_depth is not None and PLATFORM_CALL_RE.search(code):
                render_platform_hits.append(f"{rel}:{idx}: {code.strip()}")

            brace_depth += opens - closes
            if render_scope_depth is not None and brace_depth <= render_scope_depth:
                render_scope_depth = None

    print(f"Audited {len(files)} UI files in src/ui/.")

    if large_files:
        print("\nLarge UI modules (>600 LOC — split during rework, avoid expanding):")
        for rel, loc in sorted(large_files, key=lambda x: -x[1]):
            print(f"  [INFO] {rel}: {loc} lines")

    if color_hits:
        print(f"\nHardcoded rgb/rgba outside allowed theme modules ({len(color_hits)}):")
        for hit in color_hits[:20]:
            print(f"  [WARN] {hit}")
        if len(color_hits) > 20:
            print(f"  ... and {len(color_hits) - 20} more")

    if boundary_hits:
        print(f"\nUI/Platform-OS boundary violations ({len(boundary_hits)}):")
        for hit in boundary_hits:
            print(f"  [FAIL] {hit}")
        return 1

    if render_platform_hits:
        print(f"\nSynchronous ::platform:: calls inside UI render code ({len(render_platform_hits)}):")
        for hit in render_platform_hits:
            print(f"  [FAIL] {hit}")
        return 1

    if args.strict_colors and color_hits:
        print("\n[FAIL] Strict color check failed.")
        return 1

    print("\nOK ui-design-system: platform boundary clean"
          + (f", {len(color_hits)} color warnings" if color_hits else ", 0 color warnings"))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
