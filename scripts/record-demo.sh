#!/usr/bin/env bash
# Records the demo of Milestone 0 and writes it to docs/demo (or the directory given).
#
#   scripts/build-kernel.sh
#   scripts/record-demo.sh [output directory]
#
# The recording itself is made by the harness example `record_demo`
# (crates/tardis-harness/examples/record_demo.rs): it boots the kernel on a blank
# checkpoint disk, takes screendumps of the framebuffer through QMP, sends SIGKILL to
# QEMU at an instant taken from the host clock, boots the same disk image again and takes
# screendumps again. It fails when the second boot does not resume at or after the last
# acknowledged commit.
#
# This script then keeps, in the output directory:
#
#   demo.gif                         every screendump in order, cropped to the text
#   1-boot1-first.png ...            four whole screendumps, converted from PPM unchanged
#   boot1.serial.txt, boot2.serial.txt  every byte of serial output of the two boots
#   frames.tsv, summary.txt          what each screendump shows, and the result
#
# Needs the kernel ISO (scripts/build-kernel.sh), qemu-system-x86_64, and python3 with
# Pillow (`pip install pillow`) for the conversion. Every run kills at another instant,
# so the numbers differ from run to run.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"
out=${1:-docs/demo}

python3 -c 'import PIL' 2>/dev/null || {
    echo "record-demo.sh: python3 with Pillow is needed (pip install pillow)" >&2
    exit 1
}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cargo run --quiet -p tardis-harness --example record_demo -- "$work"

mkdir -p "$out"
rm -f "$out"/demo.gif "$out"/[1-4]-boot*.png
cp "$work/boot1.serial.txt" "$work/boot2.serial.txt" "$work/frames.tsv" "$work/summary.txt" "$out/"

python3 - "$work" "$out" <<'PYTHON'
"""Turns the screendumps of record_demo into four PNG files and one animated GIF."""
import csv
import re
import sys
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

work, out = Path(sys.argv[1]), Path(sys.argv[2])
with open(work / "frames.tsv", newline="") as table:
    frames = list(csv.DictReader(table, delimiter="\t"))
boots = {boot: [f for f in frames if f["boot"] == boot] for boot in ("1", "2")}

# The key frames, whole and unchanged.
keys = [
    ("1-boot1-first.png", boots["1"][0]),
    ("2-boot1-last-before-kill.png", boots["1"][-1]),
    ("3-boot2-first-after-kill.png", boots["2"][0]),
    ("4-boot2-last.png", boots["2"][-1]),
]
for name, frame in keys:
    Image.open(work / frame["file"]).save(out / name, optimize=True)

# The animation: the top left corner of the screen, where the kernel's text is, at full
# resolution, over a caption line that this script adds. The caption is not on the
# kernel's screen.
CROP = (0, 0, 640, 184)
CAPTION_HEIGHT = 36
font = ImageFont.load_default(size=18)


def last_line(name, pattern):
    text = (out / name).read_text(errors="replace")
    return re.findall(pattern, text, flags=re.MULTILINE)[-1]


last_commit = last_line("boot1.serial.txt", r"^COMMIT \d+ \d+$")
resume = last_line("boot2.serial.txt", r"^RESUME \d+ \d+$")


def panel(picture, caption):
    image = Image.new("RGB", (CROP[2], CROP[3] + CAPTION_HEIGHT), (0, 0, 0))
    if picture is not None:
        image.paste(picture.crop(CROP), (0, 0))
    draw = ImageDraw.Draw(image)
    draw.rectangle((0, CROP[3], CROP[2], CROP[3] + CAPTION_HEIGHT), fill=(40, 40, 60))
    draw.text((12, CROP[3] + 7), caption, font=font, fill=(255, 255, 255))
    return image


panels, durations = [], []
for frame in boots["1"]:
    panels.append(panel(Image.open(work / frame["file"]), "boot 1: blank disk, counting"))
    durations.append(350)
durations[0] = 1500
durations[-1] = 1200
panels.append(panel(None, f"kill -9 of QEMU; last acknowledged: {last_commit}"))
durations.append(3000)
for frame in boots["2"]:
    panels.append(panel(Image.open(work / frame["file"]), f"boot 2: same disk image, {resume}"))
    durations.append(350)
durations[len(boots["1"]) + 1] = 2500
durations[-1] = 3000

palette = panels[0].quantize(colors=16, dither=Image.Dither.NONE)
indexed = [p.quantize(palette=palette, dither=Image.Dither.NONE) for p in panels]
indexed[0].save(
    out / "demo.gif",
    save_all=True,
    append_images=indexed[1:],
    duration=durations,
    loop=0,
    optimize=False,
)
print(f"{out}/demo.gif: {len(panels)} frames, {(out / 'demo.gif').stat().st_size} bytes")
PYTHON

cat "$out/summary.txt"
