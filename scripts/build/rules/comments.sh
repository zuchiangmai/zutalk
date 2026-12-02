#!/usr/bin/env bash
# Enforce zero new implementation comments across Rust and UI sources (scripts/build/comments-exempt.json
# ratchets legacy inline comments monotonically downward; ///, //!, and exported /** */ JSDoc stay allowed).
set -euo pipefail
cd "$(dirname "$0")/../../.."

node scripts/build/ui-harness.mjs --check-comments
