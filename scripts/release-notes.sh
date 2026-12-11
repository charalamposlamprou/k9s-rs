#!/usr/bin/env bash
# Release notes from a PR description.
#
#   release-notes.sh extract < body      print the bullets under `## What's new`
#   release-notes.sh insert FILE TAG TITLE < bullets
#                                        add `## TAG — TITLE` + bullets to FILE,
#                                        right after the `# Changelog` heading
#
# `extract` exits 1 when the section is missing or has no bullets. Only `- ` /
# `* ` lines count (normalised to `- `); HTML comments, prose and blank lines
# are dropped, and CRLF / trailing spaces are tolerated. Untrusted text (the PR
# body and title) is only ever read from stdin / argv, never evaluated.
set -euo pipefail

extract() {
  tr -d '\r' | awk '
    incomment { if ($0 ~ /-->/) incomment = 0; next }
    { gsub(/<!--[^>]*-->/, "") }
    /<!--/ { incomment = 1; next }
    /^##[ \t]+[Ww]hat.s [Nn]ew[ \t]*$/ { on = 1; next }
    /^#+[ \t]/ { on = 0 }
    on && /^[ \t]*[-*][ \t]+[^ \t]/ {
      sub(/^[ \t]*[-*][ \t]+/, "- ")
      sub(/[ \t]+$/, "")
      print
      found = 1
    }
    END { exit found ? 0 : 1 }
  '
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
  insert) shift; insert "$@" ;;
  *) echo "usage: $0 extract | insert FILE TAG TITLE" >&2; exit 2 ;;
esac
