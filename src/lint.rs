//! Filesystem hygiene checks: broken symlinks, empty files and directories,
//! and (on Unix) non-stripped binaries and unknown uid/gid ownership.

#[cfg(any(unix, test))]
use std::collections::HashSet;
#[cfg(any(unix, test))]
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use walkdir::WalkDir;

/// One kind of lint finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LintKind {
    /// A symlink whose target metadata cannot be read.
    BrokenSymlink,
    /// A regular file of zero bytes.
    EmptyFile,
    /// A directory with no children.
    EmptyDir,
    /// An ELF binary that still carries a `.symtab` section (Unix only).
    NonStrippedBinary,
    /// An entry whose uid or gid is missing from /etc/passwd or /etc/group
    /// (Unix only).
    BadUidGid,
}

impl LintKind {
    /// Short human-readable label for the CLI.
    pub fn label(self) -> &'static str {
        match self {
            LintKind::BrokenSymlink => "broken symlink",
            LintKind::EmptyFile => "empty file",
            LintKind::EmptyDir => "empty directory",
            LintKind::NonStrippedBinary => "non-stripped binary",
            LintKind::BadUidGid => "unknown uid/gid",
        }
    }
}

/// A single lint finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LintItem {
    pub kind: LintKind,
    pub path: PathBuf,
    /// Specifics of the finding: size, link target, section name or ids.
    pub detail: String,
}

/// Which checks [`lint`] runs; every check is on by default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LintConfig {
    /// Symlinks whose target metadata cannot be read.
    pub broken_symlinks: bool,
    /// Regular files of zero bytes.
    pub empty_files: bool,
    /// Directories without children.
    pub empty_dirs: bool,
    /// ELF binaries that still carry a `.symtab` section (Unix only).
    pub non_stripped_binaries: bool,
    /// Entries whose uid/gid is unknown to the system (Unix only).
    pub bad_uid_gid: bool,
}

impl Default for LintConfig {
    fn default() -> Self {
        Self {
            broken_symlinks: true,
            empty_files: true,
            empty_dirs: true,
            non_stripped_binaries: true,
            bad_uid_gid: true,
        }
    }
}

/// Lints every entry under `root`.
///
/// Unlike the media scans this applies no extension filter and no
/// hidden/excluded directory policy: everything reachable from `root` is
/// checked. Checks that cannot run on the current platform never report (the
/// CLI says so on Windows).
pub fn lint(root: &Path, config: &LintConfig) -> Vec<LintItem> {
    #[cfg(unix)]
    let ownership = if config.bad_uid_gid {
        load_ownership()
    } else {
        None
    };

    let mut items = Vec::new();
    for entry in WalkDir::new(root).follow_links(false).into_iter().flatten() {
        let path = entry.path();
        let file_type = entry.file_type();

        // A link is broken when following it yields no metadata.
        if config.broken_symlinks && is_link_like(&entry) && std::fs::metadata(path).is_err() {
            items.push(LintItem {
                kind: LintKind::BrokenSymlink,
                path: path.to_path_buf(),
                detail: format!("target: {}", link_target(path)),
            });
        }
        if config.empty_files && file_type.is_file() {
            let empty = entry
                .metadata()
                .map(|meta| meta.len() == 0)
                .unwrap_or(false);
            if empty {
                items.push(LintItem {
                    kind: LintKind::EmptyFile,
                    path: path.to_path_buf(),
                    detail: "0 bytes".to_string(),
                });
            }
        }
        if config.empty_dirs && file_type.is_dir() {
            let empty = std::fs::read_dir(path)
                .map(|mut children| children.next().is_none())
                .unwrap_or(false);
            if empty {
                items.push(LintItem {
                    kind: LintKind::EmptyDir,
                    path: path.to_path_buf(),
                    detail: "no entries".to_string(),
                });
            }
        }

        #[cfg(unix)]
        {
            if config.non_stripped_binaries && file_type.is_file() && is_non_stripped_binary(path) {
                items.push(LintItem {
                    kind: LintKind::NonStrippedBinary,
                    path: path.to_path_buf(),
                    // The ELF scan looks for this one section only.
                    detail: ".symtab".to_string(),
                });
            }
            if let Some((uids, gids)) = &ownership {
                use std::os::unix::fs::MetadataExt;
                if let Ok(metadata) = std::fs::symlink_metadata(path) {
                    if !uid_gid_known(metadata.uid(), metadata.gid(), uids, gids) {
                        items.push(LintItem {
                            kind: LintKind::BadUidGid,
                            path: path.to_path_buf(),
                            detail: format!("uid {} gid {}", metadata.uid(), metadata.gid()),
                        });
                    }
                }
            }
        }
    }
    items.sort_by(|a, b| a.path.cmp(&b.path).then(a.kind.cmp(&b.kind)));
    items
}

/// True for a symlink and, on Windows, for any reparse point: junctions are
/// reported as directories, not symlinks.
fn is_link_like(entry: &walkdir::DirEntry) -> bool {
    if entry.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if let Ok(metadata) = entry.metadata() {
            return metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0;
        }
    }
    false
}

/// The link target for display, or `"unreadable"` when it cannot be read.
fn link_target(path: &Path) -> String {
    std::fs::read_link(path)
        .map(|target| target.display().to_string())
        .unwrap_or_else(|_| "unreadable".to_string())
}

/// Known uids and gids of this system, or `None` when they cannot be read.
#[cfg(unix)]
fn load_ownership() -> Option<(HashSet<u32>, HashSet<u32>)> {
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    let group = std::fs::read_to_string("/etc/group").ok()?;
    let uids = parse_id_column(&passwd, 2);
    let mut gids = parse_id_column(&group, 2);
    // A user's primary gid is valid even without a matching group line.
    gids.extend(parse_id_column(&passwd, 3));
    Some((uids, gids))
}

/// Collects one colon-separated numeric column (uid/gid) of a passwd/group
/// style file, ignoring comments and unparseable lines.
#[cfg(any(unix, test))]
fn parse_id_column(content: &str, field: usize) -> HashSet<u32> {
    content
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .filter_map(|line| line.split(':').nth(field))
        .filter_map(|value| value.trim().parse().ok())
        .collect()
}

/// True when both ids are in the known sets.
#[cfg(any(unix, test))]
fn uid_gid_known(uid: u32, gid: u32, uids: &HashSet<u32>, gids: &HashSet<u32>) -> bool {
    uids.contains(&uid) && gids.contains(&gid)
}

/// True when `path` is an ELF file that still has a `.symtab` section.
#[cfg(unix)]
fn is_non_stripped_binary(path: &Path) -> bool {
    match std::fs::File::open(path) {
        Ok(mut file) => elf_has_symbol_table(&mut file).unwrap_or(false),
        Err(_) => false,
    }
}

/// True when the ELF image read from `reader` has a `.symtab` section.
///
/// Minimal section-header scan (no `object` crate): the ELF ident, the
/// section-header table offset/count and the section-name string table.
#[cfg(any(unix, test))]
fn elf_has_symbol_table(reader: &mut (impl Read + Seek)) -> std::io::Result<bool> {
    /// Reads exactly `buffer.len()` bytes; `false` on a truncated file.
    fn read_exact_or_eof(reader: &mut impl Read, buffer: &mut [u8]) -> std::io::Result<bool> {
        match reader.read_exact(buffer) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => Ok(false),
            Err(err) => Err(err),
        }
    }

    let mut ident = [0u8; 16];
    if !read_exact_or_eof(reader, &mut ident)? {
        return Ok(false);
    }
    if ident[..4] != *b"\x7fELF" {
        return Ok(false);
    }
    let is_64 = match ident[4] {
        1 => false,
        2 => true,
        _ => return Ok(false),
    };
    let little_endian = match ident[5] {
        1 => true,
        2 => false,
        _ => return Ok(false),
    };

    let read_u16 = |bytes: &[u8], offset: usize| -> Option<u16> {
        let raw: [u8; 2] = bytes.get(offset..offset + 2)?.try_into().ok()?;
        Some(if little_endian {
            u16::from_le_bytes(raw)
        } else {
            u16::from_be_bytes(raw)
        })
    };
    let read_u32 = |bytes: &[u8], offset: usize| -> Option<u32> {
        let raw: [u8; 4] = bytes.get(offset..offset + 4)?.try_into().ok()?;
        Some(if little_endian {
            u32::from_le_bytes(raw)
        } else {
            u32::from_be_bytes(raw)
        })
    };
    let read_u64 = |bytes: &[u8], offset: usize| -> Option<u64> {
        let raw: [u8; 8] = bytes.get(offset..offset + 8)?.try_into().ok()?;
        Some(if little_endian {
            u64::from_le_bytes(raw)
        } else {
            u64::from_be_bytes(raw)
        })
    };

    let mut header = vec![0u8; if is_64 { 64 } else { 52 }];
    reader.seek(SeekFrom::Start(0))?;
    if !read_exact_or_eof(reader, &mut header)? {
        return Ok(false);
    }

    let (section_offset, section_size, section_count, names_index) = if is_64 {
        (
            read_u64(&header, 0x28),
            read_u16(&header, 0x3A).map(usize::from),
            read_u16(&header, 0x3C).map(usize::from),
            read_u16(&header, 0x3E).map(usize::from),
        )
    } else {
        (
            read_u32(&header, 0x20).map(u64::from),
            read_u16(&header, 0x2E).map(usize::from),
            read_u16(&header, 0x30).map(usize::from),
            read_u16(&header, 0x32).map(usize::from),
        )
    };
    let (Some(section_offset), Some(section_size), Some(section_count), Some(names_index)) =
        (section_offset, section_size, section_count, names_index)
    else {
        return Ok(false);
    };
    if section_offset == 0
        || section_size == 0
        || section_count == 0
        || names_index >= section_count
    {
        return Ok(false);
    }

    let section_at = |index: usize| section_offset.checked_add(index as u64 * section_size as u64);

    // The section-name string table lives in section `names_index`.
    let Some(names_header_offset) = section_at(names_index) else {
        return Ok(false);
    };
    reader.seek(SeekFrom::Start(names_header_offset))?;
    let mut names_header = vec![0u8; section_size];
    if !read_exact_or_eof(reader, &mut names_header)? {
        return Ok(false);
    }
    let (names_offset, names_size) = if is_64 {
        (read_u64(&names_header, 0x18), read_u64(&names_header, 0x20))
    } else {
        (
            read_u32(&names_header, 0x10).map(u64::from),
            read_u32(&names_header, 0x14).map(u64::from),
        )
    };
    let (Some(names_offset), Some(names_size)) = (names_offset, names_size) else {
        return Ok(false);
    };
    // Sanity cap: a normal section-name table is far smaller than this.
    if names_size == 0 || names_size > 16 * 1024 * 1024 {
        return Ok(false);
    }
    reader.seek(SeekFrom::Start(names_offset))?;
    let mut names = vec![0u8; names_size as usize];
    if !read_exact_or_eof(reader, &mut names)? {
        return Ok(false);
    }

    for index in 0..section_count {
        let Some(header_offset) = section_at(index) else {
            return Ok(false);
        };
        reader.seek(SeekFrom::Start(header_offset))?;
        let mut section_header = vec![0u8; section_size];
        if !read_exact_or_eof(reader, &mut section_header)? {
            return Ok(false);
        }
        let name_offset = read_u32(&section_header, 0).unwrap_or(0) as usize;
        let name = names.get(name_offset..).unwrap_or_default();
        let name = &name[..name
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(name.len())];
        if name == b".symtab" {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn empty_files_and_dirs_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("empty.txt"), b"").unwrap();
        std::fs::create_dir(dir.path().join("empty-dir")).unwrap();
        std::fs::write(dir.path().join("full.txt"), b"data").unwrap();

        let items = lint(dir.path(), &LintConfig::default());
        let kinds: Vec<LintKind> = items.iter().map(|i| i.kind).collect();
        assert!(kinds.contains(&LintKind::EmptyFile));
        assert!(kinds.contains(&LintKind::EmptyDir));
        assert!(items.iter().all(|i| !i.path.ends_with("full.txt")));
    }

    #[test]
    fn disabled_checks_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("empty.txt"), b"").unwrap();
        let config = LintConfig {
            empty_files: false,
            ..LintConfig::default()
        };
        assert!(lint(dir.path(), &config).is_empty());
    }

    #[test]
    fn broken_symlinks_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("dangling");
        #[cfg(unix)]
        let created = std::os::unix::fs::symlink(dir.path().join("missing"), &link).is_ok();
        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_file(dir.path().join("missing"), &link).is_ok();
        if !created {
            // Windows only allows symlinks in developer mode or as admin.
            eprintln!("skipping: cannot create a symlink on this machine");
            return;
        }

        let items = lint(dir.path(), &LintConfig::default());
        assert!(
            items
                .iter()
                .any(|i| i.kind == LintKind::BrokenSymlink && i.path == link)
        );

        let config = LintConfig {
            broken_symlinks: false,
            ..LintConfig::default()
        };
        assert!(lint(dir.path(), &config).is_empty());
    }

    #[test]
    fn lint_items_carry_a_detail() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("empty.txt"), b"").unwrap();
        let items = lint(dir.path(), &LintConfig::default());
        let empty = items.iter().find(|i| i.kind == LintKind::EmptyFile).unwrap();
        assert_eq!(empty.detail, "0 bytes");
    }

    #[cfg(windows)]
    #[test]
    fn dangling_junction_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        let link = dir.path().join("link");
        std::fs::create_dir(&target).unwrap();
        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(&target)
            .status()
            .unwrap();
        if !status.success() {
            eprintln!("cannot create a junction here - skipping");
            return;
        }
        std::fs::remove_dir(&target).unwrap();
        let items = lint(dir.path(), &LintConfig::default());
        assert!(items.iter().any(|i| i.kind == LintKind::BrokenSymlink && i.path == link));
    }

    #[test]
    fn hidden_directories_are_still_linted() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(".hidden")).unwrap();
        fs::write(dir.path().join(".hidden").join("empty.txt"), b"").unwrap();

        let items = lint(dir.path(), &LintConfig::default());
        assert!(
            items
                .iter()
                .any(|i| i.kind == LintKind::EmptyFile && i.path.ends_with("empty.txt"))
        );
    }

    #[test]
    fn ids_are_looked_up_in_passwd_and_group() {
        let passwd = "root:x:0:0:root:/root:/bin/sh\nalice:x:1000:1000::/home/alice:/bin/sh\n";
        let group = "root:x:0:\nusers:x:100:\n";
        let uids = parse_id_column(passwd, 2);
        let mut gids = parse_id_column(group, 2);
        // A user's primary gid counts even without a matching group line.
        gids.extend(parse_id_column(passwd, 3));

        assert!(uid_gid_known(0, 0, &uids, &gids));
        assert!(uid_gid_known(1000, 100, &uids, &gids));
        assert!(uid_gid_known(0, 1000, &uids, &gids));
        assert!(!uid_gid_known(4242, 4242, &uids, &gids));
    }

    #[test]
    fn elf_symbol_table_is_detected() {
        let mut with_symtab = std::io::Cursor::new(minimal_elf(true));
        assert!(elf_has_symbol_table(&mut with_symtab).unwrap());
        let mut stripped = std::io::Cursor::new(minimal_elf(false));
        assert!(!elf_has_symbol_table(&mut stripped).unwrap());
        // Not an ELF file at all.
        let mut other = std::io::Cursor::new(b"MZ".to_vec());
        assert!(!elf_has_symbol_table(&mut other).unwrap());
    }

    /// Builds a minimal ELF64 little-endian file with (or without) a
    /// `.symtab` section, for exercising the section-header scan.
    fn minimal_elf(with_symtab: bool) -> Vec<u8> {
        let names: &[u8] = if with_symtab {
            b"\0.shstrtab\0.symtab\0"
        } else {
            b"\0.shstrtab\0"
        };
        let section_count: u16 = if with_symtab { 3 } else { 2 };
        let header_size = 64usize;
        let section_size = 64usize;
        let names_offset = header_size + section_size * section_count as usize;
        let mut elf = vec![0u8; names_offset + names.len()];

        // ELF header.
        elf[0..4].copy_from_slice(b"\x7fELF");
        elf[4] = 2; // ELFCLASS64
        elf[5] = 1; // little endian
        elf[6] = 1; // version
        elf[0x28..0x30].copy_from_slice(&(header_size as u64).to_le_bytes()); // e_shoff
        elf[0x3A..0x3C].copy_from_slice(&(section_size as u16).to_le_bytes()); // e_shentsize
        elf[0x3C..0x3E].copy_from_slice(&section_count.to_le_bytes()); // e_shnum
        elf[0x3E..0x40].copy_from_slice(&1u16.to_le_bytes()); // e_shstrndx

        // Section 1: the section-header string table.
        let shstrtab = header_size + section_size;
        elf[shstrtab + 0x18..shstrtab + 0x20].copy_from_slice(&(names_offset as u64).to_le_bytes()); // sh_offset
        elf[shstrtab + 0x20..shstrtab + 0x28].copy_from_slice(&(names.len() as u64).to_le_bytes()); // sh_size

        if with_symtab {
            // Section 2: .symtab, named from the string table.
            let symtab = header_size + section_size * 2;
            elf[symtab..symtab + 4].copy_from_slice(&11u32.to_le_bytes()); // sh_name
            elf[symtab + 4..symtab + 8].copy_from_slice(&2u32.to_le_bytes()); // SHT_SYMTAB
        }
        elf[names_offset..].copy_from_slice(names);
        elf
    }
}
