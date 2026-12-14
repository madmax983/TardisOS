#!/usr/bin/env bash
# Records the demo of Milestone 1 and writes it to docs/demo/milestone-1 (or the
# directory given): a kill, a resume of the newest epoch, then a boot into an older
# retained epoch that commits on from there.
#
#   scripts/build-kernel.sh
#   scripts/record-history-demo.sh [output directory]
#
# The recording itself is made by the harness example `record_history_demo`
# (crates/tardis-harness/examples/record_history_demo.rs): four boots of one disk image,
# each with screendumps of the framebuffer through QMP and a SIGKILL of QEMU at an
# instant taken from the host clock. Boot 3 asks for the oldest epoch the image retains
# through fw_cfg item opt/tardis/resume_epoch. The example fails when a boot does not
# resume what it should, or boot 3's first commit is not one past the newest epoch, or
# boot 4 does not list that commit as a child of the old epoch.
#
# This script then keeps, in the output directory:
#
#   demo.gif                          every screendump in order, cropped to the text,
#                                     with a caption line, a black frame for each kill
#                                     and the RETAIN lines boot 3 printed
#   N-bootB-first.png, N-bootB-last.png  the first and last screendump of each boot,
#                                     converted from PPM unchanged
#   boot1.serial.txt ... boot4.serial.txt  every byte of serial output of the four boots
#   frames.tsv, past.txt, summary.txt what each screendump shows, the epoch boot 3 asked
#                                     for, and the result
#
# Needs the kernel ISO (scripts/build-kernel.sh), qemu-system-x86_64, and python3 with
# Pillow (`pip install pillow`). Every run kills at other instants, so the numbers
# differ from run to run. scripts/record-demo.sh records the Milestone 0 demo.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"
out=${1:-docs/demo/milestone-1}

python3 -c 'import PIL' 2>/dev/null || {
    echo "record-history-demo.sh: python3 with Pillow is needed (pip install pillow)" >&2
    exit 1
}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cargo run --quiet -p tardis-harness --example record_history_demo -- "$work"

mkdir -p "$out"
rm -f "$out"/demo.gif "$out"/[1-8]-boot*.png
cp "$work"/boot[1-4].serial.txt "$work/frames.tsv" "$work/past.txt" "$work/summary.txt" "$out/"

python3 - "$work" "$out" <<'PYTHON'
"""Turns the screendumps of record_history_demo into PNG files and one animated GIF."""
import csv
import re
import sys
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

work, out = Path(sys.argv[1]), Path(sys.argv[2])
with open(work / "frames.tsv", newline="") as table:
    frames = list(csv.DictReader(table, delimiter="\t"))
boots = {boot: [f for f in frames if f["boot"] == boot] for boot in ("1", "2", "3", "4")}
past_epoch, past_counter = (out / "past.txt").read_text().split()

# The key frames, whole and unchanged: the first and the last of each boot.
index = 1
for boot in ("1", "2", "3", "4"):
    for which, frame in (("first", boots[boot][0]), ("last", boots[boot][-1])):
        Image.open(work / frame["file"]).save(out / f"{index}-boot{boot}-{which}.png", optimize=True)
        index += 1


def serial(boot):
    return (out / f"boot{boot}.serial.txt").read_text(errors="replace")


def lines(boot, pattern):
    return re.findall(pattern, serial(boot), flags=re.MULTILINE)


# The animation: the top left corner of the screen, where the kernel's text is, at full
# resolution, over a caption line that this script adds. Captions, kill frames and the
# RETAIN listing are not on the kernel's screen.
CROP = (0, 0, 640, 184)
CAPTION_HEIGHT = 36
font = ImageFont.load_default(size=18)
small = ImageFont.load_default(size=16)


def panel(picture, caption, text=None, highlight=None):
    image = Image.new("RGB", (CROP[2], CROP[3] + CAPTION_HEIGHT), (0, 0, 0))
    draw = ImageDraw.Draw(image)
    if picture is not None:
        image.paste(picture.crop(CROP), (0, 0))
    for row, line in enumerate(text or []):
        colour = (255, 220, 90) if line == highlight else (190, 190, 190)
        draw.text((16, 6 + row * 19), line, font=small, fill=colour)
    draw.rectangle((0, CROP[3], CROP[2], CROP[3] + CAPTION_HEIGHT), fill=(40, 40, 60))
    draw.text((12, CROP[3] + 7), caption, font=font, fill=(255, 255, 255))
    return image


def last_commit(boot):
    return lines(boot, r"^COMMIT \d+ \d+$")[-1]


def resume(boot):
    return lines(boot, r"^RESUME \d+ \d+$")[0]


captions = {
    "1": "boot 1: blank disk, counting",
    "2": f"boot 2: same disk, {resume(2)} (the newest)",
    "3": f"boot 3: asks for epoch {past_epoch}: {resume(3)}",
    "4": f"boot 4: no epoch asked, {resume(4)}",
}
panels, durations = [], []
for boot in ("1", "2", "3", "4"):
    if boot == "3":
        listing = lines(3, r"^RETAIN \d+ \d+ \d+$")
        chosen = next(line for line in listing if line.split()[1] == past_epoch)
        panels.append(panel(None, f"boot 3 lists what the disk retains; it asked for {past_epoch}",
                            ["RETAIN <epoch> <parent> <counter>"] + listing, chosen))
        durations.append(4500)
    if boot == "4":
        listing = lines(4, r"^RETAIN \d+ \d+ \d+$")
        child = next(line for line in listing if line.split()[2] == past_epoch)
        panels.append(panel(None, f"boot 4: epoch {child.split()[1]} has parent {past_epoch}",
                            ["RETAIN <epoch> <parent> <counter>"] + listing, child))
        durations.append(4500)
    first = len(panels)
    for frame in boots[boot]:
        panels.append(panel(Image.open(work / frame["file"]), captions[boot]))
        durations.append(350)
    durations[first] = 2500
    durations[-1] = 1200
    if boot != "4":
        panels.append(panel(None, f"kill -9 of QEMU; last acknowledged: {last_commit(boot)}"))
        durations.append(2500)
durations[-1] = 3000

# One palette for every frame: the colours of the first screendump and of the listing.
listing_palette = Image.new("RGB", (4, 1))
for x, colour in enumerate([(0, 0, 0), (190, 190, 190), (255, 220, 90), (40, 40, 60)]):
    listing_palette.putpixel((x, 0), colour)
combined = Image.new("RGB", (panels[0].width, panels[0].height + 1))
combined.paste(panels[0], (0, 0))
combined.paste(listing_palette, (0, panels[0].height))
palette = combined.quantize(colors=32, dither=Image.Dither.NONE)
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
