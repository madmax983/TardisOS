# The recorded demo of Milestone 1: a kill, a resume, and a boot into the past

![Four boots of one disk: counting, a kill, a resume, a boot into epoch 15, and its child](demo.gif)

Recorded 2026-12-14 with `scripts/record-history-demo.sh`, QEMU 8.2.2, the default kernel
(N = 10,000,000 instructions between checkpoints, K = 8 retained epochs). The files next
to this one are as the script wrote them. The Milestone 0 demo is one directory up and
was not recorded again.

## What happened

Four boots of one disk image. Each was ended with `SIGKILL` of QEMU at an instant taken
from the host clock.

1. **Boot 1**, on a blank disk: `NO VALID CHECKPOINT`, `# DISK BLANK`, the task counts
   from 0 and commits about every ten counts. It was killed after `COMMIT 16 152`, so
   epochs 1 to 8 had already aged out of the window of eight.
2. **Boot 2**, the same image, no epoch named: `RESUME 16 152`, the newest epoch, then
   the eight `RETAIN` lines of epochs 9 to 16. The screen shows `EPOCH: 16`,
   `COUNTER: 152` and counts on. Killed after `COMMIT 22 209`.
3. **Boot 3**, the same image, asking for the oldest epoch it retains
   (`-fw_cfg name=opt/tardis/resume_epoch,string=15`):

   ```text
   # FWCFG opt/tardis/resume_epoch=15
   RESUME 15 142
   # RESUMED epoch 15 (parent 14) of 8 retained, the newest 22: 37 cells, ...
   RETAIN 15 14 142
   ...
   RETAIN 22 21 209
   # TASK resumes at epoch 15, counter 142; ..., the next is epoch 23
   TICK 143
   ...
   COMMIT 23 152
   # DELTA epoch 23 parent 15: 3 of 37 cells written
   ```

   The counter comes back at 142, the value boot 1 committed as epoch 15, and the
   screen shows `EPOCH: 15`, `COUNTER: 142`. The first commit is epoch 23, one past the
   newest on the device, never 16 again. It holds counter 152, the same count epoch 16
   held, because the task is deterministic. Killed after `COMMIT 26 180`.
4. **Boot 4**, the same image, no epoch named: `RESUME 26 180`, the newest epoch, which
   boot 3 made. Its listing shows the branch: `RETAIN 22 21 209` (boot 2's last epoch,
   still retained), then `RETAIN 23 15 152`, the first epoch of boot 3 with epoch 15 as
   its parent. Killed after `COMMIT 39 304`.

## The files

| File | What it shows |
|---|---|
| `demo.gif` | All 28 screendumps in order (10, 7, 3 and 8 of the four boots), a black frame for each kill, and before boots 3 and 4 a frame with the `RETAIN` lines that boot printed, the epoch asked for (boot 3) and its child (boot 4) in yellow. Each screendump frame is the top left 640 by 184 pixels of the 1280 by 800 screen, unscaled. The grey caption line, the kill frames and the listing frames are added by the script and are not on the kernel's screen. The animation is slower than the run: the screendumps were taken 70 ms apart |
| `1-boot1-first.png` | Boot 1 at its first `TICK`: `EPOCH: 0`, `COUNTER: 0` |
| `2-boot1-last.png` | The last screendump of boot 1: `EPOCH: 16`, `COUNTER: 152` |
| `3-boot2-first.png` | The first screendump of boot 2: `EPOCH: 16`, `COUNTER: 152`, the values of its `RESUME` line |
| `4-boot2-last.png` | The last screendump of boot 2: `EPOCH: 22`, `COUNTER: 209` |
| `5-boot3-first.png` | The first screendump of boot 3: `EPOCH: 15`, `COUNTER: 142`, the epoch it asked for |
| `6-boot3-last.png` | The last screendump of boot 3: `EPOCH: 26`, `COUNTER: 180` |
| `7-boot4-first.png` | The first screendump of boot 4: `EPOCH: 26`, `COUNTER: 180` |
| `8-boot4-last.png` | The last screendump of boot 4: `EPOCH: 38`, `COUNTER: 295` |
| `boot1.serial.txt` ... `boot4.serial.txt` | Every byte of serial output of the four boots |
| `frames.tsv` | One line per screendump: when it was taken, the epoch and the counter read back from the picture, and the last serial line the recorder had read by then |
| `past.txt` | The epoch boot 3 asked for and the counter it resumed: `15 142` |
| `summary.txt` | The recorder's own result |

The PNG files are whole screendumps, converted from QEMU's PPM without any other change.
The numbers in `frames.tsv` are read from the pixels with the kernel's font
(`tardis_harness::screen`), not copied from the serial line. Pictures are taken from a
boot's first `TICK` on, because the kernel draws its first screen after the `RETAIN`
lines. The screen changes only at a commit, so a picture can show a state a few commits
older than the last serial line.

## What the recorder checks

`crates/tardis-harness/examples/record_history_demo.rs` fails, and writes no
`summary.txt`, unless:

- boot 1 starts fresh;
- boots 2 and 4 resume at or after the last `COMMIT` of the boot before, with the counter
  that epoch's `COMMIT` announced, their newest `RETAIN` line is the resumed epoch, and no
  picture shows an earlier state;
- boot 3 resumes exactly the epoch it asked for with the counter its `COMMIT` announced,
  lists it, and its first `COMMIT` is one past the newest epoch it listed; no picture
  shows a state other than that epoch or one after the newest;
- boot 4 lists boot 3's first epoch with the asked-for epoch as its parent.

## Reproduce

```sh
scripts/build-kernel.sh
scripts/record-history-demo.sh     # writes docs/demo/milestone-1; or name another directory
```

It needs `qemu-system-x86_64` and `python3` with Pillow. Every run kills at other
instants, so the epochs and counters differ from run to run. Boot 3 is killed within
20 ms of its fourth commit, so that it makes fewer than K commits and boot 4 still
lists its first epoch.

The same properties are tests under QEMU: `history::boot_into_the_past`,
`history::retained_epochs_are_listed` and `kill::anywhere` in
`crates/tardis-harness/tests/qemu`.
