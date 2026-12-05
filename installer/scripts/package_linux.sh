#!/usr/bin/env bash
set -euo pipefail

version="${1:?usage: package_linux.sh VERSION}"
if [[ ! "$version" =~ ^[0-9A-Za-z][0-9A-Za-z.+~-]*$ ]]; then
  echo "Invalid package version: $version" >&2
  exit 2
fi

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
dist="$repo_root/installer/dist"
compiler="$repo_root/target/release/fast_lang"
stdlib="$repo_root/src/std"

for required in "$compiler" "$stdlib/clib"; do
  if [[ ! -e "$required" ]]; then
    echo "Required release input is missing: $required" >&2
    exit 1
  fi
done

mkdir -p "$dist"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

deb_root="$work/deb"
mkdir -p "$deb_root/DEBIAN" "$deb_root/usr/bin" "$deb_root/usr/share/fastlang"
install -m 0755 "$compiler" "$deb_root/usr/bin/fast"
cp -a "$stdlib" "$deb_root/usr/share/fastlang/std"
deb_version="${version//-/.}"
cat > "$deb_root/DEBIAN/control" <<EOF
Package: fastlang
Version: $deb_version
Section: devel
Priority: optional
Architecture: amd64
Depends: libc6, libgcc-s1, libstdc++6
Maintainer: FastLang contributors
Description: FastLang command-line compiler
 Headless compiler and standard library.
EOF
dpkg-deb --build --root-owner-group "$deb_root" \
  "$dist/FastLang-Setup-${version}-linux-x64.deb" >/dev/null

rpm_root="$work/rpmbuild"
mkdir -p "$rpm_root"/{BUILD,BUILDROOT,RPMS,SOURCES,SPECS,SRPMS}
rpm_version="${version%%-*}"
rpm_release="${version#"$rpm_version"}"
rpm_release="${rpm_release#-}"
if [[ "$rpm_release" == "$version" ]]; then
  rpm_release="1"
elif [[ -z "$rpm_release" ]]; then
  rpm_release="1"
fi
cat > "$rpm_root/SPECS/fastlang.spec" <<EOF
Name: fastlang
Version: $rpm_version
Release: $rpm_release
Summary: FastLang command-line compiler
License: MIT
BuildArch: x86_64
Requires: glibc, libgcc, libstdc++

%description
Headless compiler and standard library for FastLang.

%install
mkdir -p %{buildroot}/usr/bin %{buildroot}/usr/share/fastlang
install -m 0755 "$compiler" %{buildroot}/usr/bin/fast
cp -a "$stdlib" %{buildroot}/usr/share/fastlang/std

%files
/usr/bin/fast
/usr/share/fastlang/std
EOF
rpmbuild --define "_topdir $rpm_root" -bb "$rpm_root/SPECS/fastlang.spec" >/dev/null
rpm_file="$(find "$rpm_root/RPMS" -type f -name '*.rpm' -print -quit)"
if [[ -z "$rpm_file" ]]; then
  echo "rpmbuild did not produce an RPM package" >&2
  exit 1
fi
cp "$rpm_file" "$dist/FastLang-Setup-${version}-linux-x64.rpm"
