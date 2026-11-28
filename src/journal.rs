//! The run journal (issue #3): one JSON Lines file per real run, listing
//! every change the run made, so `oxisort --undo JOURNAL` can reverse it.
//!
//! Format v1: every line is `{"v":1,"rec":"<kind>",...}`. The first line is
//! a `header`, the last an `end` (missing when the run was killed). Paths
//! are JSON strings when they are valid UTF-8, else `{"b64":"..."}` holding
//! the raw bytes, so names with ` -> `, newlines or invalid UTF-8 round-trip.
//!
//! Each record is written with one `write(2)` on an `O_APPEND` file as soon
//! as its operation has succeeded. A `kill -9` therefore loses at most the
//! records of the operations in flight (up to `--io-jobs`); undo warns when
//! the `end` record is missing. Records never interleave: a line is
//! serialized first, then written under a lock.
//!
//! This module only knows the format; it never touches other files.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// The format version this build reads and writes.
pub const VERSION: u32 = 1;

/// The folder under OUTPUT that oxisort reserves for its own files. It is
/// never scanned, sorted or used as a target.
pub const RESERVED_DIR: &str = ".oxisort";

/// A path as stored in the journal (see the module docs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "PathRepr", into = "PathRepr")]
pub struct JPath(pub PathBuf);

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum PathRepr {
    Utf8(String),
    Bytes { b64: String },
}

impl From<JPath> for PathRepr {
    fn from(p: JPath) -> Self {
        let bytes = p.0.into_os_string().into_vec();
        match String::from_utf8(bytes) {
            Ok(s) => PathRepr::Utf8(s),
            Err(e) => PathRepr::Bytes {
                b64: b64::encode(e.as_bytes()),
            },
        }
    }
}

impl TryFrom<PathRepr> for JPath {
    type Error = String;
    fn try_from(r: PathRepr) -> Result<Self, String> {
        let bytes = match r {
            PathRepr::Utf8(s) => s.into_bytes(),
            PathRepr::Bytes { b64 } => b64::decode(&b64)?,
        };
        Ok(JPath(PathBuf::from(OsString::from_vec(bytes))))
    }
}

impl From<&Path> for JPath {
    fn from(p: &Path) -> Self {
        JPath(p.to_path_buf())
    }
}

impl From<&PathBuf> for JPath {
    fn from(p: &PathBuf) -> Self {
        JPath(p.clone())
    }
}

/// The file operation behind a file record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Op {
    Copy,
    Move,
    Link,
    Symlink,
}

/// What a destination looked like right after the operation (lstat), so
/// undo can tell "still ours" from "changed since the run". Taken after
/// the operation, so it holds on coarse-mtime filesystems (exFAT) and
/// after cross-device copies (new inode).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint {
    pub size: u64,
    /// `[seconds, nanoseconds]` since the Unix epoch.
    pub mtime: (i64, u32),
    pub dev: u64,
    pub ino: u64,
    /// For a symlink: where it points.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<JPath>,
}

impl Fingerprint {
    /// lstat's `path` (a symlink is described, not followed).
    ///
    /// # Errors
    /// The lstat or readlink error.
    pub fn of(path: &Path) -> io::Result<Fingerprint> {
        let m = fs::symlink_metadata(path)?;
        let target = if m.file_type().is_symlink() {
            Some(JPath(fs::read_link(path)?))
        } else {
            None
        };
        Ok(Fingerprint {
            size: m.len(),
            mtime: (m.mtime(), u32::try_from(m.mtime_nsec()).unwrap_or(0)),
            dev: m.dev(),
            ino: m.ino(),
            target,
        })
    }

    /// True if `path` still is what this fingerprint describes: the same
    /// link target for a symlink, else the same size, mtime and inode.
    ///
    /// `dev` is recorded but not compared: macOS (and Linux, for USB
    /// devices) can give a volume a new device number each time it is
    /// mounted, so an external drive unplugged after the run would make
    /// every file look changed. A false match needs the same inode number,
    /// size and nanosecond mtime, which is negligible.
    pub fn matches(&self, path: &Path) -> bool {
        let Ok(now) = Fingerprint::of(path) else {
            return false;
        };
        self.same_as(&now)
    }

    fn same_as(&self, now: &Fingerprint) -> bool {
        match &self.target {
            Some(t) => now.target.as_ref() == Some(t),
            None => {
                now.target.is_none()
                    && (now.size, now.mtime, now.ino) == (self.size, self.mtime, self.ino)
            }
        }
    }
}

/// One file the run created (a transfer, a sidecar, a filed duplicate).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRec {
    pub op: Op,
    /// How it was done (`cloned`, `renamed`, `copied-across-devices` …).
    pub how: String,
    pub src: JPath,
    pub dst: JPath,
    /// The kept copy, for a filed duplicate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub of: Option<JPath>,
    #[serde(flatten)]
    pub fp: Fingerprint,
    /// Hex blake3 of the contents, when this operation verified them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blake3: Option<String>,
}

/// The first record: what the run was.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Header {
    /// oxisort version that wrote the journal.
    pub oxisort: String,
    pub argv: Vec<JPath>,
    /// `copy`, `move`, `link`, `symlink`, or `undo`.
    pub mode: String,
    /// The roots every other record's paths must lie under.
    pub input: JPath,
    pub output: JPath,
    /// UTC, RFC 3339.
    pub started: String,
    pub verify: bool,
    pub durable: bool,
    pub delete_duplicates: bool,
    pub rmdirs: bool,
    /// Bounds how many records a killed run can be missing.
    pub io_jobs: usize,
    /// Record kinds this run may write that undo can't reverse.
    pub irreversible: Vec<String>,
    /// For an undo journal: the journal it reversed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo_of: Option<JPath>,
}

/// One journal line's payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "rec", rename_all = "kebab-case")]
pub enum Record {
    Header(Header),
    /// A folder this run created (not one that already existed).
    Mkdir {
        path: JPath,
    },
    Transfer(FileRec),
    Sidecar(FileRec),
    DupFile(FileRec),
    /// A duplicate source deleted after verification: not undoable.
    DupDelete {
        src: JPath,
        of: JPath,
        size: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        blake3: Option<String>,
    },
    /// A source folder `--rmdirs` removed (undo recreates it).
    Rmdir {
        path: JPath,
    },
    /// A junk file (`.DS_Store` …) `--rmdirs` deleted: not undoable.
    JunkDelete {
        path: JPath,
    },
    /// Undo only: a copy, link or symlink at `path` (made from `from`)
    /// that undo removed. Undoing the undo makes it again.
    Unlink {
        op: Op,
        path: JPath,
        from: JPath,
    },
    /// The last record of a run that ended normally (also after Ctrl-C).
    End {
        /// False when the run stopped early (Ctrl-C, full disk, journal
        /// failure).
        complete: bool,
        errors: usize,
    },
}

/// A journal line as read back: the version next to the record's fields.
#[derive(Deserialize)]
struct Line {
    #[allow(dead_code)] // checked separately, before the full parse
    v: u32,
    #[serde(flatten)]
    rec: Record,
}

/// Serializes one record as a complete journal line (with `\n`). The
/// version is spliced in front of the record's own object instead of going
/// through `#[serde(flatten)]`, which is several times slower on the
/// per-file hot path.
pub fn line(rec: &Record) -> String {
    let body = serde_json::to_string(rec).expect("journal records always serialize");
    debug_assert!(body.starts_with('{'));
    let mut s = String::with_capacity(body.len() + 8);
    s.push_str("{\"v\":");
    s.push_str(&VERSION.to_string());
    s.push(',');
    s.push_str(&body[1..]);
    s.push('\n');
    s
}

/// The current UTC time in RFC 3339, for headers.
pub fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Hex form of a blake3 hash, as stored in records.
pub fn hex(h: &blake3::Hash) -> String {
    h.to_hex().to_string()
}

/// Appends records to a journal file. Shared by the I/O worker threads.
#[derive(Debug)]
pub struct Writer {
    file: Mutex<File>,
    path: PathBuf,
    durable: bool,
}

impl Writer {
    /// Creates a new journal at `path` (which must not exist), creating
    /// its folder if needed.
    ///
    /// # Errors
    /// Any error creating the folder or the file (`AlreadyExists` included).
    pub fn create(path: &Path, durable: bool) -> io::Result<Writer> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .append(true)
            .create_new(true)
            .open(path)?;
        Ok(Writer {
            file: Mutex::new(file),
            path: path.to_path_buf(),
            durable,
        })
    }

    /// Creates a journal under `dir` named after the current UTC time and
    /// the process id (`20261128T090000Z-1234.jsonl`), with a counter if
    /// that name is taken.
    ///
    /// # Errors
    /// As [`Writer::create`].
    pub fn create_in(dir: &Path, suffix: &str, durable: bool) -> io::Result<Writer> {
        let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
        let pid = std::process::id();
        let mut last = None;
        for n in 0..100 {
            let name = match n {
                0 => format!("{stamp}-{pid}{suffix}.jsonl"),
                n => format!("{stamp}-{pid}-{n}{suffix}.jsonl"),
            };
            match Writer::create(&dir.join(name), durable) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => last = Some(e),
                r => return r,
            }
        }
        Err(last.unwrap_or_else(|| io::Error::from(io::ErrorKind::AlreadyExists)))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Writes one record as a single line (one `write_all` under the lock,
    /// so lines from parallel workers never mix). Under `--durable` the data
    /// is also flushed to the device.
    ///
    /// # Errors
    /// The write (or fsync) error.
    pub fn record(&self, rec: &Record) -> io::Result<()> {
        self.write(&line(rec))
    }

    /// Writes several records with one `write_all`: for the folder records
    /// written before any file moves, where a lost tail costs at most some
    /// empty folders, and one syscall per record is measurable.
    ///
    /// # Errors
    /// The write (or fsync) error.
    pub fn records(&self, recs: &[Record]) -> io::Result<()> {
        if recs.is_empty() {
            return Ok(());
        }
        self.write(&recs.iter().map(line).collect::<String>())
    }

    fn write(&self, line: &str) -> io::Result<()> {
        // A poisoned lock means a writer panicked mid-call; the file itself
        // is still usable, and O_APPEND keeps whole lines at the end.
        let mut file = self
            .file
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        file.write_all(line.as_bytes())?;
        if self.durable {
            file.sync_data()?;
        }
        Ok(())
    }
}

/// A journal read back for undo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Journal {
    pub header: Header,
    /// Every record after the header, in file order (`end` included).
    pub records: Vec<Record>,
    /// The last line was cut off (the run was killed mid-write) and dropped.
    pub truncated: bool,
    /// An `end` record with `complete: true` is present.
    pub complete: bool,
    /// An `end` record is present (the run wasn't killed).
    pub ended: bool,
}

/// Reads a journal. A last line that doesn't parse is a write cut short
/// by a kill: it is dropped and reported as `truncated`. A bad line
/// anywhere else is corruption, and nothing is returned.
///
/// # Errors
/// I/O errors, a missing or wrong-version header, or a corrupt line.
pub fn read(path: &Path) -> Result<Journal, String> {
    let bytes =
        fs::read(path).map_err(|e| format!("cannot read journal {}: {e}", path.display()))?;
    let mut lines: Vec<&[u8]> = bytes.split(|&b| b == b'\n').collect();
    // A trailing newline leaves one empty piece; anything else there is a
    // last line that was never finished.
    let unfinished = lines.pop().filter(|l| !l.is_empty());
    let mut records = Vec::new();
    for (i, raw) in lines.iter().enumerate() {
        records.push(parse_line(raw).map_err(|e| format!("journal line {}: {e}", i + 1))?);
    }
    let mut truncated = false;
    if let Some(raw) = unfinished {
        match parse_line(raw) {
            Ok(r) => records.push(r),
            // A line from a newer format is not a truncation.
            Err(e) if e.starts_with("unsupported") => {
                return Err(format!("journal line {}: {e}", lines.len() + 1));
            }
            Err(_) => truncated = true,
        }
    }
    let mut it = records.into_iter();
    let header = match it.next() {
        Some(Record::Header(h)) => h,
        Some(_) => return Err("journal does not start with a header".to_owned()),
        None => return Err("journal is empty".to_owned()),
    };
    let records: Vec<Record> = it.collect();
    let end = records.iter().rev().find_map(|r| match r {
        Record::End { complete, .. } => Some(*complete),
        _ => None,
    });
    Ok(Journal {
        header,
        records,
        truncated,
        complete: end == Some(true),
        ended: end.is_some(),
    })
}

fn parse_line(raw: &[u8]) -> Result<Record, String> {
    #[derive(Deserialize)]
    struct Version {
        v: u32,
    }
    let v: Version = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
    if v.v != VERSION {
        return Err(format!(
            "unsupported journal format v{} (this oxisort reads v{VERSION})",
            v.v
        ));
    }
    let line: Line = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
    Ok(line.rec)
}

/// Standard base64 (RFC 4648, with padding) for non-UTF-8 paths: small
/// enough to keep here instead of adding a crate.
mod b64 {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    pub fn encode(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
        for chunk in bytes.chunks(3) {
            let b = [
                chunk[0],
                chunk.get(1).copied().unwrap_or(0),
                chunk.get(2).copied().unwrap_or(0),
            ];
            let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
            for i in 0..4 {
                if i <= chunk.len() {
                    out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    pub fn decode(s: &str) -> Result<Vec<u8>, String> {
        let bad = || format!("invalid base64 path {s:?}");
        let s = s.as_bytes();
        if s.len() % 4 != 0 {
            return Err(bad());
        }
        let mut out = Vec::with_capacity(s.len() / 4 * 3);
        for (ci, chunk) in s.chunks(4).enumerate() {
            let last = ci == s.len() / 4 - 1;
            let pad = chunk.iter().rev().take_while(|&&c| c == b'=').count();
            if pad > 2 || (pad > 0 && !last) {
                return Err(bad());
            }
            let mut n = 0u32;
            for &c in &chunk[..4 - pad] {
                let v = ALPHABET.iter().position(|&a| a == c).ok_or_else(bad)?;
                n = (n << 6) | v as u32;
            }
            n <<= 6 * pad as u32;
            let bytes = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
            out.extend_from_slice(&bytes[..3 - pad]);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b64_round_trips_every_byte_and_short_lengths() {
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(b64::decode(&b64::encode(&all)).unwrap(), all);
        for len in 0..=5 {
            let v: Vec<u8> = (0..len).map(|i| 0xF0 ^ i as u8).collect();
            assert_eq!(b64::decode(&b64::encode(&v)).unwrap(), v, "len {len}");
        }
        assert_eq!(b64::encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(b64::encode(b"fo"), "Zm8=");
        assert_eq!(b64::encode(b"f"), "Zg==");
        assert!(b64::decode("Zm9").is_err());
        assert!(b64::decode("Z===").is_err());
        assert!(b64::decode("Zg==Zg==").is_err());
        assert!(b64::decode("Zm9!").is_err());
    }

    fn round_trip(p: &Path) -> String {
        let json = serde_json::to_string(&JPath(p.to_path_buf())).unwrap();
        let back: JPath = serde_json::from_str(&json).unwrap();
        assert_eq!(back.0, p);
        json
    }

    #[test]
    fn paths_round_trip_including_odd_and_non_utf8_names() {
        assert_eq!(round_trip(Path::new("/in/a.jpg")), r#""/in/a.jpg""#);
        assert_eq!(
            round_trip(Path::new("/in/a -> b.jpg")),
            r#""/in/a -> b.jpg""#
        );
        assert_eq!(round_trip(Path::new("/in/a\nb.jpg")), r#""/in/a\nb.jpg""#);
        let raw = PathBuf::from(OsString::from_vec(b"/in/\xff\xfe.jpg".to_vec()));
        assert_eq!(round_trip(&raw), r#"{"b64":"L2luL//+LmpwZw=="}"#);
    }

    fn file_rec() -> FileRec {
        FileRec {
            op: Op::Move,
            how: "renamed".to_owned(),
            src: JPath("/in/a.jpg".into()),
            dst: JPath("/out/2017/a.jpg".into()),
            of: None,
            fp: Fingerprint {
                size: 3,
                mtime: (1_420_167_845, 7),
                dev: 1,
                ino: 2,
                target: None,
            },
            blake3: None,
        }
    }

    /// The v1 schema, pinned: changing it needs a new version.
    #[test]
    fn golden_lines() {
        assert_eq!(
            line(&Record::Mkdir {
                path: JPath("/out/2017".into())
            }),
            "{\"v\":1,\"rec\":\"mkdir\",\"path\":\"/out/2017\"}\n"
        );
        assert_eq!(
            line(&Record::Transfer(file_rec())),
            "{\"v\":1,\"rec\":\"transfer\",\"op\":\"move\",\"how\":\"renamed\",\
             \"src\":\"/in/a.jpg\",\"dst\":\"/out/2017/a.jpg\",\"size\":3,\
             \"mtime\":[1420167845,7],\"dev\":1,\"ino\":2}\n"
        );
        assert_eq!(
            line(&Record::End {
                complete: true,
                errors: 0
            }),
            "{\"v\":1,\"rec\":\"end\",\"complete\":true,\"errors\":0}\n"
        );
    }

    fn header() -> Header {
        Header {
            oxisort: "0.2.0".to_owned(),
            argv: vec![JPath("oxisort".into())],
            mode: "move".to_owned(),
            input: JPath("/in".into()),
            output: JPath("/out".into()),
            started: "2026-11-28T09:00:00Z".to_owned(),
            verify: true,
            durable: false,
            delete_duplicates: false,
            rmdirs: false,
            io_jobs: 4,
            irreversible: vec![],
            undo_of: None,
        }
    }

    #[test]
    fn every_record_round_trips() {
        let mut sym = file_rec();
        sym.op = Op::Symlink;
        sym.fp.target = Some(JPath("/in/a.jpg".into()));
        let recs = [
            Record::Header(header()),
            Record::Mkdir {
                path: JPath("/out/x".into()),
            },
            Record::Transfer(file_rec()),
            Record::Sidecar(sym),
            Record::DupFile(FileRec {
                of: Some(JPath("/out/k.jpg".into())),
                blake3: Some("ab".repeat(32)),
                ..file_rec()
            }),
            Record::DupDelete {
                src: JPath("/in/d.jpg".into()),
                of: JPath("/out/k.jpg".into()),
                size: 3,
                blake3: Some("cd".repeat(32)),
            },
            Record::Rmdir {
                path: JPath("/in/sub".into()),
            },
            Record::JunkDelete {
                path: JPath("/in/sub/.DS_Store".into()),
            },
            Record::Unlink {
                op: Op::Copy,
                path: JPath("/out/a.jpg".into()),
                from: JPath("/in/a.jpg".into()),
            },
            Record::End {
                complete: false,
                errors: 2,
            },
        ];
        for r in &recs {
            let l = line(r);
            assert_eq!(&parse_line(l.trim_end().as_bytes()).unwrap(), r, "{l}");
        }
    }

    fn write_journal(text: &str) -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("j.jsonl");
        fs::write(&p, text).unwrap();
        (d, p)
    }

    fn body() -> String {
        let mut s = line(&Record::Header(header()));
        s += &line(&Record::Transfer(file_rec()));
        s
    }

    #[test]
    fn reader_handles_clean_truncated_and_corrupt_journals() {
        let end = line(&Record::End {
            complete: true,
            errors: 0,
        });
        let (_d, p) = write_journal(&(body() + &end));
        let j = read(&p).unwrap();
        assert_eq!(j.records.len(), 2);
        assert!(j.complete && j.ended && !j.truncated);

        // Killed: no end record, last line cut in half.
        let half = &line(&Record::Transfer(file_rec()))[..30];
        let (_d, p) = write_journal(&(body() + half));
        let j = read(&p).unwrap();
        assert_eq!(j.records.len(), 1);
        assert!(j.truncated && !j.ended && !j.complete);

        // A bad line in the middle is corruption.
        let (_d, p) = write_journal(&(body() + "garbage\n" + &end));
        assert!(read(&p).unwrap_err().contains("line 3"));

        // A newer format is refused, not mistaken for truncation.
        let v2 = body().replace("{\"v\":1,", "{\"v\":2,");
        let (_d, p) = write_journal(&v2);
        assert!(read(&p).unwrap_err().contains("unsupported"));
        let (_d, p) = write_journal(v2.trim_end());
        assert!(read(&p).unwrap_err().contains("unsupported"));

        let (_d, p) = write_journal(&line(&Record::Transfer(file_rec())));
        assert!(read(&p).unwrap_err().contains("header"));
        let (_d, p) = write_journal("");
        assert!(read(&p).unwrap_err().contains("empty"));
    }

    /// Parallel writers produce only whole lines.
    #[test]
    fn concurrent_records_never_interleave() {
        let d = tempfile::tempdir().unwrap();
        let w = Writer::create(&d.path().join("sub/j.jsonl"), false).unwrap();
        w.record(&Record::Header(header())).unwrap();
        std::thread::scope(|s| {
            for t in 0..8 {
                let w = &w;
                s.spawn(move || {
                    for i in 0..1000 {
                        let mut r = file_rec();
                        r.fp.ino = t * 10_000 + i;
                        w.record(&Record::Transfer(r)).unwrap();
                    }
                });
            }
        });
        let j = read(w.path()).unwrap();
        assert_eq!(j.records.len(), 8000);
        assert!(!j.truncated);
        assert!(Writer::create(w.path(), false).is_err(), "create_new");
    }

    #[test]
    fn fingerprints_match_until_the_file_changes() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("f");
        fs::write(&f, b"abc").unwrap();
        let fp = Fingerprint::of(&f).unwrap();
        assert!(fp.matches(&f));
        fs::write(&f, b"abcd").unwrap();
        assert!(!fp.matches(&f));
        let l = d.path().join("l");
        std::os::unix::fs::symlink("/somewhere", &l).unwrap();
        let fp = Fingerprint::of(&l).unwrap();
        assert_eq!(fp.target, Some(JPath("/somewhere".into())));
        assert!(fp.matches(&l));
        fs::remove_file(&l).unwrap();
        std::os::unix::fs::symlink("/elsewhere", &l).unwrap();
        assert!(!fp.matches(&l));
        assert!(!fp.matches(&d.path().join("missing")));
    }

    /// Review M3: a remount (new device number) is not a change.
    #[test]
    fn fingerprint_ignores_the_device_number() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("f");
        fs::write(&f, b"abc").unwrap();
        let mut fp = Fingerprint::of(&f).unwrap();
        fp.dev = fp.dev.wrapping_add(4);
        assert!(fp.matches(&f));
        fp.ino = fp.ino.wrapping_add(1);
        assert!(!fp.matches(&f), "the inode still counts");
    }
}
