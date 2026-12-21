//! Pure-Rust Parallax V4.2.0 engine and wire contract.
#![forbid(unsafe_code)]

mod audio;
pub mod bank;
pub mod context;
pub mod f16;
pub mod geometry;
pub mod head;
pub mod npz;
pub mod runner;
mod side;

use crate::{model_spec::ModelSpec, Error};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::OnceLock};

pub use bank::PoseBank;
pub use context::Context;
pub use head::Head;
pub use runner::{decode_plan, Forecast, HostPolicy, ParallaxRunner};

pub use openpilot_ssikssik::catalog::{
    PARALLAX_NAME, PARALLAX_SHA, PARALLAX_SIZE as PARALLAX_NBYTES,
};
pub const PARALLAX_SPEC_SHA: &str =
    "50f643820370cb61799f1c871b71ee3753ba517cc5e00a5813b1065a84cd2900";
pub const CAPABILITY: &str = "carrot_parallax_v420_bsd";
pub const MOTION_FLOATS: usize = 8475;
pub const PREFIX_FLOATS: usize = 2066;
pub const ACTION_END: usize = PREFIX_FLOATS + 4;
pub const SCENE_SIZE: usize = 144;
pub const SCENE_END: usize = ACTION_END + SCENE_SIZE;
pub const HORN_T: [f32; 6] = [0., 2., 4., 6., 8., 10.];
pub const REPLY_FLOATS: usize = SCENE_END;
pub const STOCK_OUTPUTS: usize = 18456;
pub const FULL_OUTPUTS: usize = STOCK_OUTPUTS + 128 * 24 + 512;

pub const PARALLAX_SPEC_JSON: &[u8] =
    include_bytes!("../../../../../openpilot/selfdrive/modeld/model_catalog/parallax.json");

/// Encode per-frame motion and uint16-split counters into 10 exact float32 values.
#[must_use]
pub fn encode_motion(
    mode: u8,
    speed: f32,
    curvature: f32,
    left: bool,
    right: bool,
    frame_id: u32,
    eof: u64,
) -> [f32; MOTION_FLOATS] {
    encode_motion_with_blindspots(
        mode, speed, curvature, left, right, frame_id, eof, [false; 2],
    )
}

#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn encode_motion_with_blindspots(
    mode: u8,
    speed: f32,
    curvature: f32,
    left: bool,
    right: bool,
    frame_id: u32,
    eof: u64,
    blindspots: [bool; 2],
) -> [f32; MOTION_FLOATS] {
    let mut packet = [0.0; MOTION_FLOATS];
    packet[..10].copy_from_slice(&[
        f32::from(mode),
        speed,
        curvature,
        f32::from(
            u8::from(left)
                + 2 * u8::from(right)
                + 4 * u8::from(blindspots[0])
                + 8 * u8::from(blindspots[1]),
        ),
        ((frame_id >> 16) & 0xffff) as f32,
        (frame_id & 0xffff) as f32,
        ((eof >> 48) & 0xffff) as f32,
        ((eof >> 32) & 0xffff) as f32,
        ((eof >> 16) & 0xffff) as f32,
        (eof & 0xffff) as f32,
    ]);
    packet
}

fn canonical_spec_json(spec: &ModelSpec) -> Result<String, Error> {
    let mut slices = BTreeMap::new();
    for (name, section) in &spec.output_slices {
        if !(1..=3).contains(&section.len())
            || section.get(2).copied().flatten().is_some_and(|v| v != 1)
        {
            return Err(Error::Contract("Parallax output slice step"));
        }
        let pair = if section.len() == 1 {
            [None, section[0]]
        } else {
            [section[0], section[1]]
        };
        slices.insert(name.as_str(), pair);
    }
    let canonical = serde_json::json!({
        "checkpoint": spec.checkpoint,
        "frame_skip": spec.frame_skip,
        "input_shapes": spec.input_shapes,
        "nbytes": spec.nbytes,
        "output_shapes": spec.output_shapes,
        "output_slices": slices,
        "sha256": spec.sha256,
    });
    serde_json::to_string(&canonical).map_err(Error::from)
}

pub(super) struct Assets {
    pub weights: head::Weights,
    pub stats: context::Stats,
    pub side: side::Encoder,
    pub audio: audio::Audio,
}

pub(super) fn assets() -> Result<&'static Assets, String> {
    static ASSETS: OnceLock<Result<Assets, String>> = OnceLock::new();
    ASSETS
        .get_or_init(|| {
            let map = npz::load_npz(head::WEIGHTS_BYTES, head::WEIGHTS_SHA256)?;
            let weights = head::load_weights_from_map(&map)?;
            let stats = context::load_stats_from_map(&map)?;
            let side = side::Encoder::load_from_map(&map)?;
            let audio = audio::Audio::load_from_map(&map)?;
            Ok(Assets {
                weights,
                stats,
                side,
                audio,
            })
        })
        .as_ref()
        .map_err(Clone::clone)
}

pub fn pinned_spec() -> &'static ModelSpec {
    static SPEC: OnceLock<ModelSpec> = OnceLock::new();
    SPEC.get_or_init(|| {
        serde_json::from_slice(PARALLAX_SPEC_JSON).expect("embedded parallax.json must parse")
    })
}

/// Validate a Parallax `ModelSpec` against the embedded `parallax.json` and `PARALLAX_SPEC_SHA`.
pub fn validate_spec(spec: &ModelSpec) -> Result<(), Error> {
    if spec.sha256 != PARALLAX_SHA
        || spec.nbytes != PARALLAX_NBYTES
        || !spec.stateful()
        || spec.navigation()
    {
        return Err(Error::Contract(
            "Parallax requires the pinned graph and tensor contract",
        ));
    }
    let canonical = canonical_spec_json(spec)?;
    let actual_sha = format!("{:x}", Sha256::digest(canonical.as_bytes()));
    let pinned = pinned_spec();
    if actual_sha != PARALLAX_SPEC_SHA
        || spec.frame_skip != pinned.frame_skip
        || spec.checkpoint != pinned.checkpoint
        || spec.input_shapes != pinned.input_shapes
        || spec.output_shapes != pinned.output_shapes
        || spec.output_slices.len() != pinned.output_slices.len()
        || pinned
            .output_slices
            .keys()
            .any(|k| spec.range(k).ok() != pinned.range(k).ok())
    {
        return Err(Error::Contract(
            "Parallax requires the pinned graph and tensor contract",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parallax::{
        f16::{f16_to_f32, f32_to_f16},
        geometry::{from_grid, make_cells},
        head::{load_weights_from, HeadInputs},
    };

    /// Exact port of NumPy's `np.random.RandomState(seed)` (MT19937 + `rk_interval`).
    struct Mt19937 {
        state: [u32; 624],
        index: usize,
    }

    impl Mt19937 {
        fn new(seed: u32) -> Self {
            let mut state = [0_u32; 624];
            state[0] = seed;
            for i in 1..624 {
                let prev = state[i - 1];
                state[i] = 1_812_433_253_u32
                    .wrapping_mul(prev ^ (prev >> 30))
                    .wrapping_add(i as u32);
            }
            Self { state, index: 624 }
        }

        fn next_u32(&mut self) -> u32 {
            if self.index >= 624 {
                self.twist();
            }
            let mut y = self.state[self.index];
            self.index += 1;
            y ^= y >> 11;
            y ^= (y << 7) & 0x9d2c_5680;
            y ^= (y << 15) & 0xefc6_0000;
            y ^= y >> 18;
            y
        }

        fn twist(&mut self) {
            const UPPER: u32 = 0x8000_0000;
            const LOWER: u32 = 0x7fff_ffff;
            const MATRIX_A: u32 = 0x9908_b0df;
            for i in 0..624 {
                let y = (self.state[i] & UPPER) | (self.state[(i + 1) % 624] & LOWER);
                self.state[i] = self.state[(i + 397) % 624] ^ (y >> 1);
                if (y & 1) != 0 {
                    self.state[i] ^= MATRIX_A;
                }
            }
            self.index = 0;
        }

        /// Exact `RandomState.randint(-512, 513).astype(np.float32) / np.float32(512.0)`.
        fn next_unit(&mut self) -> f32 {
            loop {
                let v = self.next_u32() & 0x7ff;
                if v <= 1024 {
                    return (v as i32 - 512) as f32 / 512.0_f32;
                }
            }
        }

        fn skip(&mut self, count: usize) {
            for _ in 0..count {
                let _ = self.next_unit();
            }
        }
    }

    // test_parallax_v4.py inputs(), V4Head.predict and V4Head.path(8.5).
    const REFERENCE: [[f32; 6]; 3] = [
        [
            -0.0174502786,
            0.167827636,
            0.0191570278,
            -0.0159552805,
            -0.0857588351,
            -0.0321546011,
        ],
        [
            0.0492056832,
            -0.232043341,
            -0.065147683,
            -0.0944019556,
            -0.0236812532,
            -0.705774188,
        ],
        [
            -0.0139626823,
            -0.232148394,
            -0.0730252564,
            -0.0772141889,
            -0.0537063032,
            -0.692421257,
        ],
    ];
    const HORIZONS: [f32; 10] = [0.25, 0.5, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0, 10.0];
    const PLAN_REFERENCE: [[[f32; 5]; 10]; 3] = [
        [
            [
                2.1291914,
                0.000977482996,
                8.53935242,
                0.102737427,
                -0.108112663,
            ],
            [
                4.25954056,
                0.00568082882,
                8.56089306,
                0.0742340609,
                -0.139627472,
            ],
            [
                8.50157166,
                0.0380921513,
                8.54835987,
                -0.00211918121,
                -0.036743544,
            ],
            [
                12.7104387,
                0.0770847425,
                8.52582645,
                -0.0669669732,
                0.0200521983,
            ],
            [
                16.8572979,
                0.0984154344,
                8.44613647,
                -0.0939547494,
                -0.345851421,
            ],
            [
                25.0833607,
                0.108458117,
                8.28228474,
                -0.0600360706,
                -1.0027355,
            ],
            [
                33.302639,
                -0.00687919557,
                8.12876511,
                -0.0695004612,
                -1.66328466,
            ],
            [
                50.1170654,
                -0.398488075,
                8.05911446,
                -0.00479170727,
                -2.97745562,
            ],
            [
                67.0334244,
                -1.51691568,
                7.97406197,
                0.0594936199,
                -5.57315254,
            ],
            [
                85.5185089,
                -3.38684511,
                8.13117218,
                0.114013903,
                -5.98579502,
            ],
        ],
        [
            [
                2.13369012,
                -0.00044479323,
                8.57068253,
                0.197259128,
                -0.120687477,
            ],
            [
                4.27349234,
                -0.00174976571,
                8.61341572,
                0.159498289,
                -0.247505546,
            ],
            [
                8.55174065,
                -0.00791199412,
                8.6510191,
                0.0740347356,
                -0.561507106,
            ],
            [
                12.8220587,
                -0.0260699168,
                8.65730381,
                -0.0188491829,
                -0.823508739,
            ],
            [
                17.0577755,
                -0.0546111763,
                8.58419895,
                -0.0675546899,
                -1.30681717,
            ],
            [
                25.4795723,
                -0.0875887945,
                8.39835739,
                -0.0535581596,
                -1.97180223,
            ],
            [
                33.7692986,
                -0.197764963,
                8.1892252,
                -0.0527512431,
                -2.53616381,
            ],
            [
                50.9437904,
                -0.81059438,
                8.18597507,
                0.0494889729,
                -4.54741716,
            ],
            [69.2186508, -2.19463754, 8.30771065, 0.102951869, -10.722106],
            [
                88.4706039,
                -4.97156286,
                8.48019981,
                0.0442059077,
                -12.7802448,
            ],
        ],
        [
            [
                2.1298964,
                -0.000190592022,
                8.549716,
                0.172162399,
                -0.0638295487,
            ],
            [
                4.26542997,
                0.00120468833,
                8.59360504,
                0.174725965,
                -0.0751485974,
            ],
            [
                8.5434866,
                0.024460705,
                8.65466976,
                0.121205434,
                0.0433110595,
            ],
            [
                12.8115044,
                0.0784438327,
                8.6710434,
                0.033303827,
                0.209247768,
            ],
            [
                17.0344887,
                0.133950576,
                8.60993481,
                -0.0191725865,
                -0.0858282521,
            ],
            [
                25.4317207,
                0.231898636,
                8.45500278,
                -0.00469589047,
                -0.948802233,
            ],
            [
                33.7552681,
                0.226433888,
                8.29325962,
                -0.0371113643,
                -1.31742704,
            ],
            [
                50.8850517,
                0.0108008459,
                8.29967117,
                0.0202432014,
                -1.35150063,
            ],
            [
                67.4419937,
                -0.896602094,
                8.30742741,
                0.0874654055,
                -4.91418934,
            ],
            [
                85.2292862,
                -2.58972001,
                8.52176952,
                0.126549169,
                -5.89004993,
            ],
        ],
    ];
    const EXTRAS: [[f32; 5]; 3] = [
        [
            24.1728783,
            5.78211479e-09,
            0.000681162346,
            1.57176459,
            9.49886608,
        ],
        [
            23.4884586,
            4.59142257e-06,
            0.00118186779,
            1.42830873,
            9.40644264,
        ],
        [
            26.7296944,
            5.51439427e-07,
            0.00456538144,
            1.51237977,
            9.69631958,
        ],
    ];

    struct GoldenFixture {
        x: [[f32; 40]; 4],
        valid: [bool; 4],
        sig: [[f32; 5]; 4],
        summary: [f32; 64],
        grid: Box<[[f32; 512]; 32]>,
        older: [[f32; 72]; 6],
        available: [bool; 6],
        history: [bool; 8],
        raw: Box<[[[f32; 512]; 32]; 8]>,
        early: Box<[[[f32; 24]; 128]; 8]>,
        delta: [[f32; 4]; 8],
    }

    fn golden_fixture(case: usize) -> GoldenFixture {
        let mut rng = Mt19937::new(9700 + case as u32);
        let mut x = [[0.0_f32; 40]; 4];
        for row in &mut x {
            for v in row {
                *v = rng.next_unit();
            }
        }
        rng.skip(4); // valid shape (4,)
        let mut sig = [[0.0_f32; 5]; 4];
        for row in &mut sig {
            for v in row {
                *v = rng.next_unit();
            }
        }
        let mut summary = [0.0_f32; 64];
        for v in &mut summary {
            *v = rng.next_unit();
        }
        let mut grid = Box::new([[0.0_f32; 512]; 32]);
        for row in grid.iter_mut() {
            for v in row {
                *v = rng.next_unit();
            }
        }
        let mut older = [[0.0_f32; 72]; 6];
        for row in &mut older {
            for v in row {
                *v = rng.next_unit();
            }
        }
        rng.skip(6); // available shape (6,)
        rng.skip(8 * 128 * 36); // cells shape (8, 128, 36)
        rng.skip(8); // history shape (8,)

        let mut raw = Box::new([[[0.0_f32; 512]; 32]; 8]);
        for s in 0..8 {
            for r in 0..32 {
                for c in 0..512 {
                    raw[s][r][c] = rng.next_unit();
                }
            }
        }
        let mut early = Box::new([[[0.0_f32; 24]; 128]; 8]);
        for s in 0..8 {
            for c in 0..128 {
                for k in 0..24 {
                    early[s][c][k] = f16_to_f32(f32_to_f16(rng.next_unit()));
                }
            }
        }
        let mut delta = [[0.0_f32; 4]; 8];
        for s in 0..8 {
            for k in 0..4 {
                delta[s][k] = rng.next_unit();
            }
        }
        delta[0] = [0.0; 4];
        for row in &mut delta {
            row[0] *= 20.0;
        }
        let ages = [0.0_f32, 0.5, 1.0, 1.5, 3.0, 4.25, 6.25, 10.0];
        for (row, &age) in delta.iter_mut().zip(&ages) {
            row[3] = age;
        }
        let valid = [true, case != 0, case == 2, case == 2];
        let available = match case {
            0 => [false; 6],
            1 => [true, true, false, true, false, false],
            _ => [true; 6],
        };
        let history = match case {
            0 => [true, false, false, false, false, false, false, false],
            1 => [true, true, true, true, false, true, false, false],
            _ => [true; 8],
        };
        GoldenFixture {
            x,
            valid,
            sig,
            summary,
            grid,
            older,
            available,
            history,
            raw,
            early,
            delta,
        }
    }

    #[test]
    fn golden_head_forecasts_masked_slot_invariance_and_sha256() {
        let model = Head::new().expect("embedded weights valid");
        for (case, expected) in REFERENCE.iter().enumerate() {
            let mut fx = golden_fixture(case);
            let mut occ = [[[0.0_f32; 4]; 32]; 8];
            for s in 0..8 {
                occ[s] = from_grid(&fx.raw[s]).unwrap();
            }
            let mut cells = make_cells(&fx.early, &occ, &fx.delta).unwrap();
            let (actual, plan, extra) = model
                .predict_sensors(
                    &HeadInputs {
                        x: &fx.x,
                        valid: &fx.valid,
                        sig: &fx.sig,
                        summary: &fx.summary,
                        grid: &fx.grid,
                        older: &fx.older,
                        available: &fx.available,
                        cells: &cells,
                        history: &fx.history,
                    },
                    8.5,
                    &std::array::from_fn(|_| Vec::new()),
                    &[],
                    None,
                )
                .unwrap();
            let aux = [
                extra.distance_plan[9][3],
                extra.blinker[0][1],
                extra.reverse[1],
                extra.scene[18],
                extra.scene[82],
            ];
            for (value, reference) in aux.iter().zip(EXTRAS[case]) {
                assert!((value - reference).abs() < 2e-4, "case={case} aux={aux:?}");
            }
            for (index, row) in plan.iter().enumerate() {
                assert_eq!(row[0], HORIZONS[index]);
                for (actual, expected) in row[1..].iter().zip(PLAN_REFERENCE[case][index]) {
                    assert!(
                        (actual - expected).abs() < 2e-4,
                        "case={case} time={} plan={row:?}",
                        row[0]
                    );
                }
            }
            for i in 0..6 {
                let diff = (actual[i] - expected[i]).abs();
                let tol = 2.0e-4 + 1.0e-4 * expected[i].abs();
                assert!(
                    diff <= tol,
                    "case={case} idx={i} actual={} expected={} diff={diff} tol={tol}",
                    actual[i],
                    expected[i]
                );
            }

            // Masked slots must have exactly zero influence.
            for t in 0..4 {
                // V4.2.0 masks all motion columns, even in the newest valid row.
                for v in &mut fx.x[t] {
                    *v += 5.0;
                }
                if !fx.valid[t] {
                    for v in &mut fx.sig[t] {
                        *v -= 5.0;
                    }
                }
            }
            for s in 0..6 {
                if !fx.available[s] {
                    for v in &mut fx.older[s] {
                        *v -= 5.0;
                    }
                }
            }
            for s in 0..8 {
                if !fx.history[s] {
                    for cell in &mut cells[s] {
                        for v in cell {
                            *v += 5.0;
                        }
                    }
                }
            }
            let masked = model
                .predict(&HeadInputs {
                    x: &fx.x,
                    valid: &fx.valid,
                    sig: &fx.sig,
                    summary: &fx.summary,
                    grid: &fx.grid,
                    older: &fx.older,
                    available: &fx.available,
                    cells: &cells,
                    history: &fx.history,
                })
                .unwrap();
            assert_eq!(masked, actual, "case={case} masked-slot invariance failed");
        }

        // Invalid inputs and damaged archive SHA-256 verification.
        let mut fx = golden_fixture(1);
        let mut occ = [[[0.0_f32; 4]; 32]; 8];
        for s in 0..8 {
            occ[s] = from_grid(&fx.raw[s]).unwrap();
        }
        let cells = make_cells(&fx.early, &occ, &fx.delta).unwrap();
        assert!(model
            .predict(&HeadInputs {
                x: &fx.x,
                valid: &fx.valid,
                sig: &fx.sig,
                summary: &fx.summary,
                grid: &fx.grid,
                older: &fx.older,
                available: &fx.available,
                cells: &cells,
                history: &[false; 8],
            })
            .is_err());
        fx.x[0][1] = f32::NAN;
        assert!(model
            .predict(&HeadInputs {
                x: &fx.x,
                valid: &fx.valid,
                sig: &fx.sig,
                summary: &fx.summary,
                grid: &fx.grid,
                older: &fx.older,
                available: &fx.available,
                cells: &cells,
                history: &fx.history,
            })
            .is_err());
        fx.delta[2][3] = -0.1;
        assert!(make_cells(&fx.early, &occ, &fx.delta).is_err());
        let err = load_weights_from(b"damaged").err().expect("must fail");
        assert!(err.contains("SHA-256"), "{err}");
    }

    #[test]
    fn passive_motion_warms_history_without_control_and_matches_python_v420() {
        // NumPy HostPolicy.reply, RandomState(19), right blinker, 20 Hz.
        // Only frames 30..=34 and 210 request controls. The last frame uses long-term history.
        let expected = [
            (30, -0.0339056477, 0.00546747353, 1.0),
            (31, -0.0375291556, 0.00559729803, 0.0),
            (32, -0.0357922241, 0.00261778198, 0.0),
            (33, -0.0318452492, -0.000284859765, 0.0),
            (34, -0.0340211093, -9.64526989e-05, 0.0),
            (210, -0.0486270189, -8.36001782e-05, 0.0),
        ];
        let mut rng = Mt19937::new(19);
        let mut host = HostPolicy::new().unwrap();
        let mut row = vec![0.0; FULL_OUTPUTS];
        for i in 0..=210_u32 {
            for x in &mut row {
                *x = rng.next_unit() * 0.1;
            }
            let reference = expected.iter().find(|(id, ..)| *id == i);
            let mode = if reference.is_some() { 2 } else { 0 };
            let speed = [0.0, 3.0, 4.0, 5.0, 13.0][i.saturating_sub(30).min(4) as usize];
            let ts = 20_000_000_000 + u64::from(i) * 50_000_000;
            let sample = encode_motion(mode, speed, 0.001, false, true, i, ts);
            let result = host.reply(&row, &sample, &[1.0, 0.0]);
            let output = &result[PREFIX_FLOATS..];
            if let Some(&(_, accel, curvature, stop)) = reference {
                assert_eq!(output[0], 2.0, "frame {i}");
                assert!((output[1] - accel).abs() < 2e-4, "frame {i}: {output:?}");
                assert!(
                    (output[2] - curvature).abs() < 2e-6,
                    "frame {i}: {output:?}"
                );
                assert_eq!(output[3], stop);
            } else {
                assert_eq!(output, &[0.0; REPLY_FLOATS - PREFIX_FLOATS]);
            }
        }
        let _ = host.reply(&row, &[0.0; MOTION_FLOATS], &[1.0, 0.0]);
        assert!(host.runner.context.last_frame_id.is_none());
        let fresh = encode_motion(2, 13.0, 0.001, false, true, 211, 30_550_000_000);
        assert_eq!(
            &host.reply(&row, &fresh, &[1.0, 0.0])[PREFIX_FLOATS..],
            &[0.0; REPLY_FLOATS - PREFIX_FLOATS]
        );
    }

    #[test]
    fn runner_and_host_policy_33_frames_modes_bridge_rhd_limbs_and_resets() {
        let mut rng = Mt19937::new(19);
        let mut rows: Vec<Vec<f32>> = Vec::with_capacity(34);
        for _ in 0..34 {
            let mut row = vec![0.0_f32; FULL_OUTPUTS];
            for v in &mut row {
                *v = rng.next_unit() * 0.1;
            }
            rows.push(row);
        }

        // Independent NumPy V4Context + V4Head reference, RandomState(19).
        let expected = [
            (30, -0.0427792668, 8.2283128e-05, 0.0),
            (31, -0.0463087857, 4.2616688e-05, 0.0),
            (32, -0.0430410728, 4.80743474e-05, 0.0),
        ];
        // Modes 0, 1, 2 across 33 consecutive frames: HostPolicy matches ParallaxRunner.
        for mode in [0_u8, 1, 2] {
            let mut reference = ParallaxRunner::new(1).unwrap();
            let mut host = HostPolicy::new().unwrap();
            for (i, row) in rows.iter().take(33).enumerate() {
                let ts = 20_000_000_000_u64 + (i as u64) * 50_000_000;
                let pred = reference
                    .step_output(i as u64, ts, 13.0, 0.0, false, false, row, false, false)
                    .unwrap();
                let sample = if mode == 0 {
                    [0.0_f32; MOTION_FLOATS]
                } else {
                    encode_motion(mode, 13.0, 0.0, false, false, i as u32, ts)
                };
                let reply = host.reply(row, &sample, &[1.0, 0.0]);
                assert_eq!(&reply[..PREFIX_FLOATS], &row[..PREFIX_FLOATS]);
                if mode != 0 && i >= 30 {
                    let pred = pred.expect("forecast ready at frame 30");
                    let (index, accel, curvature, stop) = expected[i - 30];
                    assert_eq!(i, index);
                    assert_eq!(pred.source_frame, i as u64 - 1);
                    assert_eq!(pred.ui_distance_plan()[9][0], 200.);
                    assert_eq!(pred.ui_plan()[9][0], 10.);
                    assert!((pred.acceleration - accel).abs() < 2e-4);
                    assert!((pred.curvature - curvature).abs() < 2e-6);
                    assert_eq!(pred.should_stop, stop != 0.0);
                    assert_eq!(reply[PREFIX_FLOATS], f32::from(mode));
                    assert!((reply[PREFIX_FLOATS + 1] - pred.acceleration as f32).abs() < 1e-6);
                    let expected_curv = if mode == 2 {
                        pred.curvature as f32
                    } else {
                        0.0
                    };
                    assert!((reply[PREFIX_FLOATS + 2] - expected_curv).abs() < 1e-6);
                    assert_eq!(
                        reply[PREFIX_FLOATS + 3],
                        if pred.should_stop { 1.0 } else { 0.0 }
                    );
                } else {
                    assert_eq!(
                        &reply[PREFIX_FLOATS..],
                        &[0.0; REPLY_FLOATS - PREFIX_FLOATS]
                    );
                }
            }
            // Zero-mode frame resets HostPolicy context cleanly.
            let zero_reply = host.reply(&rows[32], &[0.0; MOTION_FLOATS], &[1.0, 0.0]);
            assert_eq!(zero_reply[PREFIX_FLOATS], 0.0);
            assert!(host.runner.context.last_frame_id.is_none());
        }

        // Gap-bridge (step=2 with dt=100ms) keeps history unbroken and still forecasts on frame 31.
        let mut bridged = HostPolicy::new().unwrap();
        for (i, row) in rows.iter().take(30).enumerate() {
            let ts = 20_000_000_000_u64 + (i as u64) * 50_000_000;
            let sample = encode_motion(2, 13.0, 0.001, false, false, i as u32, ts);
            let reply = bridged.reply(row, &sample, &[1.0, 0.0]);
            assert_eq!(reply[PREFIX_FLOATS], 0.0);
        }
        // Skip frame 30, feed frame 31 at +100 ms (step=2 bridged by max_bridge=1).
        let ts31 = 20_000_000_000_u64 + 31 * 50_000_000;
        let sample31 = encode_motion(2, 13.0, 0.001, false, false, 31, ts31);
        let reply31 = bridged.reply(&rows[31], &sample31, &[1.0, 0.0]);
        assert_eq!(reply31[PREFIX_FLOATS], 2.0);
        assert_eq!(bridged.runner.context.source_frame, Some(29));
        assert_eq!(
            &reply31[ACTION_END..ACTION_END + 5],
            &[0., 6.75, 18.75, 36.75, 60.75]
        );
        assert!(reply31[PREFIX_FLOATS + 1].is_finite());
        assert!(reply31[PREFIX_FLOATS + 2].is_finite());

        // Extreme u32/u64 limbs, RHD flag, and invalid traffic/limb resets (matching test_wire_contract).
        let mut host = HostPolicy::new().unwrap();
        let zero_row = vec![0.0_f32; FULL_OUTPUTS];
        let frame = u32::MAX - 1;
        let ts = (1_u64 << 58) + 1_234_567;
        let mut sample = encode_motion(2, 20.0, 0.001, true, false, frame, ts);
        assert_eq!(
            host.reply(&zero_row, &sample, &[0.0, 1.0])[PREFIX_FLOATS],
            0.0
        );
        assert!(host.runner.context.rhd);
        assert_eq!(host.runner.context.last_frame_id, Some(u64::from(frame)));
        assert_eq!(host.runner.context.timestamp_ns, Some(ts));

        // Invalid traffic convention resets context.
        assert_eq!(
            &host.reply(&zero_row, &sample, &[1.0, 1.0])[PREFIX_FLOATS..],
            &[0.0; REPLY_FLOATS - PREFIX_FLOATS]
        );
        assert!(host.runner.context.last_frame_id.is_none());

        // Non-integer limb resets context.
        assert_eq!(
            host.reply(&zero_row, &sample, &[1.0, 0.0])[PREFIX_FLOATS],
            0.0
        );
        assert!(host.runner.context.last_frame_id.is_some());
        sample[9] = 0.5;
        assert_eq!(
            &host.reply(&zero_row, &sample, &[1.0, 0.0])[PREFIX_FLOATS..],
            &[0.0; REPLY_FLOATS - PREFIX_FLOATS]
        );
        assert!(host.runner.context.last_frame_id.is_none());
    }

    #[test]
    fn host_33_frames_with_side_and_masked_audio_matches_python_v420() {
        // parallax_wire.HostPolicy.reply, RandomState(19), px.add_sensors.
        let expected = [
            (0.0315325111, 0.000612233416),
            (0.0301405247, 0.000501443632),
            (0.032386139, 0.000485634722),
        ];
        let mut host = HostPolicy::new().unwrap();
        let mut rng = Mt19937::new(19);
        let mut row = vec![0.0; FULL_OUTPUTS];
        for i in 0..33_usize {
            for v in &mut row {
                *v = rng.next_unit() * 0.1;
            }
            let ts = 20_000_000_000 + i as u64 * 50_000_000;
            let mode = if i < 30 { 0 } else { 2 };
            let mut sample = encode_motion(mode, 13.0, 0.001, false, true, i as u32, ts);
            sample[10] = 1.0;
            let pixel = |x: usize| ((x * 13 + x / 23 + 17 * (x / 6400) + 7 * i) % 256) as u8;
            for (j, pair) in sample[11..6411].iter_mut().enumerate() {
                *pair = f32::from(u16::from_le_bytes([pixel(2 * j), pixel(2 * j + 1)]));
            }
            for step in 0..16 {
                if step % 3 != 0 {
                    sample[8459 + step] = 1.0;
                    for k in step * 128..(step + 1) * 128 {
                        sample[6411 + k] = ((k + i) % 29) as f32 / 4.0 - 9.0;
                    }
                }
            }
            let reply = host.reply(&row, &sample, &[1.0, 0.0]);
            assert_eq!(&reply[..PREFIX_FLOATS], &row[..PREFIX_FLOATS]);
            let out = &reply[PREFIX_FLOATS..];
            if i < 30 {
                assert_eq!(out, &[0.0; REPLY_FLOATS - PREFIX_FLOATS]);
            } else {
                let (accel, curvature) = expected[i - 30];
                assert_eq!(out[0], 2.0);
                assert!((out[1] - accel).abs() < 2e-4, "frame {i}: {out:?}");
                assert!((out[2] - curvature).abs() < 2e-6, "frame {i}: {out:?}");
                assert_eq!(out[3], 0.0);
            }
        }
    }

    #[test]
    fn blindspot_history_match_python_v420() {
        // Independent parallax_wire.HostPolicy with both blind spots changing in passive and active frames.
        let expected = [
            (-0.0647027194, -0.000171213615),
            (-0.0724005774, -0.000172470536),
            (-0.0608758405, -0.000252524071),
        ];
        let mut host = HostPolicy::new().unwrap();
        let mut rng = Mt19937::new(19);
        let mut row = vec![0.0; FULL_OUTPUTS];
        for i in 0..33_u32 {
            for v in &mut row {
                *v = rng.next_unit() * 0.1;
            }
            let ts = 20_000_000_000 + u64::from(i) * 50_000_000;
            let mode = if i < 30 { 0 } else { 2 };
            let sample = encode_motion_with_blindspots(
                mode,
                13.,
                0.001,
                false,
                true,
                i,
                ts,
                [i % 5 < 2, i % 3 != 0],
            );
            let reply = host.reply(&row, &sample, &[1., 0.]);
            if i < 30 {
                assert_eq!(&reply[PREFIX_FLOATS..], &[0.; REPLY_FLOATS - PREFIX_FLOATS]);
                continue;
            }
            let (accel, curvature) = expected[(i - 30) as usize];
            assert_eq!(reply[PREFIX_FLOATS], 2.);
            assert!((reply[PREFIX_FLOATS + 1] - accel).abs() < 2e-4);
            assert!((reply[PREFIX_FLOATS + 2] - curvature).abs() < 2e-6);
            assert_eq!(reply.len(), SCENE_END);
        }
        for invalid in [16., -1., 4.5] {
            let mut sample = encode_motion_with_blindspots(
                2,
                13.,
                0.001,
                true,
                true,
                33,
                21_650_000_000,
                [true, true],
            );
            assert_eq!(sample[3], 15.);
            sample[3] = invalid;
            assert_eq!(
                &host.reply(&row, &sample, &[1., 0.])[PREFIX_FLOATS..],
                &[0.; REPLY_FLOATS - PREFIX_FLOATS]
            );
            assert!(host.runner.context.last_frame_id.is_none());
        }
    }

    #[test]
    fn shared_assets_deduplicates_npz_loading_and_empty_sample_allocates_no_history() {
        let bundle = assets().expect("shared Parallax bundle valid");
        assert!(std::ptr::eq(head::weights().unwrap(), &bundle.weights));
        assert!(std::ptr::eq(context::statistics().unwrap(), &bundle.stats));
        assert!(std::ptr::eq(side::encoder().unwrap(), &bundle.side));
        assert!(std::ptr::eq(audio::model().unwrap(), &bundle.audio));

        let mut host = HostPolicy::new().unwrap();
        let row = vec![0.0_f32; FULL_OUTPUTS];
        assert_eq!(
            &host.reply(&row, &[0.0_f32; MOTION_FLOATS], &[1.0, 0.0])[PREFIX_FLOATS..],
            &[0.0; REPLY_FLOATS - PREFIX_FLOATS]
        );
        assert!(host.runner.context.last_frame_id.is_none());
    }
}
