//! Port of `openpilot/selfdrive/modeld/parallax/heads/head.py` (Personal v3.10.2, seed 43).
use super::npz::{load_npz, NpyArray, NpyData};
use std::{collections::HashMap, sync::OnceLock};

pub const WEIGHTS_BYTES: &[u8] =
    include_bytes!("../../../../../openpilot/selfdrive/modeld/parallax/heads/parallax_v2.npz");
pub const WEIGHTS_SHA256: &str = "9b9df612e080f8a1c812e13210a41178d00ef115c276891951e453c8846141ab";
pub const SIGNATURE: &str = "49e13af19baccc08c7271d7e552497c5560d314b68b649547b4c8b9035b2f666";
pub const EXPECTED_STEP: i32 = 950;
pub const EXPECTED_SEED: i32 = 43;
pub const EXPECTED_SCALE: [f32; 6] = [1.0, 5.0, 1.0, 2.0, 2.0, 10.0];

const MOTION_DIM: usize = 96;
const FEATURES: usize = MOTION_DIM + 16;
const BRANCH_DIM: usize = 128;
const QUERY_DIM: usize = 64;
pub type Plan = [[f32; 6]; 8];

pub struct Linear {
    pub out_dim: usize,
    pub in_dim: usize,
    /// Row-major `[out_dim, in_dim]`, matching PyTorch/NPZ layout without transpose.
    pub weight: Vec<f32>,
    pub bias: Option<Vec<f32>>,
}

impl Linear {
    fn apply_vec(&self, input: &[f32], out: &mut [f32]) {
        debug_assert_eq!(input.len(), self.in_dim);
        debug_assert_eq!(out.len(), self.out_dim);
        for (o, dst) in out.iter_mut().enumerate() {
            let row = &self.weight[o * self.in_dim..(o + 1) * self.in_dim];
            let mut acc = 0.0_f32;
            for (&x, &w) in input.iter().zip(row) {
                acc += x * w;
            }
            if let Some(bias) = &self.bias {
                acc += bias[o];
            }
            *dst = acc;
        }
    }

    fn apply_rows(&self, rows: usize, input: &[f32], out: &mut [f32]) {
        debug_assert_eq!(input.len(), rows * self.in_dim);
        debug_assert_eq!(out.len(), rows * self.out_dim);
        for r in 0..rows {
            self.apply_vec(
                &input[r * self.in_dim..(r + 1) * self.in_dim],
                &mut out[r * self.out_dim..(r + 1) * self.out_dim],
            );
        }
    }
}

pub struct LayerNorm {
    pub dim: usize,
    pub weight: Vec<f32>,
    pub bias: Vec<f32>,
}

impl LayerNorm {
    fn apply_vec(&self, input: &[f32], out: &mut [f32]) {
        debug_assert_eq!(input.len(), self.dim);
        debug_assert_eq!(out.len(), self.dim);
        let n = self.dim as f32;
        let mean = input.iter().copied().sum::<f32>() / n;
        let mut sq = 0.0_f32;
        for (dst, &x) in out.iter_mut().zip(input) {
            let d = x - mean;
            *dst = d;
            sq += d * d;
        }
        let denom = (sq / n + 1.0e-5_f32).sqrt();
        for ((dst, &w), &b) in out.iter_mut().zip(&self.weight).zip(&self.bias) {
            *dst = (*dst / denom) * w + b;
        }
    }
}

pub struct RecentWeights {
    pub position: Vec<f32>, // [4, dim]
    pub embed: Linear,
    pub norm: LayerNorm,
    pub qkv: Linear,
    pub mix: Linear,
    pub dim: usize,
    pub heads: usize,
}

pub struct OccWeights {
    pub mean: [f32; 4],
    pub std: [f32; 4],
    pub center: [f32; 512],
    pub scale: [f32; 512],
    pub w1: Vec<f32>, // [512, 24]
    pub b1: [f32; 24],
    pub position: Vec<f32>, // [32, 24]
    pub w2: Vec<f32>,       // [24, 11]
    pub b2: [f32; 11],
    pub bias: Vec<f32>, // [32, 9]
    pub bins: [f32; 9],
}

pub struct Weights {
    pub scale: [f32; 6],
    pub motion: RecentWeights,
    pub signal: RecentWeights,
    pub summary_1: Linear,
    pub request_0: LayerNorm,
    pub request_1: Linear,
    pub content: Linear,
    pub position: Linear,
    pub spatial_1: Linear,
    pub gridout: Linear,
    pub memoryk: Linear,
    pub memoryv: Linear,
    pub memoryout: Linear,
    pub intent_0: Linear,
    pub intent_2: Linear,
    pub branch_0_0: Linear,
    pub branch_0_2: Linear,
    pub branch_1_0: Linear,
    pub branch_1_2: Linear,
    pub read_0: Linear,
    pub read_1: Linear,
    pub query_0: LayerNorm,
    pub query_1: Linear,
    pub path: Linear,
    pub look: Linear,
    pub mix_1: Linear,
    pub plan_norm: LayerNorm,
    pub plan_hidden: Linear,
    pub plan_out: Linear,
    pub plan_horizons: [f32; 8],
    pub plan_mean: [f32; 40],
    pub plan_std: [f32; 40],
    pub occ: OccWeights,
}

fn take_f32(
    map: &HashMap<String, NpyArray>,
    name: &str,
    expected_shape: &[usize],
) -> Result<Vec<f32>, String> {
    let arr = map
        .get(name)
        .ok_or_else(|| format!("missing Parallax tensor {name}"))?;
    if arr.shape != expected_shape {
        return Err(format!(
            "unexpected shape for {name}: expected {expected_shape:?}, got {:?}",
            arr.shape
        ));
    }
    match &arr.data {
        NpyData::F32(v) => Ok(v.clone()),
        _ => Err(format!("expected float32 tensor for {name}")),
    }
}

fn take_fixed<const N: usize>(
    map: &HashMap<String, NpyArray>,
    name: &str,
) -> Result<[f32; N], String> {
    let v = take_f32(map, name, &[N])?;
    v.try_into()
        .map_err(|_| format!("invalid length for {name}"))
}

fn take_linear(
    map: &HashMap<String, NpyArray>,
    name: &str,
    out_dim: usize,
    in_dim: usize,
    has_bias: bool,
) -> Result<Linear, String> {
    let weight = take_f32(map, &format!("{name}.weight"), &[1, out_dim, in_dim])?;
    let bias = if has_bias {
        Some(take_f32(map, &format!("{name}.bias"), &[1, out_dim])?)
    } else {
        None
    };
    Ok(Linear {
        out_dim,
        in_dim,
        weight,
        bias,
    })
}

fn take_norm(map: &HashMap<String, NpyArray>, name: &str, dim: usize) -> Result<LayerNorm, String> {
    Ok(LayerNorm {
        dim,
        weight: take_f32(map, &format!("{name}.weight"), &[1, dim])?,
        bias: take_f32(map, &format!("{name}.bias"), &[1, dim])?,
    })
}

fn take_recent(
    map: &HashMap<String, NpyArray>,
    prefix: &str,
    in_dim: usize,
    dim: usize,
    heads: usize,
) -> Result<RecentWeights, String> {
    Ok(RecentWeights {
        position: take_f32(map, &format!("{prefix}.position"), &[1, 1, 4, dim])?,
        embed: take_linear(map, &format!("{prefix}.embed"), dim, in_dim, true)?,
        norm: take_norm(map, &format!("{prefix}.norm"), dim)?,
        qkv: take_linear(map, &format!("{prefix}.qkv"), 3 * dim, dim, true)?,
        mix: take_linear(map, &format!("{prefix}.mix"), dim, dim, true)?,
        dim,
        heads,
    })
}

pub(crate) fn load_weights_from(bytes: &[u8]) -> Result<Weights, String> {
    let mut map = load_npz(bytes, WEIGHTS_SHA256)?;

    let identity = map
        .remove("identity")
        .ok_or_else(|| "missing Parallax identity".to_owned())?;
    let identity_hex = match identity.data {
        NpyData::U8(b) => b.iter().map(|v| format!("{v:02x}")).collect::<String>(),
        _ => return Err("invalid Parallax identity dtype".to_owned()),
    };
    let step = match map
        .remove("step")
        .ok_or_else(|| "missing Parallax step".to_owned())?
        .data
    {
        NpyData::I32(v) if v.len() == 1 => v[0],
        _ => return Err("invalid Parallax step".to_owned()),
    };
    let seeds = match map
        .remove("seeds")
        .ok_or_else(|| "missing Parallax seeds".to_owned())?
        .data
    {
        NpyData::I32(v) => v,
        _ => return Err("invalid Parallax seeds".to_owned()),
    };
    let scale = take_fixed::<6>(&map, "scale")?;
    if identity_hex != SIGNATURE
        || step != EXPECTED_STEP
        || seeds != [EXPECTED_SEED]
        || scale != EXPECTED_SCALE
    {
        return Err("Unexpected Parallax model identity".to_owned());
    }
    for (name, arr) in &map {
        match &arr.data {
            NpyData::F32(v) if v.iter().all(|x| x.is_finite()) => {}
            _ => return Err(format!("Invalid Parallax parameter {name}")),
        }
    }

    Ok(Weights {
        scale,
        motion: take_recent(&map, "motion", 40, MOTION_DIM, 3)?,
        signal: take_recent(&map, "signal", 5, 16, 2)?,
        summary_1: take_linear(&map, "summary.1", MOTION_DIM, 64, false)?,
        request_0: take_norm(&map, "request.0", FEATURES)?,
        request_1: take_linear(&map, "request.1", 16, FEATURES, true)?,
        content: take_linear(&map, "content", 1024, 16, false)?,
        position: take_linear(&map, "position", 64, 16, true)?,
        spatial_1: take_linear(&map, "spatial.1", 16, 512, false)?,
        gridout: take_linear(&map, "gridout", MOTION_DIM, 32, false)?,
        memoryk: take_linear(&map, "memoryk", 16, 72, true)?,
        memoryv: take_linear(&map, "memoryv", 24, 72, true)?,
        memoryout: take_linear(&map, "memoryout", MOTION_DIM, 24, false)?,
        intent_0: take_linear(&map, "intent.0", 64, FEATURES, true)?,
        intent_2: take_linear(&map, "intent.2", 16, 64, true)?,
        branch_0_0: take_linear(&map, "branch.0.0", BRANCH_DIM, FEATURES, true)?,
        branch_0_2: take_linear(&map, "branch.0.2", MOTION_DIM, BRANCH_DIM, true)?,
        branch_1_0: take_linear(&map, "branch.1.0", BRANCH_DIM, FEATURES, true)?,
        branch_1_2: take_linear(&map, "branch.1.2", MOTION_DIM, BRANCH_DIM, true)?,
        read_0: take_linear(&map, "read.0", 3, MOTION_DIM, true)?,
        read_1: take_linear(&map, "read.1", 3, MOTION_DIM, true)?,
        query_0: take_norm(&map, "query.0", FEATURES)?,
        query_1: take_linear(&map, "query.1", QUERY_DIM, FEATURES, true)?,
        path: take_linear(&map, "path", QUERY_DIM, 6, false)?,
        look: take_linear(&map, "look", 72, QUERY_DIM, true)?,
        mix_1: take_linear(&map, "mix.1", MOTION_DIM, 72, false)?,
        plan_norm: take_norm(&map, "plan_head.0", FEATURES)?,
        plan_hidden: take_linear(&map, "plan_head.1", BRANCH_DIM, FEATURES, true)?,
        plan_out: take_linear(&map, "plan_head.3", 40, BRANCH_DIM, true)?,
        plan_horizons: take_fixed::<8>(&map, "plan_horizons")?,
        plan_mean: take_fixed::<40>(&map, "plan_mean")?,
        plan_std: take_fixed::<40>(&map, "plan_std")?,
        occ: OccWeights {
            mean: take_fixed::<4>(&map, "occ.mean")?,
            std: take_fixed::<4>(&map, "occ.std")?,
            center: take_fixed::<512>(&map, "occ.center")?,
            scale: take_fixed::<512>(&map, "occ.scale")?,
            w1: take_f32(&map, "occ.w1", &[512, 24])?,
            b1: take_fixed::<24>(&map, "occ.b1")?,
            position: take_f32(&map, "occ.position", &[32, 24])?,
            w2: take_f32(&map, "occ.w2", &[24, 11])?,
            b2: take_fixed::<11>(&map, "occ.b2")?,
            bias: take_f32(&map, "occ.bias", &[32, 9])?,
            bins: take_fixed::<9>(&map, "occ.bins")?,
        },
    })
}

pub(crate) fn weights() -> Result<&'static Weights, String> {
    static WEIGHTS: OnceLock<Result<Weights, String>> = OnceLock::new();
    WEIGHTS
        .get_or_init(|| load_weights_from(WEIGHTS_BYTES))
        .as_ref()
        .map_err(Clone::clone)
}

#[inline]
fn silu(x: f32) -> f32 {
    x / (1.0 + (-x).exp())
}

fn softmax_in_place(values: &mut [f32]) {
    let mut max = f32::NEG_INFINITY;
    for &v in values.iter() {
        if v > max {
            max = v;
        }
    }
    let mut sum = 0.0_f32;
    for v in values.iter_mut() {
        let e = (*v - max).exp();
        *v = e;
        sum += e;
    }
    for v in values.iter_mut() {
        *v /= sum;
    }
}

pub struct HeadInputs<'a> {
    pub x: &'a [[f32; 40]; 4],
    pub valid: &'a [bool; 4],
    pub sig: &'a [[f32; 5]; 4],
    pub summary: &'a [f32; 64],
    pub grid: &'a [[f32; 512]; 32],
    pub older: &'a [[f32; 72]; 6],
    pub available: &'a [bool; 6],
    pub cells: &'a [[[f32; 36]; 128]; 8],
    pub history: &'a [bool; 8],
}

pub struct Head {
    w: &'static Weights,
}

impl Head {
    pub fn new() -> Result<Self, String> {
        Ok(Self { w: weights()? })
    }

    fn recent(w: &RecentWeights, input: &[f32], valid: &[bool; 4]) -> Vec<f32> {
        let dim = w.dim;
        let heads = w.heads;
        let head_dim = dim / heads;
        let scale = (head_dim as f32).sqrt();

        let mut z = vec![0.0_f32; 4 * dim];
        w.embed.apply_rows(4, input, &mut z);
        for (dst, &pos) in z.iter_mut().zip(&w.position) {
            *dst += pos;
        }

        let mut normed = vec![0.0_f32; 4 * dim];
        for t in 0..4 {
            w.norm.apply_vec(
                &z[t * dim..(t + 1) * dim],
                &mut normed[t * dim..(t + 1) * dim],
            );
        }

        let mut qkv = vec![0.0_f32; 4 * 3 * dim];
        w.qkv.apply_rows(4, &normed, &mut qkv);

        let mut prior = vec![0.0_f32; dim];
        for h in 0..heads {
            let q_off = h * head_dim;
            let q = &qkv[q_off..q_off + head_dim];
            let mut score = [0.0_f32; 4];
            for t in 0..4 {
                if !valid[t] {
                    score[t] = f32::NEG_INFINITY;
                    continue;
                }
                let k_off = t * 3 * dim + dim + h * head_dim;
                let k = &qkv[k_off..k_off + head_dim];
                let mut dot = 0.0_f32;
                for (&qv, &kv) in q.iter().zip(k) {
                    dot += qv * kv;
                }
                score[t] = dot / scale;
            }
            softmax_in_place(&mut score);
            let dst = &mut prior[h * head_dim..(h + 1) * head_dim];
            for t in 0..4 {
                let a = score[t];
                if a == 0.0 {
                    continue;
                }
                let v_off = t * 3 * dim + 2 * dim + h * head_dim;
                let v = &qkv[v_off..v_off + head_dim];
                for (d, &vv) in dst.iter_mut().zip(v) {
                    *d += a * vv;
                }
            }
        }

        let mut mixed = vec![0.0_f32; dim];
        w.mix.apply_vec(&prior, &mut mixed);
        for i in 0..dim {
            mixed[i] += z[i];
        }
        mixed
    }

    fn decode(
        &self,
        motion: &[f32; MOTION_DIM],
        signal: &[f32; 16],
    ) -> ([f32; FEATURES], [f32; 6]) {
        let mut pair = [0.0_f32; FEATURES];
        pair[..MOTION_DIM].copy_from_slice(motion);
        pair[MOTION_DIM..].copy_from_slice(signal);

        let mut intent_h = [0.0_f32; 64];
        self.w.intent_0.apply_vec(&pair, &mut intent_h);
        for v in &mut intent_h {
            *v = silu(*v);
        }
        let mut intent = [0.0_f32; 16];
        self.w.intent_2.apply_vec(&intent_h, &mut intent);
        for i in 0..16 {
            intent[i] += signal[i];
        }

        let mut features = [0.0_f32; FEATURES];
        features[..MOTION_DIM].copy_from_slice(motion);
        features[MOTION_DIM..].copy_from_slice(&intent);

        let mut out = [0.0_f32; 6];
        for (i, (b0, b2, read)) in [
            (&self.w.branch_0_0, &self.w.branch_0_2, &self.w.read_0),
            (&self.w.branch_1_0, &self.w.branch_1_2, &self.w.read_1),
        ]
        .into_iter()
        .enumerate()
        {
            let mut h = [0.0_f32; BRANCH_DIM];
            b0.apply_vec(&features, &mut h);
            for v in &mut h {
                *v = silu(*v);
            }
            let mut branch = [0.0_f32; MOTION_DIM];
            b2.apply_vec(&h, &mut branch);
            for k in 0..MOTION_DIM {
                branch[k] += motion[k];
            }
            read.apply_vec(&branch, &mut out[i * 3..(i + 1) * 3]);
        }
        (features, out)
    }

    pub fn predict(&self, inputs: &HeadInputs<'_>) -> Result<[f32; 6], String> {
        self.predict_with_plan(inputs, 0.0)
            .map(|(forecast, _)| forecast)
    }

    pub fn predict_with_plan(
        &self,
        inputs: &HeadInputs<'_>,
        speed: f32,
    ) -> Result<([f32; 6], Plan), String> {
        if !inputs.valid[0] || !inputs.history[0] {
            return Err("Current motion and visual slots are required".to_owned());
        }
        let all_finite = inputs.x.iter().flatten().all(|v| v.is_finite())
            && inputs.sig.iter().flatten().all(|v| v.is_finite())
            && inputs.summary.iter().all(|v| v.is_finite())
            && inputs.grid.iter().flatten().all(|v| v.is_finite())
            && inputs.older.iter().flatten().all(|v| v.is_finite())
            && inputs
                .cells
                .iter()
                .flatten()
                .flatten()
                .all(|v| v.is_finite());
        if !all_finite {
            return Err("Nonfinite Parallax head input".to_owned());
        }

        let mut x_flat = [0.0_f32; 4 * 40];
        for (t, row) in inputs.x.iter().enumerate() {
            x_flat[t * 40..(t + 1) * 40].copy_from_slice(row);
        }
        let motion_recent = Self::recent(&self.w.motion, &x_flat, inputs.valid);
        let mut summary_proj = [0.0_f32; MOTION_DIM];
        self.w
            .summary_1
            .apply_vec(inputs.summary, &mut summary_proj);
        let mut motion = [0.0_f32; MOTION_DIM];
        for i in 0..MOTION_DIM {
            motion[i] = motion_recent[i] + 0.18 * summary_proj[i];
        }

        let mut sig_flat = [0.0_f32; 4 * 5];
        for (t, row) in inputs.sig.iter().enumerate() {
            sig_flat[t * 5..(t + 1) * 5].copy_from_slice(row);
        }
        let signal_vec = Self::recent(&self.w.signal, &sig_flat, inputs.valid);
        let mut signal = [0.0_f32; 16];
        signal.copy_from_slice(&signal_vec);

        let mut ms = [0.0_f32; FEATURES];
        ms[..MOTION_DIM].copy_from_slice(&motion);
        ms[MOTION_DIM..].copy_from_slice(&signal);
        let mut request = [0.0_f32; FEATURES];
        self.w.request_0.apply_vec(&ms, &mut request);
        let mut ask = [0.0_f32; 16];
        self.w.request_1.apply_vec(&request, &mut ask);
        for v in &mut ask {
            *v = silu(*v);
        }

        let mut content = [0.0_f32; 1024];
        self.w.content.apply_vec(&ask, &mut content);
        let mut pos_scores = [0.0_f32; 64];
        self.w.position.apply_vec(&ask, &mut pos_scores);

        let inv_sqrt_512 = 1.0_f32 / (512.0_f32).sqrt();
        let mut attended_grid = [0.0_f32; 2 * 512];
        for head in 0..2 {
            let c_row = &content[head * 512..(head + 1) * 512];
            let p_row = &pos_scores[head * 32..(head + 1) * 32];
            let mut scores = [0.0_f32; 32];
            for g in 0..32 {
                let mut dot = 0.0_f32;
                for (&cv, &gv) in c_row.iter().zip(&inputs.grid[g]) {
                    dot += cv * gv;
                }
                scores[g] = dot * inv_sqrt_512 + p_row[g];
            }
            softmax_in_place(&mut scores);
            let dst = &mut attended_grid[head * 512..(head + 1) * 512];
            for g in 0..32 {
                let a = scores[g];
                for (d, &gv) in dst.iter_mut().zip(&inputs.grid[g]) {
                    *d += a * gv;
                }
            }
        }
        let mut spatial_out = [0.0_f32; 32];
        self.w
            .spatial_1
            .apply_rows(2, &attended_grid, &mut spatial_out);
        let mut image = [0.0_f32; MOTION_DIM];
        self.w.gridout.apply_vec(&spatial_out, &mut image);

        // Remote memory with extra null key at index 6 (zero logit and zero value).
        let mut older_flat = [0.0_f32; 6 * 72];
        for (i, row) in inputs.older.iter().enumerate() {
            older_flat[i * 72..(i + 1) * 72].copy_from_slice(row);
        }
        let mut mem_k = [0.0_f32; 6 * 16];
        self.w.memoryk.apply_rows(6, &older_flat, &mut mem_k);
        let mut mem_scores = [0.0_f32; 7];
        for i in 0..6 {
            if !inputs.available[i] {
                mem_scores[i] = f32::NEG_INFINITY;
                continue;
            }
            let k_row = &mem_k[i * 16..(i + 1) * 16];
            let mut dot = 0.0_f32;
            for (&av, &kv) in ask.iter().zip(k_row) {
                dot += av * kv;
            }
            mem_scores[i] = dot / 4.0;
        }
        softmax_in_place(&mut mem_scores);
        let mut mem_v = [0.0_f32; 6 * 24];
        self.w.memoryv.apply_rows(6, &older_flat, &mut mem_v);
        let mut mem_weighted = [0.0_f32; 24];
        for i in 0..6 {
            let a = mem_scores[i];
            if a == 0.0 {
                continue;
            }
            let v_row = &mem_v[i * 24..(i + 1) * 24];
            for (d, &vv) in mem_weighted.iter_mut().zip(v_row) {
                *d += a * vv;
            }
        }
        let mut remote = [0.0_f32; MOTION_DIM];
        self.w.memoryout.apply_vec(&mem_weighted, &mut remote);

        let mut root = [0.0_f32; MOTION_DIM];
        for i in 0..MOTION_DIM {
            root[i] = motion[i] + 0.12 * image[i] + 0.10 * remote[i];
        }

        let (mut features, mut out) = self.decode(&root, &signal);
        let mut scores = [0.0_f32; 1024];
        for _ in 0..2 {
            let mut q_norm = [0.0_f32; FEATURES];
            self.w.query_0.apply_vec(&features, &mut q_norm);
            let mut q1 = [0.0_f32; QUERY_DIM];
            self.w.query_1.apply_vec(&q_norm, &mut q1);
            let mut p_out = [0.0_f32; QUERY_DIM];
            self.w.path.apply_vec(&out, &mut p_out);
            let mut query = [0.0_f32; QUERY_DIM];
            for i in 0..QUERY_DIM {
                query[i] = silu(q1[i]) + p_out[i];
            }
            let mut rays = [0.0_f32; 72];
            self.w.look.apply_vec(&query, &mut rays);

            let mut view = [0.0_f32; 72];
            for r in 0..2 {
                let ray = &rays[r * 36..(r + 1) * 36];
                for s in 0..8 {
                    let base = s * 128;
                    if !inputs.history[s] {
                        scores[base..base + 128].fill(f32::NEG_INFINITY);
                        continue;
                    }
                    for c in 0..128 {
                        let cell = &inputs.cells[s][c];
                        let mut dot = 0.0_f32;
                        for (&rv, &cv) in ray.iter().zip(cell) {
                            dot += rv * cv;
                        }
                        scores[base + c] = dot / 6.0;
                    }
                }
                softmax_in_place(&mut scores);
                let dst = &mut view[r * 36..(r + 1) * 36];
                for s in 0..8 {
                    if !inputs.history[s] {
                        continue;
                    }
                    let base = s * 128;
                    for c in 0..128 {
                        let a = scores[base + c];
                        let cell = &inputs.cells[s][c];
                        for (d, &cv) in dst.iter_mut().zip(cell) {
                            *d += a * cv;
                        }
                    }
                }
            }
            let mut mix = [0.0_f32; MOTION_DIM];
            self.w.mix_1.apply_vec(&view, &mut mix);
            let mut next_motion = [0.0_f32; MOTION_DIM];
            for i in 0..MOTION_DIM {
                next_motion[i] = root[i] + 0.15 * mix[i];
            }
            (features, out) = self.decode(&next_motion, &signal);
        }

        if !out.iter().all(|v| v.is_finite()) {
            return Err("Nonfinite Parallax forecast".to_owned());
        }
        let mut scaled = [0.0_f32; 6];
        for i in 0..6 {
            scaled[i] = out[i] * self.w.scale[i];
        }
        // The plan reads the final latent state, independently of the control targets.
        let mut normalized = [0.0; FEATURES];
        self.w.plan_norm.apply_vec(&features, &mut normalized);
        let mut hidden = [0.0; BRANCH_DIM];
        self.w.plan_hidden.apply_vec(&normalized, &mut hidden);
        let mut path = [0.0; 40];
        self.w.plan_out.apply_vec(&hidden.map(silu), &mut path);
        let mut plan = [[0.0; 6]; 8];
        for (i, row) in plan.iter_mut().enumerate() {
            row[0] = self.w.plan_horizons[i];
            for (j, dst) in row[1..].iter_mut().enumerate() {
                let k = i * 5 + j;
                *dst = path[k] * self.w.plan_std[k] + self.w.plan_mean[k];
            }
            row[1] += speed * row[0];
            row[3] += speed;
        }
        if !plan.iter().flatten().all(|v| v.is_finite()) {
            return Err("Nonfinite Parallax plan".to_owned());
        }
        Ok((scaled, plan))
    }
}
