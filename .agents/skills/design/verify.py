#!/usr/bin/env python3
"""Zero-dep design/UI/web verification for streamo (Linux & macOS)."""
import json
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[3]
STRINGS_KEY_RE = re.compile(r'^\s*"([^"]+)"\s*=', re.MULTILINE)
ASSET_RE = re.compile(r'(?:src|href)="([^"]+)"')
REQUIRED_ASSETSIGNORE = {"cloudflare.config.ts", "wrangler.jsonc", ".assetsignore"}


def parse_strings_keys(path: Path) -> set[str]:
    return set(STRINGS_KEY_RE.findall(path.read_text(encoding="utf-8")))


def strip_js_comments_and_trailing_commas(text: str, quote_keys: bool = False) -> str:
    """Strip // and /* */ comments and trailing commas outside string literals."""
    out: list[str] = []
    i = 0
    n = len(text)
    in_str: str | None = None
    while i < n:
        ch = text[i]
        if in_str is not None:
            out.append(ch)
            if ch == "\\" and i + 1 < n:
                i += 1
                out.append(text[i])
            elif ch == in_str:
                in_str = None
            i += 1
            continue
        if ch in ('"', "'"):
            in_str = ch
            out.append('"' if quote_keys and ch == "'" else ch)
            i += 1
            continue
        if ch == "/" and i + 1 < n and text[i + 1] == "/":
            i += 2
            while i < n and text[i] != "\n":
                i += 1
            continue
        if ch == "/" and i + 1 < n and text[i + 1] == "*":
            i += 2
            while i + 1 < n and not (text[i] == "*" and text[i + 1] == "/"):
                i += 1
            i += 2
            continue
        out.append(ch)
        i += 1

    cleaned = "".join(out)
    if quote_keys:
        # Quote unquoted JS object keys (e.g. `worker: {` -> `"worker": {`)
        # while leaving string literals untouched.
        token_re = re.compile(r'"(?:\\.|[^"\\])*"|\b([A-Za-z_$][A-Za-z0-9_$]*)\s*:')
        cleaned = token_re.sub(
            lambda m: f'"{m.group(1)}":' if m.group(1) is not None else m.group(0),
            cleaned,
        )
    # Remove trailing commas before } or ] outside strings.
    comma_re = re.compile(r'"(?:\\.|[^"\\])*"|,(\s*[}\]])')
    cleaned = comma_re.sub(
        lambda m: m.group(1) if m.group(1) is not None else m.group(0),
        cleaned,
    )
    return cleaned


def parse_wrangler_jsonc(text: str) -> dict:
    cleaned = strip_js_comments_and_trailing_commas(text, quote_keys=False)
    data = json.loads(cleaned)
    if not isinstance(data, dict):
        raise ValueError("wrangler.jsonc root must be a JSON object")
    return data


def parse_cloudflare_config_ts(text: str) -> dict:
    cleaned = strip_js_comments_and_trailing_commas(text, quote_keys=True)
    m = re.search(r"\bexport\s+default\s*(\{[\s\S]*\})\s*(?:satisfies\b[\s\S]*?)?;?\s*$", cleaned)
    if not m:
        raise ValueError("cloudflare.config.ts missing `export default { ... }` object")
    data = json.loads(m.group(1))
    if not isinstance(data, dict):
        raise ValueError("cloudflare.config.ts default export must be an object")
    return data


def verify_cloudflare_configs(web_dir: Path) -> list[str]:
    errors: list[str] = []
    cf_path = web_dir / "cloudflare.config.ts"
    wr_path = web_dir / "wrangler.jsonc"
    ignore_path = web_dir / ".assetsignore"

    for p in (cf_path, wr_path, ignore_path):
        if not p.is_file():
            errors.append(f"Missing required Cloudflare web file: web/{p.name}")
    if errors:
        return errors

    try:
        cf_root = parse_cloudflare_config_ts(cf_path.read_text(encoding="utf-8"))
    except Exception as exc:
        return [f"Failed to parse web/cloudflare.config.ts: {exc}"]

    try:
        wr = parse_wrangler_jsonc(wr_path.read_text(encoding="utf-8"))
    except Exception as exc:
        return [f"Failed to parse web/wrangler.jsonc: {exc}"]

    worker = cf_root.get("worker")
    if not isinstance(worker, dict):
        return ["web/cloudflare.config.ts missing `worker` object"]

    # 1. Worker name & compatibility date
    ts_name, wr_name = worker.get("name"), wr.get("name")
    if not ts_name or ts_name != wr_name:
        errors.append(
            f"Cloudflare worker name mismatch: cloudflare.config.ts={ts_name!r} vs wrangler.jsonc={wr_name!r}"
        )

    ts_date, wr_date = worker.get("compatibilityDate"), wr.get("compatibility_date")
    if not ts_date or ts_date != wr_date:
        errors.append(
            f"Cloudflare compatibility date mismatch: cloudflare.config.ts={ts_date!r} vs wrangler.jsonc={wr_date!r}"
        )

    # 2. Static assets config parity
    ts_assets = worker.get("assets") if isinstance(worker.get("assets"), dict) else {}
    wr_assets = wr.get("assets") if isinstance(wr.get("assets"), dict) else {}
    if wr_assets.get("directory") != ".":
        errors.append(
            f"web/wrangler.jsonc assets.directory must be '.' (got {wr_assets.get('directory')!r})"
        )
    for ts_key, wr_key in (
        ("htmlHandling", "html_handling"),
        ("notFoundHandling", "not_found_handling"),
    ):
        if ts_assets.get(ts_key) != wr_assets.get(wr_key):
            errors.append(
                f"Cloudflare assets.{ts_key}/{wr_key} mismatch: "
                f"cloudflare.config.ts={ts_assets.get(ts_key)!r} vs wrangler.jsonc={wr_assets.get(wr_key)!r}"
            )

    # 3. Custom domains / routes parity
    ts_domains = worker.get("domains")
    wr_routes = wr.get("routes")
    if not isinstance(ts_domains, list) or not all(isinstance(d, str) for d in ts_domains):
        errors.append("web/cloudflare.config.ts worker.domains must be a list of domain strings")
    elif not isinstance(wr_routes, list):
        errors.append("web/wrangler.jsonc routes must be a list")
    else:
        wr_domains: list[str] = []
        for idx, route in enumerate(wr_routes):
            if not isinstance(route, dict) or not isinstance(route.get("pattern"), str):
                errors.append(f"web/wrangler.jsonc routes[{idx}] missing string `pattern`")
                continue
            if route.get("custom_domain") is not True:
                errors.append(
                    f"web/wrangler.jsonc routes[{idx}] ({route['pattern']!r}) must set custom_domain=true"
                )
                continue
            wr_domains.append(route["pattern"])
        if ts_domains != wr_domains:
            errors.append(
                f"Cloudflare domains/routes mismatch: cloudflare.config.ts={ts_domains!r} vs wrangler.jsonc={wr_domains!r}"
            )

    # 4. Ensure config files are excluded from static asset uploads
    ignore_entries = {
        line.strip()
        for line in ignore_path.read_text(encoding="utf-8").splitlines()
        if line.strip() and not line.strip().startswith("#")
    }
    missing_ignores = sorted(REQUIRED_ASSETSIGNORE - ignore_entries)
    if missing_ignores:
        errors.append(f"web/.assetsignore missing required entries: {missing_ignores}")

    return errors


def main() -> int:
    errors: list[str] = []

    # 1. Localization parity: en.lproj vs es.lproj
    en_path = ROOT / "resources/en.lproj/InfoPlist.strings"
    es_path = ROOT / "resources/es.lproj/InfoPlist.strings"
    en_keys = parse_strings_keys(en_path)
    es_keys = parse_strings_keys(es_path)
    if en_keys != es_keys:
        errors.append(
            f"l10n key mismatch: en-only={sorted(en_keys - es_keys)} es-only={sorted(es_keys - en_keys)}"
        )

    # 2. Verify local assets referenced in web/index.html exist
    web_dir = ROOT / "web"
    html = (web_dir / "index.html").read_text(encoding="utf-8")
    for ref in ASSET_RE.findall(html):
        if ref.startswith(("http://", "https://", "mailto:", "#", "data:")):
            continue
        clean = ref.split("?", 1)[0].split("#", 1)[0].lstrip("/")
        if not clean:
            continue
        if not (web_dir / clean).exists():
            errors.append(f"Missing web asset referenced in index.html: {ref}")

    # 3. Verify cloudflare.config.ts, wrangler.jsonc, and .assetsignore stay synced
    errors.extend(verify_cloudflare_configs(web_dir))

    if errors:
        for err in errors:
            print(f"FAIL design: {err}", file=sys.stderr)
        return 1

    print(f"OK design: l10n parity ok ({len(en_keys)} keys), web assets valid, cloudflare configs synced")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
