#!/usr/bin/env bash
# Enforce anti-prompt-rot invariants on AGENTS.md, CLAUDE.md, and scripts/build/prompts/common.md:
#   1. AGENTS.md holds the full rules and CLAUDE.md delegates via @AGENTS.md so both Antigravity and Claude Code read one truth;
#   2. repo-relative paths referenced in AGENTS.md and common.md exist on disk;
#   3. retired split-repo and inline-comment instructions never reappear.
set -euo pipefail
cd "$(dirname "$0")/../../.."

bad=0
fail() {
  echo "[docs] $1" >&2
  echo "  Fix: $2" >&2
  bad=1
}

if [ ! -f CLAUDE.md ] || [ "$(tr -d '[:space:]' < CLAUDE.md)" != "@AGENTS.md" ]; then
  fail "CLAUDE.md missing or diverged from @AGENTS.md" "Write '@AGENTS.md' in CLAUDE.md and keep full rules in AGENTS.md so both Antigravity and Claude Code load them."
fi

if [ ! -f AGENTS.md ] || [ "$(tr -d '[:space:]' < AGENTS.md)" = "@CLAUDE.md" ]; then
  fail "AGENTS.md missing or still delegating to @CLAUDE.md" "Keep full repository rules directly in AGENTS.md."
fi

for doc in AGENTS.md scripts/build/prompts/common.md; do
  [ -f "$doc" ] || { fail "$doc missing" "Restore $doc."; continue; }
  while IFS= read -r rel; do
    clean="${rel%/}"
    if [ ! -e "$clean" ]; then
      fail "$doc references missing path '$rel'" "Update '$rel' in $doc to the current repository path."
    fi
  done < <(perl -ne 'while (/`((?:docs|scripts|ui|core|app|server|log)\/[A-Za-z0-9_.\-\/]+)`/g) { print "$1\n" unless $1 =~ /\*/; }' "$doc")
done

if grep -En 'sibling `zulangue`|The 0\.8 app is in `(~/Zuzalu/|/Users/[^/]+/Zuzalu/)zulangue`|Code comments go in\s*$|short English, about why\.' AGENTS.md scripts/build/prompts/common.md >/dev/null; then
  fail "AGENTS.md or common.md contains retired split-repo or inline-comment prompt text" "Point 0.9 to ~/Zuzalu/zutalk (0.8 on release/0.8) and require Rust /// doc-comments instead of inline // comments."
fi

exit "$bad"
