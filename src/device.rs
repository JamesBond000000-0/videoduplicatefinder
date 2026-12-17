use std::path::Path;

/// Broad class of the storage a scan root lives on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveKind {
    Fixed,
    Network,
    Removable,
    Unknown,
}

/// `true` for UNC paths such as `\\server\share\dir`.
///
/// Verbatim and device paths (`\\?\C:\...`, `\\.\pipe\...`) are not UNC, but a
/// verbatim UNC path (`\\?\UNC\server\share`) is.
fn is_unc(path: &Path) -> bool {
    let text = path.to_string_lossy().replace('/', "\\");
    for prefix in [r"\\?\", r"\\.\"] {
        if let Some(rest) = text.strip_prefix(prefix) {
            return rest
                .get(..4)
                .is_some_and(|head| head.eq_ignore_ascii_case("UNC\\"));
        }
    }
    text.starts_with(r"\\")
}

#[cfg(windows)]
const DRIVE_REMOVABLE: u32 = 2;
#[cfg(windows)]
const DRIVE_FIXED: u32 = 3;
#[cfg(windows)]
const DRIVE_REMOTE: u32 = 4;

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    #[link_name = "GetDriveTypeW"]
    fn get_drive_type_w(lp_root_path_name: *const u16) -> u32;
}

/// NUL-terminated wide form of the drive root (`C:\` style).
#[cfg(windows)]
fn drive_root_wide(path: &Path) -> Option<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Component;

    match path.components().next()? {
        Component::Prefix(prefix) => {
            let mut wide: Vec<u16> = prefix.as_os_str().encode_wide().collect();
            if wide.last() != Some(&u16::from(b'\\')) {
                wide.push(u16::from(b'\\'));
            }
            wide.push(0);
            Some(wide)
        }
        Component::RootDir => Some(vec![u16::from(b'\\'), 0]),
        _ => None,
    }
}

#[cfg(windows)]
fn query_drive_type(root: &Path) -> Option<u32> {
    let owned = if root.is_absolute() {
        None
    } else {
        Some(std::env::current_dir().ok()?.join(root))
    };
    let target = owned.as_deref().unwrap_or(root);
    let wide = drive_root_wide(target)?;
    Some(unsafe { get_drive_type_w(wide.as_ptr()) })
}

/// UNC paths count as Network; on Windows the drive type comes from
/// GetDriveTypeW; elsewhere everything is Fixed.
pub fn drive_kind(root: &Path) -> DriveKind {
    if is_unc(root) {
        return DriveKind::Network;
    }
    #[cfg(windows)]
    let kind = match query_drive_type(root) {
        Some(DRIVE_REMOVABLE) => DriveKind::Removable,
        Some(DRIVE_FIXED) => DriveKind::Fixed,
        Some(DRIVE_REMOTE) => DriveKind::Network,
        _ => DriveKind::Unknown,
    };
    #[cfg(not(windows))]
    let kind = DriveKind::Fixed;
    kind
}

/// Parallel file reads to use: 1 on network shares (and never 0),
/// otherwise the configured value.
pub fn effective_parallelism(root: &Path, configured: usize) -> usize {
    match drive_kind(root) {
        DriveKind::Network => 1,
        _ => configured.max(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unc() -> &'static Path {
        Path::new(r"\\server\share\videos")
    }

    #[test]
    fn unc_paths_are_network() {
        assert_eq!(drive_kind(unc()), DriveKind::Network);
        assert_eq!(
            drive_kind(Path::new("//server/share/videos")),
            DriveKind::Network
        );
    }

    #[test]
    fn unc_paths_force_single_read() {
        assert_eq!(effective_parallelism(unc(), 8), 1);
        assert_eq!(effective_parallelism(unc(), 0), 1);
    }

    #[test]
    fn local_path_keeps_configured_parallelism() {
        let local = std::env::current_dir().unwrap();
        let parallelism = effective_parallelism(&local, 8);
        assert!(parallelism >= 1);
        if drive_kind(&local) != DriveKind::Network {
            assert_eq!(parallelism, 8);
        }
    }

    #[test]
    fn zero_configured_parallelism_is_never_zero() {
        let local = std::env::current_dir().unwrap();
        assert_eq!(effective_parallelism(&local, 0), 1);
    }

    #[test]
    fn verbatim_drive_paths_are_not_unc() {
        assert!(!is_unc(Path::new(r"\\?\C:\videos")));
        assert!(!is_unc(Path::new(r"\\.\pipe\videoduplicate")));
        assert!(is_unc(Path::new(r"\\?\UNC\server\share")));
    }
}
