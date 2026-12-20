#!/bin/zsh
set -eu
cd -- "$(dirname "$0")"
name='CopiaGo传文件.shortcut'
src="unsigned/$name"
/usr/bin/shasum -a 256 -c SHA256SUMS
/usr/bin/plutil -lint "$src"
out="$(/usr/bin/mktemp -d "$PWD/signed-XXXXXXXX")/$name"
/usr/bin/shortcuts sign --mode anyone --input "$src" --output "$out"
[[ "$(/usr/bin/head -c 4 "$out")" == AEA1 ]] || exit 1
/usr/bin/shasum -a 256 "$out"
# Import remains an explicit action in Shortcuts. Do not replace an existing shortcut here.
if [[ "${1:-}" != "--no-open" ]]; then
  /usr/bin/open "$out"
fi
