use std::path::{Path, PathBuf};

/// Name of the quarantine folder created inside the scan root.
pub const QUARANTINE_DIR_NAME: &str = ".duplicates";

/// One completed move, enough to undo it and to audit it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveRecord {
    pub original: PathBuf,
    pub moved: PathBuf,
}

/// Moves `from` to `to`, falling back to copy + fsync + remove when the two
/// paths live on different volumes (where a plain rename fails).
pub fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    match std::fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(err) if is_cross_device(&err) => copy_then_remove(from, to),
        Err(err) => Err(err),
    }
}

/// Copies `from` to `to` and flushes the copy to disk before returning. The
/// source is left in place. The source's permissions are applied after the
/// data is written: copying them first (as `fs::copy` does) would make a
/// read-only source produce a read-only destination that cannot be synced.
pub fn copy_file(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut source = std::fs::File::open(from)?;
    let permissions = source.metadata()?.permissions();
    let mut destination = std::fs::File::create(to)?;
    let written = std::io::copy(&mut source, &mut destination).and_then(|_| destination.sync_all());
    drop(destination);
    let result = written.and_then(|()| std::fs::set_permissions(to, permissions));
    if result.is_err() {
        let _ = std::fs::remove_file(to);
    }
    result
}

fn is_cross_device(err: &std::io::Error) -> bool {
    if err.kind() == std::io::ErrorKind::CrossesDevices {
        return true;
    }
    match err.raw_os_error() {
        // ERROR_NOT_SAME_DEVICE on Windows, EXDEV on Unix.
        Some(code) => (cfg!(windows) && code == 17) || (cfg!(unix) && code == 18),
        None => false,
    }
}

/// Copies `from` to `to`, flushes the copy to disk, then deletes `from`.
///
/// On any failure the copy at `to` is removed and `from` is left untouched.
fn copy_then_remove(from: &Path, to: &Path) -> std::io::Result<()> {
    let result = (|| {
        copy_file(from, to)?;
        std::fs::remove_file(from)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(to);
    }
    result
}

/// Moves a duplicate file into `<root>/.duplicates/`, returning the new path.
///
/// The file must exist, live inside `root`, and not already be quarantined.
/// Name collisions get a " (n)" suffix.
pub fn move_to_quarantine(root: &Path, path: &Path) -> std::io::Result<PathBuf> {
    let canonical_root = root.canonicalize()?;
    let canonical_path = path.canonicalize()?; // fails when the file is missing

    if !canonical_path.starts_with(&canonical_root) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "{} is outside the scan root {}",
                canonical_path.display(),
                canonical_root.display()
            ),
        ));
    }
    if !canonical_path.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is not a file", canonical_path.display()),
        ));
    }

    let quarantine = canonical_root.join(QUARANTINE_DIR_NAME);
    if canonical_path.starts_with(&quarantine) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is already quarantined", canonical_path.display()),
        ));
    }
    std::fs::create_dir_all(&quarantine)?;

    let file_name = canonical_path
        .file_name()
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "path has no file name")
        })?
        .to_string_lossy()
        .to_string();
    let (stem, extension) = match file_name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem.to_string(), format!(".{extension}")),
        _ => (file_name.clone(), String::new()),
    };

    let mut destination = quarantine.join(&file_name);
    let mut counter = 1u32;
    while destination.exists() {
        destination = quarantine.join(format!("{stem} ({counter}){extension}"));
        counter += 1;
    }

    move_file(&canonical_path, &destination)?;
    Ok(destination)
}

/// Like [`move_to_quarantine`], but refuses when the file changed since it was
/// scanned (size or modification time differ) - a stale cache row must never
/// authorize moving a file whose content is no longer what was reviewed.
pub fn move_to_quarantine_if_unchanged(
    root: &Path,
    path: &Path,
    expected_size: u64,
    expected_mtime: i64,
) -> std::io::Result<PathBuf> {
    let metadata = std::fs::metadata(path)?;
    if metadata.len() != expected_size || crate::scan::mtime_millis(&metadata) != expected_mtime {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "{} changed since it was scanned; rescan before moving it",
                path.display()
            ),
        ));
    }
    move_to_quarantine(root, path)
}

/// Moves a quarantined file back to its original location.
pub fn undo_move(record: &MoveRecord) -> std::io::Result<()> {
    if record.original.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!(
                "{} already exists; refusing to overwrite it",
                record.original.display()
            ),
        ));
    }
    if let Some(parent) = record.original.parent() {
        std::fs::create_dir_all(parent)?;
    }
    move_file(&record.moved, &record.original)
}

fn csv_field(value: &str) -> String {
    if value.contains([',', '"', '\n']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

/// Replaces `duplicate` with a hard link to `keeper`, reclaiming the
/// duplicate's disk space while keeping its path usable.
///
/// Refuses when the two files have different permissions: the replacement
/// would silently change who can read or write the path.
pub fn replace_with_hardlink(keeper: &Path, duplicate: &Path) -> std::io::Result<()> {
    hardlink_replace(keeper, duplicate, false)
}

/// Like [`replace_with_hardlink`], but `force` skips the permission check
/// (the user opted in through `Config::force_hardlink`).
pub fn replace_with_hardlink_force(keeper: &Path, duplicate: &Path) -> std::io::Result<()> {
    hardlink_replace(keeper, duplicate, true)
}

fn hardlink_replace(keeper: &Path, duplicate: &Path, force: bool) -> std::io::Result<()> {
    let keeper = keeper.canonicalize()?;
    let duplicate = duplicate.canonicalize()?;
    if keeper == duplicate {
        return Ok(());
    }
    if !force {
        ensure_permissions_match(&keeper, &duplicate, "enable force hardlink to replace anyway")?;
    }
    swap_in_place(&keeper, &duplicate, "vdf-link-tmp", |keeper, temp| {
        std::fs::hard_link(keeper, temp)
    })
}

/// Replaces `duplicate` with a symbolic link to `keeper`, reclaiming the
/// duplicate's disk space while keeping its path usable.
///
/// Refuses when the two files have different permissions: the replacement
/// would silently change who can read or write the path.
pub fn replace_with_symlink(keeper: &Path, duplicate: &Path) -> std::io::Result<()> {
    let keeper = keeper.canonicalize()?;
    let duplicate = duplicate.canonicalize()?;
    if keeper == duplicate {
        return Ok(());
    }
    ensure_permissions_match(&keeper, &duplicate, "refusing to replace with a symlink")?;
    swap_in_place(&keeper, &duplicate, "vdf-symlink-tmp", create_symlink)
}

/// Creates a symbolic link to `target` at `link`.
#[cfg(unix)]
fn create_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn create_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_file(target, link)
}

#[cfg(not(any(unix, windows)))]
fn create_symlink(_target: &Path, _link: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "symbolic links are not supported on this platform",
    ))
}

/// Replaces `duplicate`'s data with a copy-on-write clone of `keeper`'s,
/// reclaiming the duplicate's disk space while keeping its path usable.
///
/// Unlike a link, a reflink never shares later writes: each path keeps its own
/// copy-on-write view. On success the duplicate is trimmed to the keeper's
/// length. If the clone succeeded but that trim fails, the returned error says
/// so: the duplicate then holds the cloned data with a stale tail, not its
/// unchanged original.
///
/// On filesystems without reflink support (or platforms without a clone
/// primitive) this fails before touching the duplicate.
///
/// Windows block cloning is limited: the extents must be cluster-aligned, the
/// source must stay under 4 GiB and the destination must already be at least
/// as large as the source.
pub fn reflink_replace(keeper: &Path, duplicate: &Path) -> std::io::Result<()> {
    let keeper = keeper.canonicalize()?;
    let duplicate = duplicate.canonicalize()?;
    if keeper == duplicate {
        return Ok(());
    }
    let source = std::fs::File::open(&keeper)?;
    let keeper_len = source.metadata()?.len();
    let target = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&duplicate)?;
    reflink_file(&source, &target)?;
    trim_reflink_tail(&target, keeper_len)
}

/// Trims a successful clone to the keeper's length: neither FICLONE nor block
/// cloning shrinks a larger destination on its own. The error says the clone
/// already succeeded, because the duplicate is no longer untouched by then.
fn trim_reflink_tail(target: &std::fs::File, keeper_len: u64) -> std::io::Result<()> {
    if target.metadata()?.len() <= keeper_len {
        return Ok(());
    }
    target.set_len(keeper_len).map_err(|err| {
        std::io::Error::new(
            err.kind(),
            format!(
                "the clone succeeded but the duplicate's tail could not be trimmed to {keeper_len} bytes: {err}"
            ),
        )
    })
}

/// Clones `source`'s data into `target` (already opened for reading and
/// writing). Both primitives below are all-or-nothing: a failure leaves the
/// target's content untouched.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn reflink_file(source: &std::fs::File, target: &std::fs::File) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;

    // _IOW(0x94, 9, int): clone the whole source file into the target.
    const FICLONE: std::ffi::c_ulong = 0x4004_9409;
    unsafe extern "C" {
        fn ioctl(fd: std::ffi::c_int, request: std::ffi::c_ulong, ...) -> std::ffi::c_int;
    }

    // SAFETY: both descriptors are open for the duration of the call and
    // FICLONE takes the source descriptor as its third argument.
    let result = unsafe { ioctl(target.as_raw_fd(), FICLONE, source.as_raw_fd()) };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn reflink_file(source: &std::fs::File, target: &std::fs::File) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;

    #[repr(C)]
    struct DuplicateExtentsData {
        file_handle: *mut std::ffi::c_void,
        source_file_offset: i64,
        target_file_offset: i64,
        byte_count: i64,
    }

    // CTL_CODE(FILE_DEVICE_FILE_SYSTEM, 209, METHOD_BUFFERED, FILE_WRITE_DATA).
    const FSCTL_DUPLICATE_EXTENTS_TO_FILE: u32 = 0x0009_8344;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        #[link_name = "DeviceIoControl"]
        fn device_io_control(
            device: *mut std::ffi::c_void,
            code: u32,
            in_buffer: *mut std::ffi::c_void,
            in_size: u32,
            out_buffer: *mut std::ffi::c_void,
            out_size: u32,
            returned: *mut u32,
            overlapped: *mut std::ffi::c_void,
        ) -> i32;
    }

    let source_len = source.metadata()?.len();
    let byte_count = i64::try_from(source_len).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "file is too large to reflink")
    })?;
    let mut data = DuplicateExtentsData {
        file_handle: source.as_raw_handle(),
        source_file_offset: 0,
        target_file_offset: 0,
        byte_count,
    };
    let mut returned = 0u32;
    // A failed call is all-or-nothing: the duplicate keeps its content.
    // shortcut: Windows block cloning needs cluster-aligned offsets, <4 GiB and a destination at least as large as the source; upgrade when ReFS becomes a target
    // SAFETY: `data` outlives the call, its handle is a live source handle and
    // the target handle was opened with read and write access.
    let ok = unsafe {
        device_io_control(
            target.as_raw_handle(),
            FSCTL_DUPLICATE_EXTENTS_TO_FILE,
            std::ptr::from_mut(&mut data).cast(),
            std::mem::size_of::<DuplicateExtentsData>() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux", target_os = "android")))]
fn reflink_file(_source: &std::fs::File, _target: &std::fs::File) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "reflink is not supported on this platform",
    ))
}

/// Refuses when the two files have different permissions, with `hint`
/// appended to the message.
fn ensure_permissions_match(
    keeper: &Path,
    duplicate: &Path,
    hint: &str,
) -> std::io::Result<()> {
    if permissions_equal(&std::fs::metadata(keeper)?, &std::fs::metadata(duplicate)?) {
        return Ok(());
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        format!(
            "{} and {} have different permissions; {hint}",
            keeper.display(),
            duplicate.display()
        ),
    ))
}

/// Creates the replacement at a hidden temporary name next to `duplicate`
/// with `create`, then swaps it in: a failure at any point never loses the
/// duplicate.
fn swap_in_place(
    keeper: &Path,
    duplicate: &Path,
    temp_suffix: &str,
    create: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let temp = duplicate.with_file_name(format!(
        ".{}.{temp_suffix}",
        duplicate
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    ));
    let _ = std::fs::remove_file(&temp);
    create(keeper, &temp)?;
    if let Err(err) = std::fs::remove_file(duplicate) {
        let _ = std::fs::remove_file(&temp);
        return Err(err);
    }
    std::fs::rename(&temp, duplicate)
}

/// True when both files carry the same permissions: the readonly flag
/// everywhere, and mode's low 9 bits, uid and gid additionally on Unix.
pub fn permissions_equal(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    let readonly_equal = a.permissions().readonly() == b.permissions().readonly();
    #[cfg(unix)]
    let readonly_equal = {
        use std::os::unix::fs::MetadataExt;

        const PERMISSION_BITS: u32 = 0o777;
        readonly_equal
            && (a.mode() & PERMISSION_BITS) == (b.mode() & PERMISSION_BITS)
            && a.uid() == b.uid()
            && a.gid() == b.gid()
    };
    readonly_equal
}

/// Appends audit rows (timestamp, original, moved) as CSV to `log_path`.
pub fn append_move_log(log_path: &Path, records: &[MoveRecord]) -> std::io::Result<()> {
    use std::io::Write;

    if records.is_empty() {
        return Ok(());
    }
    if let Some(parent) = log_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)?;
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    for record in records {
        writeln!(
            file,
            "{timestamp},{},{}",
            csv_field(&record.original.display().to_string()),
            csv_field(&record.moved.display().to_string())
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn setup() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("library");
        fs::create_dir(&root).unwrap();
        (dir, root)
    }

    #[test]
    fn moves_file_into_quarantine() {
        let (_dir, root) = setup();
        let file = root.join("a.mp4");
        fs::write(&file, b"content").unwrap();

        let moved = move_to_quarantine(&root, &file).unwrap();

        assert!(!file.exists());
        assert!(moved.exists());
        assert_eq!(moved.file_name().unwrap(), "a.mp4");
        assert_eq!(fs::read(&moved).unwrap(), b"content");
        assert!(moved.starts_with(root.canonicalize().unwrap().join(QUARANTINE_DIR_NAME)));
    }

    #[test]
    fn rejects_path_outside_root() {
        let (_dir, root) = setup();
        let outside = _dir.path().join("outside.mp4");
        fs::write(&outside, b"x").unwrap();

        let err = move_to_quarantine(&root, &outside).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert!(outside.exists(), "file must not be moved");
    }

    #[test]
    fn rejects_missing_file() {
        let (_dir, root) = setup();
        assert!(move_to_quarantine(&root, &root.join("nope.mp4")).is_err());
    }

    #[test]
    fn rejects_file_already_in_quarantine() {
        let (_dir, root) = setup();
        let file = root.join("a.mp4");
        fs::write(&file, b"x").unwrap();
        let moved = move_to_quarantine(&root, &file).unwrap();

        let err = move_to_quarantine(&root, &moved).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    }

    #[test]
    fn name_collisions_get_a_suffix() {
        let (_dir, root) = setup();
        let sub = root.join("sub");
        fs::create_dir(&sub).unwrap();
        let first = root.join("a.mp4");
        let second = sub.join("a.mp4");
        fs::write(&first, b"first").unwrap();
        fs::write(&second, b"second").unwrap();

        let moved_first = move_to_quarantine(&root, &first).unwrap();
        let moved_second = move_to_quarantine(&root, &second).unwrap();

        assert_eq!(moved_first.file_name().unwrap(), "a.mp4");
        assert_eq!(moved_second.file_name().unwrap(), "a (1).mp4");
        assert_eq!(fs::read(&moved_first).unwrap(), b"first");
        assert_eq!(fs::read(&moved_second).unwrap(), b"second");
    }

    #[test]
    fn unchanged_file_moves() {
        let (_dir, root) = setup();
        let file = root.join("a.mp4");
        fs::write(&file, b"content").unwrap();
        let metadata = fs::metadata(&file).unwrap();
        let mtime = crate::scan::mtime_millis(&metadata);

        let moved =
            move_to_quarantine_if_unchanged(&root, &file, metadata.len(), mtime).unwrap();

        assert!(!file.exists());
        assert!(moved.exists());
    }

    #[test]
    fn changed_file_is_refused() {
        let (_dir, root) = setup();
        let file = root.join("a.mp4");
        fs::write(&file, b"content").unwrap();
        let metadata = fs::metadata(&file).unwrap();
        let (size, mtime) = (metadata.len(), crate::scan::mtime_millis(&metadata));

        fs::write(&file, b"content changed after the scan").unwrap();
        let err = move_to_quarantine_if_unchanged(&root, &file, size, mtime).unwrap_err();

        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert!(file.exists(), "changed file must stay in place");
    }

    #[test]
    fn undo_move_restores_original() {
        let (_dir, root) = setup();
        let file = root.join("a.mp4");
        fs::write(&file, b"content").unwrap();
        let moved = move_to_quarantine(&root, &file).unwrap();
        let record = MoveRecord {
            original: file.clone(),
            moved,
        };

        undo_move(&record).unwrap();

        assert!(file.exists());
        assert!(!record.moved.exists());
        assert_eq!(fs::read(&file).unwrap(), b"content");
    }

    #[test]
    fn undo_move_refuses_when_original_exists() {
        let (_dir, root) = setup();
        let file = root.join("a.mp4");
        fs::write(&file, b"content").unwrap();
        let moved = move_to_quarantine(&root, &file).unwrap();
        fs::write(&file, b"new file at the original path").unwrap();
        let record = MoveRecord {
            original: file.clone(),
            moved,
        };

        assert!(undo_move(&record).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"new file at the original path");
    }

    #[test]
    fn move_log_appends_csv_rows() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("moves.csv");
        let records = [MoveRecord {
            original: PathBuf::from("C:/videos/a.mp4"),
            moved: PathBuf::from("C:/videos/.duplicates/a.mp4"),
        }];

        append_move_log(&log, &records).unwrap();
        append_move_log(&log, &records).unwrap();

        let lines: Vec<String> = fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert_eq!(lines.len(), 2, "second call must append, not overwrite");
        assert!(lines[0].contains("C:/videos/a.mp4"));
        assert!(lines[0].contains("C:/videos/.duplicates/a.mp4"));
    }

    #[test]
    fn hardlink_replace_keeps_path_and_shares_data() {
        let dir = tempfile::tempdir().unwrap();
        let keeper = dir.path().join("keeper.mp4");
        let duplicate = dir.path().join("duplicate.mp4");
        fs::write(&keeper, b"keeper").unwrap();
        fs::write(&duplicate, b"duplicate").unwrap();

        replace_with_hardlink(&keeper, &duplicate).unwrap();

        assert_eq!(fs::read(&duplicate).unwrap(), b"keeper");
        fs::write(&keeper, b"updated").unwrap();
        assert_eq!(
            fs::read(&duplicate).unwrap(),
            b"updated",
            "must be the same underlying file"
        );
    }

    #[test]
    fn hardlink_replace_missing_keeper_keeps_duplicate() {
        let dir = tempfile::tempdir().unwrap();
        let keeper = dir.path().join("keeper.mp4");
        let duplicate = dir.path().join("duplicate.mp4");
        fs::write(&duplicate, b"duplicate").unwrap();

        assert!(replace_with_hardlink(&keeper, &duplicate).is_err());
        assert!(duplicate.exists());
        assert_eq!(fs::read(&duplicate).unwrap(), b"duplicate");
    }

    #[test]
    fn hardlink_refuses_mismatched_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let keeper = dir.path().join("keeper.mp4");
        let duplicate = dir.path().join("duplicate.mp4");
        std::fs::write(&keeper, b"k").unwrap();
        std::fs::write(&duplicate, b"d").unwrap();
        let mut permissions = std::fs::metadata(&duplicate).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&duplicate, permissions).unwrap();

        assert!(replace_with_hardlink(&keeper, &duplicate).is_err());
        assert_eq!(std::fs::read(&duplicate).unwrap(), b"d", "nothing changed");
    }

    #[test]
    fn hardlink_refuses_when_only_the_keeper_is_readonly() {
        let dir = tempfile::tempdir().unwrap();
        let keeper = dir.path().join("keeper.mp4");
        let duplicate = dir.path().join("duplicate.mp4");
        std::fs::write(&keeper, b"k").unwrap();
        std::fs::write(&duplicate, b"d").unwrap();
        let mut permissions = std::fs::metadata(&keeper).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&keeper, permissions).unwrap();

        assert!(replace_with_hardlink(&keeper, &duplicate).is_err());
        assert_eq!(std::fs::read(&duplicate).unwrap(), b"d", "nothing changed");
    }

    #[test]
    fn symlink_replace_points_the_duplicate_at_the_keeper() {
        let dir = tempfile::tempdir().unwrap();
        let keeper = dir.path().join("keeper.mp4");
        let dupe = dir.path().join("dupe.mp4");
        std::fs::write(&keeper, b"data").unwrap();
        std::fs::write(&dupe, b"data").unwrap();
        if let Err(err) = replace_with_symlink(&keeper, &dupe) {
            eprintln!("cannot create symlinks here ({err}) - skipping");
            return;
        }
        let meta = std::fs::symlink_metadata(&dupe).unwrap();
        assert!(meta.file_type().is_symlink());
        assert_eq!(std::fs::read(&dupe).unwrap(), b"data");
        assert_eq!(std::fs::read(&keeper).unwrap(), b"data");
    }

    #[test]
    fn symlink_replace_refuses_mismatched_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let keeper = dir.path().join("keeper.mp4");
        let dupe = dir.path().join("dupe.mp4");
        std::fs::write(&keeper, b"data").unwrap();
        std::fs::write(&dupe, b"data").unwrap();
        let mut permissions = std::fs::metadata(&keeper).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&keeper, permissions).unwrap();
        let err = replace_with_symlink(&keeper, &dupe).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(!std::fs::symlink_metadata(&dupe).unwrap().file_type().is_symlink());
    }

    #[test]
    fn symlink_replace_missing_keeper_keeps_duplicate() {
        let dir = tempfile::tempdir().unwrap();
        let keeper = dir.path().join("keeper.mp4");
        let dupe = dir.path().join("dupe.mp4");
        std::fs::write(&dupe, b"data").unwrap();
        assert!(replace_with_symlink(&keeper, &dupe).is_err());
        assert_eq!(std::fs::read(&dupe).unwrap(), b"data");
    }

    #[test]
    fn reflink_never_corrupts_the_duplicate_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let keeper = dir.path().join("keeper.mp4");
        let dupe = dir.path().join("dupe.mp4");
        std::fs::write(&keeper, b"keeper-data").unwrap();
        std::fs::write(&dupe, b"keeper-data").unwrap();
        match reflink_replace(&keeper, &dupe) {
            Ok(()) => assert_eq!(std::fs::read(&dupe).unwrap(), b"keeper-data"),
            Err(err) => {
                eprintln!("reflink unsupported here ({err}) - skipping");
                assert_eq!(std::fs::read(&dupe).unwrap(), b"keeper-data");
            }
        }
        assert_eq!(std::fs::read(&keeper).unwrap(), b"keeper-data");
    }

    #[test]
    fn trim_reflink_tail_shrinks_a_longer_clone_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clone.mp4");
        fs::write(&path, b"0123456789").unwrap();
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();

        trim_reflink_tail(&file, 4).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"0123");

        // A destination shorter than the keeper is left alone: growing it is
        // the clone's job, not the trim's.
        trim_reflink_tail(&file, 100).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"0123");
    }

    #[test]
    fn permissions_equal_compares_the_readonly_flag() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.mp4");
        let b = dir.path().join("b.mp4");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        assert!(permissions_equal(
            &std::fs::metadata(&a).unwrap(),
            &std::fs::metadata(&b).unwrap()
        ));

        let mut permissions = std::fs::metadata(&b).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&b, permissions).unwrap();
        assert!(!permissions_equal(
            &std::fs::metadata(&a).unwrap(),
            &std::fs::metadata(&b).unwrap()
        ));
    }

    #[test]
    fn move_log_quotes_commas() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("moves.csv");
        let records = [MoveRecord {
            original: PathBuf::from("C:/videos/a,b.mp4"),
            moved: PathBuf::from("C:/videos/.duplicates/a,b.mp4"),
        }];
        append_move_log(&log, &records).unwrap();
        let contents = fs::read_to_string(&log).unwrap();
        assert!(contents.contains("\"C:/videos/a,b.mp4\""), "got: {contents}");
    }

    #[test]
    fn move_file_moves_within_a_volume() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("a.mp4");
        let to = dir.path().join("sub/b.mp4");
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::write(&from, b"data").unwrap();

        move_file(&from, &to).unwrap();
        assert!(!from.exists());
        assert_eq!(std::fs::read(&to).unwrap(), b"data");
    }

    #[test]
    fn copy_file_keeps_the_source_and_copies_the_content() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("a.mp4");
        let to = dir.path().join("b.mp4");
        fs::write(&from, b"content").unwrap();

        copy_file(&from, &to).unwrap();

        assert_eq!(fs::read(&to).unwrap(), b"content");
        assert_eq!(fs::read(&from).unwrap(), b"content");
    }

    #[test]
    fn copy_file_syncs_and_copies_a_read_only_source() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("a.mp4");
        let to = dir.path().join("b.mp4");
        fs::write(&from, b"content").unwrap();
        let mut permissions = fs::metadata(&from).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&from, permissions).unwrap();

        copy_file(&from, &to).unwrap();

        assert_eq!(fs::read(&to).unwrap(), b"content");
        assert!(fs::read(&from).is_ok(), "the source must survive the copy");
        assert!(fs::metadata(&to).unwrap().permissions().readonly());
        // Restore write access so the tempdir can clean itself up on Windows.
        for path in [&from, &to] {
            let mut permissions = fs::metadata(path).unwrap().permissions();
            permissions.set_readonly(false);
            fs::set_permissions(path, permissions).unwrap();
        }
    }

    #[test]
    fn copy_fallback_leaves_the_source_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("a.mp4");
        std::fs::write(&from, b"data").unwrap();
        // Destination directory does not exist: the copy must fail cleanly.
        let to = dir.path().join("missing/b.mp4");
        assert!(copy_then_remove(&from, &to).is_err());
        assert!(from.exists(), "the source must survive a failed fallback");
        assert!(!to.exists());
    }
}
