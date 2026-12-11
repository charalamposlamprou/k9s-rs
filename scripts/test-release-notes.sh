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

# insert, with hostile title/notes
d=$(mktemp -d); trap 'rm -rf "$d"' EXIT
printf '# Changelog\n\n## v1.0.0 — Old\n- old\n\nEarlier versions: https://x\n' > "$d/C.md"
printf -- '- a $(touch %s/pwned) `x` \\n &\n- b\n' "$d" | $n insert "$d/C.md" v1.1.0 'Ti"tle $(id) & \1'$'\r'
check insert $'# Changelog\n\n## v1.1.0 — Ti"tle $(id) & \\1\n- a $(touch '"$d"$'/pwned) `x` \\n &\n- b\n\n## v1.0.0 — Old\n- old\n\nEarlier versions: https://x' "$(cat "$d/C.md")"
check no-injection "no" "$([ -e "$d/pwned" ] && echo yes || echo no)"
printf -- '- z\n' | $n insert "$d/C.md" v1.1.0 Again
check idempotent 1 "$(grep -c '^## v1.1.0 ' "$d/C.md")"
exit $fail
