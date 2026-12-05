#!/bin/zsh
# Render resources/icon/ferrite.svg to every macOS icon size and build resources/AppIcon.icns.
set -euo pipefail
cd "${0:A:h}/.."
SVG=resources/icon/ferrite.svg
SET=$(mktemp -d)/AppIcon.iconset
mkdir -p "$SET"
for size in 16 32 128 256 512; do
  rsvg-convert -w $size -h $size "$SVG" -o "$SET/icon_${size}x${size}.png"
  rsvg-convert -w $((size * 2)) -h $((size * 2)) "$SVG" -o "$SET/icon_${size}x${size}@2x.png"
done
iconutil -c icns "$SET" -o resources/AppIcon.icns
cp "$SET/icon_512x512.png" resources/icon/preview-512.png
echo resources/AppIcon.icns
