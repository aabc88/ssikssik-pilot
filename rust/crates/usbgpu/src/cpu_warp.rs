//! C4 NV12 pre-upload warp, following the pinned compile_warp.py.
//! No internal GPU allocation while the internal driving model is running.
use crate::{warp_validation::IMAGE_BYTES, Error};

const STRIDE: usize = 1408;
const UV: usize = STRIDE * 768;
const FRAME: usize = UV + STRIDE * 384;
const PLANE: usize = 128 * 256;

pub(crate) fn prepare(frames: &[u8], transforms: &[u8]) -> Result<Vec<u8>, Error> {
    if frames.len() != FRAME * 2 || transforms.len() != 72 {
        return Err(Error::Contract("C4 warp input layout mismatch"));
    }
    let mut output = vec![0; IMAGE_BYTES];
    for camera in 0..2 {
        let frame = &frames[camera * FRAME..][..FRAME];
        let dst = &mut output[camera * 6 * PLANE..][..6 * PLANE];
        let mut m = [0f32; 9];
        for (value, raw) in m.iter_mut().zip(transforms[camera * 36..].chunks_exact(4)) {
            *value = f32::from_le_bytes(raw.try_into().expect("four byte chunk"));
        }
        if !m.iter().all(|v| v.is_finite()) {
            return Err(Error::Contract("invalid C4 transform"));
        }
        // Y is packed by parity in the order (x,y) = 00, 01, 10, 11.
        for y in 0..256 {
            for x in 0..512 {
                let pos = project(&m, x, y, 1)?;
                let plane = (x % 2) * 2 + y % 2;
                dst[plane * PLANE + y / 2 * 256 + x / 2] = frame[pos];
            }
        }
        for (v, scale) in m.iter_mut().zip([1., 1., 0.5, 1., 1., 0.5, 2., 2., 1.]) {
            *v *= scale;
        }
        for y in 0..128 {
            for x in 0..256 {
                let pos = UV + project(&m, x, y, 2)?;
                let index = 4 * PLANE + y * 256 + x;
                dst[index] = frame[pos];
                dst[index + PLANE] = frame[pos + 1];
            }
        }
    }
    Ok(output)
}

#[inline]
fn project(m: &[f32; 9], x: usize, y: usize, step: usize) -> Result<usize, Error> {
    let dot = |i: usize| m[i] * x as f32 + m[i + 1] * y as f32 + m[i + 2];
    let w = dot(6);
    let sx = dot(0) / w;
    let sy = dot(3) / w;
    if !sx.is_finite() || !sy.is_finite() {
        return Err(Error::Contract("invalid C4 projection"));
    }
    let col = (sx.round_ties_even() as usize).min(1344 / step - 1);
    let row = (sy.round_ties_even() as usize).min(760 / step - 1);
    Ok(row * STRIDE + col * step)
}

#[cfg(test)]
mod tests {
    use super::*;
    const ID: [f32; 9] = [1., 0., 0., 0., 1., 0., 0., 0., 1.];
    fn matrices(a: [f32; 9], b: [f32; 9]) -> Vec<u8> {
        a.into_iter().chain(b).flat_map(f32::to_le_bytes).collect()
    }

    #[test]
    fn both_views_all_channels_and_edges() {
        let data: Vec<u8> = (0..2 * FRAME).map(|i| (i % 251) as u8).collect();
        let mut wide = ID;
        wide[2] = 1200.;
        wide[5] = 640.;
        let out = prepare(&data, &matrices(ID, wide)).unwrap();
        let mut expected = Vec::new();
        for cam in 0..2 {
            for (dx, dy) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                for y in 0..128 {
                    for x in 0..256 {
                        expected.push(
                            data[cam * FRAME
                                + (2 * y + dy + cam * 640).min(759) * STRIDE
                                + (2 * x + dx + cam * 1200).min(1343)],
                        );
                    }
                }
            }
            for channel in 0..2 {
                for y in 0..128 {
                    for x in 0..256 {
                        expected.push(
                            data[cam * FRAME
                                + UV
                                + (y + cam * 320).min(379) * STRIDE
                                + 2 * (x + cam * 600).min(671)
                                + channel],
                        );
                    }
                }
            }
        }
        assert_eq!(out, expected);
    }
    #[test]
    fn perspective_ties_and_negative_border() {
        let m = [1., 0., -0.5, 0., 1., 0., 0., 0., 1.];
        assert_eq!(project(&m, 0, 0, 1).unwrap(), 0);
        assert_eq!(project(&m, 1, 0, 1).unwrap(), 0);
        assert_eq!(project(&m, 2, 0, 1).unwrap(), 2);
        let mut perspective = ID;
        perspective[6] = 0.125;
        assert_eq!(project(&perspective, 8, 10, 2).unwrap(), 5 * STRIDE + 8);
    }
    #[test]
    fn invalid_inputs_rejected() {
        let frames = vec![0; 2 * FRAME];
        assert!(prepare(&frames[1..], &matrices(ID, ID)).is_err());
        assert!(prepare(&frames, &[0; 71]).is_err());
        assert!(prepare(&frames, &[0; 72]).is_err());
        assert!(prepare(&frames, &matrices([f32::NAN; 9], ID)).is_err());
    }
}
