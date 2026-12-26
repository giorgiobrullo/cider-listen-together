#!/bin/bash
# Makes a package for Arch Linux, for `pacman -U`. Called by package.sh.
# Usage: package-arch.sh <version> <usr folder> <output folder>
set -euo pipefail

version=$1
out=$(realpath "$3")
arch=$(uname -m)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cp -r "$2" "$work/usr"
cat > "$work/.PKGINFO" <<INFO
pkgname = cider-together
pkgbase = cider-together
pkgver = $version-1
pkgdesc = Listen to music together with friends using Cider
url = https://github.com/giorgiobrullo/cider-listen-together
builddate = $(date +%s)
packager = Giorgio Brullo <giorgiobrullo@users.noreply.github.com>
size = $(du -sb "$work/usr" | cut -f1)
arch = $arch
license = LicenseRef-proprietary
depend = gtk4
depend = libadwaita
depend = openssl
depend = gcc-libs
depend = ca-certificates
depend = hicolor-icon-theme
INFO
cd "$work"
bsdtar --uid 0 --gid 0 --format=mtree --options='!all,use-set,type,uid,gid,mode,time,size,sha256,link' \
  -czf .MTREE .PKGINFO usr
bsdtar --uid 0 --gid 0 -cf - .PKGINFO .MTREE usr \
  | zstd -q -f -o "$out/cider-together-$version-1-$arch.pkg.tar.zst"
