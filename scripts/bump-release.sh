#!/bin/sh
# Computes the next Streamo version, updates Cargo.toml + Cargo.lock, commits,
# creates tag vX.Y.Z, and pushes main + tag to origin to trigger .github/workflows/release.yml.
#
# Usage:
#   ./scripts/bump-release.sh [--dry-run] [patch|minor|major|X.Y.Z]
#
# Defaults to `patch` bump over the highest version found across git tags,
# GitHub releases (if `gh` is authenticated), and Cargo.toml.
set -eu
cd "$(dirname "$0")/.."

die() { echo "Error: $*" >&2; exit 1; }

DRY_RUN=0
BUMP="patch"

while [ "$#" -gt 0 ]; do
	case "$1" in
		--dry-run) DRY_RUN=1 ;;
		-h|--help)
			sed -n '2,10p' "$0" | sed 's/^# \{0,1\}//'
			exit 0
			;;
		patch|minor|major) BUMP="$1" ;;
		*)
			if printf '%s' "$1" | grep -Eq '^v?[0-9]+\.[0-9]+\.[0-9]+$'; then
				BUMP=$(printf '%s' "$1" | sed 's/^v//')
			else
				die "invalid argument: $1 (expected patch, minor, major, or X.Y.Z)"
			fi
			;;
	esac
	shift
done

BRANCH=$(git rev-parse --abbrev-ref HEAD)
if [ "$DRY_RUN" -eq 0 ]; then
	case "$BRANCH" in
		main|production) ;;
		*) die "releases must be created from branch main or production (current: $BRANCH)" ;;
	esac
	[ -z "$(git status --porcelain)" ] || die "working tree has uncommitted changes; commit or stash them first"
	git fetch --quiet --tags origin "$BRANCH" || die "failed to fetch origin $BRANCH and tags"
	git merge-base --is-ancestor "origin/$BRANCH" HEAD || die "local $BRANCH is behind origin/$BRANCH; pull/rebase first"
fi

# Collect latest version from Cargo.toml, local/remote git tags, and GitHub Releases (when available).
CARGO_VER=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
TAG_VER=$(git tag -l 'v[0-9]*.[0-9]*.[0-9]*' --sort=-v:refname | head -1 | sed 's/^v//' || true)
GH_VER=""
if command -v gh >/dev/null 2>&1 && gh auth status >/dev/null 2>&1; then
	GH_VER=$(gh release list --limit 1 --json tagName --jq '.[0].tagName // ""' 2>/dev/null | sed 's/^v//' || true)
fi

NEXT_VERSION=$(python3 - "$BUMP" "$CARGO_VER" "$TAG_VER" "$GH_VER" <<'PY'
import re
import sys

bump, cargo_v, tag_v, gh_v = sys.argv[1:5]
SEMVER = re.compile(r"^(\d+)\.(\d+)\.(\d+)$")


def parse(v: str) -> tuple[int, int, int] | None:
    m = SEMVER.match(v.strip())
    return (int(m.group(1)), int(m.group(2)), int(m.group(3))) if m else None


if SEMVER.match(bump):
    print(bump)
    sys.exit(0)

candidates = [p for p in (parse(cargo_v), parse(tag_v), parse(gh_v)) if p is not None]
base = max(candidates) if candidates else (0, 0, 0)
maj, min_, pat = base

if bump == "major":
    nxt = (maj + 1, 0, 0)
elif bump == "minor":
    nxt = (maj, min_ + 1, 0)
else:
    nxt = (maj, min_, pat + 1)

print(f"{nxt[0]}.{nxt[1]}.{nxt[2]}")
PY
)

TAG="v$NEXT_VERSION"
TITLE="Streamo - $TAG"

if git rev-parse -q --verify "refs/tags/$TAG" >/dev/null 2>&1; then
	die "tag $TAG already exists"
fi

echo "Current versions: Cargo.toml=${CARGO_VER:-none}, git_tag=${TAG_VER:-none}, gh_release=${GH_VER:-none}"
echo "Next release:     $TITLE (tag: $TAG)"

if [ "$DRY_RUN" -eq 1 ]; then
	echo "Dry run complete; no files modified and nothing pushed."
	exit 0
fi

# Update package version in Cargo.toml (portable across Linux and macOS).
python3 - "$NEXT_VERSION" <<'PY'
import re
import sys

ver = sys.argv[1]
with open("Cargo.toml", "r", encoding="utf-8") as fh:
    text = fh.read()
updated, count = re.subn(r'(?m)^version = "[^"]+"', f'version = "{ver}"', text, count=1)
if count != 1:
    raise SystemExit("Error: could not update version in Cargo.toml")
with open("Cargo.toml", "w", encoding="utf-8") as fh:
    fh.write(updated)
PY

cargo update --workspace --quiet
git add Cargo.toml Cargo.lock
git commit --quiet -m "chore(release): $TAG"
git tag -a "$TAG" -m "$TITLE"
git push --atomic origin "$BRANCH" "refs/tags/$TAG"

echo "Pushed $BRANCH and $TAG. GitHub Actions will build and publish \"$TITLE\"."
