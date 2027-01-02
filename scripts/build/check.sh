#!/usr/bin/env bash
# The gate every task passes before it is committed. A task may add checks here (the rules
# section is where PLAN.md's lints go once the code obeys them); it may not remove one without
# the owner.
set -euo pipefail
cd "$(dirname "$0")/../.."

step() { printf '\n== %s\n' "$*"; }

step "rustfmt"
cargo fmt --all -- --check

step "clippy"
cargo clippy --workspace --all-targets --quiet -- -D warnings

step "rules"
# Added by the tasks that make them hold, e.g. no `unbounded_channel` (CLAUDE.md Rules).
echo "-- scripts/build/ui-harness.mjs --check-all"
node scripts/build/ui-harness.mjs --check-all
for rule in scripts/build/rules/*.sh; do
  [ -e "$rule" ] || continue
  echo "-- $rule"
  ZUTALK_HARNESS_BATCHED=1 bash "$rule"
done

step "cargo test"
log=$(mktemp)
if cargo nextest --version >/dev/null 2>&1; then
  if ! cargo nextest run --workspace --cargo-quiet >"$log" 2>&1; then
    awk '!/^[[:space:]]*(PASS|SKIP) \[/ { print; if (++n >= 120) exit }' "$log"
    rm -f "$log"
    exit 1
  fi
  perl -pe 's/\e\[[0-9;]*m//g' "$log" | awk '/Summary \[/ { sub(/^[[:space:]]+/, ""); line = $0 } END { if (line != "") print line }'
else
  if ! cargo test --workspace --lib --bins --tests --quiet >"$log" 2>&1; then
    awk '
      /^(test result|error|failures:|---- )|FAILED/ { print; if (++n >= 120) exit; next }
      /panicked/ { p = 6 }
      p > 0 { print; p--; if (++n >= 120) exit }
    ' "$log"
    rm -f "$log"
    exit 1
  fi
  perl -ne 'if (/test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored; \d+ measured; 0 filtered out/) {
    $passed += $1; $failed += $2; $ignored += $3; $suites++
  } END {
    die "missing cargo test summary\n" unless $suites;
    print "passed $passed, failed $failed, ignored $ignored\n"
  }' "$log"
fi
rm -f "$log"

step "ui"
if [ -f ui/package.json ]; then
  (cd ui && npm run --silent check && npm test --silent)
fi

step "visual"
if [ -f scripts/build/visual.sh ]; then
  bash scripts/build/visual.sh --if-available
fi

echo
echo "check: all green"
