//! Opens a file that must be a regular file, without blocking on anything else.
//!
//! The type is checked on the open handle, not on the path before it, so nothing can be swapped
//! in between. `O_NONBLOCK` keeps the open of a FIFO from hanging; a FIFO is then refused by the
//! type check.

use std::fs::File;
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// A regular file. With `follow` false a symlink at `path` is refused (`O_NOFOLLOW`); with
/// `follow` true it is followed, as a Kubernetes secret mount needs.
pub fn regular_file(path: &Path, follow: bool) -> io::Result<File> {
    let flags = if follow {
        libc::O_NONBLOCK
    } else {
        libc::O_NONBLOCK | libc::O_NOFOLLOW
    };
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(path)?;
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(io::Error::other("is not a regular file"))
    }
}
