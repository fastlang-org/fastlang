#!/usr/bin/env bash
set -euo pipefail

version="${1:?usage: package_portable_linux.sh VERSION}"
if [[ ! "$version" =~ ^[0-9A-Za-z][0-9A-Za-z.+~-]*$ ]]; then
  echo "Invalid package version: $version" >&2
  exit 2
fi

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
dist="$repo_root/installer/dist"
compiler="$repo_root/target/release/fast_lang"
setup="$repo_root/installer/gui/target/release/fastlang-setup-linux-x64"
stdlib="$repo_root/src/std"

for required in "$compiler" "$setup" "$stdlib/clib"; do
  if [[ ! -e "$required" ]]; then
    echo "Required release input is missing: $required" >&2
    exit 1
  fi
done

mkdir -p "$dist"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
portable="$work/fastlang"
mkdir -p "$portable/bin" "$portable/lib"
install -m 0755 "$compiler" "$portable/fast"
install -m 0755 "$setup" "$portable/bin/fastlang-setup"
cp -a "$stdlib" "$portable/std"
cp -a "$stdlib/clib" "$portable/clib"
tar -C "$portable" -czf \
  "$dist/FastLang-Setup-${version}-portable-linux-x64.tar.gz" .
