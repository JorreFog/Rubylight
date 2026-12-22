#!/bin/bash
# Builds the rubylight package from the committed state of this checkout.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); root=$(cd "$here/../.." && pwd)
version=$(sed -n 's/^pkgver=//p' "$here/PKGBUILD"); work=${1:-$here/work}
[[ -z $(git -C "$root" status --porcelain) ]] || echo "warning: uncommitted changes are not in the package" >&2
mkdir -p "$work"; cp "$here/PKGBUILD" "$here/rubylight.install" "$work/"
git -C "$root" archive --prefix="rubylight-$version/" -o "$work/rubylight-$version.tar.gz" HEAD
cd "$work" && makepkg --syncdeps --force "${@:2}"
