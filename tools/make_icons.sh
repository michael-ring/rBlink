#!/usr/bin/env bash
# Draws the rBlink icon and writes the files in assets/:
#   rBlink-1024.png   master image (macOS icon grid: 824 px rounded square)
#   rBlink.icns       macOS application bundle icon
#   rBlink.ico        Windows executable, shortcut and installer icon
#   rBlink-256.rgba   raw 256x256 RGBA window icon embedded by src/main.rs
# Needs ImageMagick 7 (magick) and, for the .icns, macOS iconutil.
set -euo pipefail
cd "$(dirname "$0")/../assets"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

S=1024
magick -size ${S}x${S} xc:none -fill white -draw "roundrectangle 100,100 924,924 185,185" "$tmp/mask.png"
magick -size 824x824 gradient:'#22344f'-'#0b0e13' -gravity center -background none -extent ${S}x${S} "$tmp/grad.png"
magick "$tmp/grad.png" "$tmp/mask.png" -compose CopyOpacity -composite "$tmp/bg.png"
# The previous frame of the blink, dimmer, and the current one in the accent blue.
magick -size ${S}x${S} xc:none -fill '#0f141bcc' -stroke '#69b7ee90' -strokewidth 26 \
    -draw "roundrectangle 214,236 676,620 40,40" "$tmp/back.png"
magick -size ${S}x${S} xc:none -fill '#0c0f14' -stroke '#69b7ee' -strokewidth 30 \
    -draw "roundrectangle 348,404 810,788 44,44" "$tmp/front.png"
magick -size ${S}x${S} xc:none -fill '#69b7ee' -draw "circle 579,596 579,666" -blur 0x34 "$tmp/glow.png"
magick -size ${S}x${S} xc:none -fill white \
    -draw "polygon 579,500 593,582 675,596 593,610 579,692 565,610 483,596 565,582" \
    -draw "circle 579,596 579,618" \
    -draw "circle 450,478 450,488" -draw "circle 728,470 728,478" \
    -draw "circle 470,720 470,728" -draw "circle 745,718 745,729" \
    -fill '#ffffffb0' -draw "circle 300,320 300,328" -draw "circle 600,300 600,307" \
    -draw "circle 280,540 280,546" "$tmp/stars.png"
magick "$tmp/bg.png" "$tmp/back.png" -composite "$tmp/front.png" -composite \
    "$tmp/glow.png" -composite "$tmp/stars.png" -composite rBlink-1024.png

mkdir "$tmp/rBlink.iconset"
for s in 16 32 128 256 512; do
    magick rBlink-1024.png -resize ${s}x${s} "$tmp/rBlink.iconset/icon_${s}x${s}.png"
    magick rBlink-1024.png -resize $((s * 2))x$((s * 2)) "$tmp/rBlink.iconset/icon_${s}x${s}@2x.png"
done
iconutil -c icns "$tmp/rBlink.iconset" -o rBlink.icns
# Windows and the window icon: the rounded square fills the image.
magick rBlink-1024.png -crop 840x840+92+92 +repage -define icon:auto-resize=256,64,48,32,24,16 rBlink.ico
magick rBlink-1024.png -crop 840x840+92+92 +repage -resize 256x256 -depth 8 RGBA:rBlink-256.rgba
ls -l
