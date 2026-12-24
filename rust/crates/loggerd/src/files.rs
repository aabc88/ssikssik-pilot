use std::{fs::File, io};

/// The source `ZstdFileWriter` checks `fclose` errors without fsync. The
/// descriptor is gone even on error, so the close is never retried.
pub fn close(file: File) -> io::Result<()> {
    nix::unistd::close(file).map_err(io::Error::from)
}
