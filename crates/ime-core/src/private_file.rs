//! Reading the files Kajiki keeps for the user (history, settings, user
//! dictionary) defensively: another program running as the same user can put
//! anything at those paths.

use std::path::Path;

/// Reads the regular file at `path`, at most `max_bytes` of it, without
/// following a symlink at its last component. For files only Kajiki writes
/// (the learning history).
///
/// Anything that is not a regular file (a FIFO would block the reader for
/// ever) is refused, and a file larger than `max_bytes` is `InvalidData`
/// rather than read into memory.
pub(crate) fn read_private_file(path: &Path, max_bytes: u64) -> std::io::Result<Vec<u8>> {
    read_regular_file(path, max_bytes, libc::O_NOFOLLOW)
}

/// Like [`read_private_file`], but follows symlinks. For the files the user
/// may edit or keep elsewhere (settings, user dictionary): their content only
/// configures Kajiki, so reading through a link gives nothing away.
pub(crate) fn read_bounded_file(path: &Path, max_bytes: u64) -> std::io::Result<Vec<u8>> {
    read_regular_file(path, max_bytes, 0)
}

fn read_regular_file(path: &Path, max_bytes: u64, extra_flags: i32) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    // O_NONBLOCK: opening a FIFO returns at once instead of waiting for a
    // writer. It has no effect on reading a regular file.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(extra_flags | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let too_large = || std::io::Error::new(std::io::ErrorKind::InvalidData, "file is too large");
    if meta.len() > max_bytes {
        return Err(too_large());
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(max_bytes + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(too_large());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("kajiki-private-file-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn reads_a_regular_file_within_the_limit() {
        let dir = temp_dir("regular");
        let path = dir.join("file");
        std::fs::write(&path, b"12345").expect("write");
        assert_eq!(read_private_file(&path, 5).expect("read"), b"12345");
        let err = read_private_file(&path, 4).expect_err("too large");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        let missing = read_private_file(&dir.join("missing"), 5).expect_err("missing");
        assert_eq!(missing.kind(), std::io::ErrorKind::NotFound);
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn refuses_links_directories_and_fifos() {
        let dir = temp_dir("special");
        let target = dir.join("target");
        std::fs::write(&target, b"secret").expect("write");
        let link = dir.join("link");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        assert!(read_private_file(&link, 100).is_err(), "symlink");
        assert_eq!(read_bounded_file(&link, 100).expect("followed"), b"secret");
        assert!(
            read_bounded_file(&link, 5).is_err(),
            "limit applies through links"
        );
        assert!(read_private_file(&dir, 100).is_err(), "directory");
        assert!(read_bounded_file(&dir, 100).is_err(), "directory");

        let fifo = dir.join("fifo");
        let c_path = std::ffi::CString::new(fifo.to_str().expect("utf-8 path")).expect("no NUL");
        // SAFETY: `c_path` is a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        // Returns at once (no writer ever opens the FIFO) and refuses it.
        let err = read_private_file(&fifo, 100).expect_err("fifo");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        let link_to_fifo = dir.join("link-to-fifo");
        std::os::unix::fs::symlink(&fifo, &link_to_fifo).expect("symlink");
        let err = read_bounded_file(&link_to_fifo, 100).expect_err("fifo behind a link");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }
}
