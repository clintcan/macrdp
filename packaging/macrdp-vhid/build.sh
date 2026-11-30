#!/bin/bash
# Builds macrdp-vhid, the virtual keyboard and mouse helper for
# `macrdp --login-window`, on a Mac with the Command Line Tools. Fetches the
# Karabiner-DriverKit-VirtualHIDDevice client headers (pqrs-org, public
# domain) at a pinned commit (driver 8.9.0, client protocol 7).
set -euo pipefail
commit=a6c894ee08af4a4d3502ff73377cd22f0f058655
here="$(cd "$(dirname "$0")" && pwd)"
kvhid="$here/kvhid"
if [ ! -d "$kvhid/.git" ]; then
  git clone https://github.com/pqrs-org/Karabiner-DriverKit-VirtualHIDDevice.git "$kvhid"
fi
git -C "$kvhid" fetch --depth 1 origin "$commit"
git -C "$kvhid" checkout --quiet "$commit"
mkdir -p "$here/build"
clang++ -std=c++23 -O2 -Wall -Werror \
  -isystem "$kvhid/vendor/vendor/include" -isystem "$kvhid/include" \
  -c "$here/src/macrdp-vhid.cpp" -o "$here/build/vhid.o"
clang -O2 -Wall -Werror -fno-objc-arc \
  -isystem "$kvhid/vendor/vendor/include" \
  -c "$kvhid/vendor/vendor/src/pqrs/osx/autorelease_pool/PQRSOSXAutoreleasePoolImpl.m" \
  -o "$here/build/autorelease_pool.o"
clang++ "$here/build/vhid.o" "$here/build/autorelease_pool.o" \
  -framework Foundation -framework IOKit -framework CoreFoundation \
  -o "$here/build/macrdp-vhid"
# Ad-hoc by default. Pass a signing identity (e.g. macrdp-dev) as $1 to sign
# with a certificate instead.
codesign -s "${1:--}" -f "$here/build/macrdp-vhid"
echo "built $here/build/macrdp-vhid"
