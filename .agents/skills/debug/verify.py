#!/usr/bin/env python3
"""Zero-dep debug/env/scripts verification for streamo (Linux & macOS)."""
from pathlib import Path
import platform
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[3]


def main() -> int:
    errors: list[str] = []
    os_name = platform.system().lower()
    arch = platform.machine().lower()

    # 1. Core files & cross-platform packaging assets exist
    for rel in (
        "build.rs",
        "Cargo.lock",
        "about.toml",
        "scripts/package-linux.sh",
        "scripts/package-windows.ps1",
        "resources/linux/dev.midu.streamo.desktop",
        "resources/linux/dev.midu.streamo.metainfo.xml",
        "resources/linux/streamo.png",
        "resources/windows/streamo.ico",
        "resources/windows/streamo.manifest",
        "resources/windows/streamo.rc",
        "resources/windows/streamo.nsi",
    ):
        if not (ROOT / rel).is_file():
            errors.append(f"Missing core file: {rel}")

    # 2. Check shell syntax of scripts/*.sh
    sh_bin = shutil.which("sh")
    if not sh_bin:
        errors.append("POSIX sh not found in PATH")
    else:
        for script in sorted((ROOT / "scripts").glob("*.sh")):
            res = subprocess.run([sh_bin, "-n", str(script)], capture_output=True, text=True)
            if res.returncode != 0:
                errors.append(f"Shell syntax error in {script.name}: {res.stderr.strip()}")

    # 3. Validate Linux .desktop file when desktop-file-validate is available
    dfv = shutil.which("desktop-file-validate")
    desktop = ROOT / "resources/linux/dev.midu.streamo.desktop"
    if dfv and desktop.is_file():
        res = subprocess.run([dfv, str(desktop)], capture_output=True, text=True)
        if res.returncode != 0:
            errors.append(f"Invalid .desktop file: {res.stderr.strip() or res.stdout.strip()}")

    if errors:
        for err in errors:
            print(f"FAIL debug: {err}", file=sys.stderr)
        return 1

    note = "native-build-ready" if os_name in ("darwin", "linux", "windows") else "unknown-host"
    print(f"OK debug: env={os_name}/{arch} ({note}), scripts syntax ok, repo checks passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
