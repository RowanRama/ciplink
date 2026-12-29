#!/usr/bin/env bash
# Packs the C library and ciplink-server of one platform into out/ (release.yml, jobs ffi and mac):
#   package-ffi.sh <rust target> <rid> <shared library> [static and import libraries...]
set -euo pipefail
target=$1 rid=$2 shared=$3
shift 2
built="target/$target/release"
name="ciplink-ffi-${GITHUB_REF_NAME}-$rid"
mkdir -p "out/$name/include" "out/$name/lib" "out/runtimes/$rid/native"
cp crates/ciplink-ffi/include/ciplink.h "out/$name/include/"
cp LICENSE "out/$name/"
printf '%s\n' "ciplink $GITHUB_REF_NAME C library. Documentation: https://rowanrama.github.io/ciplink/" \
  "It includes async-opcua (MPL-2.0); its source is at https://github.com/freeopcua/async-opcua and https://crates.io/crates/async-opcua." > "out/$name/README.txt"
for f in "$@"; do cp "$built/$f" "out/$name/lib/"; done
cp "$built/$shared" "out/runtimes/$rid/native/"
server="ciplink-server-${GITHUB_REF_NAME}-$rid"
exe=""
[ "$RUNNER_OS" = Windows ] && exe=.exe
mkdir -p "out/$server"
cp "$built/ciplink-server$exe" crates/ciplink-server/README.md LICENSE "out/$server/"
cd out
for archive in "$name" "$server"; do
  if [ "$RUNNER_OS" = Windows ]; then 7z a "$archive.zip" "$archive" >/dev/null; else tar -czf "$archive.tar.gz" "$archive"; fi
done
