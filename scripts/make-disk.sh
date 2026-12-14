#!/usr/bin/env bash
# Creates a blank checkpoint disk image: two slots and an arena, all zeros.
#
#   scripts/make-disk.sh <path>
#
# The kernel reports a device without a valid root as blank only when every sector is
# zero, and as damaged otherwise.
#
# The geometry has one source of truth, two files in crates/tardis-harness:
# slot-sectors.txt (512-byte sectors in one slot, header sector included) and
# arena-sectors.txt (sectors of the arena after slot B: (K + 1) blocks of 8 sectors per
# cell of the task, for the default K = 8). This script, the harness
# (tardis_harness::DEFAULT_GEOMETRY) and the kernel's build.rs read them; build.rs
# checks them against what tardis-epoch requires. The kernel uses slots of the compiled
# size and every sector after them as the arena.
set -euo pipefail

if [ "$#" -ne 1 ] || [ -z "$1" ]; then
    echo "usage: $0 <path>" >&2
    exit 2
fi

image=$1
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)

read_sectors() {
    local file="$root/crates/tardis-harness/$1" value
    value=$(tr -d '[:space:]' < "$file")
    case "$value" in
        '' | *[!0-9]* | 0*)
            echo "$0: $file must hold one positive decimal number, found '$value'" >&2
            exit 1
            ;;
    esac
    echo "$value"
}

slot_sectors=$(read_sectors slot-sectors.txt)
arena_sectors=$(read_sectors arena-sectors.txt)

bytes=$(((slot_sectors * 2 + arena_sectors) * 512))
rm -f -- "$image"
truncate -s "$bytes" -- "$image"
echo "$image: 2 slots of $slot_sectors sectors and an arena of $arena_sectors, $bytes bytes of zeros"
