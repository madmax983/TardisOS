# The recorded demo: the counter survives a pulled plug

![The counter on the framebuffer, a kill, and the counter going on](demo.gif)

Recorded 2026-12-07 with `scripts/record-demo.sh`, QEMU 8.2.2, the default kernel
(N = 10,000,000 instructions between checkpoints). The files next to this one are as the
script wrote them.

## What happened

1. **Boot 1**, on a blank checkpoint disk. The kernel prints `NO VALID CHECKPOINT`, the
   task counts from 0, and the kernel commits a checkpoint every N instructions. The
   screen shows the epoch and the counter of the last acknowledged commit.
2. **The pulled plug.** QEMU got `SIGKILL` 1,825 ms after it was started, at an instant
   taken from the host clock. The last line of its kind the kernel had printed was
   `COMMIT 42 399`. Whatever the task counted after that commit was not committed
   and is lost, which is the bounded loss of the design; boot 2 counts it again.
3. **Boot 2**, on the same disk image. The kernel prints

   ```text
   RESUME 42 399
   # RESUMED from slot B: 6 cells, rip=0xffffffffd0000054 rsp=0xffffffffd0005ff0
   # TASK resumes at epoch 42, counter 399; a checkpoint every 10000000 steps
   TICK 400
   ```

   and the screen shows `EPOCH: 42`, `COUNTER: 399`, then counts on. The counter never
   shows 0 again. This boot was killed too, after `COMMIT 94 895`.

## The files

| File | What it shows |
|---|---|
| `demo.gif` | All 27 screendumps in order, 12 of boot 1 and 15 of boot 2, with one black frame for the kill between them. Each frame is the top left 640 by 184 pixels of the 1280 by 800 screen, unscaled. The grey caption line under it is added by the script and is not on the kernel's screen. The animation is slower than the run: the screendumps were taken 70 ms apart |
| `1-boot1-first.png` | Boot 1 right after the boot report: `EPOCH: 0`, `COUNTER: 0` |
| `2-boot1-last-before-kill.png` | The last screendump of boot 1, 70 ms before the kill: `EPOCH: 38`, `COUNTER: 361`. Four more commits were acknowledged on the serial line before the kill |
| `3-boot2-first-after-kill.png` | The first screendump of boot 2: `EPOCH: 42`, `COUNTER: 399`, the values of the `RESUME` line and of the last `COMMIT` of boot 1 |
| `4-boot2-last.png` | The last screendump of boot 2: `EPOCH: 91`, `COUNTER: 866` |
| `boot1.serial.txt`, `boot2.serial.txt` | Every byte of serial output of the two boots. Boot 1 ends with `COMMIT 42 399`; boot 2 has `RESUME 42 399` on line 6 |
| `frames.tsv` | One line per screendump: when it was taken, the epoch and the counter read back from the picture, and the last serial line the recorder had read by then |
| `summary.txt` | The recorder's own result |

The four PNG files are whole screendumps, converted from QEMU's PPM without any other
change. The numbers in `frames.tsv` are read from the pixels with the kernel's font
(`tardis_harness::screen`), not copied from the serial line.

The screen changes only at a commit, so it steps by about ten counts every N
instructions. A screendump can show a state a few commits older than the last serial
line: the pictures are taken on a timer, not at a commit.

## Reproduce

```sh
scripts/build-kernel.sh
scripts/record-demo.sh            # writes docs/demo; or name another directory
```

It needs `qemu-system-x86_64` and `python3` with Pillow. Every run kills at another
instant, so the epochs and counters differ from run to run. The recorder
(`crates/tardis-harness/examples/record_demo.rs`) fails when boot 2 does not resume at
or after the last acknowledged commit of boot 1, or when a picture of boot 2 shows an
earlier state.

The same property is a test: `display::the_screen_follows_the_counter_across_a_kill` in
`crates/tardis-harness/tests/qemu` reads the screen back after a kill and a reboot and
compares it with the serial line.
