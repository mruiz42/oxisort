//! `oxisort --undo JOURNAL`: reverses a run from its journal (issue #3).
//!
//! The records are replayed in reverse order, serially:
//! - a moved file goes back to its source path (no-clobber, verified when
//!   it crosses volumes, missing source folders recreated);
//! - a copy, hard link or symlink is removed;
//! - a folder `--rmdirs` removed is recreated, and a folder the run created
//!   is removed once empty;
//! - deleted duplicates and junk files can't come back: they are listed.
//!
//! Nothing is ever forced. A file whose fingerprint (size, mtime, inode, or
//! link target) no longer matches the journal was changed since the run,
//! so it is left alone and reported as an error. A file already back in
//! place counts as "already undone", so undo can safely run again after an
//! interruption. Every path must lie under the INPUT or OUTPUT recorded in
//! the journal's header (which can't be `/`), so an edited record can't
//! point undo elsewhere; an edited header can widen that, but every removal
//! and move-back is still gated by the recorded fingerprint. A copy or hard
//! link is removed only while its source provably still holds the same
//! content. Undo writes its own journal, so it can itself be undone.

use std::fmt::Write as _;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

use crate::exec::{self, Stop};
use crate::fsops::{self, WriteOpts};
use crate::journal::{self, FileRec, Header, JPath, Journal, Op, Record, Writer};
use crate::logging::ACTION;
use crate::model::{JournalTarget, NotRun, UndoConfig};

/// Why undo refused to start.
#[derive(Debug, thiserror::Error)]
pub enum UndoError {
    /// A bad or unsafe journal (exit 2); nothing was changed.
    #[error("{0}")]
    Usage(String),
    /// Undo's own journal can't be created (exit 3); nothing was changed.
    #[error("{0}")]
    Fatal(String),
}

/// What an undo did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct UndoSummary {
    pub dry_run: bool,
    /// Moved files put back at their source path.
    pub restored: usize,
    /// Copies, hard links and symlinks removed.
    pub removed: usize,
    /// Files made again (undoing an undo's removals).
    pub recreated: usize,
    pub dirs_recreated: usize,
    pub dirs_removed: usize,
    /// Records whose effect was already reversed (a second undo).
    pub already_undone: usize,
    /// Deleted duplicates and junk files: listed, can't be restored.
    pub not_undoable: Vec<String>,
    /// Files left alone because they changed or something is in the way.
    pub errors: Vec<String>,
    /// The journal ended early (the run was killed).
    pub journal_ended_early: bool,
    pub interrupted: bool,
    pub journal_failed: bool,
    /// Undo's own journal.
    pub journal_path: Option<PathBuf>,
}

impl UndoSummary {
    /// 130 after Ctrl-C; 1 if any file was left alone or the journal
    /// failed; else 0. Items that can't be undone don't fail the undo
    /// (plan-gate decision 3): the run announced them.
    pub fn exit_code(&self) -> u8 {
        if self.interrupted {
            130
        } else if !self.errors.is_empty() || self.journal_failed {
            1
        } else {
            0
        }
    }

    /// The human-readable summary.
    pub fn render(&self, secs: f64) -> String {
        let verb = if self.dry_run { "undo dry run" } else { "undo" };
        let ended = if self.journal_failed {
            "stopped: journal could not be written after"
        } else if self.interrupted {
            "interrupted after"
        } else {
            "finished in"
        };
        let mut s = String::new();
        let _ = writeln!(s, "oxisort: {verb} {ended} {secs:.2} s");
        let _ = writeln!(s, "  moved back:       {}", self.restored);
        let _ = writeln!(s, "  removed:          {} (copies and links)", self.removed);
        if self.recreated > 0 {
            let _ = writeln!(s, "  recreated:        {}", self.recreated);
        }
        let _ = writeln!(
            s,
            "  folders:          recreated {}, removed {}",
            self.dirs_recreated, self.dirs_removed
        );
        let _ = writeln!(s, "  already undone:   {}", self.already_undone);
        let _ = writeln!(s, "  not undoable:     {}", self.not_undoable.len());
        for n in &self.not_undoable {
            let _ = writeln!(s, "    {n}");
        }
        let _ = writeln!(s, "  errors:           {}", self.errors.len());
        for e in &self.errors {
            let _ = writeln!(s, "    {e}");
        }
        if let Some(j) = &self.journal_path {
            let _ = writeln!(s, "  journal:          {}", j.display());
        }
        if self.dry_run {
            let _ = writeln!(s, "  (dry run, nothing changed)");
        }
        s.trim_end().to_owned()
    }
}

/// Reverses the run recorded in `cfg.journal`.
///
/// # Errors
/// [`UndoError::Usage`] for an unreadable, corrupt, wrong-version or
/// out-of-bounds journal; [`UndoError::Fatal`] when undo's own journal
/// can't be created. Nothing is changed in either case.
pub fn run(cfg: &UndoConfig, stop: &Stop) -> Result<UndoSummary, UndoError> {
    let started = Instant::now();
    let j = journal::read(&cfg.journal).map_err(UndoError::Usage)?;
    check_contained(&j)?;
    if !j.ended {
        log::warn!(
            "journal ends early (the run was killed); up to {} operations in flight may be \
             missing from it and stay where they are",
            j.header.io_jobs
        );
    }
    let writer = if cfg.dry_run {
        None
    } else {
        open_journal(cfg, &j.header)?
    };
    let mut u = Undo {
        dry_run: cfg.dry_run,
        opts: WriteOpts {
            durable: cfg.durable,
            verify: cfg.verify,
        },
        journal: writer.as_ref(),
        stop,
        sum: UndoSummary {
            dry_run: cfg.dry_run,
            journal_ended_early: !j.ended,
            ..UndoSummary::default()
        },
    };
    for rec in j.records.iter().rev() {
        if let Some(why) = stop.reason() {
            match why {
                NotRun::JournalFailed => u.sum.journal_failed = true,
                _ => u.sum.interrupted = true,
            }
            break;
        }
        u.step(rec);
    }
    let mut summary = u.sum;
    if let Some(w) = &writer {
        let end = Record::End {
            complete: stop.reason().is_none(),
            errors: summary.errors.len(),
        };
        exec::note(Some(w), stop, &end);
        if stop.reason() == Some(NotRun::JournalFailed) {
            summary.journal_failed = true;
        }
        summary.journal_path = Some(w.path().to_path_buf());
    }
    if !summary.not_undoable.is_empty() {
        log::warn!(
            "input not fully restored: {} deleted files cannot be undone",
            summary.not_undoable.len()
        );
    }
    log::info!(
        target: crate::logging::SUMMARY,
        "{}",
        summary.render(started.elapsed().as_secs_f64())
    );
    Ok(summary)
}

/// Every path a record names must be absolute, free of `.`/`..`, and under
/// the run's INPUT or OUTPUT. Checked for the whole journal before any
/// change, so a crafted journal is refused outright.
fn check_contained(j: &Journal) -> Result<(), UndoError> {
    let roots = [&j.header.input.0, &j.header.output.0];
    for root in roots {
        // `/` would make every path "contained" (review m2).
        let named = root.components().any(|c| matches!(c, Component::Normal(_)));
        if !clean_absolute(root) || !named {
            return Err(UndoError::Usage(format!(
                "journal header: {} is not a usable input or output folder",
                root.display()
            )));
        }
    }
    let ok = |p: &JPath| clean_absolute(&p.0) && roots.iter().any(|r| p.0.starts_with(r));
    for (i, rec) in j.records.iter().enumerate() {
        let paths: Vec<&JPath> = match rec {
            Record::Header(_) | Record::End { .. } => vec![],
            Record::Mkdir { path } | Record::Rmdir { path } | Record::JunkDelete { path } => {
                vec![path]
            }
            Record::Transfer(f) | Record::Sidecar(f) | Record::DupFile(f) => vec![&f.src, &f.dst],
            Record::DupDelete { src, .. } => vec![src],
            Record::Unlink { path, from, .. } => vec![path, from],
        };
        if let Some(bad) = paths.into_iter().find(|p| !ok(p)) {
            return Err(UndoError::Usage(format!(
                "journal record {}: {} is outside the run's input and output; nothing was undone",
                i + 2,
                bad.0.display()
            )));
        }
    }
    Ok(())
}

fn clean_absolute(p: &Path) -> bool {
    p.is_absolute()
        && p.components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
}

/// Opens undo's own journal (next to the run's journals by default).
fn open_journal(cfg: &UndoConfig, run: &Header) -> Result<Option<Writer>, UndoError> {
    let w = match &cfg.journal_out {
        JournalTarget::Disabled => return Ok(None),
        JournalTarget::Default => Writer::create_in(
            &run.output.0.join(journal::RESERVED_DIR).join("journal"),
            "-undo",
            cfg.durable,
        ),
        JournalTarget::File(p) => Writer::create(p, cfg.durable),
    };
    let fatal = |e: io::Error| {
        UndoError::Fatal(format!(
            "cannot create the undo journal: {e} (use --no-journal to undo without one)"
        ))
    };
    let w = w.map_err(fatal)?;
    let header = Header {
        oxisort: env!("CARGO_PKG_VERSION").to_owned(),
        argv: cfg.argv.iter().map(|a| JPath(a.into())).collect(),
        mode: "undo".to_owned(),
        input: run.input.clone(),
        output: run.output.clone(),
        started: journal::now_rfc3339(),
        verify: cfg.verify,
        durable: cfg.durable,
        delete_duplicates: false,
        rmdirs: false,
        io_jobs: 1,
        irreversible: vec![],
        undo_of: Some(JPath(cfg.journal.clone())),
    };
    w.record(&Record::Header(header)).map_err(fatal)?;
    Ok(Some(w))
}

struct Undo<'a> {
    dry_run: bool,
    opts: WriteOpts,
    journal: Option<&'a Writer>,
    stop: &'a Stop,
    sum: UndoSummary,
}

fn emit(line: &str) {
    log::info!(target: ACTION, "{line}");
}

fn exists(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

impl Undo<'_> {
    fn step(&mut self, rec: &Record) {
        match rec {
            Record::Header(_) | Record::End { .. } => {}
            Record::Transfer(f) | Record::Sidecar(f) | Record::DupFile(f) => match f.op {
                Op::Move => self.move_back(f),
                Op::Copy | Op::Link | Op::Symlink => self.remove_created(f),
            },
            Record::Unlink { op, path, from } => self.recreate(*op, &path.0, &from.0),
            Record::Mkdir { path } => self.remove_dir(&path.0),
            Record::Rmdir { path } => self.recreate_dir(&path.0),
            Record::DupDelete { src, of, .. } => self.sum.not_undoable.push(format!(
                "{}: duplicate of {} was deleted",
                src.0.display(),
                of.0.display()
            )),
            Record::JunkDelete { path } => self.sum.not_undoable.push(format!(
                "{}: junk file deleted by --rmdirs",
                path.0.display()
            )),
        }
    }

    fn error(&mut self, msg: String) {
        log::error!("{msg}");
        self.sum.errors.push(msg);
    }

    fn note(&self, rec: &Record) {
        exec::note(self.journal, self.stop, rec);
    }

    /// Creates the missing folders above `path`, journaling each one.
    fn make_parents(&self, path: &Path) -> io::Result<()> {
        let Some(parent) = path.parent() else {
            return Ok(());
        };
        let mut created = Vec::new();
        let r = exec::create_levels(parent, &mut created);
        for level in &created {
            self.note(&Record::Mkdir { path: level.into() });
        }
        r
    }

    /// Journals a file undo just put in place.
    fn note_file(&mut self, op: Op, src: &Path, dst: &Path, how: &str, h: Option<blake3::Hash>) {
        if self.journal.is_none() {
            return;
        }
        match exec::file_rec(op, src, dst, None, how, h) {
            Ok(rec) => self.note(&Record::Transfer(rec)),
            Err(e) => {
                log::error!("{}: cannot fingerprint for the journal: {e}", dst.display());
                self.stop.request(NotRun::JournalFailed);
            }
        }
    }

    fn move_back(&mut self, f: &FileRec) {
        let (dst, src) = (&f.dst.0, &f.src.0);
        if !exists(dst) {
            let back = fs::symlink_metadata(src).is_ok_and(|m| m.len() == f.fp.size);
            if back {
                self.sum.already_undone += 1;
            } else {
                self.error(format!(
                    "{}: gone, so {} can't be restored",
                    dst.display(),
                    src.display()
                ));
            }
            return;
        }
        if !f.fp.matches(dst) {
            return self.error(format!(
                "{}: changed since the run; left in place (not moved back to {})",
                dst.display(),
                src.display()
            ));
        }
        if exists(src) {
            return self.error(format!(
                "{}: something is there now; {} left in place",
                src.display(),
                dst.display()
            ));
        }
        if self.dry_run {
            emit(&format!(
                "[dry-run] would move back {} -> {}",
                dst.display(),
                src.display()
            ));
            self.sum.restored += 1;
            return;
        }
        if let Err(e) = self.make_parents(src) {
            return self.error(format!("{}: create folder: {e}", src.display()));
        }
        match fsops::move_file(dst, src, &self.opts) {
            Ok((how, hash)) => {
                self.note_file(Op::Move, dst, src, exec::move_how(how), hash);
                emit(&format!("move back {} -> {}", dst.display(), src.display()));
                self.sum.restored += 1;
            }
            Err(e) => self.error(format!("{}: move back: {e}", dst.display())),
        }
    }

    /// Removes a copy, hard link or symlink the run made. A copy or hard
    /// link is kept when its source is gone: it may be the only one left.
    fn remove_created(&mut self, f: &FileRec) {
        let (dst, src) = (&f.dst.0, &f.src.0);
        if !exists(dst) {
            self.sum.already_undone += 1;
            return;
        }
        if !f.fp.matches(dst) {
            return self.error(format!(
                "{}: changed since the run; left in place",
                dst.display()
            ));
        }
        if let Some(why) = self.source_differs(f) {
            return self.error(format!(
                "{}: its source {} {why}, so this may be the only copy; left in place",
                dst.display(),
                src.display()
            ));
        }
        if self.dry_run {
            emit(&format!("[dry-run] would remove {}", dst.display()));
            self.sum.removed += 1;
            return;
        }
        // A copy keeps its source's Finder lock (uchg), which forbids the
        // unlink. It is proven redundant above, so unlock it. Never for a
        // hard link: the flags belong to the inode the source shares.
        if f.op == Op::Copy {
            if let Err(e) = fsops::clear_lock_flags(dst) {
                return self.error(format!(
                    "{}: cannot unlock it to remove it: {e}",
                    dst.display()
                ));
            }
        }
        match fs::remove_file(dst) {
            Ok(()) => {
                self.note(&Record::Unlink {
                    op: f.op,
                    path: dst.into(),
                    from: src.into(),
                });
                emit(&format!("remove {}", dst.display()));
                self.sum.removed += 1;
            }
            Err(e) => self.error(format!("{}: remove: {e}", dst.display())),
        }
    }

    /// Why the source of a copy or hard link no longer proves the run's file
    /// is redundant (review M2: a recycled camera file name, a re-import),
    /// or `None` when it does. A symlink holds no data, so it never matters.
    fn source_differs(&self, f: &FileRec) -> Option<&'static str> {
        let (dst, src) = (&f.dst.0, &f.src.0);
        let Ok(m) = fs::symlink_metadata(src) else {
            return (f.op != Op::Symlink).then_some("is gone");
        };
        match f.op {
            Op::Symlink | Op::Move => None,
            // The same inode: removing one name loses nothing.
            Op::Link => (fsops::dev_ino(src).ok() != fsops::dev_ino(dst).ok())
                .then_some("is a different file now"),
            Op::Copy => {
                if !m.is_file() || m.len() != f.fp.size {
                    return Some("changed");
                }
                if self.opts.verify {
                    // Same bytes: the strong check, and it holds where the
                    // copy's mtime was rounded (exFAT).
                    let same = matches!(
                        (fsops::hash_with_buf(src), fsops::hash_with_buf(dst)),
                        (Ok(a), Ok(b)) if a == b
                    );
                    (!same).then_some("changed (blake3 differs)")
                } else {
                    // --no-verify: copies keep the source's mtime.
                    let mtime = (m.mtime(), u32::try_from(m.mtime_nsec()).unwrap_or(0));
                    (mtime != f.fp.mtime).then_some("changed (modification time differs)")
                }
            }
        }
    }

    /// Undoing an undo's `unlink`: makes the copy, link or symlink again.
    fn recreate(&mut self, op: Op, path: &Path, from: &Path) {
        if exists(path) {
            let same = match op {
                Op::Symlink => fs::read_link(path).is_ok_and(|t| t == from),
                Op::Link => fsops::dev_ino(path).ok() == fsops::dev_ino(from).ok(),
                Op::Copy | Op::Move => true,
            };
            if same {
                self.sum.already_undone += 1;
            } else {
                self.error(format!("{}: something else is there now", path.display()));
            }
            return;
        }
        if !exists(from) {
            return self.error(format!(
                "{}: its source {} is gone; not recreated",
                path.display(),
                from.display()
            ));
        }
        if self.dry_run {
            emit(&format!("[dry-run] would recreate {}", path.display()));
            self.sum.recreated += 1;
            return;
        }
        if let Err(e) = self.make_parents(path) {
            return self.error(format!("{}: create folder: {e}", path.display()));
        }
        let r = match op {
            Op::Copy | Op::Move => fsops::copy_file(from, path, &self.opts).map(exec::copy_how),
            Op::Link => fsops::hard_link(from, path, &self.opts).map(|()| "linked"),
            Op::Symlink => fsops::symlink(from, path, &self.opts).map(|()| "symlinked"),
        };
        match r {
            Ok(how) => {
                self.note_file(op, from, path, how, None);
                emit(&format!(
                    "recreate {} -> {}",
                    from.display(),
                    path.display()
                ));
                self.sum.recreated += 1;
            }
            Err(e) => self.error(format!("{}: recreate: {e}", path.display())),
        }
    }

    /// Removes a folder the run created, if it is empty now.
    fn remove_dir(&mut self, dir: &Path) {
        if self.dry_run {
            if exists(dir) {
                emit(&format!(
                    "[dry-run] would rmdir {} (if empty)",
                    dir.display()
                ));
            }
            return;
        }
        match fs::remove_dir(dir) {
            Ok(()) => {
                self.note(&Record::Rmdir { path: dir.into() });
                emit(&format!("rmdir {}", dir.display()));
                self.sum.dirs_removed += 1;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            // Holds something the run didn't put there (or a journal).
            Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => {
                log::debug!("kept {} (not empty)", dir.display());
            }
            Err(e) => log::warn!("{}: not removed: {e}", dir.display()),
        }
    }

    /// Recreates a source folder `--rmdirs` removed.
    fn recreate_dir(&mut self, dir: &Path) {
        if exists(dir) {
            self.sum.already_undone += 1;
            return;
        }
        if self.dry_run {
            emit(&format!("[dry-run] would mkdir {}", dir.display()));
            self.sum.dirs_recreated += 1;
            return;
        }
        let mut created = Vec::new();
        let r = exec::create_levels(dir, &mut created);
        for level in &created {
            self.note(&Record::Mkdir { path: level.into() });
        }
        match r {
            Ok(()) => {
                emit(&format!("mkdir {}", dir.display()));
                self.sum.dirs_recreated += 1;
            }
            Err(e) => self.error(format!("{}: recreate folder: {e}", dir.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn journal_with(records: Vec<Record>) -> Journal {
        Journal {
            header: Header {
                oxisort: "x".to_owned(),
                argv: vec![],
                mode: "copy".to_owned(),
                input: JPath("/in".into()),
                output: JPath("/out".into()),
                started: String::new(),
                verify: true,
                durable: false,
                delete_duplicates: false,
                rmdirs: false,
                io_jobs: 4,
                irreversible: vec![],
                undo_of: None,
            },
            records,
            truncated: false,
            complete: true,
            ended: true,
        }
    }

    #[test]
    fn containment_refuses_paths_outside_the_roots() {
        let mk = |p: &str| Record::Mkdir {
            path: JPath(p.into()),
        };
        assert!(check_contained(&journal_with(vec![mk("/out/2017"), mk("/in/a")])).is_ok());
        let mut rooted = journal_with(vec![]);
        rooted.header.input = JPath("/".into());
        assert!(
            check_contained(&rooted)
                .unwrap_err()
                .to_string()
                .contains("usable")
        );
        for bad in ["/etc", "/out/../etc", "relative", "/inx/a"] {
            let err = check_contained(&journal_with(vec![mk(bad)])).unwrap_err();
            assert!(err.to_string().contains("outside"), "{bad}: {err}");
        }
        let unlink = Record::Unlink {
            op: Op::Copy,
            path: JPath("/out/a".into()),
            from: JPath("/home/x".into()),
        };
        assert!(check_contained(&journal_with(vec![unlink])).is_err());
    }

    #[test]
    fn exit_codes() {
        let mut s = UndoSummary::default();
        assert_eq!(s.exit_code(), 0);
        s.not_undoable.push("x".to_owned());
        assert_eq!(s.exit_code(), 0, "announced losses don't fail the undo");
        s.errors.push("changed".to_owned());
        assert_eq!(s.exit_code(), 1);
        s.interrupted = true;
        assert_eq!(s.exit_code(), 130);
    }
}
