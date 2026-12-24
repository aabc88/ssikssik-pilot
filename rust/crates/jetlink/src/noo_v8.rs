//! Springbok NOO v8. Map engines run on a negotiated Orin host.
//! Keep the two steering histories independent, as in noo_readout.py.
use crate::{parallax, Error};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::VecDeque;

pub const CAPABILITY: &str = "carrot_springbock_noo_v8_px4214_bsd";
pub const SPEED: usize = 12 + parallax::MOTION_FLOATS;
const ROUTE: usize = SPEED + 1;
const COMMAND: usize = ROUTE + 4;
pub const PIXELS: usize = COMMAND + 47;
pub const PACKED: usize = PIXELS + 256 * 256 / 2;

// V3 keeps the Parallax history on comma. The remote turn and curb heads
// only need the controls, navigation context and one full 256x256 u8 map.
pub const V3_CAPABILITY: &str = "ssikssik_noo_v8";
pub const V3_FLAG: u32 = 1 << 6;
pub const V3_CONTROLS: usize = 12 + PIXELS - SPEED;
pub const V3_LATERAL: usize = 166;

pub fn orin_requested() -> Result<bool, Error> {
    if !std::path::Path::new("/TICI").is_file() {
        return Ok(false);
    }
    openpilot_params::Params::for_runtime()
        .and_then(|p| p.get_bool("JetlinkOrinNooV8"))
        .map_err(|_| Error::Contract("Orin NOO v8 setting unavailable"))
}

pub fn v3_controls(packed: &[f32]) -> Result<[f32; V3_CONTROLS], Error> {
    if packed.len() != PACKED || packed[SPEED] < 0. {
        return Err(Error::Contract("V3 NOO v8 motion"));
    }
    let mut controls = [0.; V3_CONTROLS];
    controls[..12].copy_from_slice(&packed[..12]);
    controls[12..].copy_from_slice(&packed[SPEED..PIXELS]);
    Ok(controls)
}

// The host returns corrected[noo_math.LATERAL] after the unmodified camera
// row. Never feed these corrections back to the local Parallax head.
pub fn merge_v3(reply: &mut [f32; parallax::REPLY_FLOATS], lateral: &[f32]) -> Result<(), Error> {
    if lateral.len() != V3_LATERAL || !lateral.iter().all(|v| v.is_finite()) {
        return Err(Error::Contract("V3 NOO v8 lateral output"));
    }
    for (column, channel) in [1, 4, 7, 11, 14].into_iter().enumerate() {
        for i in 0..33 {
            reply[917 + 15 * i + channel] = lateral[column * 33 + i];
        }
    }
    reply[2062] = lateral[165];
    Ok(())
}

/// Map words are independent of the camera warp. Keep the expiry with this
/// frame and check it again at handoff, after both operations have finished.
pub(crate) struct PreparedMap {
    expires: u64,
    words: Vec<f32>,
    nonblank: bool,
}

impl PreparedMap {
    pub fn new((route, expires, image): (u64, u64, Vec<u8>)) -> Option<Self> {
        if route == 0 || image.len() != 65536 {
            return None;
        }
        let mut words = Vec::with_capacity(PACKED);
        words.resize(PIXELS, 0.);
        for (dest, shift) in words[ROUTE..COMMAND].iter_mut().zip([48, 32, 16, 0]) {
            *dest = f32::from((route >> shift) as u16);
        }
        words.extend(
            image
                .chunks_exact(2)
                .map(|pair| f32::from(u16::from_le_bytes([pair[0], pair[1]]))),
        );
        Some(Self {
            expires,
            words,
            nonblank: image.iter().any(|&v| v != 0),
        })
    }
}

type Motion = (u32, u64, f32, f32);
type Corrections = (Option<f64>, Option<f64>, u8);

/// The owner RPC uses f32 throughout. Only the USB link uses compact u8 pixels.
pub fn compact_map(packed: &[f32]) -> Result<Vec<u8>, Error> {
    let word = |v: f32| {
        (v == f32::from(v as u16))
            .then_some(v as u16)
            .ok_or(Error::Contract("NOO v8 route or pixel word"))
    };
    if packed.len() != PACKED {
        return Err(Error::Contract("NOO v8 input size"));
    }
    let mut present = false;
    for &v in &packed[ROUTE..COMMAND] {
        present |= word(v)? != 0;
    }
    if !present {
        if packed[PIXELS..].iter().any(|&v| v != 0.) {
            return Err(Error::Contract("NOO v8 image without route"));
        }
        return Ok(Vec::new());
    }
    let mut bytes = Vec::with_capacity(65536);
    for &v in &packed[PIXELS..] {
        bytes.extend_from_slice(&word(v)?.to_le_bytes());
    }
    Ok(bytes)
}

#[derive(Deserialize)]
struct Weights {
    px_weight: f64,
    temporal: [f64; 3],
    recovery: [f64; 5],
}
#[derive(Deserialize)]
struct Coeff {
    coeff: [f64; 5],
}
#[derive(Deserialize)]
struct Residual {
    off: Coeff,
    on: Coeff,
}
#[derive(Deserialize)]
struct Calibration {
    weights: Residual,
}

fn verified<T: serde::de::DeserializeOwned>(raw: &str, sha: &str) -> Result<T, Error> {
    let normalized = raw.replace("\r\n", "\n");
    if format!("{:x}", Sha256::digest(normalized.as_bytes())) != sha {
        return Err(Error::Contract("NOO calibration mismatch"));
    }
    Ok(serde_json::from_str(&normalized)?)
}

pub struct Navigation {
    weights: Weights,
    residual: Residual,
    off: Readout,
    on: Readout,
    motion: Option<Motion>,
    turn: Option<usize>,
}

impl Navigation {
    pub fn new() -> Result<Self, Error> {
        let calibration: Calibration = verified(
            include_str!("../../../../openpilot/selfdrive/modeld/jetlink/weights8.json"),
            "c94e851e356e539e8b7e80667d463185040ca544353d06e9bc605e6780a1da32",
        )?;
        Ok(Self {
            weights: verified(
                include_str!("../../../../openpilot/selfdrive/modeld/jetlink/weights7.json"),
                "7099e2e266b6cad00d964ffc809c2ab41458d5be9660e0082cd2da90cda16491",
            )?,
            residual: calibration.weights,
            off: Readout::default(),
            on: Readout::default(),
            motion: None,
            turn: None,
        })
    }

    pub fn reset(&mut self) {
        self.off = Readout::default();
        self.on = Readout::default();
    }

    pub(crate) fn pack(
        &mut self,
        packed: &mut Vec<f32>,
        motion: Option<Motion>,
        command: &[f32; 47],
        map: Option<PreparedMap>,
    ) -> Result<(), Error> {
        if packed.len() != SPEED {
            return Err(Error::Contract("NOO v8 motion size"));
        }
        let map = map.filter(|m| motion.is_some() && crate::now_ns() < m.expires);
        let nonblank = if let Some(mut m) = map {
            m.words[..SPEED].copy_from_slice(packed);
            *packed = m.words;
            m.nonblank
        } else {
            packed.resize(PACKED, 0.);
            false
        };
        self.motion = motion;
        self.turn = None;
        let Some((_, _, v, k)) = motion else {
            return Ok(());
        };
        if !v.is_finite() || !k.is_finite() || !command.iter().all(|x| x.is_finite()) {
            return Err(Error::Contract("NOO v8 motion finite"));
        }
        packed[SPEED] = v;
        packed[COMMAND..PIXELS].copy_from_slice(command);
        if command[..46].iter().filter(|&&v| v != 0.).count() == 1
            && (0.0..=1.0).contains(&command[46])
            && nonblank
        {
            self.turn = [10, 15].into_iter().find(|&i| command[i] == 1.);
        }
        Ok(())
    }

    pub fn predict(&mut self, row: &[f32]) -> Result<Option<Corrections>, Error> {
        let Some(motion) = self.motion else {
            self.reset();
            return Ok(None);
        };
        if row.len() != parallax::REPLY_FLOATS || !row.iter().all(|v| v.is_finite()) {
            return Err(Error::Contract("invalid NOO v8 reply"));
        }
        let actual = row[parallax::PREFIX_FLOATS];
        if !matches!(actual, 0.0 | 1.0 | 2.0) {
            return Err(Error::Contract("invalid NOO v8 mode"));
        }
        let px = (actual == 2.).then(|| f64::from(row[parallax::PREFIX_FLOATS + 2]));
        let base = self
            .off
            .select(motion, row, None, self.turn, &self.weights, &self.residual)?;
        let steering = self
            .on
            .select(motion, row, px, self.turn, &self.weights, &self.residual)?;
        Ok(Some((base, steering, actual as u8)))
    }
}

#[derive(Default)]
struct Readout {
    last: Option<(u32, u64)>,
    grace: u32,
    base: VecDeque<f64>,
    history: VecDeque<(f64, f64)>,
    delay: f64,
    peak: f64,
    phase: u8,
    yaw: f64,
    travel: f64,
    tail: f64,
    mix: f64,
    prev: Option<f64>,
    loss: f64,
}

fn dot<const N: usize>(weights: &[f64; N], values: [f64; N]) -> f64 {
    weights.iter().zip(values).map(|(w, x)| w * x).sum()
}
fn unit(x: f64) -> f64 {
    x.clamp(0., 1.)
}

impl Readout {
    fn estimate(&mut self, k: f64) {
        let n = self.history.len();
        if n < 22 {
            return;
        }
        let obs = |i: usize| if i == n { k } else { self.history[i].1 };
        let (mut min, mut max) = (k, k);
        for i in n - 8..n {
            min = min.min(obs(i));
            max = max.max(obs(i));
        }
        if max - min <= 0.002 || max <= 0.002 {
            return;
        }
        let r = (-0.05_f64 / 0.08).exp();
        let mut best = (f64::INFINITY, 0.17);
        for j in 0..=50 {
            let lag = 0.17 + f64::from(j) * 0.005;
            let mut cost = 0.;
            for i in n - 9..n {
                let t = i as f64 + 0.5 - (lag - 0.08) / 0.05;
                let a = t as usize;
                let sampled =
                    self.history[a].0 + t.fract() * (self.history[a + 1].0 - self.history[a].0);
                cost += (obs(i + 1) - r * obs(i) - (1. - r) * sampled).powi(2);
            }
            if cost < best.0 {
                best = (cost, lag)
            }
        }
        self.delay += 0.47 * (best.1 - self.delay);
    }

    fn select(
        &mut self,
        (fid, ts, v, k): Motion,
        row: &[f32],
        px: Option<f64>,
        turn: Option<usize>,
        weights: &Weights,
        residual: &Residual,
    ) -> Result<Option<f64>, Error> {
        if self.last.is_some_and(|(f, t)| {
            f.checked_add(1) != Some(fid)
                || !(35_000_000..=65_000_000).contains(&ts.saturating_sub(t))
        }) {
            *self = Self::default();
        }
        if self.last.is_none() {
            self.delay = 0.29;
        }
        self.last = Some((fid, ts));
        let (v, k) = (f64::from(v), f64::from(k));
        let vv = v * v;
        let smooth = 0.11 + unit((f64::from(row[1563]).exp() - 0.15) / 0.10) * 0.22;
        let raw = f64::from(row[2062]) / v.max(2.5).powi(2);
        let prev = self
            .prev
            .map_or(raw, |p| p + (1. - (-0.05 / smooth).exp()) * (raw - p));
        self.prev = Some(prev);
        let standard = px.unwrap_or(prev);
        let right = turn == Some(10);
        if turn.is_some() && !right || v <= 2.5 || k < -0.015 || self.travel > 88. {
            self.phase = 0;
            self.peak = 0.;
            self.yaw = 0.;
            self.travel = 0.;
            self.tail = 0.;
            self.mix = 0.;
        }
        if right && self.phase == 0 && v > 2.5 && k >= -0.015 {
            self.phase = 1;
        }
        self.grace = if right {
            0
        } else {
            self.grace.saturating_add(1)
        };
        let continuing = self.peak >= 0.028
            || self.grace <= 24 && self.peak >= 0.014 && k >= 0.010 && self.yaw >= 0.028;
        if self.phase != 0 && !right && !continuing {
            self.phase = 0;
            self.peak = 0.;
            self.yaw = 0.;
            self.travel = 0.;
        }
        let mut request = standard;
        if self.phase != 0 {
            self.estimate(k);
            self.peak = self.peak.max(k);
            self.yaw += k.max(0.) * v * 0.05;
            if self.peak > 0.028 {
                self.travel += v * 0.05;
            }
            if self.phase == 1 && self.peak > 0.035 && self.yaw > 0.75 && k < self.peak * 0.68 {
                self.phase = 2;
            }
            self.mix = (self.mix + 0.08).min(1.);
            if self.travel > 76. {
                self.mix = self.mix.min(((88. - self.travel) / 12.).max(0.));
            }
            let mut base = px.map_or(prev, |p| prev + weights.px_weight * (p - prev));
            self.loss = if !right && self.peak >= 0.014 && self.yaw >= 0.028 {
                (self.loss + 0.125).min(1.)
            } else {
                self.loss * 0.81
            };
            if self.loss > 0.001 && self.phase == 1 && prev > 0. {
                let gate = unit((0.99 - self.yaw) / 0.37) * unit((k - 0.010) / 0.010);
                let x = [
                    prev * vv,
                    k * vv,
                    (prev - k) * vv,
                    (px.unwrap_or(prev) - prev) * vv,
                    prev * 30.,
                ];
                let w = if px.is_some() {
                    &residual.on
                } else {
                    &residual.off
                };
                let delta = dot(&w.coeff, x).clamp(0., (0.12 * prev * vv).min(0.25));
                base += delta * self.loss * gate / vv;
            }
            if self.base.len() == 6 {
                self.base.pop_front();
            }
            self.base.push_back(base);
            let mut timed = base;
            if self.base.len() == 6 && self.base.iter().any(|&x| x > 0.0005) {
                let slope = [1, 3, 5].map(|j| (base - self.base[5 - j]) / (j as f64 * 0.05));
                let mut change = (self.delay - 0.29) * dot(&weights.temporal, slope);
                if self.peak > 0.035 && self.yaw > 0.75 && k > 0.012 && slope[1] < 0. {
                    change = change.max(0.);
                }
                timed += change.clamp(-0.40 / vv, 0.40 / vv);
            }
            if self.phase == 2 {
                let (left, right) = (f64::from(row[66]), f64::from(row[132]));
                let e = 0.5 * (left + right);
                let ahead = 0.5 * f64::from(row[82] + row[148]);
                let heading = (ahead - e) / 12.;
                let ok = (2.35..=4.5).contains(&(right - left))
                    && e.abs() < 1.7
                    && heading.abs() < 0.18
                    && row[531].max(row[533]) > -2.2;
                let target = if ok { unit((0.047 - k) / 0.032) } else { 0. };
                self.tail += (target - self.tail).clamp(-0.12, 0.055);
                let candidate = dot(
                    &weights.recovery,
                    [
                        e,
                        heading * v,
                        k * vv,
                        self.delay * heading * v,
                        self.delay * k * vv,
                    ],
                ) / vv;
                let mut delta = (candidate - timed).clamp(-1.05 / vv, 1.05 / vv);
                if delta < 0. && ahead > 0.25 {
                    delta *= unit((0.020 - k) / 0.010);
                }
                let preview = if ok { unit((ahead - 0.40) / 0.7) } else { 0. };
                timed +=
                    self.tail * (0.90 * delta + 0.17 * preview * unit((k - 0.004) / 0.012) / vv);
            }
            request = standard + self.mix * (timed - standard);
        } else {
            self.loss = 0.;
            self.base.clear();
            self.delay = 0.29;
        }
        if !request.is_finite() {
            return Err(Error::Contract("non-finite NOO readout"));
        }
        if self.history.len() == 35 {
            self.history.pop_front();
        }
        self.history.push_back((request, k));
        Ok((self.phase != 0).then_some(request))
    }
}

pub fn warmup_input(packed: &mut [f32], frame: u32) {
    packed.fill(0.);
    if frame < 36 {
        packed[8..12].copy_from_slice(&[1., 0., 0.48, 0.375]);
        packed[12..SPEED].copy_from_slice(&parallax::encode_motion(
            2,
            6.,
            0.,
            false,
            false,
            frame,
            1_000_000_000 + 50_000_000 * u64::from(frame),
        ));
        packed[12 + 10] = 1.; // two valid, black 80x80 side strips
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_roundtrip_and_missing_route_clear() {
        let mut nav = Navigation::new().unwrap();
        let mut cmd = [0.; 47];
        cmd[10] = 1.;
        let image: Vec<u8> = (0..65536).map(|i| i as u8).collect();
        let mut packed = vec![0.; SPEED];
        nav.pack(
            &mut packed,
            Some((1, 1_000_000_000, 5., 0.03)),
            &cmd,
            PreparedMap::new((0xfedc_ba98_7654_3210, u64::MAX, image.clone())),
        )
        .unwrap();
        assert_eq!(&packed[ROUTE..COMMAND], &[65244., 47768., 30292., 12816.]);
        assert_eq!(compact_map(&packed).unwrap(), image);
        assert_eq!(nav.turn, Some(10));
        let v3 = v3_controls(&packed).unwrap();
        assert_eq!(v3.len(), 64);
        assert_eq!(&v3[12..17], &[5., 65244., 47768., 30292., 12816.]);
        assert_eq!(&v3[17..], &cmd);
        let mut output = [0.; parallax::REPLY_FLOATS];
        let lateral = std::array::from_fn::<_, V3_LATERAL, _>(|i| (i + 1) as f32);
        merge_v3(&mut output, &lateral).unwrap();
        assert_eq!((output[918], output[921], output[2062]), (1., 34., 166.));
        assert!(output[parallax::PREFIX_FLOATS..].iter().all(|v| *v == 0.));
        assert!(merge_v3(&mut output, &[f32::NAN; V3_LATERAL]).is_err());
        let row = vec![0.; parallax::REPLY_FLOATS];
        assert!(nav.predict(&row).unwrap().unwrap().0.is_some());
        for bad in [-1., 1.5, 65536., f32::NAN] {
            packed[PIXELS] = bad;
            assert!(compact_map(&packed).is_err());
        }
        packed[PIXELS] = 1.;
        packed[ROUTE..COMMAND].fill(0.);
        assert!(compact_map(&packed).is_err());
        packed.truncate(SPEED);
        nav.pack(
            &mut packed,
            Some((2, 2_000_000_000, 5., 0.03)),
            &cmd,
            PreparedMap::new((1, 0, image.clone())),
        )
        .unwrap();
        assert!(compact_map(&packed).unwrap().is_empty());
        assert_eq!(nav.turn, None);
        packed.truncate(SPEED);
        nav.pack(&mut packed, None, &cmd, None).unwrap();
        assert!(packed.iter().all(|&v| v == 0.));
        assert!(compact_map(&packed).unwrap().is_empty());
        assert!(nav.predict(&row).unwrap().is_none());
        assert_eq!(nav.turn, None);
        assert!(nav.on.history.is_empty() && nav.off.history.is_empty());
    }

    #[test]
    fn coefficients_and_history_match_python_turn_loss_and_recovery() {
        // Golden samples from noo_readout.py for this float32 right turn.
        let mut nav = Navigation::new().unwrap();
        let mut row = vec![0f32; parallax::REPLY_FLOATS];
        row[1563] = -1.6;
        row[66] = -1.6;
        row[132] = 1.9;
        row[82] = 0.6;
        row[148] = 0.8;
        row[2066] = 2.;
        for i in 0..=110_u32 {
            let t = f64::from(i);
            let k = if i < 60 {
                (0.008 + t * 0.001).min(0.046)
            } else {
                (0.046 - (t - 60.) * 0.002).max(0.001)
            } as f32;
            row[2062] = (f64::from(k) * 60. + 0.03) as f32;
            row[2068] = (f64::from(k) * 0.90) as f32;
            nav.motion = Some((i, 1_000_000_000 + u64::from(i) * 50_000_000, 8., k));
            nav.turn = (i < 18).then_some(10);
            let (off, on, mode) = nav.predict(&row).unwrap().unwrap();
            assert_eq!(mode, 2);
            let pair = match i {
                0 => (0.007968750782310963, 0.00724729679000213),
                17 => (0.02023898803610049, 0.02076117461995448),
                23 => (0.02562799959050573, 0.025774636984500606),
                50 => (0.04716326434088812, 0.045992679518522823),
                69 => (0.03726756225235498, 0.035441670323861696),
                75 => (0.024751055319609375, 0.022831413624246514),
                88 => (0.010283318171930787, 0.01018849112788335),
                110 => (0.009926014031126274, 0.009913707272393487),
                _ => continue,
            };
            assert!((off.unwrap() - pair.0).abs() < 1e-10, "frame {i}: {off:?}");
            assert!((on.unwrap() - pair.1).abs() < 1e-10, "frame {i}: {on:?}");
        }
        nav.motion = Some((112, 6_600_000_000, 8., 0.01));
        assert_eq!(nav.predict(&row).unwrap(), Some((None, None, 2)));
        assert!(nav.predict(&row[..2066]).is_err());
        row[1563] = f32::NAN;
        assert!(nav.predict(&row).is_err());
    }

    #[test]
    fn warmup_frames_are_contiguous_then_fully_clear() {
        let mut packed = vec![0.; PACKED];
        for i in 0..36 {
            warmup_input(&mut packed, i);
            assert_eq!(&packed[8..12], &[1., 0., 0.48, 0.375]);
            assert_eq!(packed[12 + 5], i as f32);
            assert_eq!(packed[12 + 10], 1.);
            assert!(compact_map(&packed).unwrap().is_empty());
        }
        warmup_input(&mut packed, 36);
        assert!(packed.iter().all(|&v| v == 0.));
    }
}
