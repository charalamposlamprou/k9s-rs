#!/usr/bin/env bash
# Release notes from a PR description.
#
#   release-notes.sh extract < body      print the bullets under `## What's new`
#   release-notes.sh notes TITLE < body  like extract, but falls back to one
#                                        `- TITLE` bullet (and a ::warning::)
#   release-notes.sh insert FILE TAG TITLE < bullets
#                                        add `## TAG — TITLE` + bullets to FILE,
#                                        right after the `# Changelog` heading
#
# `extract` exits 1 when the section is missing or has no bullets. Only `- ` /
# `* ` lines count (normalised to `- `); HTML comments, prose and blank lines
# are dropped, and CRLF / trailing spaces are tolerated. Only top-level bullets
# are kept: indented continuation lines are joined onto their bullet, nested
# bullets and fenced code blocks are dropped. Untrusted text (the PR
# body and title) is only ever read from stdin / argv, never evaluated.
set -euo pipefail

extract() {
  tr -d '\r' | awk '
    function flush() { if (cur != "") { print cur; found = 1 } cur = "" }
    incomment { if ($0 ~ /-->/) incomment = 0; next }
    { gsub(/<!--[^>]*-->/, "") }
    /<!--/ { incomment = 1; next }
    /^[ \t]*(```|~~~)/ { infence = !infence; next }
    infence { next }
    /^##[ \t]+[Ww]hat.s [Nn]ew[ \t]*$/ { flush(); on = 1; next }
    /^#+[ \t]/ { flush(); on = 0 }
    !on { next }
    /^[-*][ \t]+[^ \t]/ {
      flush()
      sub(/^[-*][ \t]+/, "- ")
      cur = $0
      sub(/[ \t]+$/, "", cur)
      next
    }
    # Indented line: continues the current bullet, unless it is a nested bullet.
    /^[ \t]+[^ \t]/ && cur != "" && $0 !~ /^[ \t]+([-*]|[0-9]+[.)])[ \t]/ {
      sub(/^[ \t]+/, ""); sub(/[ \t]+$/, "")
      cur = cur " " $0
      next
    }
    /^[ \t]*$/ { flush(); next }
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
  local file=$1 tag=$2 title=$3 notes
  notes=$(cat)
  [ -n "$notes" ] || { echo "no notes on stdin" >&2; exit 1; }
  title=$(printf '%s' "$title" | tr -d '\r' | tr '\n' ' ' | sed -E 's/^[ \t]+|[ \t]+$//g')
  if grep -q "^## ${tag} " "$file"; then
    echo "$file already has an entry for $tag" >&2
    return 0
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

case "${1:-}" in
  extract) extract ;;
  notes) shift; notes "$@" ;;
  insert) shift; insert "$@" ;;
  *) echo "usage: $0 extract | notes TITLE | insert FILE TAG TITLE" >&2; exit 2 ;;
esac
