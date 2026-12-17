#!/usr/bin/env bash
# Automated codebase garden pruner: flags orphaned UI modules, dead internal exports, and suppressed
# Rust dead_code / unused_imports attributes (scripts/build/garden-exempt.json ratchets legacy items downward).
set -euo pipefail
if [ "${ZUTALK_HARNESS_BATCHED:-}" = "1" ]; then
  exit 0
fi
cd "$(dirname "$0")/../../.."

node scripts/build/ui-harness.mjs --check-garden
