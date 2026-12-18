#!/bin/sh
# Generates formal, emoji-free Markdown release notes for Streamo.
#
# Usage:
#   ./scripts/release-notes.sh <VERSION> [OUTPUT_FILE]
#
# Example:
#   ./scripts/release-notes.sh 0.4.1 dist/release-notes.md
set -eu
cd "$(dirname "$0")/.."

if [ "$#" -lt 1 ]; then
	echo "Usage: ./scripts/release-notes.sh <VERSION> [OUTPUT_FILE]" >&2
	exit 2
fi

VERSION=$(printf '%s' "$1" | sed 's/^v//')
OUT="${2:-dist/release-notes.md}"
mkdir -p "$(dirname "$OUT")"

PREVIOUS=$(git describe --tags --abbrev=0 --match 'v[0-9]*' --exclude "v$VERSION" HEAD 2>/dev/null || true)
if [ -n "$PREVIOUS" ]; then
	RANGE="$PREVIOUS..HEAD"
else
	RANGE="HEAD"
fi

# Strip emojis / pictographs and format formal release notes with Python 3.
python3 - "$VERSION" "$RANGE" "$OUT" <<'PY'
import re
import subprocess
import sys

version, rev_range, out_path = sys.argv[1], sys.argv[2], sys.argv[3]

EMOJI_RE = re.compile(
    "["
    "\U0001F300-\U0001FAFF"
    "\U00002600-\U000027BF"
    "\U0001F1E6-\U0001F1FF"
    "\U0000FE0E-\U0000FE0F"
    "\U0000200D"
    "]+",
    flags=re.UNICODE,
)


def clean(text: str) -> str:
    text = EMOJI_RE.sub("", text)
    return " ".join(text.split()).strip()


def git_subjects(rng: str) -> list[str]:
    res = subprocess.run(
        ["git", "log", "--no-merges", "--format=%s", rng],
        capture_output=True,
        text=True,
        check=True,
    )
    return [line.strip() for line in res.stdout.splitlines() if line.strip()]


subjects = git_subjects(rev_range)
sections: dict[str, list[str]] = {
    "New": [],
    "Fixes": [],
    "Performance": [],
    "Other Changes": [],
}

CONV_RE = re.compile(r"^([a-z]+)(?:\(([^)]*)\))?!?:\s*(.+)$")

for raw in subjects:
    m = CONV_RE.match(raw)
    if m:
        kind, scope, msg = m.group(1), (m.group(2) or ""), clean(m.group(3))
        if scope == "web" or scope == "release" or not msg:
            continue
        if kind == "feat":
            sections["New"].append(msg)
        elif kind == "fix":
            sections["Fixes"].append(msg)
        elif kind == "perf":
            sections["Performance"].append(msg)
        elif kind in ("refactor", "build", "ci", "docs", "chore"):
            sections["Other Changes"].append(msg)
    else:
        msg = clean(raw)
        if msg:
            sections["Other Changes"].append(msg)

lines: list[str] = [
    f"Release notes for **Streamo - v{version}**.",
    "",
]

any_changes = False
for title in ("New", "Fixes", "Performance"):
    items = sections[title]
    if items:
        any_changes = True
        lines.append(f"## {title}")
        lines.append("")
        for item in items:
            lines.append(f"- {item}")
        lines.append("")

if not any_changes and sections["Other Changes"]:
    lines.append("## Changes")
    lines.append("")
    for item in sections["Other Changes"][:25]:
        lines.append(f"- {item}")
    lines.append("")

lines.extend([
    "## Downloads",
    "",
    "| Platform | Package | Notes |",
    "| :--- | :--- | :--- |",
    f"| Linux (x86_64) | `Streamo-{version}-linux-x86_64.AppImage` | Portable AppImage (`chmod +x` and run) |",
    f"| Windows (x64) | `Streamo-{version}-windows-x64-setup.exe` | Standard NSIS installer (portable `.zip` also attached) |",
    f"| macOS (Apple Silicon) | `Streamo-{version}-macos-arm64.dmg` | Disk image: drag **Streamo** to Applications (`.zip` also attached for Homebrew and auto-updates) |",
    "",
    "## Verification",
    "",
    "Each release artifact includes a matching `.sha256` checksum file.",
    "",
    "```sh",
    "sha256sum -c Streamo-<version>-<platform>.sha256",
    "```",
    "",
])

with open(out_path, "w", encoding="utf-8") as fh:
    fh.write("\n".join(lines))
PY

echo "Release notes written to $OUT"
