#!/usr/bin/env bash
# readme-shots.sh — render the README images into assets/screenshots/ from Lyra's sample library
# (no Apple Music account needed). Run `cargo build -p lyra-app` first.
#
# Usage: scripts/readme-shots.sh
#   LYRA_BIN  debug build to render with (default: target/debug/lyra)
#   RAW       folder of finished 2x renders to reuse instead of rendering
#   CHROMIUM  browser that adds the rounded corners and shadows (default: chromium)
#
# Needs chromium and cwebp. terminal.webp is a capture of `lyra-cli --mock tui`: save it as
# $RAW/terminal.png to have it framed too.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
out="$root/assets/screenshots"
bin="${LYRA_BIN:-${CARGO_TARGET_DIR:-$root/target}/debug/lyra}"
chromium="${CHROMIUM:-chromium}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
raw="${RAW:-$work/raw}"

if [ -z "${RAW:-}" ]; then
    mkdir -p "$raw"
    render() {
        echo "render $1"
        "$bin" --scene "$1" --snap "$raw/$1.png" --size "$2" --scale 2 --settle >/dev/null 2>&1
    }
    for scene in home home-light now-playing quality equalizer artist smart-playlist \
        theme-{nord,mocha,rose-pine,latte,gruvbox,solarized}; do
        render "readme-$scene" 1440x900
    done
    render miniplayer-square-controls 340x340
    render miniplayer-square-lyrics 340x580
    render miniplayer-strip-controls 340x84
fi
raw="$(cd "$raw" && pwd)"

# frame NAME HEIGHT BODY: a transparent 1280-point wide image at 2x.
frame() {
    echo "frame $1"
    cat >"$work/$1.html" <<EOF
<!doctype html><meta charset="utf-8"><style>
* { box-sizing: border-box }
body { margin: 0; padding: 22px 40px 56px; width: 1280px; height: $2px; overflow: hidden }
.row { display: flex; gap: 28px }
.grid { display: grid; grid-template-columns: repeat(3, 1fr); gap: 26px }
.win { border-radius: 14px; overflow: hidden; background-repeat: no-repeat;
  box-shadow: 0 0 0 1px rgba(128,128,140,.35), 0 18px 44px rgba(0,0,0,.34), 0 4px 12px rgba(0,0,0,.22) }
.win img { display: block; width: 100% }
</style>$3
EOF
    "$chromium" --headless=new --no-sandbox --hide-scrollbars --allow-file-access-from-files \
        --user-data-dir="$work/profile" --force-device-scale-factor=2 \
        --default-background-color=00000000 --window-size="1280,$2" \
        --screenshot="$work/$1.png" "file://$work/$1.html" >/dev/null 2>&1
    cwebp -quiet -q 90 -alpha_q 100 -m 6 "$work/$1.png" -o "$out/$1.webp"
}

win() { echo "<div class=win style='${2:-}'><img src='file://$raw/$1.png'></div>"; }
# crop NAME WIDTH HEIGHT X Y ZOOM: part of a 1440-point wide window, X and Y in window points.
crop() {
    awk -v n="file://$raw/$1.png" -v w="$2" -v h="$3" -v x="$4" -v y="$5" -v z="$6" 'BEGIN {
        printf "<div class=win style=\"width:%dpx;height:%dpx;background-image:url(%s);", w, h, n
        printf "background-position:%.1fpx %.1fpx;background-size:%.1fpx auto\"></div>", -x*z, -y*z, 1440*z }'
}

frame home-dark 828 "$(win readme-home)"
frame home-light 828 "$(win readme-home-light)"
frame now-playing 828 "$(win readme-now-playing)"
frame artist 828 "$(win readme-artist)"
frame sound 548 "<div class=row>$(crop readme-quality 586 470 759 354 .86)$(crop readme-equalizer 586 470 380 178 .86)</div>"
frame smart-playlist 828 "$(win readme-smart-playlist)"
themes=""
for t in nord mocha rose-pine latte gruvbox solarized; do
    themes+="$(crop "readme-theme-$t" 382 300 0 0 .4444)"
done
frame themes 704 "<div class=grid>$themes</div>"
frame miniplayer 670 "<div class=row style='gap:56px;justify-content:center;align-items:flex-start'>
<div>$(win miniplayer-square-controls 'width:340px;margin-bottom:56px')$(win miniplayer-strip-controls 'width:340px')</div>
$(win miniplayer-square-lyrics 'width:340px')</div>"
if [ -f "$raw/terminal.png" ]; then
    frame terminal 650 "$(win terminal)"
fi
