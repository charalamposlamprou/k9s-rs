#!/usr/bin/env bash
# scripts/release.sh PR LABELS
#
# Cuts the release for merged pull request PR, on main: bumps the version
# (patch, or minor/major when LABELS, the PR's labels as JSON, include
# release:minor or release:major), turns the changelog's Unreleased section
# into the new version, commits `release: vX.Y.Z (#PR)`, pushes it and the
# tag, and dispatches release.yml to build and publish.
#
# Running it again for the same PR resumes that release instead of bumping
# twice: it pushes the tag if missing and dispatches if there is no release.
#
# Run by .github/workflows/release-on-merge.yml. DRY_RUN=1 changes the files
# and prints what it would push, without committing.
set -euo pipefail

pr=$1
labels=${2:-[]}
repo_url=https://github.com/charalamposlamprou/k9s-rs

current=$(sed -n 's/^version = "\([0-9.]*\)"$/\1/p' Cargo.toml | head -1)
subject=$(git log -1 --format=%s)

if [[ $subject =~ ^release:\ v([0-9.]+)\ \(#$pr\)$ ]]; then
  next=${BASH_REMATCH[1]}
  echo "resuming the release of v$next for #$pr"
else
  if grep -q 'release:major' <<<"$labels"; then bump=major
  elif grep -q 'release:minor' <<<"$labels"; then bump=minor
  else bump=patch
  fi
  IFS=. read -r major minor patch <<<"$current"
  case $bump in
    major) next="$((major + 1)).0.0" ;;
    minor) next="$major.$((minor + 1)).0" ;;
    patch) next="$major.$minor.$((patch + 1))" ;;
  esac
  echo "v$current -> v$next ($bump) for #$pr"

  # The workspace version is the first `version =` in Cargo.toml.
  perl -0pi -e "s/^version = \"\Q$current\E\"/version = \"$next\"/m" Cargo.toml
  cargo update --workspace --quiet

  today=$(date -u +%F)
  perl -0pi -e "
    s/^## \[Unreleased\]\n/## [Unreleased]\n\n## [$next] - $today\n/m;
    s{^\[Unreleased\]: .*\$}{[Unreleased]: $repo_url/compare/v$next...HEAD\n[$next]: $repo_url/compare/v$current...v$next}m;
  " CHANGELOG.md

  if [[ ${DRY_RUN:-} == 1 ]]; then
    git --no-pager diff --stat
    echo "would commit 'release: v$next (#$pr)', tag v$next and dispatch release.yml"
    exit 0
  fi
  git config user.name "github-actions[bot]"
  git config user.email "41898282+github-actions[bot]@users.noreply.github.com"
  git commit -qam "release: v$next (#$pr)"
  # Main may have moved since checkout (the formula of the release before,
  # say): rebase and push again.
  for attempt in 1 2 3; do
    git push -q origin HEAD:main && break
    [[ $attempt == 3 ]] && exit 1
    echo "main moved: rebasing (attempt $attempt)"
    git pull -q --rebase origin main
  done
fi

tag=v$next
if ! git ls-remote --exit-code --tags origin "refs/tags/$tag" >/dev/null; then
  git tag -a "$tag" -m "k9s-rs $next"
  git push -q origin "$tag"
fi
if gh release view "$tag" >/dev/null 2>&1; then
  echo "$tag is already released"
else
  gh workflow run release.yml --ref "$tag" -f tag="$tag"
  echo "dispatched release.yml for $tag"
fi
