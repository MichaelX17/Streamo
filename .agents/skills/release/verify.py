#!/usr/bin/env python3
"""Zero-dep verifier for Streamo's automated cross-platform release workflow."""
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[3]
EMOJI_RE = re.compile(
    "["
    "\U0001F300-\U0001FAFF"
    "\U00002600-\U000027BF"
    "\U0001F1E6-\U0001F1FF"
    "]",
    flags=re.UNICODE,
)


def main() -> int:
    errors: list[str] = []

    scripts = (
        "scripts/bump-release.sh",
        "scripts/release-notes.sh",
        "scripts/package-macos-dmg.sh",
    )
    sh_bin = shutil.which("sh")
    for rel in scripts:
        p = ROOT / rel
        if not p.is_file():
            errors.append(f"Missing release script: {rel}")
            continue
        if sh_bin:
            res = subprocess.run([sh_bin, "-n", str(p)], capture_output=True, text=True)
            if res.returncode != 0:
                errors.append(f"POSIX sh syntax error in {rel}: {res.stderr.strip()}")

    wf = ROOT / ".github/workflows/release.yml"
    if not wf.is_file():
        errors.append("Missing .github/workflows/release.yml")
    else:
        text = wf.read_text(encoding="utf-8")
        if EMOJI_RE.search(text):
            errors.append(".github/workflows/release.yml must not contain emojis")
        for needle, label in (
            ('TITLE="Streamo - ${TAG}"', 'release title format "Streamo - vX.Y.Z"'),
            ("build-linux:", "Linux build job"),
            ("--appimage-only", "Linux AppImage packaging"),
            ("build-windows:", "Windows build job"),
            ("package-windows.ps1", "Windows NSIS installer packaging"),
            ("setup.exe", "Windows installer artifact"),
            ("build-macos:", "macOS build job"),
            ("package-macos-dmg.sh", "macOS DMG packaging"),
            (".dmg", "macOS DMG artifact"),
            ("release-notes.sh", "formal release notes generator"),
        ):
            if needle not in text:
                errors.append(f".github/workflows/release.yml missing {label} ({needle})")

    # Dry-run bump-release.sh
    bump = ROOT / "scripts/bump-release.sh"
    if bump.is_file() and sh_bin:
        res = subprocess.run([sh_bin, str(bump), "--dry-run"], cwd=ROOT, capture_output=True, text=True)
        if res.returncode != 0:
            errors.append(f"bump-release.sh --dry-run failed: {res.stderr.strip()}")
        elif not re.search(r"Streamo - v\d+\.\d+\.\d+", res.stdout):
            errors.append(f"bump-release.sh --dry-run missing 'Streamo - vX.Y.Z' output: {res.stdout.strip()}")

    # Verify release-notes.sh produces formal, emoji-free Markdown
    notes_script = ROOT / "scripts/release-notes.sh"
    if notes_script.is_file() and sh_bin:
        with tempfile.TemporaryDirectory() as tmp:
            out_file = Path(tmp) / "notes.md"
            res = subprocess.run(
                [sh_bin, str(notes_script), "0.0.1", str(out_file)],
                cwd=ROOT,
                capture_output=True,
                text=True,
            )
            if res.returncode != 0:
                errors.append(f"release-notes.sh failed: {res.stderr.strip()}")
            elif out_file.is_file():
                notes = out_file.read_text(encoding="utf-8")
                if EMOJI_RE.search(notes):
                    errors.append("release-notes.sh output contains emojis")
                for required in ("Streamo - v0.0.1", ".AppImage", "-setup.exe", ".dmg"):
                    if required not in notes:
                        errors.append(f"release-notes.sh output missing {required}")

    if errors:
        for err in errors:
            print(f"FAIL release: {err}", file=sys.stderr)
        return 1

    print("OK release: workflow, bump/notes/dmg scripts, title format, and emoji-free notes verified")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
