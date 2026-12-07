#!/usr/bin/env bash
# Builds the TardisOS kernel and a bootable BIOS ISO with Limine.
#
#   scripts/build-kernel.sh                      default build
#   TARDIS_N=2000000 scripts/build-kernel.sh     another checkpoint interval (machine steps)
#   scripts/build-kernel.sh --features timer-probe  extra arguments go to `cargo build`
#
# Output: ${CARGO_TARGET_DIR:-target}/tardis/tardis.iso
#
# Needs `xorriso`, the `limine` host tool on PATH, and the Limine BIOS binaries
# (limine-bios.sys, limine-bios-cd.bin). Their directory is taken from LIMINE_DIR, else
# from `limine --print-datadir`, else /home/user/limine-bootloader/limine. The binaries
# come from the v8.x-binary branch of https://github.com/limine-bootloader/limine.
set -euo pipefail

cd "$(dirname "$0")/.."

fail() {
    echo "build-kernel.sh: $1" >&2
    exit 1
}

command -v xorriso >/dev/null || fail "xorriso is not installed"
command -v limine >/dev/null || fail "the limine host tool is not on PATH"

limine_dir=""
for candidate in "${LIMINE_DIR:-}" "$(limine --print-datadir 2>/dev/null || true)" \
    /home/user/limine-bootloader/limine; do
    if [ -n "$candidate" ] && [ -f "$candidate/limine-bios.sys" ] \
        && [ -f "$candidate/limine-bios-cd.bin" ]; then
        limine_dir=$candidate
        break
    fi
done
[ -n "$limine_dir" ] || fail "limine-bios.sys and limine-bios-cd.bin not found; set LIMINE_DIR"

target_dir=${CARGO_TARGET_DIR:-target}
cargo build -p tardis-kernel --target x86_64-unknown-none --release "$@"
kernel=$target_dir/x86_64-unknown-none/release/tardis-kernel
[ -f "$kernel" ] || fail "kernel not found at $kernel"

out=$target_dir/tardis
root=$out/iso_root
rm -rf "$root"
mkdir -p "$root/boot/limine"
cp "$kernel" "$root/boot/tardis-kernel"
cp crates/tardis-kernel/limine.conf "$root/boot/limine/limine.conf"
cp "$limine_dir/limine-bios.sys" "$limine_dir/limine-bios-cd.bin" "$root/boot/limine/"

# A fixed timestamp keeps the ISO byte-identical for identical inputs.
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-1767225600}
find "$root" -exec touch -h -d "@$SOURCE_DATE_EPOCH" {} +

# The ISO is written under a temporary name and renamed, so that a test running in
# parallel never boots a half-written image.
tmp=$out/tardis.iso.tmp.$$
trap 'rm -f "$tmp"' EXIT
xorriso -as mkisofs -quiet -R -r -J \
    -b boot/limine/limine-bios-cd.bin -no-emul-boot -boot-load-size 4 -boot-info-table \
    "$root" -o "$tmp"
# Makes the image bootable from a hard disk or USB stick as well as from a CD drive.
log=$(limine bios-install "$tmp" 2>&1) || fail "limine bios-install failed: $log"
mv "$tmp" "$out/tardis.iso"
trap - EXIT
echo "$out/tardis.iso"
