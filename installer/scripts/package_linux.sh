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
tar -C "$portable" -czf "$dist/FastLang-Setup-${version}-portable-linux-x64.tar.gz" .

deb_root="$work/deb"
mkdir -p "$deb_root/DEBIAN" "$deb_root/usr/bin"
install -m 0755 "$setup" "$deb_root/usr/bin/fastlang-setup"
deb_version="${version//-/.}"
cat > "$deb_root/DEBIAN/control" <<EOF
Package: fastlang-setup
Version: $deb_version
Section: devel
Priority: optional
Architecture: amd64
Depends: libc6, libgcc-s1, libstdc++6, libx11-6, libxkbcommon0, libxcb1, libxcursor1, libxi6, libxrandr2, libxinerama1
Maintainer: FastLang contributors
Description: FastLang graphical installer
 Installs the FastLang compiler and standard library.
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
cat > "$rpm_root/SPECS/fastlang-setup.spec" <<EOF
Name: fastlang-setup
Version: $rpm_version
Release: $rpm_release
Summary: FastLang graphical installer
License: MIT
BuildArch: x86_64
Requires: glibc, libgcc, libstdc++, libX11, libxkbcommon, libxcb, libXcursor, libXi, libXrandr, libXinerama

%description
Graphical installer for the FastLang compiler and standard library.

%install
mkdir -p %{buildroot}/usr/bin
install -m 0755 "$setup" %{buildroot}/usr/bin/fastlang-setup

%files
/usr/bin/fastlang-setup
EOF
rpmbuild --define "_topdir $rpm_root" -bb "$rpm_root/SPECS/fastlang-setup.spec" >/dev/null
rpm_file="$(find "$rpm_root/RPMS" -type f -name '*.rpm' -print -quit)"
if [[ -z "$rpm_file" ]]; then
  echo "rpmbuild did not produce an RPM package" >&2
  exit 1
fi
cp "$rpm_file" "$dist/FastLang-Setup-${version}-linux-x64.rpm"
