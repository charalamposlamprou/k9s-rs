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
check lazy-continuation $'- One and more\n- Two' "$(ex '## What'"'"'s new\n- One\nand more\n- Two\n')"
check lazy-after-nested $'- One\n- Two' "$(ex '## What'"'"'s new\n- One\n  - nested\ndropped\n- Two\n')"
check lazy-not-a-list $'- One\n- Two' "$(ex '## What'"'"'s new\n- One\n1. ordered\n+ plus\n- Two\n')"
check inline-open-comment $'- a\n- b' "$(ex '## What'"'"'s new\n- a <!-- note\n- fake\n-->\n- b\n')"
check after-comment-close $'- a b' "$(ex '## What'"'"'s new\n- a <!-- x\ny --> b\n')"
check comment-line-keeps-bullet $'- a b' "$(ex '## What'"'"'s new\n- a\n<!-- x -->\nb\n')"
check two-comments $'- a b c' "$(ex '## What'"'"'s new\n- a <!-- x --> b <!-- y --> c\n')"
check h3 "$want" "$(ex '### What'"'"'s new\n- One\n- Two\n')"
check curly "$want" "$(ex '## What\342\200\231s new\n- One\n- Two\n')"
check h3-curly "$want" "$(ex '### What\342\200\231s New\n- One\n- Two\n')"
check h4-not "<none>" "$(ex '#### What'"'"'s new\n- One\n')"
check other-quote-not "<none>" "$(ex '## What\342\200\230s new\n- One\n')"
check h3-ends-at-heading $'- One' "$(ex '### What'"'"'s new\n- One\n### Testing\n- not me\n')"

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
check insert-twice-fails 1 "$(printf -- '- z\n' | $n insert "$d/C.md" v1.1.0 Again 2>/dev/null; echo $?)"
check insert-twice-unchanged 1 "$(grep -c '^## v1.1.0 ' "$d/C.md")"
check insert-resume 0 "$(printf -- '- z\n' | $n insert --resume "$d/C.md" v1.1.0 Again 2>/dev/null; echo $?)"
check insert-resume-unchanged 1 "$(grep -c '^## v1.1.0 ' "$d/C.md")"
check insert-dots-literal 1 "$(printf -- '- z\n' | $n insert "$d/C.md" v1x1x0 X >/dev/null 2>&1; grep -c '^## v1x1x0 ' "$d/C.md")"

# version: the release a merge cuts, and re-runs of it, in a scratch clone of main
nn=$PWD/release-notes.sh
r=$d/repo
git init -q "$r"
g() { git -C "$r" -c user.name=t -c user.email=t@t -c commit.gpgsign=false -c tag.gpgsign=false "$@"; }
commit() { g commit -q --allow-empty -m "$1"; }
ver() { (cd "$r" && "$nn" version "$@" 2>/dev/null) | tr '\n' ' ' || true; }
head_sha() { g rev-parse HEAD; }
printf 'version = "1.0.0"\n' > "$r/Cargo.toml"; g add Cargo.toml; commit "init"
check first-release "tag=v1.0.0 resume=false sha= " "$(ver 1 patch)"
g tag -a v1.0.0 -m v1.0.0
commit "Feature (#5)"
check normal-patch "tag=v1.0.1 resume=false sha= " "$(ver 5 patch)"
check normal-minor "tag=v1.1.0 resume=false sha= " "$(ver 5 minor)"
check normal-major "tag=v2.0.0 resume=false sha= " "$(ver 5 major)"
# Run 1 pushed the release commit, then pushing the tag failed: the tag is absent.
commit "release: v1.0.1 (#5)"
rel=$(head_sha)
check rerun-tag-absent "tag=v1.0.1 resume=true sha=$rel " "$(ver 5 patch)"
check rerun-other-label "tag=v1.0.1 resume=true sha=$rel " "$(ver 5 minor)"
# Another PR merging meanwhile must wait for #5's release to finish.
check other-pr-pending "" "$(ver 6 patch)"
check other-pr-pending-error 1 "$( (cd "$r" && "$nn" version 6 patch) 2>&1 | grep -c "^::error::main's HEAD is another PR's release commit")"
# Run 1's tag push "failed" but the tag got there.
g tag -a v1.0.1 -m v1.0.1 "$rel"
check rerun-tag-present "tag=v1.0.1 resume=true sha=$rel " "$(ver 5 patch)"
check next-pr-after-release "tag=v1.0.2 resume=false sha= " "$(ver 6 patch)"
# #6 released on top: a re-run of #5 still resumes its own release, not a new one.
commit "Other (#6)"; commit "release: v1.0.2 (#6)"; g tag -a v1.0.2 -m v1.0.2
check rerun-under-a-later-release "tag=v1.0.1 resume=true sha=$rel " "$(ver 5 patch)"
check similar-subject-not-resumed "tag=v1.0.3 resume=false sha= " "$(ver 50 patch)"
commit "release: v1.0.3 (#7) extra"
check not-a-release-subject "tag=v1.0.3 resume=false sha= " "$(ver 7 patch)"
check bad-pr "" "$(ver x patch)"
exit $fail
