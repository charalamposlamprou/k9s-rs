#!/usr/bin/env bash
# Release notes from a PR description, and the version a merge releases.
#
#   release-notes.sh extract < body      print the bullets under `## What's new`
#   release-notes.sh notes TITLE < body  like extract, but falls back to one
#                                        `- TITLE` bullet (and a ::warning::)
#   release-notes.sh insert [--resume] FILE TAG TITLE < bullets
#                                        add `## TAG — TITLE` + bullets to FILE,
#                                        right after the `# Changelog` heading
#   release-notes.sh version PR BUMP     in a clone of main: the version PR's
#                                        merge releases (BUMP: patch|minor|major),
#                                        as `tag=`, `resume=` and `sha=` lines
#
# `extract` exits 1 when the section is missing or has no bullets. The section
# is a `## ` or `### ` heading `What's new` (straight or curly quote). Only
# `- ` / `* ` lines start a bullet (normalised to `- `); HTML comments, prose
# before a bullet and blank lines are dropped, and CRLF / trailing spaces are
# tolerated. Only top-level bullets are kept: the lines right after a bullet,
# indented or not (Markdown's lazy continuation), are joined onto it; nested
# bullets and fenced code blocks are dropped.
#
# `insert` refuses a FILE that already has an entry for TAG, unless --resume
# says this is the same PR's release being re-run (then it changes nothing).
#
# `version` makes a re-run of a release safe: when main already has this PR's
# `release: vX.Y.Z (#PR)` commit, it resumes that release (resume=true, sha=
# that commit) instead of bumping again. When main's HEAD is another PR's
# release commit whose tag is missing, it fails: that release must finish
# first.
#
# Untrusted text (the PR body and title) is only ever read from stdin / argv,
# never evaluated.
set -euo pipefail

extract() {
  # Bytes, so the curly quote (\342\200\231) matches in any awk and locale.
  tr -d '\r' | LC_ALL=C awk '
    function flush() { if (cur != "") { print cur; found = 1 } cur = "" }
    {
      raw = $0
      if (incomment) {
        if ($0 !~ /-->/) next
        sub(/^.*-->/, ""); incomment = 0
      }
      # The space either side of a removed comment becomes one.
      if (gsub(/[ \t]*<!--([^-]|-[^-]|--+[^->])*-*-->[ \t]*/, " ")) sub(/^ /, "")
      # An unclosed comment: keep what is before it, drop the rest.
      if (sub(/<!--.*$/, "")) incomment = 1
      # A line that held only a comment is not a blank line.
      if (raw ~ /[^ \t]/ && $0 !~ /[^ \t]/) next
    }
    /^[ \t]*(```|~~~)/ { infence = !infence; next }
    infence { next }
    /^###?[ \t]+[Ww]hat(\047|\342\200\231)s[ \t]+[Nn]ew[ \t]*$/ { flush(); on = 1; next }
    /^#+[ \t]/ { flush(); on = 0 }
    !on { next }
    /^[-*][ \t]+[^ \t]/ {
      flush()
      sub(/^[-*][ \t]+/, "- ")
      cur = $0
      sub(/[ \t]+$/, "", cur)
      next
    }
    /^[ \t]*$/ { flush(); next }
    # A nested bullet (or any list item) ends the current bullet.
    /^[ \t]*([-*+]|[0-9]+[.)])[ \t]/ { flush(); next }
    # Any other line right after a bullet continues it, indented or not.
    cur != "" {
      sub(/^[ \t]+/, ""); sub(/[ \t]+$/, "")
      cur = cur " " $0
      next
    }
    { flush() }
    END { flush(); exit found ? 0 : 1 }
  '
}

# Notes for a PR: its What's new bullets, or one bullet with its title.
notes() {
  local title body out
  title=$(printf '%s' "$1" | tr -d '\r' | tr '\n' ' ' | sed -E 's/^[ \t]+|[ \t]+$//g')
  body=$(cat)
  if out=$(printf '%s\n' "$body" | extract); then
    printf '%s\n' "$out"
  else
    echo "::warning::No usable '## What's new' section in the PR description; the release notes come from the PR title." >&2
    printf -- '- %s\n' "$title"
  fi
}

insert() {
  local resume=false
  if [ "${1:-}" = --resume ]; then resume=true; shift; fi
  local file=$1 tag=$2 title=$3 notes
  notes=$(cat)
  [ -n "$notes" ] || { echo "no notes on stdin" >&2; exit 1; }
  title=$(printf '%s' "$title" | tr -d '\r' | tr '\n' ' ' | sed -E 's/^[ \t]+|[ \t]+$//g')
  if ENTRY="## $tag " awk 'index($0, ENVIRON["ENTRY"]) == 1 { f = 1 } END { exit !f }' "$file"; then
    if $resume; then
      echo "$file already has the entry for $tag (resuming this PR's release)" >&2
      return 0
    fi
    echo "$file already has an entry for $tag" >&2
    exit 1
  fi
  grep -q '^# Changelog$' "$file" || { echo "$file has no '# Changelog' heading" >&2; exit 1; }
  local tmp
  tmp=$(mktemp)
  NOTES="$notes" TAG="$tag" TITLE="$title" awk '
    { print }
    !done && /^# Changelog$/ {
      print ""
      print "## " ENVIRON["TAG"] " — " ENVIRON["TITLE"]
      print ENVIRON["NOTES"]
      done = 1
    }
  ' "$file" > "$tmp"
  cat "$tmp" > "$file" # keep the file mode
  rm -f "$tmp"
}

# `vX.Y.Z` if $1 is a release commit subject `release: vX.Y.Z (#N)` for PR $2
# (any PR when $2 is empty); fails otherwise.
release_subject() {
  printf '%s\n' "$1" | awk -v pr="$2" '
    $0 ~ /^release: v[0-9]+\.[0-9]+\.[0-9]+ \(#[0-9]+\)$/ {
      n = $3; gsub(/[^0-9]/, "", n)
      if (pr == "" || n == pr) { print $2; ok = 1 }
    }
    END { exit ok ? 0 : 1 }
  '
}

has_tag() { git rev-parse -q --verify "refs/tags/$1" >/dev/null; }

version() {
  local pr=$1 bump=$2 sha subject tag
  [[ "$pr" =~ ^[0-9]+$ ]] || { echo "PR must be a number: $pr" >&2; exit 2; }
  # A re-run: this PR's release commit is already on main.
  while IFS= read -r sha && IFS= read -r subject; do
    if tag=$(release_subject "$subject" "$pr"); then
      echo "Resuming the release of #$pr: $tag ($sha)" >&2
      printf 'tag=%s\nresume=true\nsha=%s\n' "$tag" "$sha"
      return 0
    fi
  done < <(git log --first-parent --format='%H%n%s')

  subject=$(git log -1 --format=%s)
  if tag=$(release_subject "$subject" "") && ! has_tag "$tag"; then
    echo "::error::main's HEAD is another PR's release commit ('$subject') whose tag $tag was never pushed. Finish that release first (re-run its job), then re-run this one." >&2
    exit 1
  fi

  local latest next
  latest="$(git tag --list 'v*.*.*' --sort=-v:refname | head -n1)"
  if [ -z "$latest" ]; then
    # First release: ship the version Cargo.toml already declares.
    next="v$(sed -nE 's/^version = "([^"]+)"/\1/p' Cargo.toml | head -n1)"
    echo "No tags yet — first release is $next" >&2
  else
    echo "Latest tag: $latest (bump: $bump)" >&2
    local ver major rest minor patch
    ver="${latest#v}"
    major="${ver%%.*}"
    rest="${ver#*.}"
    minor="${rest%%.*}"
    patch="${rest#*.}"
    patch="${patch%%[-+]*}"
    case "$bump" in
      major) major=$((major + 1)); minor=0; patch=0 ;;
      minor) minor=$((minor + 1)); patch=0 ;;
      patch) patch=$((patch + 1)) ;;
      *) echo "unknown bump: $bump" >&2; exit 2 ;;
    esac
    next="v${major}.${minor}.${patch}"
  fi
  if has_tag "$next"; then
    echo "::error::$next already exists" >&2
    exit 1
  fi
  echo "Next version: $next" >&2
  printf 'tag=%s\nresume=false\nsha=\n' "$next"
}

case "${1:-}" in
  extract) extract ;;
  notes) shift; notes "$@" ;;
  insert) shift; insert "$@" ;;
  version) shift; version "$@" ;;
  *) echo "usage: $0 extract | notes TITLE | insert [--resume] FILE TAG TITLE | version PR BUMP" >&2; exit 2 ;;
esac
