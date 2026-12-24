use super::error;
use crate::Error;
use zlib_rs::{Deflate, DeflateFlush, Status};

/// A level 9 zlib stream, as the source's `zlib.compress(raw, 9)`. The bytes
/// can differ from the C library's, but any zlib decoder restores the input.
pub(crate) fn compress(source: &[u8]) -> Result<Vec<u8>, Error> {
    let mut state = Deflate::new(9, true, 15);
    let mut output = Vec::new();
    loop {
        let consumed = state.total_in() as usize;
        let before = state.total_out();
        let mut chunk = [0_u8; 16384];
        let result = state.compress(&source[consumed..], &mut chunk, DeflateFlush::Finish);
        let produced = (state.total_out() - before) as usize;
        output.extend_from_slice(&chunk[..produced]);
        match result {
            Ok(Status::StreamEnd) => return Ok(output),
            // Finish reports a full output chunk this way until the stream ends.
            Ok(Status::Ok | Status::BufError) if produced != 0 => {}
            result => {
                return Err(error(format!("Error while compressing data: {result:?}")));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{super::compression, compress};

    #[test]
    fn every_size_roundtrips_across_output_chunks() {
        let mut word = 1_u32;
        let noise: Vec<u8> = (0..100_000)
            .map(|_| {
                word = word.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (word >> 24) as u8
            })
            .collect();
        for size in [0, 1, 100, 16_383, 16_384, 16_385, 100_000] {
            for source in [&noise[..size], &vec![7; size][..]] {
                let encoded = compress(source).unwrap();
                assert_eq!(compression::zlib(&encoded).unwrap(), source);
            }
        }
    }
}
