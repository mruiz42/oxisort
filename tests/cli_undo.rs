//! `oxisort --undo JOURNAL` end to end (issue #3): every mode round-trips
//! (input and output manifests equal their pre-run state), and the edge
//! cases (truncated journal, changed files, dry run, undo of undo, odd
//! names, a tampered journal, Ctrl-C, journal failure) behave as planned.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::*;

/// Inputs exercising media, a no-date file, a sidecar and a duplicate.
fn populate(env: &Env) {
    env.add("dto.jpg", "dto.jpg");
    env.add("a.heic", "sub/a.heic");
    env.add("fake.arw", "raw/x.arw");
    env.write("raw/x.arw.xmp", b"<xmp/>");
    env.add("notes.txt", "notes.txt");
    env.add("dto.jpg", "sub/deeper/same-as-dto.jpg");
}

/// Runs oxisort with `args`, then undoes it, asserting both manifests are
/// back to their pre-run state. Returns the undo's output.
fn round_trip(env: &Env, args: &[&str]) -> std::process::Output {
    let (in_before, out_before) = (manifest(&env.input), manifest(&env.output));
    let o = env.run(args);
    assert_eq!(o.status.code(), Some(0), "{args:?}: {}", stderr(&o));
    assert_ne!(manifest(&env.output), out_before, "the run changed nothing");
    let u = undo(&journal_in(&env.output), &[]);
    assert_eq!(manifest(&env.input), in_before, "{args:?}: {}", stderr(&u));
    assert_eq!(
        manifest(&env.output),
        out_before,
        "{args:?}: {}",
        stderr(&u)
    );
    u
}

#[test]
fn every_mode_round_trips() {
    for args in [&[][..], &["-m"], &["-l"], &["-s"]] {
        let env = Env::new();
        populate(&env);
        let u = round_trip(&env, args);
        assert_eq!(u.status.code(), Some(0), "{args:?}: {}", stderr(&u));
    }
}

#[test]
fn variants_round_trip() {
    for args in [
        &["-m", "--skip-duplicates"][..],
        &["-o", "-d", "YYYY"],
        &["--prefix", "p/q"],
        &["-m", "--io-jobs", "1"],
    ] {
        let env = Env::new();
        populate(&env);
        let u = round_trip(&env, args);
        assert_eq!(u.status.code(), Some(0), "{args:?}: {}", stderr(&u));
    }
}

/// OUTPUT that already holds files: only what the run added goes away.
#[test]
fn existing_output_is_returned_to_its_prior_state() {
    let env = Env::new();
    populate(&env);
    fs::create_dir_all(env.output.join("2017/01/02")).unwrap();
    fs::write(env.output.join("2017/01/02/mine.txt"), b"keep me").unwrap();
    let u = round_trip(&env, &["-m"]);
    assert_eq!(u.status.code(), Some(0), "{}", stderr(&u));
}

/// `-m --rmdirs`: removed folders come back; the junk can't.
#[test]
fn rmdirs_folders_are_recreated_and_junk_is_listed() {
    let env = Env::new();
    populate(&env);
    env.write("sub/.DS_Store", b"junk");
    let junk = PathBuf::from("sub/.DS_Store");
    let in_before: Vec<_> = manifest(&env.input)
        .into_iter()
        .filter(|(p, _)| *p != junk)
        .collect();
    let o = env.run(&["-m", "--rmdirs"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(!env.input.join("sub").exists());
    let u = undo(&journal_in(&env.output), &[]);
    assert_eq!(u.status.code(), Some(0), "{}", stderr(&u));
    assert_eq!(manifest(&env.input), in_before);
    let err = stderr(&u);
    assert!(err.contains("not undoable:     1"), "{err}");
    assert!(err.contains("junk file deleted by --rmdirs"), "{err}");
    assert!(err.contains("input not fully restored"), "{err}");
}

/// `--delete-duplicates`: the deleted duplicate is listed, the rest comes
/// back, and the undo still exits 0 (plan-gate decision 3).
#[test]
fn deleted_duplicates_are_listed_as_not_undoable() {
    let env = Env::new();
    populate(&env);
    let gone = PathBuf::from("sub/deeper/same-as-dto.jpg");
    let in_before: Vec<_> = manifest(&env.input)
        .into_iter()
        .filter(|(p, _)| *p != gone)
        .collect();
    let o = env.run(&["-m", "--delete-duplicates"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let u = undo(&journal_in(&env.output), &[]);
    assert_eq!(u.status.code(), Some(0), "{}", stderr(&u));
    // The emptied folders still exist (no --rmdirs), so only the file is gone.
    assert_eq!(manifest(&env.input), in_before);
    assert!(stderr(&u).contains("was deleted"), "{}", stderr(&u));
}

/// In place (`-m in in`) and OUTPUT inside INPUT.
#[test]
fn in_place_and_nested_output_round_trip() {
    let env = Env::new();
    populate(&env);
    let before = manifest(&env.input);
    let o = assert_cmd::Command::cargo_bin("oxisort")
        .unwrap()
        .args(["--tz", "+00:00", "-m"])
        .arg(&env.input)
        .arg(&env.input)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let u = undo(&journal_in(&env.input), &[]);
    assert_eq!(u.status.code(), Some(0), "{}", stderr(&u));
    assert_eq!(manifest(&env.input), before);

    let env = Env::new();
    populate(&env);
    let before = manifest(&env.input);
    let nested = env.input.join("sorted");
    let o = assert_cmd::Command::cargo_bin("oxisort")
        .unwrap()
        .args(["--tz", "+00:00"])
        .arg(&env.input)
        .arg(&nested)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let u = undo(&journal_in(&nested), &[]);
    assert_eq!(u.status.code(), Some(0), "{}", stderr(&u));
    // `sorted/` itself stays: it holds the journals.
    let after: Vec<_> = manifest(&env.input)
        .into_iter()
        .filter(|(p, _)| *p != Path::new("sorted"))
        .collect();
    assert_eq!(after, before);
}

/// A journal whose last line was cut in half (the run was killed while
/// writing it): the rest is undone, with a warning.
#[test]
fn truncated_journal_is_undone_as_far_as_it_goes() {
    let env = Env::new();
    populate(&env);
    let (in_before, out_before) = (manifest(&env.input), manifest(&env.output));
    let o = env.run(&["-m"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let j = journal_in(&env.output);
    let text = fs::read_to_string(&j).unwrap();
    let last = text.trim_end().rfind('\n').unwrap() + 1;
    let cut = last + (text.len() - last) / 2;
    fs::write(&j, &text[..cut]).unwrap();
    let u = undo(&j, &[]);
    assert_eq!(u.status.code(), Some(0), "{}", stderr(&u));
    assert!(stderr(&u).contains("journal ends early"), "{}", stderr(&u));
    assert_eq!(manifest(&env.input), in_before);
    assert_eq!(manifest(&env.output), out_before);
}

/// A file changed since the run is left alone and fails the undo.
#[test]
fn changed_files_are_skipped_and_reported() {
    let env = Env::new();
    populate(&env);
    let o = env.run(&[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let edited = env.output.join("2017/01/02/20170102-030405123.jpg");
    fs::write(&edited, b"edited after the run").unwrap();
    let u = undo(&journal_in(&env.output), &[]);
    assert_eq!(u.status.code(), Some(1), "{}", stderr(&u));
    assert!(
        stderr(&u).contains("changed since the run"),
        "{}",
        stderr(&u)
    );
    assert_eq!(fs::read(&edited).unwrap(), b"edited after the run");
    assert_eq!(
        env.out_tree(),
        ["2017/01/02/20170102-030405123.jpg"],
        "everything else was removed"
    );
}

/// A copy whose source is gone may be the only copy left: kept.
#[test]
fn copy_without_its_source_is_kept() {
    let env = Env::new();
    env.add("dto.jpg", "dto.jpg");
    let o = env.run(&[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    fs::remove_file(env.input.join("dto.jpg")).unwrap();
    let u = undo(&journal_in(&env.output), &[]);
    assert_eq!(u.status.code(), Some(1), "{}", stderr(&u));
    assert!(stderr(&u).contains("only copy"), "{}", stderr(&u));
    assert_eq!(env.out_tree(), ["2017/01/02/20170102-030405123.jpg"]);
}

/// Review M2: a new file at the source path (a recycled camera name, a
/// re-import) doesn't make the run's copy or link redundant: kept.
#[test]
fn copy_or_link_whose_source_was_replaced_is_kept() {
    for (args, verify) in [(&[][..], &[][..]), (&[], &["--no-verify"]), (&["-l"], &[])] {
        let env = Env::new();
        let src = env.add("notes.txt", "DSC0001.txt");
        let o = env.run(args);
        assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
        let original = fs::read(&src).unwrap();
        // Replaced by a different file of the same size and name.
        fs::remove_file(&src).unwrap();
        let mut other = original.clone();
        other[0] ^= 0xff;
        fs::write(&src, &other).unwrap();
        let u = undo(&journal_in(&env.output), verify);
        assert_eq!(
            u.status.code(),
            Some(1),
            "{args:?} {verify:?}: {}",
            stderr(&u)
        );
        assert!(stderr(&u).contains("only copy"), "{}", stderr(&u));
        assert_eq!(
            fs::read(env.output.join("unknown/DSC0001.txt")).unwrap(),
            original
        );
    }
}

/// Review n2: a Finder-locked copy (the lock follows the source) is
/// unlocked and removed once proven redundant; the source keeps its lock.
#[cfg(target_os = "macos")]
#[test]
fn locked_copy_is_removed_by_undo() {
    use std::os::macos::fs::MetadataExt;
    let chflags = |flag: &str, p: &Path| {
        let ok = std::process::Command::new("chflags")
            .arg(flag)
            .arg(p)
            .status()
            .unwrap()
            .success();
        assert!(ok);
    };
    let env = Env::new();
    let src = env.add("notes.txt", "a.txt");
    chflags("uchg", &src);
    let o = env.run(&[]);
    let dst = env.output.join("unknown/a.txt");
    let u = undo(&journal_in(&env.output), &[]);
    let src_locked = fs::metadata(&src).unwrap().st_flags() & libc::UF_IMMUTABLE != 0;
    // Unlock everything first, so the tempdir can be removed whatever fails.
    chflags("nouchg", &src);
    if dst.exists() {
        chflags("nouchg", &dst);
    }
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(u.status.code(), Some(0), "{}", stderr(&u));
    assert!(!dst.exists(), "the locked copy is removed");
    assert!(src_locked, "the source keeps its lock");
}

#[test]
fn dry_run_undo_changes_nothing_and_writes_no_journal() {
    let env = Env::new();
    populate(&env);
    let o = env.run(&["-m"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let (in_after, out_after) = (manifest(&env.input), manifest(&env.output));
    let u = undo(&journal_in(&env.output), &["-n"]);
    assert_eq!(u.status.code(), Some(0), "{}", stderr(&u));
    assert!(
        stdout(&u).contains("[dry-run] would move back"),
        "{}",
        stdout(&u)
    );
    assert_eq!(manifest(&env.input), in_after);
    assert_eq!(manifest(&env.output), out_after);
    assert_eq!(journals(&env.output).len(), 1, "no undo journal");
}

/// Undo writes its own journal; undoing that redoes the run.
#[test]
fn undo_of_undo_redoes_the_run() {
    for args in [&["-m"][..], &[], &["-l"], &["-s"]] {
        let env = Env::new();
        populate(&env);
        let o = env.run(args);
        assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
        let (in_after, out_after) = (manifest(&env.input), manifest(&env.output));
        let run_journal = journal_in(&env.output);
        let u = undo(&run_journal, &[]);
        assert_eq!(u.status.code(), Some(0), "{}", stderr(&u));
        let undo_journal = journals(&env.output)
            .into_iter()
            .find(|j| *j != run_journal)
            .expect("undo journal");
        assert!(undo_journal.to_string_lossy().ends_with("-undo.jsonl"));
        let r = undo(&undo_journal, &[]);
        assert_eq!(r.status.code(), Some(0), "{args:?}: {}", stderr(&r));
        assert_eq!(manifest(&env.input), in_after, "{args:?}");
        // Copies are new files (fresh inode and timestamps of their own
        // only where the clone path isn't used), so compare contents.
        let strip = |m: Vec<(PathBuf, Item)>| -> Vec<(PathBuf, Item)> {
            m.into_iter()
                .map(|(p, i)| match i {
                    Item::File(size, h, _) => {
                        (p, Item::File(size, h, std::time::SystemTime::UNIX_EPOCH))
                    }
                    other => (p, other),
                })
                .collect()
        };
        assert_eq!(strip(manifest(&env.output)), strip(out_after), "{args:?}");
    }
}

#[test]
fn second_undo_reports_everything_already_undone() {
    let env = Env::new();
    populate(&env);
    let o = env.run(&["-m"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let j = journal_in(&env.output);
    let first = undo(&j, &[]);
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    let before = (manifest(&env.input), manifest(&env.output));
    let again = undo(&j, &[]);
    assert_eq!(again.status.code(), Some(0), "{}", stderr(&again));
    let err = stderr(&again);
    assert!(err.contains("moved back:       0"), "{err}");
    assert!(!err.contains("already undone:   0"), "{err}");
    assert_eq!((manifest(&env.input), manifest(&env.output)), before);
}

#[test]
fn odd_names_round_trip() {
    for args in [&["-m", "-o"][..], &["-o"]] {
        let env = Env::new();
        env.add("dto.jpg", "a -> b.jpg");
        env.add("a.heic", "line\nbreak.heic");
        env.add("notes.txt", "dir -> x/new\nline.txt");
        let u = round_trip(&env, args);
        assert_eq!(u.status.code(), Some(0), "{}", stderr(&u));
    }
}

/// APFS refuses names that aren't valid UTF-8, so this runs on Linux only
/// (CI gnu and musl).
#[cfg(target_os = "linux")]
#[test]
fn non_utf8_names_round_trip() {
    use std::os::unix::ffi::OsStrExt;
    let env = Env::new();
    let name = std::ffi::OsStr::from_bytes(b"caf\xe9.jpg");
    fs::copy(fixture("dto.jpg"), env.input.join(name)).unwrap();
    fs::copy(
        fixture("notes.txt"),
        env.input.join(std::ffi::OsStr::from_bytes(b"\xff.txt")),
    )
    .unwrap();
    let u = round_trip(&env, &["-m", "-o"]);
    assert_eq!(u.status.code(), Some(0), "{}", stderr(&u));
    // The undo added its own journal; check the run's.
    let run_journal = journals(&env.output)
        .into_iter()
        .find(|j| !j.to_string_lossy().ends_with("-undo.jsonl"))
        .unwrap();
    assert!(fs::read_to_string(run_journal).unwrap().contains("\"b64\""));
}

/// A hand-edited journal pointing outside the run's folders is refused
/// before anything is touched.
#[test]
fn tampered_journal_is_refused() {
    let env = Env::new();
    populate(&env);
    let o = env.run(&[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let victim = env.dir.path().join("victim.txt");
    fs::write(&victim, b"precious").unwrap();
    let j = journal_in(&env.output);
    let out_after = manifest(&env.output);
    let text = fs::read_to_string(&j).unwrap();
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let i = lines
        .iter()
        .position(|l| l.contains("\"rec\":\"transfer\""))
        .unwrap();
    let dst_start = lines[i].find("\"dst\":\"").unwrap() + 7;
    let dst_end = dst_start + lines[i][dst_start..].find('"').unwrap();
    lines[i].replace_range(dst_start..dst_end, victim.to_str().unwrap());
    fs::write(&j, lines.join("\n") + "\n").unwrap();
    let u = undo(&j, &[]);
    assert_eq!(u.status.code(), Some(2), "{}", stderr(&u));
    assert!(stderr(&u).contains("outside"), "{}", stderr(&u));
    assert_eq!(fs::read(&victim).unwrap(), b"precious");
    assert_eq!(manifest(&env.output), out_after);
}

#[test]
fn corrupt_or_missing_journal_is_a_usage_error() {
    let env = Env::new();
    let j = env.dir.path().join("j.jsonl");
    fs::write(&j, "not json\n{}\n").unwrap();
    assert_eq!(undo(&j, &[]).status.code(), Some(2));
    assert_eq!(
        undo(&env.dir.path().join("nope"), &[]).status.code(),
        Some(2)
    );
    assert_eq!(undo(env.dir.path(), &[]).status.code(), Some(2));
}

/// Ctrl-C mid-run: whatever the run did before stopping is undone fully.
#[test]
fn interrupted_run_is_undone_fully() {
    let env = Env::new();
    for i in 0..300 {
        env.add("notes.txt", &format!("d{}/n{i}.txt", i % 7));
    }
    let (in_before, out_before) = (manifest(&env.input), manifest(&env.output));
    let mut child = std::process::Command::new(assert_cmd::cargo::cargo_bin("oxisort"))
        .args(["--tz", "+00:00", "-m", "--io-jobs", "1", "-q"])
        .arg(&env.input)
        .arg(&env.output)
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    // Signal once the first file has moved, so the stop lands mid-run
    // (the handler is installed long before that; a signal earlier would
    // just kill the process). A run that finishes first is fine too.
    let first = env.output.join("unknown");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while fs::read_dir(&first).map_or(true, |mut d| d.next().is_none())
        && std::time::Instant::now() < deadline
        && child.try_wait().unwrap().is_none()
    {
        std::thread::yield_now();
    }
    // SAFETY: plain kill(2) on our own child's pid.
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGINT) };
    let status = child.wait().unwrap();
    assert!(matches!(status.code(), Some(0 | 130)), "{status:?}");
    let u = undo(&journal_in(&env.output), &[]);
    assert_eq!(u.status.code(), Some(0), "{}", stderr(&u));
    assert_eq!(manifest(&env.input), in_before);
    assert_eq!(manifest(&env.output), out_before);
}

/// A journal that can't be created stops the run before any change
/// (exit 3); `--no-journal` runs without one.
#[test]
fn journal_failure_is_fatal_unless_disabled() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new();
    populate(&env);
    let reserved = env.output.join(".oxisort");
    fs::create_dir_all(&reserved).unwrap();
    fs::set_permissions(&reserved, fs::Permissions::from_mode(0o555)).unwrap();
    let in_before = manifest(&env.input);
    let o = env.run(&["-m"]);
    // Root ignores the permission bits; nothing to check then.
    if fs::write(reserved.join("probe"), b"").is_err() {
        assert_eq!(o.status.code(), Some(3), "{}", stderr(&o));
        assert!(stderr(&o).contains("--no-journal"), "{}", stderr(&o));
        assert_eq!(manifest(&env.input), in_before);
        assert!(env.out_tree().is_empty());
        let o = env.run(&["-m", "--no-journal"]);
        assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
        assert!(!stderr(&o).contains("journal:"), "{}", stderr(&o));
        assert!(env.in_tree().is_empty());
    }
    fs::set_permissions(&reserved, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn explicit_journal_path() {
    let env = Env::new();
    populate(&env);
    let j = env.dir.path().join("run.jsonl");
    let (in_before, out_before) = (manifest(&env.input), manifest(&env.output));
    let o = env.run(&["-m", "--journal", j.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(
        stderr(&o).contains(&j.display().to_string()),
        "{}",
        stderr(&o)
    );
    assert!(journals(&env.output).is_empty());
    // An existing journal is never overwritten.
    let again = env.run(&["--journal", j.to_str().unwrap()]);
    assert_eq!(again.status.code(), Some(2), "{}", stderr(&again));
    let u = undo(&j, &["--no-journal"]);
    assert_eq!(u.status.code(), Some(0), "{}", stderr(&u));
    assert_eq!(manifest(&env.input), in_before);
    assert_eq!(manifest(&env.output), out_before);
}

/// A dry run and a run with nothing to do write no journal.
#[test]
fn no_journal_without_changes() {
    let env = Env::new();
    populate(&env);
    let o = env.run(&["-n"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(journals(&env.output).is_empty());
    let env = Env::new();
    env.write("x.xmp", b"orphan sidecar only");
    let o = env.run(&[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(journals(&env.output).is_empty());
}

/// `.oxisort` folders are never scanned or sorted, even in place.
#[test]
fn reserved_folder_is_never_sorted() {
    let env = Env::new();
    env.add("dto.jpg", "dto.jpg");
    env.write(".oxisort/journal/old.jsonl", b"{}\n");
    env.add("a.heic", "sub/.oxisort/a.heic");
    let o = env.run(&["-m"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(env.input.join(".oxisort/journal/old.jsonl").exists());
    assert!(env.input.join("sub/.oxisort/a.heic").exists());
    let o = env.run(&["--prefix", ".oxisort/x"]);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    let o = env.run(&["--duplicates-dir", ".OXISORT"]);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
}
