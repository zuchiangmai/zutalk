#!/usr/bin/env bash
# Enforce React 19 dsh architecture boundaries in ui/ via OXC AST (P3.md §3.2, DECISIONS.md #1).
set -euo pipefail
cd "$(dirname "$0")/../../.."

node scripts/build/ui-harness.mjs --check-ui
