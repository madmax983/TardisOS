#!/usr/bin/env bash
# Creates a blank checkpoint disk image: two slots of zeros and nothing else.
#
#   scripts/make-disk.sh <path>
#
# The kernel requires the header sector of both slots to be zero on a device that was
# never committed to, and reports any other content without a valid checkpoint as damage.
#
# The slot size has one source of truth, crates/tardis-harness/slot-sectors.txt: the
# number of 512-byte sectors in one slot, header sector included. This script and the
# harness (tardis_harness::DEFAULT_SLOT_SECTORS) both read that file. The kernel takes
# the slot size from the capacity its block device reports, which is this file's length.
set -euo pipefail

if [ "$#" -ne 1 ] || [ -z "$1" ]; then
    echo "usage: $0 <path>" >&2
    exit 2
fi

image=$1
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
geometry="$root/crates/tardis-harness/slot-sectors.txt"

slot_sectors=$(tr -d '[:space:]' < "$geometry")
case "$slot_sectors" in
    '' | *[!0-9]* | 0*)
        echo "$0: $geometry must hold one positive decimal number, found '$slot_sectors'" >&2
        exit 1
        ;;
esac

bytes=$((slot_sectors * 2 * 512))
rm -f -- "$image"
truncate -s "$bytes" -- "$image"
echo "$image: 2 slots of $slot_sectors sectors, $bytes bytes of zeros"
