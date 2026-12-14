# Vendored NSFPlay (reference tool for comparison probes)

- Upstream: https://github.com/bbbradsmith/nsfplay
- Commit: `6af5406e3325b5507bea1ae1a57c77d5efe5c7f3` (2025-02-04)
- License (`upstream/readme.txt`): "You may reuse this code without restriction, and no warranty."

NSFPlay runs only as a subprocess driven by Rust probes. It is never linked into a flutzPlayer crate.

## Contents

- `upstream/`: unmodified files from the commit above.
  - `readme.txt`
  - `contrib/`: `Makefile`, `README.md`, `nsf2wav.cpp`, `nsfplay.h`
  - `vcm/`: `vcm.h`, `vcm_ui.h`, `group.cpp`, `value.cpp`, `ReadMe.txt`
  - `xgm/`: the whole directory, minus the MSVC project files
- `nsfplay-cli.patch`: changes to `contrib/nsf2wav.cpp` and the CPU logger/interpreter.
  - `-C/--config KEY=VALUE` (repeatable) sets any NSFPlay config key after nsf2wav's own defaults. Unknown keys exit with code 64.
  - An explicit `-l` or `-f` takes precedence over NSFe/M3U track times.
  - Adds the missing `t:` and `q` to the getopt short-option string.
  - Adds `LOG_CPU=2` writes and `LOG_CPU=3` reads with cumulative CPU-clock annotations. Bus accesses use instruction-entry timestamps, so multiple accesses in one instruction may share a value; INIT/PLAY markers use the current player clock. These are not per-bus-cycle timestamps.
- `build-nsf2wav.ps1`:
  - Copies `upstream/` to `_local/tools/nsfplay/<commit>/src` and applies the patch to the copy.
  - Builds a statically linked `nsf2wav.exe` with MSYS2 MinGW-w64 and checks that it runs without MSYS2 on `PATH`.
  - Called by `build-init.ps1`; it rebuilds only when the vendored inputs change. Use `-Force` to rebuild anyway.
- `nsfplay_cycle_log_probe` runs the patched tool on `_local/nsf-tests/at/nsf2_irq.nsf`, checks instruction-entry clock monotonicity and the legacy untimed parser contract, and records the result under `_local/runtime-tests/nsfplay-cpu-cycles/`.

The `-text` entry in `.gitattributes` keeps these files byte-exact so the patch always applies.

## Usage notes for probes

- Fixed-length capture without fade: `-l <ms> -f 0 -C PLAY_ADVANCE=1`.
- Write log: `-C LOG_CPU=1 -C LOG_CPU_FILE=<path>`.
  - The log file is opened for append, so delete it before each run.
  - `LOG_CPU=1` logs APU writes; `LOG_CPU=2` logs all writes; `LOG_CPU=3` also logs reads; `LOG_CPU=4` is the bank/RAM diagnostic mode.
  - The patched format adds a CPU-clock field as the last field of INIT, PLAY, WRITE and READ records. Bus-access clock values are instruction-granular; marker values are the current player clock. The shared parser continues to accept the original untimed WRITE records.
- Values are parsed with `atoi`, so give numbers in decimal. For example, `MASK=2147483646` mutes everything except channel bit 0; a hex `0x...` reads as 0.
- nsf2wav fixes `MASTER_VOLUME=256`, `APU2_OPTION5=0` and `APU2_OPTION7=0` (no randomized noise or triangle phase), so renders are deterministic.
- `-t N` plays song index `N-1`. An out-of-range `N` silently plays song 1, so probes check the range themselves.
- The first `PLAY` happens at time zero: a render of `T` µs with play period `P` logs `floor(T/P) + 1` play ticks.
- `nsfplay_compare_probe` runs nsf2wav with `PATH` set to the Windows system directory only and stores captures under `_local/runtime-tests/nsfplay-ref/`.

## Updating

1. Replace `upstream/` with the same subset from the new commit.
2. Update the commit in this file and in `build-nsf2wav.ps1`.
3. Regenerate the patch against the new `contrib/nsf2wav.cpp`.
4. Rerun `build-nsf2wav.ps1 -Force`.
