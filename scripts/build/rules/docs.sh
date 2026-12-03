#!/usr/bin/env bash
# Enforce anti-prompt-rot invariants on CLAUDE.md, AGENTS.md, and scripts/build/prompts/common.md:
#   1. AGENTS.md delegates to @CLAUDE.md so AGENTS-only and CLAUDE-only harnesses read one truth;
#   2. repo-relative paths referenced in CLAUDE.md and common.md exist on disk;
#   3. retired split-repo and inline-comment instructions never reappear.
set -euo pipefail
cd "$(dirname "$0")/../../.."

bad=0
fail() {
  echo "[docs] $1" >&2
  echo "  Fix: $2" >&2
  bad=1
}

if [ ! -f AGENTS.md ] || [ "$(tr -d '[:space:]' < AGENTS.md)" != "@CLAUDE.md" ]; then
  fail "AGENTS.md missing or diverged from @CLAUDE.md" "Write '@CLAUDE.md' in AGENTS.md so CLAUDE.md remains the single source of truth."
fi

for doc in CLAUDE.md scripts/build/prompts/common.md; do
  [ -f "$doc" ] || { fail "$doc missing" "Restore $doc."; continue; }
  while IFS= read -r rel; do
    clean="${rel%/}"
    if [ ! -e "$clean" ]; then
      fail "$doc references missing path '$rel'" "Update '$rel' in $doc to the current repository path."
    fi
  done < <(perl -ne 'while (/`((?:docs|scripts|ui|core|app|server|log)\/[A-Za-z0-9_.\-\/]+)`/g) { print "$1\n" unless $1 =~ /\*/; }' "$doc")
done

if grep -En 'sibling `zulangue`|The 0\.8 app is in `/Users/kant/Zuzalu/zulangue`|Code comments go in\s*$|short English, about why\.' CLAUDE.md scripts/build/prompts/common.md >/dev/null; then
  fail "CLAUDE.md or common.md contains retired split-repo or inline-comment prompt text" "Point 0.9 to /Users/kant/Zuzalu/zulangue (0.8 on release/0.8) and require Rust /// doc-comments instead of inline // comments."
fi

exit "$bad"
