#!/usr/bin/env python3
"""Zero-dep backend verification for streamo (Linux & macOS)."""
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[3]
UNSAFE_BLOCK_RE = re.compile(r"\bunsafe\s*\{")
UNSAFE_IMPL_RE = re.compile(r"\bunsafe\s+impl\b")
STMT_PREFIX_RE = re.compile(r"^(let\b|return\b|const\b|static\b|[a-zA-Z0-9_.]+\s*=)")
SAFETY_RE = re.compile(r"//\s*SAFETY:", re.IGNORECASE)


def has_attached_safety(lines: list[str], idx: int) -> bool:
    """Return True if a `// SAFETY:` comment is attached to line `idx`."""
    if SAFETY_RE.search(lines[idx]):
        return True
    j = idx - 1
    while j >= 0:
        s = lines[j].strip()
        if s.startswith("//") or s.startswith("#["):
            if SAFETY_RE.search(s):
                return True
            j -= 1
        else:
            break
    # Allow single-line `let x =` / `return` wrapper directly above `unsafe {`.
    if j >= 0 and STMT_PREFIX_RE.match(lines[j].strip()):
        k = j - 1
        while k >= 0:
            s = lines[k].strip()
            if s.startswith("//") or s.startswith("#["):
                if SAFETY_RE.search(s):
                    return True
                k -= 1
            else:
                break
    return False


def main() -> int:
    errors: list[str] = []
    warnings: list[str] = []

    # 1. Verify Cargo.toml workspace & vendor patch paths exist
    cargo_toml = ROOT / "Cargo.toml"
    if not cargo_toml.is_file():
        errors.append("Missing Cargo.toml")
    else:
        text = cargo_toml.read_text(encoding="utf-8")
        for rel in ("crates/platform", "vendor/gpui-pre", "vendor/gpui-pre-apple"):
            if rel in text and not (ROOT / rel).exists():
                errors.append(f"Referenced path missing: {rel}")

    # 2. Check no secrets files are tracked by git
    tracked = subprocess.run(
        ["git", "ls-files"], cwd=ROOT, capture_output=True, text=True, check=False
    )
    if tracked.returncode == 0:
        for line in tracked.stdout.splitlines():
            name = Path(line).name
            if name in {"config.json", ".env", ".env.local"}:
                errors.append(f"Secret/local file tracked in git: {line}")

    # 3. Scan src/, crates/platform/src/, and crates/obs-compat/src/ for unsafe blocks/impls without // SAFETY:
    rs_files = (
        sorted((ROOT / "src").rglob("*.rs"))
        + sorted((ROOT / "crates/platform/src").rglob("*.rs"))
        + sorted((ROOT / "crates/obs-compat/src").rglob("*.rs"))
    )
    undoc: list[str] = []
    for path in rs_files:
        rel = path.relative_to(ROOT)
        lines = path.read_text(encoding="utf-8", errors="replace").splitlines()
        for idx, line in enumerate(lines):
            code = line.split("//", 1)[0]
            block_matches = UNSAFE_BLOCK_RE.findall(code)
            impl_match = UNSAFE_IMPL_RE.search(code)
            if len(block_matches) > 1:
                undoc.append(f"{rel}:{idx + 1} (multiple unsafe blocks on one line)")
            elif (block_matches or impl_match) and not has_attached_safety(lines, idx):
                undoc.append(f"{rel}:{idx + 1}")
    if undoc:
        sample = ", ".join(undoc[:5])
        extra = f" (+{len(undoc) - 5} more)" if len(undoc) > 5 else ""
        errors.append(f"{len(undoc)} unsafe block(s)/impl(s) without // SAFETY:: {sample}{extra}")

    if errors:
        for err in errors:
            print(f"FAIL backend: {err}", file=sys.stderr)
        return 1

    warn_suffix = f" | WARN: {'; '.join(warnings)}" if warnings else ""
    print(f"OK backend: {len(rs_files)} rs files, patches ok, secrets clean{warn_suffix}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
