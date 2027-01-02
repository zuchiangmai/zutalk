#!/usr/bin/env bash
# Interface screenshot regression on the stand-in bus (light + dark, zh-Hans).
# Usage:
#   bash scripts/build/visual.sh                 # compare all pages against baseline
#   bash scripts/build/visual.sh --update        # write/update baseline pictures
#   bash scripts/build/visual.sh --if-available  # skip cleanly when Chromium is absent (CI / check.sh)
set -euo pipefail
cd "$(dirname "$0")/../.."

update=0
if_available=0
extra=()
for arg in "$@"; do
  case "$arg" in
    --update|-u) update=1 ;;
    --if-available) if_available=1 ;;
    *) extra+=("$arg") ;;
  esac
done

if [ ! -d ui/node_modules/@playwright/test ]; then
  if [ "$if_available" = "1" ]; then
    echo "visual: skipped (@playwright/test is not installed in ui/node_modules)"
    exit 0
  fi
  echo "visual: @playwright/test is not installed in ui/node_modules" >&2
  echo "  Fix: run 'npm --prefix ui install' and 'npx --prefix ui playwright install chromium'" >&2
  exit 1
fi

browser_path=$(cd ui && node -e "import('@playwright/test').then(m => process.stdout.write(m.chromium.executablePath()))")
if [ -z "$browser_path" ] || [ ! -x "$browser_path" ]; then
  if [ "$if_available" = "1" ]; then
    echo "visual: skipped (Playwright Chromium binary not found at ${browser_path:-<unknown>})"
    exit 0
  fi
  echo "visual: Playwright Chromium binary not found at ${browser_path:-<unknown>}" >&2
  echo "  Fix: run 'npx --prefix ui playwright install chromium'" >&2
  exit 1
fi

args=(--config tests/visual/playwright.config.ts)
if [ "$update" = "1" ]; then
  args+=(--update-snapshots=all)
fi
if [ "${#extra[@]}" -gt 0 ]; then
  args+=("${extra[@]}")
  whole=0
else
  whole=1
fi

cd ui
ZUTALK_VISUAL_WHOLE="$whole" exec ./node_modules/.bin/playwright test "${args[@]}"
