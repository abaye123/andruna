# 0221 - Bounded boot image compilation and an installer space check

**Status:** accepted, 2026-12-18, by the maintainer.

## Context
A user of 0.1.0-alpha.4 (x64) reported that while the installer ran, the
disk filled up by about 30 GB, processor and memory were at their limit,
the installation failed and the 30 GB were freed at once. No log came
with the report.

The only step of the installation that can produce that much is
`andruna-sysd --prepare-runtime`, which writes the boot image and the
framework's extension on the PC (ADR 0043). As it was:

- andruna-app's output went to `compile-boot.log` and
  `compile-boot.err.log` in the scratch root
  (`%LOCALAPPDATA%\Andruna\tmp\boot-image`) with no size limit. A guest
  that loops while printing (a fault or warning per iteration) writes
  without end; on failure, or after the 30 minute timeout, sysd removed
  the scratch root in one call, which frees everything at once.
- dex2oat ran with no memory limit and with one compiler thread per
  processor. lx commits a shared memory object in full when it is created
  (ADR 0066), so commit can grow faster than use; a system-managed page
  file grows with commit, on the system drive, and shrinks when the
  process ends.
- Nothing looked at free disk space or memory before or during the step,
  the installer waited up to 30 minutes per image, and a sysd that found
  no boot image tried again at every start, without bound.
- The log said when each image started and ended, not the space, memory
  or sizes involved, so a report could not show where it stopped.

The report has no log, so which of these happened is not confirmed.

## Decision
Every boot image compilation is bounded, in sysd's runtime step
(`crates/andruna-sysd/src/runtime.rs`):

- **Before it starts:** the install drive must have the image's expected
  size (64 MiB, 256 MiB for the framework's extension) plus 1 GiB free,
  the data drive 1 GiB, and Windows must be able to commit 1 GiB more.
  Otherwise the step fails at once as "no space" or "no memory".
- **While it runs:** andruna-app runs in a kill-on-close job with a 4 GiB
  job memory limit. Its output is drained through pipes; the first
  256 KiB and the last 64 KiB of each stream are kept. Every second sysd
  measures the image directory and the scratch root; it stops the job
  when they hold more than 1 GiB, when a drive has less than 512 MiB free,
  or after 10 minutes (was 30). A stopped or failed run leaves no image
  and no scratch files.
- **dex2oat threads:** andruna-app passes `-j<n>`, at most 4.
- **Retries:** one preparation at a time per install folder (a named
  mutex). The background step at sysd start gives up on a runtime build
  after 3 failures (counted in `%LOCALAPPDATA%\Andruna\boot-image-attempts`);
  the installer always tries and starts the count again.
  A compilation that ended with a crash (a signal or a Windows exception,
  not a refused input, a stopped run or the memory limit) runs once more at
  once, in both; each failed run is in `sysd.log`, so the retry hides no
  bug (added 2026-12-25).
- **Log:** each step writes to `sysd.log` what it checked (free space per
  drive, available and committable memory), how long it took, what it
  wrote (files, KiB), the peak committed memory and how much output was
  left out, and why it was stopped.

The installer (`installer/andruna.nsi`) checks, before it changes
anything, that the install drive has room for the unpacked files of the
PC's architecture (measured by `build.ps1`) plus 1344 MiB for the
runtime step; otherwise it says how much is needed and free, writes
`no-space` to `result.ini` and ends with 3. `--prepare-runtime` ends with
5 for no space and 6 for no memory, and the installer tells the user
(not during a manager-started update).

## Consequences
- A runaway compilation costs at most about 1 GiB of disk, 4 GiB of
  commit and 10 minutes, and its log shows which bound it reached.
- On a PC with less than about 2.5 GB free, installing is refused up
  front instead of failing part way; with less than 1 GiB of commit
  available, the boot image waits for a later sysd start (apps run with
  the JIT meanwhile).
- The 4 GiB memory limit and the 4 thread cap are not measured against
  dex2oat's real peak yet; `sysd.log` now records the peak, and the
  numbers are tuned from it (docs/plan/quality-debt.md).
- A runtime build that fails three times in the background is not tried
  again until the next install or update.

## Amendment (2026-12-18): the step was not reached; an installer log
The user then sent `sysd.log` and `sysd.1.log` (2026-12-10 to
2026-12-15). They hold no line from 2026-12-13, the day of the failed
installation, and 0.1.0-alpha.3 was still installed afterwards. So the
failed installation never ran `--prepare-runtime` and never started sysd:
the disk filled before the two folders changed places, while the
installer stopped Andruna or unpacked into `<install folder>.new`. The
unpacked files are 500 to 640 MB, so unpacking them alone does not
explain 30 GB, and no other step before the swap is known to write more.
The cause is still open. The bounds above stay: the step they bound had
the same unbounded paths.

Decided in addition:
- **Installer log.** The installer writes a timestamped line per step to
  `%LOCALAPPDATA%\Andruna\logs\installer.log`: its start (path,
  parameters, install folder, `$TEMP`), the space check, the removal of
  leftovers, unpacking and its result (MB, files), each external command
  with its exit code (`--stop-folder`, the PowerShell fallback,
  `--may-update`, `--prepare-runtime`), the swap and how it ended. Every
  line carries the free space on the install drive and on the drive of
  `$TEMP`, so the next report shows where the space went. Each line is
  opened, written and closed alone, so a crash or a full disk keeps the
  lines before it. Past 256 KiB the log becomes `installer.1.log`.
- **One installer at a time** (a `Local\AndrunaSetup` mutex). A second
  one says so, reports `busy-installer` in `result.ini` and ends with 4;
  before, two installers unpacked into the same folder and removed each
  other's files.
