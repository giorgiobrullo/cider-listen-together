#!/bin/bash
# Makes a .deb, a package for Arch and a Flatpak from a release build.
# Usage: package.sh <version> <binary> <output folder>
# No version in the file names, so that releases/latest/download/<name> keeps working.
set -euo pipefail

version=$1
binary=$(realpath "$2")
mkdir -p "$3"
out=$(realpath "$3")
data=$(realpath "$(dirname "$0")")/data
id=io.github.giorgiobrullo.CiderTogether
runtime=${GNOME_RUNTIME:-51}
arch=$(dpkg --print-architecture)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Same files in both, below the given folder
install_files() {
  install -Dm755 "$binary" "$1/bin/cider-together"
  install -Dm644 "$data/$id.desktop" "$1/share/applications/$id.desktop"
  for size in 48 128 256 512; do
    install -Dm644 "$data/icons/$size.png" "$1/share/icons/hicolor/${size}x$size/apps/$id.png"
  done
  mkdir -p "$1/share/metainfo"
  sed "s/@VERSION@/$version/; s/@DATE@/$(date -u +%F)/" "$data/$id.metainfo.xml" \
    > "$1/share/metainfo/$id.metainfo.xml"
}

# .deb, with the libraries the program was linked to as dependencies
install_files "$work/deb/usr"
mkdir -p "$work/debian" "$work/deb/DEBIAN"
printf 'Source: cider-together\n\nPackage: cider-together\nArchitecture: any\n' > "$work/debian/control"
depends=$(cd "$work" && dpkg-shlibdeps -O deb/usr/bin/cider-together | sed 's/^shlibs:Depends=//')
cat > "$work/deb/DEBIAN/control" <<CONTROL
Package: cider-together
Version: $version
Architecture: $arch
Maintainer: Giorgio Brullo <giorgiobrullo@users.noreply.github.com>
Installed-Size: $(du -sk "$work/deb/usr" | cut -f1)
Depends: $depends, adwaita-icon-theme, librsvg2-common, ca-certificates
Section: sound
Priority: optional
Homepage: https://github.com/giorgiobrullo/cider-listen-together
Description: Listen to music together with friends using Cider
 One person hosts a room, others join with a code, and everyone's music
 stays in sync.
CONTROL
dpkg-deb --root-owner-group --build "$work/deb" "$out/cider-together-$arch.deb"

"$(dirname "$0")/package-arch.sh" "$version" "$work/deb/usr" "$out"

# Flatpak
if command -v flatpak > /dev/null; then
  flatpak build-init "$work/flatpak" "$id" org.gnome.Platform org.gnome.Platform "$runtime"
  install_files "$work/flatpak/files"
  # Name, version and icon for flatpak and the software centers
  info="$work/flatpak/files/share/app-info"
  appstreamcli compose --prefix=/ --origin="$id" --components="$id" --result-root="$work/flatpak/files" \
    --data-dir="$info/xmls" --icons-dir="$info/icons/flatpak" "$work/flatpak/files"
  flatpak build-finish "$work/flatpak" --command=cider-together \
    --share=network --share=ipc --device=dri \
    --socket=wayland --socket=fallback-x11
  flatpak build-export "$work/repo" "$work/flatpak"
  flatpak build-bundle "$work/repo" "$out/cider-together-$(uname -m).flatpak" "$id" \
    --runtime-repo=https://flathub.org/repo/flathub.flatpakrepo
fi
