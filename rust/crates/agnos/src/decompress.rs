use crate::{transport, Error};
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, path::Path};
use xz2::stream::{Action, Status, Stream};

const LZMA_MEMORY_LIMIT: u64 = 256 * 1024 * 1024;
const MAX_SPARSE_BLOCK_SIZE: u32 = 16 * 1024 * 1024;
const MAX_SPARSE_RAW_CHUNK_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_SPARSE_FILL_CHUNK_BYTES: u64 = 8 * 1024 * 1024 * 1024;

pub struct Decompressor {
    source: Box<dyn Read + Send>,
    status: Option<u16>,
    stream: Stream,
    input: Vec<u8>,
    position: usize,
    eof: bool,
    pub hash: Sha256,
}
impl Decompressor {
    pub fn new(url: &str, cache: Option<&Path>) -> Result<Self, Error> {
        match cache {
            Some(path) => Self::from_source(Box::new(File::open(path)?), None),
            None => {
                let response = transport::get_raw(&transport::agent(10, 60), url, 0)?;
                Self::from_source(response.body, Some(response.status))
            }
        }
    }
    pub fn from_source(source: Box<dyn Read + Send>, status: Option<u16>) -> Result<Self, Error> {
        Ok(Self {
            source,
            status,
            stream: Stream::new_auto_decoder(LZMA_MEMORY_LIMIT, 0)?,
            input: Vec::new(),
            position: 0,
            eof: false,
            hash: Sha256::new(),
        })
    }
    pub fn read(&mut self, length: usize) -> Result<Vec<u8>, Error> {
        let mut output = vec![0; length];
        let mut used = 0;
        while used < length && !self.eof {
            let before_in = self.stream.total_in();
            let before_out = self.stream.total_out();
            let status = self.stream.process(
                &self.input[self.position..],
                &mut output[used..],
                Action::Run,
            )?;
            let consumed = (self.stream.total_in() - before_in) as usize;
            let produced = (self.stream.total_out() - before_out) as usize;
            self.position += consumed;
            used += produced;
            if status == Status::StreamEnd {
                self.eof = true;
            }
            if consumed == 0 && produced == 0 && !self.eof {
                if self.position != self.input.len() {
                    return Err(Error::Contract("LZMA decoder made no progress".into()));
                }
                self.input.resize(1024 * 1024, 0);
                let size = if let Some(status) = self.status {
                    transport::check_status(status)?;
                    transport::body_read(&mut self.source, &mut self.input)?
                } else {
                    self.source.read(&mut self.input)?
                };
                self.input.truncate(size);
                self.position = 0;
                if size == 0 {
                    self.eof = true;
                }
            }
        }
        output.truncate(used);
        self.hash.update(&output);
        Ok(output)
    }
    pub fn hash_hex(&self) -> String {
        format!("{:x}", self.hash.clone().finalize())
    }
    fn exact<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        self.read(N)?
            .try_into()
            .map_err(|_| Error::Contract("truncated sparse header".into()))
    }
}
pub fn extract(
    source: &mut Decompressor,
    sparse: bool,
    mut write: impl FnMut(&[u8]) -> Result<(), Error>,
) -> Result<(), Error> {
    if !sparse {
        loop {
            let bytes = source.read(1024 * 1024)?;
            if bytes.is_empty() {
                return Ok(());
            }
            write(&bytes)?;
        }
    }
    if u32::from_ne_bytes(source.exact()?) != 0xed26ff3a
        || u16::from_ne_bytes(source.exact()?) != 1
        || u16::from_ne_bytes(source.exact()?) != 0
    {
        return Err(Error::Contract("invalid sparse image header".into()));
    }
    source.read(4)?;
    let block_size = u32::from_ne_bytes(source.exact()?);
    if block_size == 0 || block_size % 4 != 0 || block_size > MAX_SPARSE_BLOCK_SIZE {
        return Err(Error::Contract("invalid sparse block size".into()));
    }
    source.read(4)?;
    let chunks = u32::from_ne_bytes(source.exact()?);
    source.read(4)?;
    for _ in 0..chunks {
        let header: [u8; 12] = source.exact()?;
        let kind = u16::from_ne_bytes([header[0], header[1]]);
        let blocks = u32::from_ne_bytes([header[4], header[5], header[6], header[7]]);
        match kind {
            0xcac1 => {
                let mut remaining = (blocks as u64)
                    .checked_mul(block_size as u64)
                    .ok_or_else(|| Error::Contract("sparse length overflow".into()))?;
                if remaining > MAX_SPARSE_RAW_CHUNK_BYTES {
                    return Err(Error::Contract("sparse raw chunk exceeds limit".into()));
                }
                while remaining > 0 {
                    let want = remaining.min(1024 * 1024) as usize;
                    let data = source.read(want)?;
                    if data.len() != want {
                        return Err(Error::Contract("truncated sparse raw chunk".into()));
                    }
                    remaining -= data.len() as u64;
                    write(&data)?;
                }
            }
            0xcac2 => {
                let total = (blocks as u64)
                    .checked_mul(block_size as u64)
                    .ok_or_else(|| Error::Contract("sparse fill length overflow".into()))?;
                if total > MAX_SPARSE_FILL_CHUNK_BYTES {
                    return Err(Error::Contract("sparse fill chunk exceeds limit".into()));
                }
                let filler = source.exact::<4>()?.repeat(block_size as usize / 4);
                for _ in 0..blocks {
                    write(&filler)?;
                }
            }
            0xcac3 => write(&[])?,
            _ => return Err(Error::Contract("Unhandled sparse chunk type".into())),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use xz2::write::XzEncoder;

    fn compress_xz(data: &[u8]) -> Vec<u8> {
        let mut encoder = XzEncoder::new(Vec::new(), 1);
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn sparse_header(block_size: u32, chunks: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0xed26ff3a_u32.to_ne_bytes());
        bytes.extend_from_slice(&1_u16.to_ne_bytes());
        bytes.extend_from_slice(&0_u16.to_ne_bytes());
        bytes.extend_from_slice(&28_u16.to_ne_bytes());
        bytes.extend_from_slice(&12_u16.to_ne_bytes());
        bytes.extend_from_slice(&block_size.to_ne_bytes());
        bytes.extend_from_slice(&0_u32.to_ne_bytes());
        bytes.extend_from_slice(&chunks.to_ne_bytes());
        bytes.extend_from_slice(&0_u32.to_ne_bytes());
        bytes
    }

    fn chunk_header(kind: u16, blocks: u32, total_bytes: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&kind.to_ne_bytes());
        bytes.extend_from_slice(&0_u16.to_ne_bytes());
        bytes.extend_from_slice(&blocks.to_ne_bytes());
        bytes.extend_from_slice(&total_bytes.to_ne_bytes());
        bytes
    }

    #[test]
    fn extract_valid_sparse_image() {
        let mut image = sparse_header(8, 3);
        image.extend_from_slice(&chunk_header(0xcac1, 1, 20));
        image.extend_from_slice(b"ABCDEFGH");
        image.extend_from_slice(&chunk_header(0xcac2, 2, 16));
        image.extend_from_slice(&[1, 2, 3, 4]);
        image.extend_from_slice(&chunk_header(0xcac3, 1, 12));

        let mut source =
            Decompressor::from_source(Box::new(Cursor::new(compress_xz(&image))), None).unwrap();
        let mut out = Vec::new();
        extract(&mut source, true, |bytes| {
            out.extend_from_slice(bytes);
            Ok(())
        })
        .unwrap();
        assert_eq!(
            out,
            b"ABCDEFGH\x01\x02\x03\x04\x01\x02\x03\x04\x01\x02\x03\x04\x01\x02\x03\x04"
        );
    }

    #[test]
    fn extract_rejects_invalid_block_size_and_chunk_limits() {
        for bad_block_size in [0, 5, MAX_SPARSE_BLOCK_SIZE + 4] {
            let image = sparse_header(bad_block_size, 0);
            let mut source =
                Decompressor::from_source(Box::new(Cursor::new(compress_xz(&image))), None)
                    .unwrap();
            assert!(extract(&mut source, true, |_| Ok(())).is_err());
        }

        // 0xcac1 oversized chunk rejected before allocation.
        let mut raw_too_large = sparse_header(4096, 1);
        raw_too_large.extend_from_slice(&chunk_header(0xcac1, 1_000_000, 12));
        let mut source =
            Decompressor::from_source(Box::new(Cursor::new(compress_xz(&raw_too_large))), None)
                .unwrap();
        assert!(extract(&mut source, true, |_| Ok(())).is_err());

        // 0xcac2 oversized fill chunk rejected before repeating.
        let mut fill_too_large = sparse_header(MAX_SPARSE_BLOCK_SIZE, 1);
        fill_too_large.extend_from_slice(&chunk_header(0xcac2, 1024, 16));
        fill_too_large.extend_from_slice(&[0; 4]);
        let mut source =
            Decompressor::from_source(Box::new(Cursor::new(compress_xz(&fill_too_large))), None)
                .unwrap();
        assert!(extract(&mut source, true, |_| Ok(())).is_err());
    }
}
