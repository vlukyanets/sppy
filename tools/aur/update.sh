#!/bin/bash
# update.sh <package folder> <version>: point an AUR package at a released version of sppy.
# A new version starts at pkgrel 1. The same version changes only if its source archive did
# (the tag was made again): it gets the new checksum and the next pkgrel.
# Changes PKGBUILD and .SRCINFO in the folder, commits nothing. Needs Arch's pacman-contrib,
# and does not run as root (makepkg refuses).
set -euo pipefail

cd "$1"
version=$2
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "not a released version: $version" >&2; exit 1; }
current=$(sed -n 's/^pkgver=//p' PKGBUILD)
release=$(sed -n 's/^pkgrel=//p' PKGBUILD)
case $(vercmp "$version" "$current") in
  -1) echo "${PWD##*/}: has $current, newer than $version" >&2; exit 1 ;;
  0)
    before=$(sha256sum PKGBUILD)
    updpkgsums
    if [ "$(sha256sum PKGBUILD)" = "$before" ]; then
      echo "${PWD##*/}: already at $version-$release"
      exit 0
    fi
    next=$((${release%%.*} + 1))
    sed -i "s/^pkgrel=.*/pkgrel=$next/" PKGBUILD
    ;;
  *)
    next=1
    sed -i -e "s/^pkgver=.*/pkgver=$version/" -e "s/^pkgrel=.*/pkgrel=$next/" PKGBUILD
    updpkgsums
    ;;
esac
makepkg --printsrcinfo > .SRCINFO
echo "${PWD##*/}: $current-$release -> $version-$next"
