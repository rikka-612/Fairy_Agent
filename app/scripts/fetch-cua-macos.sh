#!/bin/sh
# Run from the source tree. Optional argument: previously downloaded archive.
set -eu
dest="$(cd "$(dirname "$0")/../src-tauri" && pwd)/cua-macos"
version=0.73.7
name="cua-driver-rs-$version-darwin-universal"
if [ "$#" -eq 0 ] && [ -x "$dest/cua-driver" ] && [ -s "$dest/LICENSE" ] && [ -s "$dest/THIRD_PARTY_NOTICES.md" ]; then
  if (cd "$dest" && echo '3bca0ed6c628c17e58d0d4fdb14b9a73defdc573994da4aac02513b80e773b05  cua-driver' | shasum -a 256 -c -); then
    exit 0
  fi
fi
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
if [ "$#" -gt 0 ]; then
  cp "$1" "$tmp/archive"
else
  curl --proto '=https' --proto-redir '=https' --retry 2 -fsSL \
    "https://github.com/trycua/cua/releases/download/cua-driver-rs-v$version/$name.tar.gz" -o "$tmp/archive"
fi
cd "$tmp"
echo 'fddbfc2f633e6d9309bc75ef7fd4211368f4ca732cf0dcaccd5c4d5e49b0551c  archive' | shasum -a 256 -c -
tar -xzf archive "$name/cua-driver" "$name/LICENSE" "$name/THIRD_PARTY_NOTICES.md"
codesign --verify --strict "$name/cua-driver"
mkdir -p "$dest"
install -m 644 "$name/LICENSE" "$name/THIRD_PARTY_NOTICES.md" "$dest/"
install -m 755 "$name/cua-driver" "$dest/cua-driver"
