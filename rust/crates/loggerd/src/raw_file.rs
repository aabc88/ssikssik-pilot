use std::{
    fs::File,
    io::{self, BufWriter, Write},
    path::Path,
};

/// The stdio buffer of the source writer: one filesystem block.
const BUFFER: usize = 4096;

/// Buffered output matching the source's `FILE` writer. Dropping it flushes
/// and closes without reporting errors.
pub struct RawFile(BufWriter<File>);

impl RawFile {
    pub fn create(path: &Path) -> io::Result<Self> {
        Ok(Self(BufWriter::with_capacity(BUFFER, File::create(path)?)))
    }

    pub fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.0.write_all(bytes)
    }

    /// The source `ZstdFileWriter` reports the errors of its final write and close.
    pub fn finish_checked(self) -> io::Result<()> {
        let file = self
            .0
            .into_inner()
            .map_err(io::IntoInnerError::into_error)?;
        crate::files::close(file)
    }

    /// The source raw `VideoWriter` ignores flush and close errors.
    pub fn finish(self) {
        drop(self);
    }
}

impl Write for RawFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        RawFile::write(self, bytes)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
