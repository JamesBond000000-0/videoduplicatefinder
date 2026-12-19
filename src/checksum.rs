//! Content-hash storage in a user extended attribute.
//!
//! The stored value is `size:mtime:hash`, so a rescan can reuse the hash
//! without re-reading the file when the file still looks unchanged.

use std::path::Path;

/// Extended attribute holding the encoded checksum.
pub const XATTR_NAME: &str = "user.videoduplicate.checksum";

/// Encodes `size:mtime:hash` for storage.
pub fn encode_checksum(size: u64, mtime: i64, hash: &str) -> Vec<u8> {
    format!("{size}:{mtime}:{hash}").into_bytes()
}

/// Decodes a stored checksum; `None` when the value is malformed.
pub fn decode_checksum(value: &[u8]) -> Option<(u64, i64, String)> {
    let text = std::str::from_utf8(value).ok()?;
    let mut fields = text.splitn(3, ':');
    let size = fields.next()?.parse().ok()?;
    let mtime = fields.next()?.parse().ok()?;
    let hash = fields.next()?;
    if hash.is_empty() || !hash.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    Some((size, mtime, hash.to_string()))
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod ffi {
    use std::ffi::{c_char, c_int, c_void};

    // shortcut: the four-argument Linux/Android signatures; Apple's getxattr
    // and setxattr take extra position and options arguments, add a cfg'd
    // Apple declaration if macOS ever becomes a target.
    unsafe extern "C" {
        pub fn getxattr(
            path: *const c_char,
            name: *const c_char,
            value: *mut c_void,
            size: usize,
        ) -> isize;
        pub fn setxattr(
            path: *const c_char,
            name: *const c_char,
            value: *const c_void,
            size: usize,
            flags: c_int,
        ) -> c_int;
    }
}

/// Reads the stored checksum, if any. Always `None` off Linux and Android.
pub fn read_checksum(path: &Path) -> Option<(u64, i64, String)> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        // Cap the value we read: anything longer is not a checksum we wrote.
        const MAX_VALUE: usize = 512;
        let path = CString::new(path.as_os_str().as_bytes()).ok()?;
        let name = CString::new(XATTR_NAME).expect("the xattr name has no NUL");
        let mut value = [0u8; MAX_VALUE];
        // SAFETY: both strings are NUL-terminated and `value` is a live buffer
        // of exactly the length passed.
        let len = unsafe {
            ffi::getxattr(
                path.as_ptr(),
                name.as_ptr(),
                value.as_mut_ptr().cast(),
                value.len(),
            )
        };
        if len < 0 {
            return None;
        }
        decode_checksum(&value[..len as usize])
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = path;
        None
    }
}

/// Stores the checksum; false when it could not be written. Always false off
/// Linux and Android.
pub fn write_checksum(path: &Path, size: u64, mtime: i64, hash: &str) -> bool {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        let name = CString::new(XATTR_NAME).expect("the xattr name has no NUL");
        let value = encode_checksum(size, mtime, hash);
        // SAFETY: both strings are NUL-terminated and `value` is a live buffer
        // of exactly the length passed.
        unsafe {
            ffi::setxattr(
                path.as_ptr(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            ) == 0
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = (path, size, mtime, hash);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_values_roundtrip_and_reject_garbage() {
        let encoded = encode_checksum(1234, 5678, "abc123");
        assert_eq!(decode_checksum(&encoded), Some((1234, 5678, "abc123".to_string())));
        assert_eq!(decode_checksum(b"garbage"), None);
        assert_eq!(decode_checksum(b"1:2"), None);
        assert_eq!(decode_checksum(b"1:2:nothex!"), None);
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn unix_xattr_roundtrips_on_a_tempfile() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.mp4");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(read_checksum(&file), None);
        assert!(write_checksum(&file, 1, 2, "deadbeef"));
        assert_eq!(read_checksum(&file), Some((1, 2, "deadbeef".to_string())));
    }
}
