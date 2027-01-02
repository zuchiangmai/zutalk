#!/usr/bin/env bash
# Enforce file line-count caps on Rust sources (<= 1500) and UI TS/TSX sources (<= 1000).
# Legacy oversized files are ratcheted downward in scripts/build/lines-exempt.json; new files
# cannot be added, ceilings cannot be raised, and files shrunk to or below the cap must be removed.
# Tests, generated core/bindings/, ui/lang/ JSON, ui/dev/, and CSS stylesheets are excluded.
set -euo pipefail
cd "$(dirname "$0")/../../.."

node scripts/build/check-lines.mjs "$@"
