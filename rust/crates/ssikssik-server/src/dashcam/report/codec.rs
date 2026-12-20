use std::{
    fs::{self, File},
    io::{self, Read},
    path::Path,
};

const MAX_COMPRESSED_BYTES: u64 = 128 * 1024 * 1024;
const MAX_DECOMPRESSED_BYTES: usize = 256 * 1024 * 1024;

fn limit_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "decompressed report exceeds size limit",
    )
}

fn bzip_limited(mut input: &[u8], limit: usize) -> io::Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut completed = false;
    while !input.is_empty() {
        let remaining = limit.saturating_sub(output.len());
        let decoder = bzip2::bufread::BzDecoder::new(input);
        let mut bounded = decoder.take(remaining.saturating_add(1) as u64);
        let mut member = Vec::new();
        match bounded.read_to_end(&mut member) {
            Ok(_) => {
                if member.len() > remaining {
                    return Err(limit_error());
                }
                output.extend(member);
                completed = true;
                input = bounded.into_inner().into_inner();
            }
            Err(error) if completed && error.kind() == io::ErrorKind::InvalidInput => break,
            Err(error) => return Err(error),
        }
    }
    Ok(output)
}

fn zstd_limited(input: &[u8], limit: usize) -> io::Result<Vec<u8>> {
    let mut output = Vec::new();
    let decoder = zstd::stream::read::Decoder::new(input)?;
    let mut bounded = decoder.take(limit.saturating_add(1) as u64);
    match bounded.read_to_end(&mut output) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {}
        Err(error) => return Err(error),
    }
    if output.len() > limit {
        return Err(limit_error());
    }
    Ok(output)
}

pub fn decompress(path: &Path) -> io::Result<Vec<u8>> {
    let len = fs::metadata(path)?.len();
    let ext_compressed = path
        .extension()
        .is_some_and(|value| value == "bz2" || value == "zst");
    let max_raw = if ext_compressed {
        MAX_COMPRESSED_BYTES
    } else {
        MAX_DECOMPRESSED_BYTES as u64
    };
    if len > max_raw {
        return Err(limit_error());
    }
    let mut data = Vec::new();
    File::open(path)?
        .take(max_raw.saturating_add(1))
        .read_to_end(&mut data)?;
    if data.len() as u64 > max_raw {
        return Err(limit_error());
    }
    if path.extension().is_some_and(|value| value == "bz2") || data.starts_with(b"BZh9") {
        bzip_limited(&data, MAX_DECOMPRESSED_BYTES)
    } else if path.extension().is_some_and(|value| value == "zst")
        || data.starts_with(&[0x28, 0xb5, 0x2f, 0xfd])
    {
        zstd_limited(&data, MAX_DECOMPRESSED_BYTES)
    } else {
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn bounds_bz2_and_zst_decompression() {
        let payload = vec![b'A'; 4096];
        let mut bz_encoder =
            bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
        bz_encoder.write_all(&payload).unwrap();
        let bz_bytes = bz_encoder.finish().unwrap();
        assert_eq!(bzip_limited(&bz_bytes, 4096).unwrap(), payload);
        assert_eq!(
            bzip_limited(&bz_bytes, 1024).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );

        let mut multi_bz = bz_bytes.clone();
        multi_bz.extend_from_slice(&bz_bytes);
        assert_eq!(
            bzip_limited(&multi_bz, 5000).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );

        let zst_bytes = zstd::stream::encode_all(payload.as_slice(), 1).unwrap();
        assert_eq!(zstd_limited(&zst_bytes, 4096).unwrap(), payload);
        assert_eq!(
            zstd_limited(&zst_bytes, 1024).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
