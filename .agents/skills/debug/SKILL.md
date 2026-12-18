---
name: debug
description: Use when triaging macOS/Linux build differences, scripts/*.sh packaging/release tooling, or runtime diagnostics.
---

# Skill: Debug

## Scope
- Build/environment triage (`build.rs`, `Cargo.lock`, OS/toolchain checks across macOS, Linux, and Windows).
- Release & packaging scripts: `scripts/*.sh`, `scripts/package-linux.sh`, `scripts/package-windows.ps1`, `scripts/make-icon.py`, `about.toml`.
- Packaging metadata: `resources/Info.plist`, `resources/linux/`, `resources/windows/`.
- Runtime diagnostics: `src/logging.rs`, `src/selftest.rs`.

## Guardrails
- Never run `scripts/release.sh` without `--dry-run` unless explicitly approved by the user.
- Validate POSIX shell syntax (`sh -n`) after editing any script in `scripts/*.sh`.
- Validate `resources/linux/dev.midu.streamo.desktop` with `desktop-file-validate` when edited.
- Never paste huge logs; summarize root cause + minimal repro command.

## Verify
- Cross-platform (Linux, macOS & Windows):
  ```sh
  python3 .agents/skills/debug/verify.py
  ```
  Expected: `OK debug: env=<os>/<arch> (...), scripts syntax ok, repo checks passed` (exit `0`).
- Linux packaging dry-run:
  ```sh
  ./scripts/package-linux.sh --dry-run --bin target/debug/streamo
  ```
- Windows packaging dry-run:
  ```powershell
  ./scripts/package-windows.ps1 -DryRun -BinPath target/debug/streamo.exe
  ```
- macOS release dry-run:
  ```sh
  ./scripts/release.sh --dry-run
  ```
