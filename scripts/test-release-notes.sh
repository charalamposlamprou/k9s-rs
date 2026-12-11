#!/usr/bin/env bash
# Local test for release-notes.sh: scripts/test-release-notes.sh
set -euo pipefail
cd "$(dirname "$0")"
n=./release-notes.sh
fail=0
check() { # name expected actual
  if [ "$2" == "$3" ]; then echo "ok   $1"; else echo "FAIL $1"; printf 'want: %q\ngot:  %q\n' "$2" "$3"; fail=1; fi
}
ex() { printf "$1" | $n extract 2>/dev/null || echo "<none>"; }

want=$'- One\n- Two'
check lf "$want" "$(ex '## Summary\nx\n\n## What'"'"'s new\n- One\n- Two\n\n## Testing\n- not me\n')"
check crlf "$want" "$(ex '## What'"'"'s new\r\n- One\r\n* Two  \r\n\r\n## Testing\r\n')"
check trailing-spaces "$want" "$(ex '## What'"'"'s new  \n-   One   \n- Two\t\n')"
check at-eof "$want" "$(ex 'x\n## What'"'"'s new\n- One\n- Two')"
check comment "$want" "$(ex '## What'"'"'s new\n<!-- one\n- fake\n-->\n- One\n- Two <!-- x -->\n')"
check missing "<none>" "$(ex '## Summary\n- a\n')"
check empty "<none>" "$(ex '## What'"'"'s new\n\n## Testing\n- a\n')"
check only-comment "<none>" "$(ex '## What'"'"'s new\n<!-- add bullets -->\n')"
check empty-body "<none>" "$(ex '')"

check nested-continuation $'- One two three\n- Two' "$(ex '## What'"'"'s new\n- One\n  two\n    three\n  - nested\n    - deeper\n* Two\n')"
check fenced $'- One\n- Two' "$(ex '## What'"'"'s new\n- One\n```\n- fake\n## Testing\n```\n- Two\n')"
check fenced-in-bullet $'- One\n- Two' "$(ex '## What'"'"'s new\n- One\n  ```sh\n  - fake\n  ```\n- Two\n')"
check prose-dropped $'- One' "$(ex '## What'"'"'s new\nSome prose\n- One\n\nmore prose\n')"

# notes: extract, or fall back to the PR title
nt() { printf "$1" | $n notes "$2" 2>"$d/warn" || echo "<fail>"; }
d=$(mktemp -d); trap 'rm -rf "$d"' EXIT
check notes-ok $'- One' "$(nt '## What'"'"'s new\n- One\n' 'Title')"
check notes-ok-nowarn "0" "$(wc -c < "$d/warn" | tr -d ' ')"
check notes-missing $'- My PR title' "$(nt '## Summary\nx\n' $'My PR title\r')"
check notes-warning "1" "$(grep -c '^::warning::' "$d/warn")"
check notes-empty-body $'- T' "$(nt '' T)"

# insert, with hostile title/notes
printf '# Changelog\n\n## v1.0.0 — Old\n- old\n\nEarlier versions: https://x\n' > "$d/C.md"
printf -- '- a $(touch %s/pwned) `x` \\n &\n- b\n' "$d" | $n insert "$d/C.md" v1.1.0 'Ti"tle $(id) & \1'$'\r'
check insert $'# Changelog\n\n## v1.1.0 — Ti"tle $(id) & \\1\n- a $(touch '"$d"$'/pwned) `x` \\n &\n- b\n\n## v1.0.0 — Old\n- old\n\nEarlier versions: https://x' "$(cat "$d/C.md")"
check no-injection "no" "$([ -e "$d/pwned" ] && echo yes || echo no)"
printf -- '- z\n' | $n insert "$d/C.md" v1.1.0 Again
check idempotent 1 "$(grep -c '^## v1.1.0 ' "$d/C.md")"
exit $fail
