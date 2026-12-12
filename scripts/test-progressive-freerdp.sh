#!/usr/bin/env bash
# Headless codec interop. On Ubuntu 24.04 install freerdp3-dev and pkg-config.
set -euo pipefail
cd "$(dirname "$0")/.."
fixtures=$(mktemp -d)
trap 'rm -rf "$fixtures"' EXIT

if pkg-config --exists freerdp3; then
    major=3
elif pkg-config --exists freerdp2; then
    major=2
else
    echo "Install FreeRDP development headers and pkg-config" >&2
    exit 1
fi
echo "FreeRDP $(pkg-config --modversion "freerdp$major")"
read -r -a flags <<< "$(pkg-config --cflags --libs "freerdp$major")"
cc -std=gnu11 -Wall -Wextra -DFREERDP_MAJOR="$major" scripts/test-progressive-freerdp.c \
    -o "$fixtures/decode" "${flags[@]}"

MACRDP_PROGRESSIVE_FIXTURES="$fixtures" cargo test --locked \
    progressive::tests::synthetic_ui_payload_sizes -- --exact --nocapture
(cd "$fixtures" && ./decode)
