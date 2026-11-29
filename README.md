# oxisort

[![CI](https://github.com/mruiz42/oxisort/actions/workflows/ci.yml/badge.svg)](https://github.com/mruiz42/oxisort/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/oxisort.svg)](https://crates.io/crates/oxisort)
[![License: MIT OR Apache-2.0](https://img.shields.io/crates/l/oxisort.svg)](#license)

An extremely fast photo and video organizer, written in Rust.

oxisort sorts photos, RAW files and videos into date-based folders
(`YYYY/MM/DD`) and renames them by capture time. It needs no exiftool or
other runtime dependencies, and it runs multithreaded throughout.

Inspired by [phockup](https://github.com/ivandokov/phockup).

> [!WARNING]
> **oxisort is beta software.** It moves, renames, links and can delete files.
> **Always keep a backup of your photos before running it**, and try a dry run
> (`-n`) first; a run can be reversed with `--undo`, but deleted duplicates
> and junk files can't come back. It is provided as is, with no warranty, and the authors accept
> no responsibility for lost, damaged or misplaced files. See
> [Disclaimer](#disclaimer).

```
oxisort [OPTIONS] <INPUT> <OUTPUT>
oxisort --undo <JOURNAL> [-n]

oxisort ~/Downloads/card ~/Photos            # copy into ~/Photos/YYYY/MM/DD
oxisort -m --rmdirs /Volumes/SD/DCIM ~/Photos # move, then tidy empty folders
oxisort -n ~/inbox ~/Photos                  # dry run: show what would happen
oxisort --undo ~/Photos/.oxisort/journal/20261128T090000Z-1234.jsonl  # reverse a run
```

Files are named `YYYYMMDD-HHMMSS[subsec].ext` (lowercase extension) from the
capture date and placed in `OUTPUT/YYYY/MM/DD/`. Files without a date go to
`OUTPUT/unknown/` with their original name. **Existing files are never
overwritten**: a different file with the same name gets `-2`, `-3`, …. A file
whose content already exists (in the input or anywhere under OUTPUT) is a
duplicate and goes to `OUTPUT/duplicates/` (see [Duplicates](#duplicates)).

## How a date is chosen

1. `--date-field` order (default `DateTimeOriginal CreateDate ModifyDate
   MediaCreateDate`):
   - EXIF times are the camera's wall clock; offsets are ignored. Sub-second
     digits are appended verbatim (`20170102-030405123.jpg`).
   - Videos: an Apple `com.apple.quicktime.creationdate` keeps its own local
     time. A plain `mvhd`/MKV date is UTC and is converted to the system time
     zone, or to `--tz` (`UTC`, `Z`, `±HH:MM`, `±HHMM`).
2. The filename, for media files (default pattern matches `IMG_20160915_123456`
   and `20160915_123456`; change it with `--regex`).
3. With `--timestamp`, the file's modification time.

Supported for metadata: JPEG, HEIC/HEIF, AVIF, PNG, WebP, TIFF and TIFF-based
RAW (ARW, NEF, CR2, DNG, PEF, ORF, RW2, …), CR3, RAF, MOV/MP4/M4V/3GP,
MKV/WebM. Real Sony ARW files were only tested via
TIFF-structured samples; a parse failure always falls back, never crashes.

## Install

**Release binaries** (GitHub
[releases](https://github.com/mruiz42/oxisort/releases)): one tarball per
platform, each with a `.sha256` file.

| Platform | Tarball |
|---|---|
| macOS, Apple silicon | `oxisort-v0.2.0-beta.1-aarch64-apple-darwin.tar.gz` |
| macOS, Intel | `oxisort-v0.2.0-beta.1-x86_64-apple-darwin.tar.gz` |
| Linux x86_64 (any distribution, static) | `oxisort-v0.2.0-beta.1-x86_64-unknown-linux-musl.tar.gz` |
| Linux aarch64 (any distribution, static) | `oxisort-v0.2.0-beta.1-aarch64-unknown-linux-musl.tar.gz` |

```
shasum -a 256 -c oxisort-v0.2.0-beta.1-<target>.tar.gz.sha256
tar xzf oxisort-v0.2.0-beta.1-<target>.tar.gz
./oxisort-v0.2.0-beta.1-<target>/oxisort --version
```

The Linux binaries are statically linked (musl), so they run on old
distributions and on Alpine.

**macOS Gatekeeper:** the binary is not notarized, so a browser download is
quarantined and macOS refuses to open it. Clear the flag once:

```
xattr -d com.apple.quarantine ./oxisort
```

**From crates.io** (needs Rust 1.85 or newer):

```
cargo install oxisort --version 0.2.0-beta.1
```

## Options

| Option | Meaning |
|---|---|
| `-m, --move` / `-l, --link` / `-s, --symlink` | Move, hard-link (same volume) or symlink (absolute target) instead of copying |
| `--undo JOURNAL` | Reverse the run recorded in JOURNAL (see [Undo](#undo)). Takes no INPUT/OUTPUT; only `-n -q -v --progress --log --journal --no-journal --no-verify --durable` go with it |
| `-n, --dry-run` | Print `[dry-run] would …` lines; change nothing |
| `-d, --date-format FMT` | Folder layout, default `YYYY/MM/DD`. Tokens `YYYY YY MM M m DDD DD U W`; other text is literal |
| `-o, --original-names` | Keep file names (still in dated folders) |
| `--prefix PATH`, `--suffix PATH`, `--no-date-dir NAME` | Extra folders around the date folders; name of the no-date folder |
| `-f, --date-field LIST` | Date sources and their order |
| `-r, --regex RE` | Filename pattern (named groups `year month day`, optional `hour minute second`) |
| `-t, --timestamp` | Fall back to mtime |
| `--tz ZONE` | Zone for UTC-only dates (video, mtime) |
| `--file-type image\|video` | Only one kind (other files are skipped) |
| `--from DATE`, `--to DATE` | Inclusive capture-day range (`YYYY-MM-DD`); undated files pass |
| `--skip-unknown` | Skip files without a date |
| `--max-depth N` | `0` = only files directly in INPUT |
| `--duplicates-dir NAME` | Folder under OUTPUT that receives duplicates (default `duplicates`) |
| `--skip-duplicates` | Leave duplicates where they are; only report them |
| `--delete-duplicates` | With `--move`: delete a source that is a verified duplicate instead of filing it |
| `--rmdirs` | With `--move`: remove source folders left empty (folders holding only `.DS_Store`, `Thumbs.db`, `desktop.ini`, `._*` count as empty; that junk is deleted and logged) |
| `-j, --jobs N` | Threads for metadata reading (default: CPU count) |
| `--io-jobs N` | Parallel file transfers and duplicate hashing, i.e. full-file reads (default 4) |
| `--progress`, `-q, --quiet`, `-v` | Progress bar / silence / more detail |
| `--log FILE` | Append a timestamped log of every action and the summary |
| `--journal FILE` | Write the run journal to FILE (must not exist) instead of `OUTPUT/.oxisort/journal/` |
| `--no-journal` | Write no journal (the run can't be undone) |
| `--no-verify` | Skip the blake3 re-read before deleting a source (see [Safety](#safety)) |
| `--durable` | fsync every file and its folder (survives a power cut; 3-15x slower copies) |

Exit codes: `0` ok, `1` some files failed (or the destination filled up: the
summary then starts with `stopped: destination full`), `2` usage error
(nothing touched), `3` fatal (output not creatable, internal error), `130`
interrupted (Ctrl-C: files in flight finish, the rest are reported; a second
Ctrl-C exits at once).

### Spinning disks, SD cards and USB sticks

`--io-jobs 4` suits SSDs. **Use `--io-jobs 1` when reading from a hard disk
or an SD card/USB stick**: concurrent transfers turn their sequential reads
into seeks. Writing is different: a move to another volume fsyncs every
file, and more jobs hide that latency. On a btrfs hard disk, `--move` onto
the disk ran at 45 MB/s with `--io-jobs 1`, 68 MB/s with 4 and 79 MB/s with
8, so keep the default (or raise it) when only the destination is a hard
disk.

## Duplicates

A file is a duplicate when another file has the **same inode, or the same
size and blake3 hash**. "Another file" is any other input or any existing
file anywhere under OUTPUT. Names and dates play no part: a re-imported photo
is found even if it was renamed or got a different date. Empty files are
never duplicates, and a file that can't be read is never one.

Which copy is kept, per set of identical files:
1. an existing file under OUTPUT (the first by folder, then `x.jpg` before
   `x-2.jpg`), so organized files are never displaced;
2. else a file already in place (organizing in place, or a re-run);
3. else the first input in sorted order, which is copied/moved as usual.

Every other copy is handled by one of three mutually exclusive policies:

| Policy | What happens |
|---|---|
| default | Filed under `OUTPUT/duplicates/<path relative to INPUT>`, original name kept, sidecars with it, in the run's own mode: copied (APFS clone where possible), moved with `-m`, hard-linked with `-l`, symlinked with `-s`. Name clashes there get `-2`, `-3`, …. |
| `--skip-duplicates` | Reported only (`dup SRC == KEPT`); source and sidecars stay. |
| `-m --delete-duplicates` | The source is deleted after re-checking that it and the kept copy still have their planned size and modification time, and that both still hash to the planned blake3 (skip that with `--no-verify`); sidecars stay. |

- Re-runs don't pile up: in copy, link and symlink runs, a duplicate whose
  content is already in its place in the duplicates folder is reported
  `(already in …)` and nothing is written. The first copy run after
  re-importing a card that still holds old photos copies each old photo
  there once.
- An input that shares its inode with any file under OUTPUT (a second
  `--link` or `--symlink` run) is `in-place`: nothing is written or deleted.
- A duplicate is only filed or deleted after the copy it duplicates was
  written successfully.
- The duplicates folder is reserved: it is never scanned as input, never
  used as the kept copy, and never a target of the main tree. `--prefix`,
  `--no-date-dir` or a date format starting with its name are refused, as is
  an INPUT inside it, or a `duplicates` entry that is a file or a symlink.
  Use `--duplicates-dir` if you already have a folder of that name.
- Organizing in place (`oxisort -m DIR DIR`) also dedupes the library
  itself: identical organized files beyond the first move to
  `DIR/duplicates/`. Try it with `-n` first, or use `--skip-duplicates`.
- Cost: every run lists OUTPUT once (one `lstat` per file, in parallel);
  files whose size collides with an input are hashed, large ones first by
  their first and last 64 KiB, so a chance size match costs 128 KiB of reads.
  `-v` logs `dedupe: N size groups, M partial, K full hashes, X MiB read`.

## Undo

Every real run that changes something writes a journal,
`OUTPUT/.oxisort/journal/<UTC time>-<pid>.jsonl`, and prints its path in the
summary (`journal: …`). `oxisort --undo JOURNAL` reverses that run:

- moved files go back to where they came from (missing source folders are
  recreated); copies, hard links and symlinks are removed;
- folders `--rmdirs` removed are recreated, and folders the run created are
  removed once empty (OUTPUT itself stays when the journals are in it, in
  `OUTPUT/.oxisort`);
- `-n` shows what undo would do and changes nothing.

Undo never forces anything. A file that changed since the run (its size,
modification time or inode differ, or a symlink points elsewhere), or whose
original path is taken again, is left alone and reported (exit 1). A copy or
hard link whose source is gone or changed is kept, since it may be the only
copy left: a hard link must still share its source's inode, and a copy must
have the same size and contents (blake3; the modification time with
`--no-verify`). A remounted drive is fine: the device number isn't compared. A
Finder-locked (`uchg`) copy is unlocked and removed once proven identical
to its source; a locked hard link or a locked file to move back is left in
place and reported (unlock it with `chflags nouchg` and run undo again).
Running undo twice is safe: what is already back counts as `already undone`.
Undo writes its own journal (`…-undo.jsonl`), so an undo can be undone too.
Undo refuses a journal that is corrupt, or that names any path outside the
INPUT and OUTPUT recorded in its header (exit 2, nothing touched).

What can't be undone: duplicates deleted by `--delete-duplicates` and junk
files (`.DS_Store` …) deleted by `--rmdirs`. Undo lists them and still exits
0, since the run announced them.

Limits:
- `--journal FILE` can't be inside INPUT (a later run would sort it) unless
  it is under a `.oxisort` folder.
- Records are written as each file is done. A run killed with `kill -9` or a
  second Ctrl-C can miss the last few operations in flight (up to
  `--io-jobs`); undo warns that the journal ends early, and those files stay
  in OUTPUT under their new names. A normal Ctrl-C loses nothing.
- Without `--durable`, a power cut can also lose the journal's last records.
- `.oxisort` is reserved: a folder of that name is never scanned or sorted,
  and `--prefix`, `--no-date-dir`, `--duplicates-dir` or a date format can't
  start with it. Journals are small text files; delete them once you no
  longer need to undo.
- If the journal can't be created (read-only `OUTPUT/.oxisort`), the run
  stops before changing anything (exit 3). `--no-journal` runs without one.

## Safety

- Every destination write is exclusive: an APFS clone, or a no-replace
  rename (`renamex_np(RENAME_EXCL)` on macOS, `renameat2(RENAME_NOREPLACE)` on
  Linux). A file that appears at a planned name after planning is reported,
  never overwritten.
- **Crash-safe copies.** A data copy (no clone possible) is written to a
  hidden `.oxisort-tmp-*` file in the target folder and renamed to its final
  name only once complete. A crash or `kill -9` never leaves a partial file
  under a real name. Leftover temp files are skipped by later runs and listed
  in one warning with their paths; oxisort never deletes them, so remove them
  by hand.
- `--durable` also fsyncs every file (F_FULLFSYNC on macOS) before it gets
  its name, and the folder holding it, so a power cut can't lose a file the
  run reported as done. It is off by default because it is slow: 3-15x for
  photo-sized copies on an internal SSD.
- **exFAT** (and other volumes without an atomic no-replace rename): moves and
  copies claim their final name with check-then-rename, with one warning per
  run. On exFAT, macOS also writes an AppleDouble `._.oxisort-tmp-*` twin next
  to a temp file; it is ignored like any other `._` file.
- A move to another volume copies to a temp name, `fsync`s it (F_FULLFSYNC on
  macOS), checks the size, **re-reads the copy from the device and compares
  its blake3 with the source's**, renames it into place, and only then deletes
  the source. A mismatch keeps the source and fails that file (exit 1).
- **Verification.** No source is deleted until its copy is proven identical
  by blake3: cross-volume moves (above) and `--delete-duplicates` (both files
  are re-hashed right before the delete and must match the hash planning
  found). Same-volume moves are renames and need no check. The check reads
  every moved file back from the destination drive, so **a move to another
  drive takes about twice as long**: on a USB SSD (exFAT), 150 photos
  (1.8 GB) took 22.7 s instead of 11.3 s, and one 300 MB file 1.1 s instead
  of 0.5 s. `--delete-duplicates` of 100 pairs took 1.59 s instead of
  1.47 s. `--no-verify` skips the re-read (moves are then as fast as in
  0.1) and keeps only the size and modification-time checks; the summary
  then says `verification: skipped (--no-verify)`.
- Duplicates are size-checked, then blake3-hashed (equality is decided by the
  full hash). Filing a duplicate never removes it: it is moved or copied with
  the same no-clobber primitives as any other file. Right before deleting,
  `--delete-duplicates` re-checks that the kept copy is still a regular file
  with the planned size and modification time (only the size when this run
  wrote it), and that the source still has its planned size, modification
  time and inode, then re-hashes both (see Verification). It never deletes a
  file that shares its inode with the kept copy (`(same file, kept)`).
- Symlinks in the input are not followed. System folders (`.Trashes`,
  `.Spotlight-V100`, `@eaDir`, …) and app libraries (`*.photoslibrary`,
  `*.lrlibrary`, …) are never entered. The output folder (if inside the
  input) and the `--log` file are excluded. INPUT may equal OUTPUT only with
  `-m` (organize in place); copy, link and symlink modes refuse it (exit 2),
  however the same folder is spelled.
- Copies close their temp file explicitly and fail (removing it) if `close`
  reports an error, which is where network filesystems (SMB/NFS) surface
  delayed write errors.
- Every run that changes something can be reversed with `--undo` (see
  [Undo](#undo)).
- Known limits: without `--durable`, a power cut can lose files the run
  already reported as done (and the journal's last records); a crash or
  `kill -9` can't, apart from leaving `.oxisort-tmp-*` files to delete by
  hand. An Apple video date stored with offset exactly `+00:00` is
  indistinguishable from a UTC `mvhd` date and gets converted with the zone.
  Hostile files can make the metadata parser allocate up to 1 GiB per
  thread.

## Development

```
cargo test                                   # unit + integration tests
cargo clippy --all-targets -- -D warnings
scripts/gen-fixtures.sh                      # regenerate tests/fixtures (exiftool, ffmpeg, sips)
scripts/gen-bench.sh /tmp/set 1200           # synthetic benchmark library
```

Platforms: macOS and Linux. CI tests macOS, Linux (glibc and static musl)
and the minimum supported Rust (1.85); release binaries are built and tested
for macOS (Apple silicon, Intel) and static Linux (x86_64, aarch64).
Windows doesn't build yet.

## Disclaimer

oxisort is **beta software** and is still under active development. Its
behavior, options and output layout may change between versions.

- **Keep a backup.** Before running oxisort on files you care about, make sure
  you have a complete, verified backup of them somewhere else. Run a dry run
  (`-n`) first and read what it plans to do.
- **No warranty.** oxisort is provided "as is", without warranty of any kind,
  express or implied, including fitness for a particular purpose. See the
  [MIT](LICENSE-MIT) and [Apache-2.0](LICENSE-APACHE) licenses for the full
  terms.
- **No liability.** You use oxisort entirely at your own risk. The authors and
  contributors accept no responsibility for any loss, damage, corruption,
  misplacement or deletion of files, or for any other consequence of using it.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT), at your option.

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in oxisort by you, as defined in the Apache-2.0
license, shall be dual licensed as above, without any additional terms or
conditions.
