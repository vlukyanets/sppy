#!/bin/bash
# update.sh <package folder> <version>: point an AUR package at a released version of sppy.
# Changes PKGBUILD and .SRCINFO in the folder, commits nothing. Needs Arch's pacman-contrib,
# and does not run as root (makepkg refuses).
set -euo pipefail

cd "$1"
version=$2
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "not a released version: $version" >&2; exit 1; }
current=$(sed -n 's/^pkgver=//p' PKGBUILD)
case $(vercmp "$version" "$current") in
  0) echo "${PWD##*/}: already at $version"; exit 0 ;;
  -1) echo "${PWD##*/}: has $current, newer than $version" >&2; exit 1 ;;
esac

sed -i -e "s/^pkgver=.*/pkgver=$version/" -e 's/^pkgrel=.*/pkgrel=1/' PKGBUILD
updpkgsums
makepkg --printsrcinfo > .SRCINFO
echo "${PWD##*/}: $current -> $version"
