//! Pure-Rust Parallax V4.2.9 engine and wire contract.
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
pub const CAPABILITY: &str = "carrot_parallax_v429_bsd";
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
            -0.150119379,
            0.440609306,
            0.11860574,
            0.0426029488,
            -0.118431814,
            0.251140922,
        ],
        [
            -0.0286686569,
            -0.0957851782,
            -0.0350139029,
            -0.0290959552,
            0.064574182,
            -0.35469377,
        ],
        [
            -0.0848564804,
            -0.200498626,
            -0.042225562,
            -0.0918935388,
            -0.0203007068,
            -0.28953886,
        ],
    ];
    const HORIZONS: [f32; 10] = [0.25, 0.5, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0, 10.0];
    const PLAN_REFERENCE: [[[f32; 5]; 10]; 3] = [
        [
            [
                2.11997867,
                0.00070416613,
                8.47097683,
                -0.079858996,
                0.0625800267,
            ],
            [
                4.23224354,
                0.00315361191,
                8.44495296,
                -0.0852990448,
                0.118624076,
            ],
            [8.42914867, 0.0137946522, 8.39214611, -0.0762282088, 0.221450895],
            [
                12.5979977,
                0.050388962,
                8.34490395,
                -0.0468367487,
                0.372642964,
            ],
            [
                16.747076,
                0.10753306,
                8.30832386,
                -0.0378732048,
                0.546512008,
            ],
            [
                24.9708443,
                0.276701868,
                8.20657825,
                -0.0269515999,
                0.761827052,
            ],
            [
                33.0586777,
                0.484687299,
                8.09763145,
                0.0113355974,
                0.941661,
            ],
            [
                49.1052628,
                0.959172308,
                8.14259052,
                0.11463771,
                0.849026918,
            ],
            [
                65.2519989,
                1.65376103,
                8.40297794,
                0.120757252,
                0.856588006,
            ],
            [
                81.7921829,
                2.97469401,
                8.69447994,
                0.0624344535,
                1.18969989,
            ],
        ],
        [
            [
                2.123878,
                3.16409569e-06,
                8.50193691,
                0.0442695953,
                -0.00873266347,
            ],
            [
                4.24950218,
                -7.79822003e-05,
                8.50956917,
                0.039994698,
                -0.061238911,
            ],
            [
                8.50089931,
                -0.00496770442,
                8.51447773,
                0.0232743118,
                -0.312262833,
            ],
            [
                12.7451315,
                -0.00646175165,
                8.51169586,
                0.0215530172,
                -0.596236944,
            ],
            [
                16.9984055,
                -0.00865486637,
                8.50204659,
                -0.00233677169,
                -0.80756253,
            ],
            [
                25.452179,
                -0.0328169242,
                8.41876125,
                -0.0370542929,
                -1.26387525,
            ],
            [
                33.765377,
                -0.0734551102,
                8.30389786,
                -0.0181694422,
                -1.27164018,
            ],
            [
                50.247448,
                -0.227331877,
                8.24226284,
                0.0505220331,
                -0.880281329,
            ],
            [
                66.7595673,
                -0.370700896,
                8.33557987,
                0.0590400584,
                -0.286002755,
            ],
            [83.2179642, -0.0288498402, 8.50517559, -0.00451045437, -0.772396326],
        ],
        [
            [
                2.12302208,
                -0.00126705819,
                8.49011326,
                -0.0165717993,
                -0.0327169448,
            ],
            [
                4.24374056,
                -0.00571956253,
                8.48230553,
                -0.0100849178,
                -0.13603951,
            ],
            [
                8.47237206,
                -0.0297568776,
                8.46820927,
                0.0114190094,
                -0.441812456,
            ],
            [
                12.7020226,
                -0.0571371652,
                8.4876318,
                0.0487162732,
                -0.728191257,
            ],
            [
                16.9430599,
                -0.0794081911,
                8.50191593,
                0.0448205434,
                -0.858916044,
            ],
            [
                25.4012184,
                -0.0923351273,
                8.48817348,
                0.056410905,
                -0.876997113,
            ],
            [
                33.794487,
                -0.0591976643,
                8.47160339,
                0.106756881,
                -0.59835279,
            ],
            [
                50.5554199,
                -0.171332449,
                8.64220047,
                0.212293208,
                -1.02677751,
            ],
            [67.7564316, -0.684512258, 9.08496189, 0.194435865, -2.30318546],
            [85.2434616, -1.20417678, 9.54606819, 0.116688646, -3.58506608],
        ],
    ];
    const EXTRAS: [[f32; 5]; 3] = [
        [
            18.1995277,
            3.30398736e-10,
            0.000114161463,
            1.84620285,
            9.02382183,
        ],
        [
            18.9726162,
            8.40158665e-10,
            4.49299159e-06,
            1.72375464,
            9.38147259,
        ],
        [
            23.8213825,
            5.93362026e-10,
            1.61731532e-05,
            1.64975679,
            9.2201519,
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
                // V4.2.9 masks all motion columns, even in the newest valid row.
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
    fn passive_motion_warms_history_without_control_and_matches_python_v429() {
        // NumPy HostPolicy.reply, RandomState(19), right blinker, 20 Hz.
        // Only frames 30..=34 and 210 request controls. The last frame uses long-term history.
        let expected = [
            (30, -0.0558712929, 0.00283451658, 1.0),
            (31, -0.0556980744, 0.00286184228, 0.0),
            (32, -0.0518547073, 0.00171336951, 0.0),
            (33, -0.0560426265, 0.000269524433, 0.0),
            (34, -0.052336894, 9.24944543e-05, 0.0),
            (210, -0.0193924587, 8.00154958e-05, 0.0),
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
            (30, -0.0171202067, 0.000162009994, 0.0),
            (31, -0.0197837632, 0.000141750352, 0.0),
            (32, -0.0150778536, 0.000127248044, 0.0),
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
    fn host_33_frames_with_side_and_masked_audio_matches_python_v429() {
        // parallax_wire.HostPolicy.reply, RandomState(19), px.add_sensors.
        let expected = [
            (-0.095703654, 0.000423637655),
            (-0.0962925777, 0.000396497431),
            (-0.0924685895, 0.000390271452),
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
    fn blindspot_history_match_python_v429() {
        // Independent parallax_wire.HostPolicy with both blind spots changing in passive and active frames.
        let expected = [
            (-0.0421295427, 0.000149350381),
            (-0.0424361005, 0.000128290543),
            (-0.0295925457, 0.000102687147),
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
