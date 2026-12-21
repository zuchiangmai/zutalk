#!/usr/bin/env bash
set -euo pipefail
out=${1:?usage: build.sh output-directory}
mkdir -p "$out"
root=$(cd "$(dirname "$0")" && pwd)
xcrun --sdk macosx clang++ -std=c++20 -O3 -Wall -Wextra -Werror -fobjc-arc \
    -arch arm64 -mmacosx-version-min=14.0 -framework Foundation -framework Metal \
    "$root/main.mm" -o "$out/zutalk-title"
