//! Calibrated D1 rendering with optional R3 direct-path trajectories.
#[path = "source_time.rs"]
mod source_time;
#[path = "parallel.rs"]
mod parallel;

use crate::{
    Settings,
    adm::{AdmScene, Route, ZONE_NO_BACK, ZONE_NO_SIDES, ZONE_NO_TOP},
    sofa::{BANK_TAPS, CanonicalHrtfBank, TARGET_SR},
};
use anyhow::{Context, Result, ensure};
use std::{
    f64::consts::PI,
    sync::{Arc, OnceLock},
};

pub const SUB_HOP: usize = 128;
const FFT_N: usize = 512;
const SPEC_LEN: usize = FFT_N / 2 + 1;
const HIST_LEN: usize = 2048;
const BASE_DELAY_TARGET: f32 = 64.0;
const MIN_DRAIN_FRAMES: usize = 64 + BANK_TAPS + 64;
const MAX_DRAIN_FRAMES: usize = 4_096;
const DRAIN_SILENCE_EPS: f32 = 1e-6;
const TAIL_FADE_FRAMES: usize = 64;

const SADIE_D1_BYTES: &[u8] = include_bytes!("../assets/hrtf/sadie_d1_ku100.svhrtf");
struct ElevationRing {
    elevation: f32,
    nodes: Vec<(f32, usize)>,
}

impl ElevationRing {
    fn from_dirs(dirs: &[[f32; 3]]) -> Vec<Self> {
        let mut rings: Vec<Self> = Vec::new();
        for (i, d) in dirs.iter().enumerate() {
            let elevation = d[2].clamp(-1.0, 1.0).asin().to_degrees();
            let az = d[1].atan2(d[0]).to_degrees().rem_euclid(360.0);
            if let Some(r) = rings
                .iter_mut()
                .find(|r| (r.elevation - elevation).abs() < 0.001)
            {
                r.nodes.push((az, i));
            } else {
                if rings.len() >= 181 {
                    return Vec::new();
                }
                rings.push(Self {
                    elevation,
                    nodes: vec![(az, i)],
                });
            }
        }
        rings.sort_by(|a, b| a.elevation.total_cmp(&b.elevation));
        for r in &mut rings {
            if r.nodes.len() == 1 && r.elevation.abs() > 89.99 {
                continue;
            }
            r.nodes.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut prev = r.nodes.last().unwrap().0 - 360.0;
            for &(az, _) in &r.nodes {
                if !(0.001..=45.01).contains(&(az - prev)) {
                    return Vec::new();
                }
                prev = az;
            }
        }
        rings
    }

    fn pair(&self, az: f32, weight: f32) -> [(usize, f32); 2] {
        let n = self.nodes.len();
        let i = self.nodes.partition_point(|p| p.0 < az) % n;
        let (a, left) = self.nodes[(i + n - 1) % n];
        let (b, right) = self.nodes[i];
        let span = if i == 0 { b + 360.0 - a } else { b - a };
        let t = ((az - a).rem_euclid(360.0) / span).min(1.0);
        [(left, weight * (1.0 - t)), (right, weight * t)]
    }
}

/// Precomputed off-audio-thread HRTF bank ready for zero-allocation lookups
/// and 512-point overlap-save FFT convolution (`SUB_HOP + BANK_TAPS - 1 = 383 <= 512`).
struct PreparedHrtf {
    pub bank: CanonicalHrtfBank,
    pub base_delay: f32,
    pub render_latency: usize,
    min_drain: usize,
    direct_delay: usize,
    // Precomputed frequency-domain HRIR spectra and magnitudes per node (`len = M * SPEC_LEN`)
    spec_l_re: Vec<f32>,
    spec_l_im: Vec<f32>,
    spec_r_re: Vec<f32>,
    spec_r_im: Vec<f32>,
    spec_l_mag: Vec<f32>,
    spec_r_mag: Vec<f32>,
    rings: Vec<ElevationRing>,
    reference_l: Vec<f32>,
    reference_r: Vec<f32>,
}

impl PreparedHrtf {
    pub fn from_bank(bank: CanonicalHrtfBank) -> Result<Self> {
        ensure!(
            bank.taps == BANK_TAPS && !bank.dirs.is_empty(),
            "HRIR 抽头长度不匹配（预期 {BANK_TAPS}，实际 {}）",
            bank.taps
        );
        ensure!(
            !bank.name.is_empty()
                && bank.source_sha256.len() == 64
                && bank.sample_rate == TARGET_SR
                && bank.global_gain.is_finite()
                && bank.global_gain > 0.,
            "invalid embedded bank metadata"
        );
        // Anchor canonical delay to `bank.min_delay` so NO ear at ANY direction ever arrives
        // earlier than `render_latency` (preventing latency-trim truncation of ipsilateral ears!).
        let base_delay = BASE_DELAY_TARGET;
        let render_latency = base_delay as usize;

        let max_delay = bank
            .delay_l
            .iter()
            .chain(&bank.delay_r)
            .map(|d| d - bank.min_delay)
            .fold(0.0_f32, f32::max);
        ensure!(
            max_delay.is_finite() && max_delay + base_delay < (HIST_LEN - FFT_N) as f32,
            "SOFA 耳间或方向间延迟超出渲染缓冲范围"
        );
        // Match the diffuse path to the common frontal arrival.
        // The directional filters retain their individual left/right timing.
        let front = bank
            .dirs
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| a[0].total_cmp(&b[0]))
            .unwrap()
            .0;
        let arrival = |ir: &[f32], delay: f32| {
            let start = front * BANK_TAPS;
            let peak = ir[start..start + BANK_TAPS]
                .iter()
                .enumerate()
                .max_by(|(_, a), (_, b)| a.abs().total_cmp(&b.abs()))
                .unwrap()
                .0;
            base_delay + delay - bank.min_delay + peak as f32
        };
        let direct_delay = ((arrival(&bank.hrir_l, bank.delay_l[front])
            + arrival(&bank.hrir_r, bank.delay_r[front]))
            * 0.5)
            .round() as usize;
        ensure!(
            direct_delay < HIST_LEN - SUB_HOP,
            "SOFA 正前方主到达延迟（{direct_delay} 采样）超出渲染缓冲范围"
        );
        let min_drain = render_latency + (max_delay * 1.06).ceil() as usize + BANK_TAPS + SUB_HOP;

        let rings = ElevationRing::from_dirs(&bank.dirs);
        let reference_l = phase_references(&rings, &bank.delay_l, &bank.hrir_l);
        let reference_r = phase_references(&rings, &bank.delay_r, &bank.hrir_r);
        // Precompute 512-point spectra for every measured HRIR node off the audio thread
        let m = bank.dirs.len();
        let mut spec_l_re = vec![0.0_f32; m * SPEC_LEN];
        let mut spec_l_im = vec![0.0_f32; m * SPEC_LEN];
        let mut spec_r_re = vec![0.0_f32; m * SPEC_LEN];
        let mut spec_r_im = vec![0.0_f32; m * SPEC_LEN];
        let mut spec_l_mag = vec![0.0_f32; m * SPEC_LEN];
        let mut spec_r_mag = vec![0.0_f32; m * SPEC_LEN];
        let mut buf_re = [0.0_f32; FFT_N];
        let mut buf_im = [0.0_f32; FFT_N];
        for i in 0..m {
            let base = i * BANK_TAPS;
            buf_re.fill(0.0);
            buf_im.fill(0.0);
            buf_re[..BANK_TAPS].copy_from_slice(&bank.hrir_l[base..base + BANK_TAPS]);
            buf_im[..BANK_TAPS].copy_from_slice(&bank.hrir_r[base..base + BANK_TAPS]);
            fft_in_place(&mut buf_re, &mut buf_im, false);
            let sbase = i * SPEC_LEN;
            unpack_dual_real_spectrum(
                &buf_re,
                &buf_im,
                &mut spec_l_re[sbase..sbase + SPEC_LEN],
                &mut spec_l_im[sbase..sbase + SPEC_LEN],
                &mut spec_r_re[sbase..sbase + SPEC_LEN],
                &mut spec_r_im[sbase..sbase + SPEC_LEN],
            );
            // Retain the residual phase so the measured transfer function is
            // reconstructed when the reference delay is reapplied.
            let range = sbase..sbase + SPEC_LEN;
            shift_spectrum(
                &mut spec_l_re[range.clone()],
                &mut spec_l_im[range.clone()],
                bank.delay_l[i] - reference_l[i],
            );
            shift_spectrum(
                &mut spec_r_re[range.clone()],
                &mut spec_r_im[range.clone()],
                bank.delay_r[i] - reference_r[i],
            );
            for k in range {
                spec_l_mag[k] = (spec_l_re[k] * spec_l_re[k] + spec_l_im[k] * spec_l_im[k]).sqrt();
                spec_r_mag[k] = (spec_r_re[k] * spec_r_re[k] + spec_r_im[k] * spec_r_im[k]).sqrt();
            }
        }

        ensure!(!rings.is_empty(), "D1 elevation grid missing");
        Ok(Self {
            bank,
            base_delay,
            render_latency,
            min_drain,
            direct_delay,
            spec_l_re,
            spec_l_im,
            spec_r_re,
            spec_r_im,
            spec_l_mag,
            spec_r_mag,
            rings,
            reference_l,
            reference_r,
        })
    }

    /// Build power-preserving left/right mirror-symmetric magnitudes for the calibrated D1
    /// mannequin profile (`|H_sym,L(az,el)| = sqrt(0.5 * (|H_L(az,el)|^2 + |H_R(-az,el)|^2))`).
    fn enable_mirror_symmetric_calibrated_mags(&mut self) {
        let m = self.bank.dirs.len();
        let mut sym_l = vec![0.0_f32; m * SPEC_LEN];
        let mut sym_r = vec![0.0_f32; m * SPEC_LEN];
        for i in 0..m {
            let d = self.bank.dirs[i];
            let mirror = [d[0], -d[1], d[2]];
            let mut best_j = i;
            let mut best_dot = -2.0_f32;
            for (j, &dj) in self.bank.dirs.iter().enumerate() {
                let dot = mirror[0] * dj[0] + mirror[1] * dj[1] + mirror[2] * dj[2];
                if dot > best_dot {
                    best_dot = dot;
                    best_j = j;
                }
            }
            let bi = i * SPEC_LEN;
            let bj = best_j * SPEC_LEN;
            if best_dot > 0.999 {
                for k in 0..SPEC_LEN {
                    // Blend mirror-symmetric magnitudes smoothly above 5.5 kHz (upper pinna notch band),
                    // preserving natural <5.5 kHz speech/midrange width while eliminating
                    // the 5-6.5 dB KU 100 left/right 8-12 kHz pinna asymmetry.
                    let khz = k as f32 * 48.0 / FFT_N as f32;
                    let u = ((khz - 5.5) / 2.5).clamp(0.0, 1.0);
                    let w_sym = u * u * (3.0 - 2.0 * u);
                    let ll = self.spec_l_mag[bi + k];
                    let rr_m = self.spec_r_mag[bj + k];
                    let rr = self.spec_r_mag[bi + k];
                    let ll_m = self.spec_l_mag[bj + k];
                    let sl = (0.5 * (ll * ll + rr_m * rr_m)).sqrt();
                    let sr = (0.5 * (rr * rr + ll_m * ll_m)).sqrt();
                    sym_l[bi + k] = ll + w_sym * (sl - ll);
                    sym_r[bi + k] = rr + w_sym * (sr - rr);
                }
            } else {
                sym_l[bi..bi + SPEC_LEN].copy_from_slice(&self.spec_l_mag[bi..bi + SPEC_LEN]);
                sym_r[bi..bi + SPEC_LEN].copy_from_slice(&self.spec_r_mag[bi..bi + SPEC_LEN]);
            }
        }
        self.spec_l_mag = sym_l;
        self.spec_r_mag = sym_r;
    }

    /// Synthesize time-aligned frequency-domain HRIR spectra and canonical relative delays
    /// for listener-frame unit direction `u`. Zero heap allocations.
    fn eval_direction_spec(
        &self,
        u: [f32; 3],
        out_l_re: &mut [f32; SPEC_LEN],
        out_l_im: &mut [f32; SPEC_LEN],
        out_r_re: &mut [f32; SPEC_LEN],
        out_r_im: &mut [f32; SPEC_LEN],
    ) -> (f32, f32, [f32; 2]) {
        let nodes = {
            let el = u[2].clamp(-1.0, 1.0).asin().to_degrees();
            let az = u[1].atan2(u[0]).to_degrees().rem_euclid(360.0);
            let hi = self
                .rings
                .partition_point(|r| r.elevation < el)
                .min(self.rings.len() - 1);
            let a = &self.rings[hi.saturating_sub(1)];
            let b = &self.rings[hi];
            let t = if hi == 0 {
                1.0
            } else {
                ((el - a.elevation) / (b.elevation - a.elevation)).clamp(0.0, 1.0)
            };
            let [l, r] = a.pair(az, 1.0 - t);
            let [p, q] = b.pair(az, t);
            [l, r, p, q]
        };
        out_l_re.fill(0.0);
        out_l_im.fill(0.0);
        out_r_re.fill(0.0);
        out_r_im.fill(0.0);
        let mut mag_l = [0.0; SPEC_LEN];
        let mut mag_r = [0.0; SPEC_LEN];
        let mut residual = [0.0; 2];
        let mut dl = 0.0_f32;
        let mut dr = 0.0_f32;
        let l_mag_src = &self.spec_l_mag;
        let r_mag_src = &self.spec_r_mag;
        for (idx, w) in nodes {
            if w <= 1e-7 {
                continue;
            }
            let base = idx * SPEC_LEN;
            let slr = &self.spec_l_re[base..base + SPEC_LEN];
            let sli = &self.spec_l_im[base..base + SPEC_LEN];
            let srr = &self.spec_r_re[base..base + SPEC_LEN];
            let sri = &self.spec_r_im[base..base + SPEC_LEN];
            let slm = &l_mag_src[base..base + SPEC_LEN];
            let srm = &r_mag_src[base..base + SPEC_LEN];
            for b in 0..SPEC_LEN {
                mag_l[b] += w * slm[b];
                mag_r[b] += w * srm[b];
                out_l_re[b] += w * slr[b];
                out_l_im[b] += w * sli[b];
                out_r_re[b] += w * srr[b];
                out_r_im[b] += w * sri[b];
            }
            residual[0] += w * (self.bank.delay_l[idx] - self.reference_l[idx]);
            residual[1] += w * (self.bank.delay_r[idx] - self.reference_r[idx]);
            dl += w * (self.reference_l[idx] - self.bank.min_delay);
            dr += w * (self.reference_r[idx] - self.bank.min_delay);
        }
        // Interpolate magnitude separately to avoid inventing notches from
        // phase cancellation. Bound the correction at a phase singularity.
        for (re, im, mag) in [(out_l_re, out_l_im, mag_l), (out_r_re, out_r_im, mag_r)] {
            for b in 0..SPEC_LEN {
                let amp = (re[b] * re[b] + im[b] * im[b]).sqrt();
                let scale = (mag[b] / amp.max(1e-15)).min(8.0);
                re[b] *= scale;
                im[b] *= scale;
            }
        }
        (self.base_delay + dl, self.base_delay + dr, residual)
    }
}

static BUILTIN_D1: OnceLock<Arc<PreparedHrtf>> = OnceLock::new();
fn builtin_d1() -> Result<Arc<PreparedHrtf>> {
    if let Some(h) = BUILTIN_D1.get() {
        return Ok(Arc::clone(h));
    }
    let bank = CanonicalHrtfBank::from_bytes(SADIE_D1_BYTES)
        .context("内置 SADIE II D1 (KU 100) HRTF 资产损坏")?;
    let mut prepared = PreparedHrtf::from_bank(bank)?;
    prepared.enable_mirror_symmetric_calibrated_mags();
    let prep = Arc::new(prepared);
    let _ = BUILTIN_D1.set(Arc::clone(&prep));
    Ok(prep)
}

// ============================================================================
// Coordinate Mapping, Bed Labels, LFE & Diffuse DSP Primitives
// ============================================================================

/// Canonical ADM Cartesian `(-X Left, +X Right, +Y Front, +Z Up)` -> Listener `(+X Front, +Y Left, +Z Up)`.
#[inline]
pub fn adm_xyz_to_listener_unit(xyz: [f64; 3]) -> [f32; 3] {
    let lx = xyz[1];
    let ly = -xyz[0];
    let lz = xyz[2];
    let norm = (lx * lx + ly * ly + lz * lz).sqrt();
    if norm < 1e-6 {
        [1.0, 0.0, 0.0]
    } else {
        [(lx / norm) as f32, (ly / norm) as f32, (lz / norm) as f32]
    }
}

/// Listener spherical `(az_ccw_deg, el_deg)` -> unit vector `(+X Front, +Y Left, +Z Up)`.
#[inline]
pub fn spherical_deg_to_listener_unit(az_ccw_deg: f64, el_deg: f64) -> [f32; 3] {
    let a = az_ccw_deg.to_radians();
    let e = el_deg.clamp(-90.0, 90.0).to_radians();
    [
        (e.cos() * a.cos()) as f32,
        (e.cos() * a.sin()) as f32,
        e.sin() as f32,
    ]
}

fn bed_label_direction(label: &str, has_rears: bool) -> Option<[f32; 3]> {
    let surround_az = if has_rears { 90.0 } else { 110.0 };
    let (az, el) = match label.trim().to_ascii_lowercase().as_str() {
        "l" | "fl" | "m+030" => (30.0, 0.0),
        "r" | "fr" | "m-030" => (-30.0, 0.0),
        "c" | "fc" | "m+000" => (0.0, 0.0),
        "ls" | "lss" | "sl" => (surround_az, 0.0),
        "m+090" => (90.0, 0.0),
        "m+110" => (110.0, 0.0),
        "rs" | "rss" | "sr" => (-surround_az, 0.0),
        "m-090" => (-90.0, 0.0),
        "m-110" => (-110.0, 0.0),
        "lrs" | "lb" | "bl" | "m+150" => (150.0, 0.0),
        "m+135" => (135.0, 0.0),
        "rrs" | "rb" | "br" | "m-150" => (-150.0, 0.0),
        "m-135" => (-135.0, 0.0),
        "cb" | "bc" | "m+180" => (180.0, 0.0),
        "lw" | "m+060" => (60.0, 0.0),
        "rw" | "m-060" => (-60.0, 0.0),
        "u+045" => (45.0, 45.0),
        "u-045" => (-45.0, 45.0),
        "ltf" | "tfl" | "u+030" => (30.0, 45.0),
        "rtf" | "tfr" | "u-030" => (-30.0, 45.0),
        "ltm" | "tsl" | "u+090" => (90.0, 45.0),
        "rtm" | "tsr" | "u-090" => (-90.0, 45.0),
        "ltr" | "tbl" | "u+150" => (150.0, 45.0),
        "u+135" => (135.0, 45.0),
        "rtr" | "tbr" | "u-150" => (-150.0, 45.0),
        "u-135" => (-135.0, 45.0),
        "tc" | "t+000" | "uh+180" => (0.0, 90.0),
        _ => return None,
    };
    Some(spherical_deg_to_listener_unit(az, el))
}

fn apply_zone_mask(mut u: [f32; 3], mask: u8) -> [f32; 3] {
    if mask == 0 {
        return u;
    }
    if (mask & ZONE_NO_TOP) != 0 && u[2] > 0.0 {
        u[2] = 0.0;
    }
    if (mask & ZONE_NO_BACK) != 0 && u[0] < 0.0 {
        u[0] = 0.0;
    }
    if (mask & ZONE_NO_SIDES) != 0 {
        let side = u[1].abs();
        u[1] *= 0.25;
        if u[0].abs() < 0.35 * side && u[2].abs() < 0.5 {
            u[0] += if u[0] < 0.0 { -0.5 * side } else { 0.5 * side };
        }
    }
    let norm = (u[0] * u[0] + u[1] * u[1] + u[2] * u[2]).sqrt();
    if norm < 1e-5 {
        [1.0, 0.0, 0.0]
    } else {
        [u[0] / norm, u[1] / norm, u[2] / norm]
    }
}

/// Short all-pass decorrelator for ADM `diffuse > 0` without any synthetic room tail.
#[derive(Clone)]
struct DiffuseAllpass {
    buf_l: Vec<f32>,
    buf_r: Vec<f32>,
    pos_l: usize,
    pos_r: usize,
    g: f32,
}

impl DiffuseAllpass {
    fn clear(&mut self) {
        self.buf_l.fill(0.);
        self.buf_r.fill(0.);
        self.pos_l = 0;
        self.pos_r = 0;
    }

    fn new(seed: usize) -> Self {
        let primes_l = [19usize, 29, 37, 43, 53, 61, 71, 79];
        let primes_r = [23usize, 31, 41, 47, 59, 67, 73, 83];
        let dl = primes_l[seed % primes_l.len()];
        let dr = primes_r[seed % primes_r.len()];
        Self {
            buf_l: vec![0.0; dl],
            buf_r: vec![0.0; dr],
            pos_l: 0,
            pos_r: 0,
            g: 0.52,
        }
    }

    #[inline]
    fn process_stereo(&mut self, x: f32) -> (f32, f32) {
        let d_l = self.buf_l[self.pos_l];
        let v_l = x - self.g * d_l;
        self.buf_l[self.pos_l] = v_l;
        self.pos_l = (self.pos_l + 1) % self.buf_l.len();
        let y_l = d_l + self.g * v_l;

        let d_r = self.buf_r[self.pos_r];
        let v_r = x + self.g * d_r;
        self.buf_r[self.pos_r] = v_r;
        self.pos_r = (self.pos_r + 1) % self.buf_r.len();
        let y_r = d_r - self.g * v_r;
        (y_l, y_r)
    }
}

/// Integer part of the delay. The filter carries the fractional part.
#[inline]
fn fill_int_delay_block(
    hist: &[f32; HIST_LEN],
    newest_wp: usize,
    delay: f32,
    out: &mut [f32; FFT_N],
) {
    let d_int = delay.round() as isize;
    let mask = HIST_LEN - 1;
    let start = (newest_wp as isize - (FFT_N as isize - 1) - d_int) as usize & mask;
    let first = (HIST_LEN - start).min(FFT_N);
    out[..first].copy_from_slice(&hist[start..start + first]);
    if first < FFT_N {
        out[first..].copy_from_slice(&hist[..FFT_N - first]);
    }
}

fn phase_references(rings: &[ElevationRing], external: &[f32], ir: &[f32]) -> Vec<f32> {
    let delays: Vec<_> = ir
        .chunks_exact(BANK_TAPS)
        .zip(external)
        .map(|(samples, delay)| {
            let peak = samples.iter().fold(0.0_f32, |p, v| p.max(v.abs()));
            let onset = samples
                .iter()
                .position(|v| v.abs() >= 0.15 * peak)
                .unwrap_or(0);
            delay + onset as f32
        })
        .collect();
    // Threshold-based onsets can change lobes between adjacent directions.
    // Smooth only the phase reference on dense, evenly spaced azimuth rings.
    let mut result = delays.to_vec();
    let mut previous = result.clone();
    for r in rings {
        let n = r.nodes.len();
        let step = 360.0 / n as f32;
        if step > 5.01
            || r.nodes
                .windows(2)
                .any(|w| (w[1].0 - w[0].0 - step).abs() > 0.01)
        {
            continue;
        }
        for _ in 0..8 {
            for (i, &(_, idx)) in r.nodes.iter().enumerate() {
                let left = r.nodes[(i + n - 1) % n].1;
                let right = r.nodes[(i + 1) % n].1;
                let mean = (previous[left] + 2.0 * previous[idx] + previous[right]) * 0.25;
                result[idx] = mean.clamp(delays[idx] - 8.0, delays[idx] + 8.0);
            }
            for &(_, idx) in &r.nodes {
                previous[idx] = result[idx];
            }
        }
    }
    result
}

fn shift_spectrum(re: &mut [f32], im: &mut [f32], frac: f32) {
    if frac.abs() < 1e-4 {
        return;
    }
    let step = -2.0 * PI * (frac as f64) / (FFT_N as f64);
    let (ds, dc) = step.sin_cos();
    let mut c = dc;
    let mut s = ds;
    for k in 1..SPEC_LEN {
        let (cs, sn) = (c as f32, s as f32);
        let r = re[k];
        let i = im[k];
        re[k] = r * cs - i * sn;
        im[k] = r * sn + i * cs;
        let next_c = c * dc - s * ds;
        let next_s = s * dc + c * ds;
        c = next_c;
        s = next_s;
    }
}

/// Precomputed frequency-only basis tables for `calibrate_direction` and `finalize_delays`.
/// Eliminates ~4,600 quartic `bell()` evaluations and repeated frequency math per filter refresh
/// while producing mathematically identical coefficients.
struct CalibLut {
    khz: [f32; SPEC_LEN],
    pi_khz_48: [f32; SPEC_LEN],
    w_rad: [f32; SPEC_LEN],
    taper_4k: [f32; SPEC_LEN],
    d1_gain_base: [f32; SPEC_LEN],
    d1_g_front: [f32; SPEC_LEN],
    d1_g_rear: [f32; SPEC_LEN],
    d1_g_up: [f32; SPEC_LEN],
    d1_g_fl: [f32; SPEC_LEN],
    b_0_05: [f32; SPEC_LEN],
    b_113_030: [f32; SPEC_LEN],
    b_0_26: [f32; SPEC_LEN],
    b_175_088: [f32; SPEC_LEN],
    b_145_062: [f32; SPEC_LEN],
    b_305_065: [f32; SPEC_LEN],
    b_29_045: [f32; SPEC_LEN],
    b_123_145: [f32; SPEC_LEN],
    sh_low: [f32; SPEC_LEN],
    sh_rear: [f32; SPEC_LEN],
    sh_w_nonlow: [f32; SPEC_LEN],
    sh_w_oblique: [f32; SPEC_LEN],
    sh_frontal: [f32; SPEC_LEN],
    sh_nonfrontal: [f32; SPEC_LEN],
    sd_794: [f32; SPEC_LEN],
    sd_70: [f32; SPEC_LEN],
    sd_60: [f32; SPEC_LEN],
    sd_up_far: [f32; SPEC_LEN],
    up_near_hf: [f32; SPEC_LEN],
    ob_tilt: [f32; SPEC_LEN],
    ob_near: [f32; SPEC_LEN],
    ob_far: [f32; SPEC_LEN],
    fin_t_smooth: [f32; SPEC_LEN],
    fin_high_smooth: [f32; SPEC_LEN],
    fin_near_hf: [f32; SPEC_LEN],
    fin_start_k: usize,
}

fn calib_lut() -> &'static CalibLut {
    static LUT: OnceLock<CalibLut> = OnceLock::new();
    LUT.get_or_init(|| {
        let bell = |khz: f32, center: f32, width: f32| {
            let t = (khz - center) / width;
            1.0 / (1.0 + t * t * t * t)
        };
        let mut lut = CalibLut {
            khz: [0.0; SPEC_LEN],
            pi_khz_48: [0.0; SPEC_LEN],
            w_rad: [0.0; SPEC_LEN],
            taper_4k: [0.0; SPEC_LEN],
            d1_gain_base: [0.0; SPEC_LEN],
            d1_g_front: [0.0; SPEC_LEN],
            d1_g_rear: [0.0; SPEC_LEN],
            d1_g_up: [0.0; SPEC_LEN],
            d1_g_fl: [0.0; SPEC_LEN],
            b_0_05: [0.0; SPEC_LEN],
            b_113_030: [0.0; SPEC_LEN],
            b_0_26: [0.0; SPEC_LEN],
            b_175_088: [0.0; SPEC_LEN],
            b_145_062: [0.0; SPEC_LEN],
            b_305_065: [0.0; SPEC_LEN],
            b_29_045: [0.0; SPEC_LEN],
            b_123_145: [0.0; SPEC_LEN],
            sh_low: [0.0; SPEC_LEN],
            sh_rear: [0.0; SPEC_LEN],
            sh_w_nonlow: [0.0; SPEC_LEN],
            sh_w_oblique: [0.0; SPEC_LEN],
            sh_frontal: [0.0; SPEC_LEN],
            sh_nonfrontal: [0.0; SPEC_LEN],
            sd_794: [0.0; SPEC_LEN],
            sd_70: [0.0; SPEC_LEN],
            sd_60: [0.0; SPEC_LEN],
            sd_up_far: [0.0; SPEC_LEN],
            up_near_hf: [0.0; SPEC_LEN],
            ob_tilt: [0.0; SPEC_LEN],
            ob_near: [0.0; SPEC_LEN],
            ob_far: [0.0; SPEC_LEN],
            fin_t_smooth: [0.0; SPEC_LEN],
            fin_high_smooth: [0.0; SPEC_LEN],
            fin_near_hf: [0.0; SPEC_LEN],
            fin_start_k: SPEC_LEN,
        };
        for k in 0..SPEC_LEN {
            let khz = k as f32 * 48.0 / FFT_N as f32;
            let pi_k = std::f32::consts::PI * khz / 48.0;
            let w = 2.0 * pi_k;
            let b026 = bell(khz, 0.0, 2.6);
            let high = ((khz - 3.5) / 1.5).clamp(0.0, 1.0);
            let low =
                0.85 * (khz / 0.30).min(1.0) * bell(khz, 0.0, 0.84) + 0.26 * bell(khz, 1.45, 0.9);

            lut.khz[k] = khz;
            lut.pi_khz_48[k] = pi_k;
            lut.w_rad[k] = w;
            lut.taper_4k[k] = ((4.0 - khz) / 0.75).clamp(0.0, 1.0);
            lut.d1_gain_base[k] = 1.0 - 0.13 * bell(khz, 0.0, 0.085)
                + 0.19 * bell(khz, 0.65, 0.44)
                + 0.25 * bell(khz, 0.80, 0.17)
                - 0.05 * bell(khz, 1.22, 0.32)
                + 0.24 * bell(khz, 2.85, 1.45)
                + 0.14 * bell(khz, 8.0, 1.35)
                - 0.12 * bell(khz, 10.95, 0.90)
                + 0.19 * bell(khz, 14.1, 2.0)
                + 0.28 * bell(khz, 17.5, 2.8);
            lut.d1_g_front[k] = 0.56 * bell(khz, 7.35, 1.50);
            lut.d1_g_rear[k] = 0.62 * bell(khz, 4.1, 0.58) + 0.45 * bell(khz, 7.93, 0.8)
                - 0.13 * bell(khz, 5.6, 1.3);
            lut.d1_g_up[k] = 0.16 * bell(khz, 0.0, 0.35)
                + 0.16 * bell(khz, 2.7, 2.0)
                + 0.22 * bell(khz, 9.8, 2.2);
            lut.d1_g_fl[k] = 0.46 * bell(khz, 14.1, 2.0);

            lut.b_0_05[k] = bell(khz, 0.0, 0.5);
            lut.b_113_030[k] = bell(khz, 1.13, 0.30);
            lut.b_0_26[k] = b026;
            lut.b_175_088[k] = bell(khz, 1.75, 0.88);
            lut.b_145_062[k] = bell(khz, 1.45, 0.62);
            lut.b_305_065[k] = bell(khz, 3.05, 0.65);
            lut.b_29_045[k] = bell(khz, 2.9, 0.45);
            lut.b_123_145[k] = bell(khz, 12.3, 1.45);

            lut.sh_low[k] = -0.88 * low;
            lut.sh_rear[k] = 0.55 * bell(khz, 1.42, 0.35) + 0.90 * bell(khz, 2.9, 0.53);
            lut.sh_w_nonlow[k] = w * (1.0 - b026);
            lut.sh_w_oblique[k] = w * 4.0 * bell(khz, 3.0, 0.65);
            lut.sh_frontal[k] = 0.48 * bell(khz, 1.8, 1.2) + 1.45 * bell(khz, 5.1, 2.2)
                - 1.5 * bell(khz, 8.5, 0.98)
                + 0.6 * bell(khz, 11.6, 1.3);
            lut.sh_nonfrontal[k] = 0.65 * bell(khz, 4.85, 1.1) + 2.15 * bell(khz, 6.9, 1.05);

            lut.sd_794[k] = high * 1.55 * bell(khz, 7.94, 0.62);
            lut.sd_70[k] = high * 0.85 * bell(khz, 7.0, 4.0);
            lut.sd_60[k] = high * 1.05 * bell(khz, 6.0, 3.5);
            lut.sd_up_far[k] = 0.42 * bell(khz, 2.8, 1.2) + 0.55 * bell(khz, 14.5, 2.6);
            lut.up_near_hf[k] = 0.28 * bell(khz, 14.8, 2.4);

            lut.ob_tilt[k] = 1.15
                * (0.035 * bell(khz, 0.34, 0.18) - 0.06 * bell(khz, 0.84, 0.28)
                    + 0.26 * bell(khz, 1.86, 0.46)
                    - 0.29 * bell(khz, 2.9, 0.56)
                    + 0.095 * bell(khz, 4.05, 0.62)
                    + 0.055 * bell(khz, 6.0, 1.0));
            lut.ob_near[k] = 0.12 * bell(khz, 3.2, 1.55) - 0.08 * bell(khz, 1.16, 0.37)
                + 0.16 * bell(khz, 6.85, 1.15);
            lut.ob_far[k] = 0.78 * bell(khz, 2.25, 0.65) + 0.30 * bell(khz, 3.0, 0.55);

            let t = ((khz - 2.65) / 0.68).clamp(0.0, 1.0);
            lut.fin_t_smooth[k] = 0.91 * t * t * (3.0 - 2.0 * t);
            if k > 0 && t > 0.0 && lut.fin_start_k == SPEC_LEN {
                lut.fin_start_k = k;
            }
            let hi15 = (khz - 15.0).clamp(0.0, 1.0);
            lut.fin_high_smooth[k] = hi15 * hi15 * (3.0 - 2.0 * hi15);
            // Smooth near-ear HF continuation strictly above 12.1 kHz (leaves 4-12 kHz pinna cues intact)
            let nh_up = ((khz - 12.1) / 1.1).clamp(0.0, 1.0);
            let nh_dn = ((khz - 15.6) / 1.0).clamp(0.0, 1.0);
            let nh_u = nh_up * nh_up * (3.0 - 2.0 * nh_up);
            let nh_d = nh_dn * nh_dn * (3.0 - 2.0 * nh_dn);
            lut.fin_near_hf[k] = (nh_u * (1.0 - nh_d)).clamp(0.0, 1.0);
        }
        lut
    })
}

// Broad frequency bands from the front/back noise comparison. A real,
// positive common response preserves the interaural phase before D1 correction.
fn calibrate_direction(rs: &mut RouteState, dir: [f32; 3]) {
    let lut = calib_lut();
    let [front, left, z] = dir;
    // A broad median blend erased much of the ITD within ten degrees of centre.
    let front_pos = front.max(0.0);
    let rear = (-front).max(0.0);
    let left_abs = left.abs();
    let up = z.max(0.0);
    let width = 0.12;
    let median = (1.0 - left_abs / width).max(0.0);
    let median = median * median * (3.0 - 2.0 * median);
    let side = 1.0 - median;
    // Between the front diagonal and the side the measured phase slope reverses.
    let oblique = (5.0 * front_pos * (left_abs - front).max(0.0)).min(1.0);
    let oblique = oblique * oblique * (3.0 - 2.0 * oblique);

    // Hoist all direction-only terms outside the 257-bin frequency loop.
    let fl_prod = front_pos * left_abs;
    let front_abs = front.abs();
    let lateral_itd = 4.0 * ((left_abs - 0.55) * 3.2).clamp(0.0, 1.0) - 7.0 * up;
    let delta_58 = 5.8 - lateral_itd;
    let delta_113 = 1.1 - 0.45 * front;
    let mid_a = 5.0 * up + 2.0 * oblique;
    let mid_b = 1.5 * front_abs;
    let upper_a = 3.8 + 3.0 * front + 5.0 * up;
    let upper_b = 12.0 * oblique;
    let rear_phase_scale = 1.55 * left * rear;
    let shared_rear_phase_scale = (1.16 + 0.42 * left) * rear;
    let frontal = front_pos.powi(10);
    let one_minus_frontal = 1.0 - frontal;
    let front6_5 = 5.0 * front_pos.powi(6);
    let left6_4 = 4.0 * left.powi(6);
    let left4 = left.powi(4);
    let rear_left_abs = rear * left_abs;
    let up_left_abs = up * left_abs;
    let ob_lateral = oblique * (1.0 - z.abs());
    let left_pos = left > 0.0;
    let center_lift = 0.06 * frontal * median;

    for k in 0..SPEC_LEN {
        let gain = lut.d1_gain_base[k]
            + center_lift
            + front_pos * lut.d1_g_front[k]
            + rear * lut.d1_g_rear[k]
            + up * lut.d1_g_up[k]
            + fl_prod * lut.d1_g_fl[k];
        let (lr, li) = (rs.tgt_l_re[k], rs.tgt_l_im[k]);
        let (rr, ri) = (rs.tgt_r_re[k], rs.tgt_r_im[k]);
        // Fade out artificial ear asymmetry only at the median plane.
        let (mr, mi) = ((lr + rr) * 0.5, (li + ri) * 0.5);
        let power_l = lr * lr + li * li;
        let power_r = rr * rr + ri * ri;
        let power = (power_l + power_r) * 0.5;
        let scale = (power / (mr * mr + mi * mi).max(1e-15)).sqrt().min(3.0);
        let common = median * scale;
        let mut nl_re = gain * (lr * side + mr * common);
        let mut nl_im = gain * (li * side + mi * common);
        let mut nr_re = gain * (rr * side + mr * common);
        let mut nr_im = gain * (ri * side + mi * common);
        // D1 has excess low-frequency ITD at the sides. Split the
        // correction between ears so the mean arrival time stays fixed.
        let delta = left * (lateral_itd + delta_58 * lut.b_0_05[k] - delta_113 * lut.b_113_030[k]);
        let mid = mid_a * lut.b_175_088[k] - mid_b * lut.b_145_062[k];
        let upper = upper_a * lut.b_305_065[k] - upper_b * lut.b_29_045[k];
        let b123 = lut.b_123_145[k];
        let phase = lut.pi_khz_48[k]
            * (delta * lut.b_0_26[k] + left * (mid + upper) * lut.taper_4k[k])
            + rear_phase_scale * b123;
        // DC must stay real when both ears share one complex FFT.
        let shared = if k == 0 {
            0.0
        } else {
            lut.sh_low[k] - shared_rear_phase_scale * b123
                + rear * lut.sh_rear[k]
                + lut.w_rad[k] * front6_5
                - left6_4 * lut.sh_w_nonlow[k]
                - oblique * lut.sh_w_oblique[k]
                + frontal * lut.sh_frontal[k]
                - one_minus_frontal * lut.sh_nonfrontal[k]
        };
        let (sl, cl) = (shared - phase).sin_cos();
        let (sr, cr) = (shared + phase).sin_cos();
        // Soften the excessive high-frequency shadow at the opposite ear.
        let contrast = (power_l - power_r).abs() / (power_l + power_r).max(1e-15);
        let c2 = contrast * contrast;
        let shadow = 1.0
            + rear_left_abs * lut.sd_794[k]
            + left4 * lut.sd_70[k]
            + left_abs * (c2 * c2) * lut.sd_60[k]
            + up_left_abs * lut.sd_up_far[k];
        let near_g = (1.0 - up_left_abs * lut.up_near_hf[k]).max(0.5);
        let (l, r) = if left_pos {
            (near_g, shadow)
        } else {
            (shadow, near_g)
        };
        let (tl_re, tl_im) = (l * (nl_re * cl - nl_im * sl), l * (nl_im * cl + nl_re * sl));
        let (tr_re, tr_im) = (r * (nr_re * cr - nr_im * sr), r * (nr_im * cr + nr_re * sr));
        nl_re = tl_re;
        nl_im = tl_im;
        nr_re = tr_re;
        nr_im = tr_im;
        // Restore spectral differences for mirrored front-oblique sources
        // using real ear gains so the interaural phase is unchanged.
        if ob_lateral > 0.0 {
            let tilt = ob_lateral * lut.ob_tilt[k];
            let (l_ob, r_ob) = if left_pos {
                (lut.ob_near[k], lut.ob_far[k])
            } else {
                (lut.ob_far[k], lut.ob_near[k])
            };
            let gl = 1.0 + ob_lateral * l_ob + tilt;
            let gr = 1.0 + ob_lateral * r_ob - tilt;
            nl_re *= gl;
            nl_im *= gl;
            nr_re *= gr;
            nr_im *= gr;
        }
        rs.tgt_l_re[k] = nl_re;
        rs.tgt_l_im[k] = nl_im;
        rs.tgt_r_re[k] = nr_re;
        rs.tgt_r_im[k] = nr_im;
    }
}

fn finalize_delays(
    rs: &mut RouteState,
    tl: f32,
    tr: f32,
    residual: [f32; 2],
    dir: [f32; 3],
    direct_delay: usize,
    impulse: Option<&mut [[f32; BANK_TAPS]; 2]>,
) -> (f32, f32) {
    // Place the FIR window at the measured waveform origin, independently of the
    // smoother phase reference. The integer and fractional shifts sum to tau.
    let il = (tl + residual[0]).round();
    let ir = (tr + residual[1]).round();
    shift_spectrum(&mut rs.tgt_l_re, &mut rs.tgt_l_im, tl - il);
    shift_spectrum(&mut rs.tgt_r_re, &mut rs.tgt_r_im, tr - ir);
    calibrate_direction(rs, dir);
    // Off-median far ears follow the common direct arrival smoothly through 15.5 kHz,
    // while near ears preserve all <=12 kHz pinna cues and continue smoothly above 12.1 kHz.
    // All extensions fade cleanly to zero at the median plane and poles.
    let lut = calib_lut();
    let rear = (-dir[0]).max(0.0);
    let lat_u = (dir[1].abs() / 0.35).clamp(0.0, 1.0);
    let lat_ext = lat_u * lat_u * (3.0 - 2.0 * lat_u);
    let rear_diag = (2.0 * rear * dir[1].abs()).min(1.0);
    let rear_ext = rear_diag * rear_diag * (3.0 - 2.0 * rear_diag);
    let far_extension = rear_ext.max(lat_ext * 0.72);
    let near_extension = lat_ext * 0.60;
    let keep_origin = 9.9 + 0.28 * rear;
    let inv_keep_span = 1.0 / 2.2_f32;
    let start_k = lut.fin_start_k;
    for (re, im, delay, far) in [
        (&mut rs.tgt_l_re, &mut rs.tgt_l_im, il, dir[1] < 0.0),
        (&mut rs.tgt_r_re, &mut rs.tgt_r_im, ir, dir[1] > 0.0),
    ] {
        let step = -2.0 * PI * ((direct_delay as f64) - (delay as f64)) / FFT_N as f64;
        let far_w = if far { far_extension } else { 0.0 };
        let near_w = if !far { near_extension } else { 0.0 };
        let (ds, dc) = step.sin_cos();
        let (mut s, mut c) = (step * start_k as f64).sin_cos();
        for k in start_k..SPEC_LEN {
            let khz = lut.khz[k];
            let keep = ((khz - keep_origin) * inv_keep_span).clamp(0.0, 1.0);
            if keep == 1.0 && ((far_w == 0.0 && near_w == 0.0) || khz >= 16.6) {
                break;
            }
            let pinna = keep * keep * (3.0 - 2.0 * keep);
            let direct = if far {
                1.0 - pinna + far_w * (pinna - lut.fin_high_smooth[k])
            } else {
                (1.0 - pinna) + near_w * pinna * lut.fin_near_hf[k]
            };
            let mix = lut.fin_t_smooth[k] * direct;
            let (cos, sin) = (c as f32, s as f32);
            let mag = (re[k] * re[k] + im[k] * im[k]).sqrt();
            re[k] += mix * (mag * cos - re[k]);
            im[k] += mix * (mag * sin - im[k]);
            let norm = (mag / (re[k] * re[k] + im[k] * im[k]).sqrt().max(1e-12)).min(1.5);
            re[k] *= norm;
            im[k] *= norm;
            let nc = c * dc - s * ds;
            let ns = s * dc + c * ds;
            c = nc;
            s = ns;
        }
    }
    rs.tgt_l_im[FFT_N / 2] = 0.0;
    rs.tgt_r_im[FFT_N / 2] = 0.0;
    let mut re = [0.0; FFT_N];
    let mut im = [0.0; FFT_N];
    for k in 0..SPEC_LEN {
        re[k] = rs.tgt_l_re[k] - rs.tgt_r_im[k];
        im[k] = rs.tgt_l_im[k] + rs.tgt_r_re[k];
        if k > 0 && k < FFT_N / 2 {
            re[FFT_N - k] = rs.tgt_l_re[k] + rs.tgt_r_im[k];
            im[FFT_N - k] = rs.tgt_r_re[k] - rs.tgt_l_im[k];
        }
    }
    fft_in_place(&mut re, &mut im, true);
    // Keep the dry filter within the bank support after frequency-domain shaping.
    if let Some(taps) = impulse {
        taps[0].copy_from_slice(&re[..BANK_TAPS]);
        taps[1].copy_from_slice(&im[..BANK_TAPS]);
        return (il, ir);
    }
    re[BANK_TAPS..].fill(0.0);
    im[BANK_TAPS..].fill(0.0);
    fft_in_place(&mut re, &mut im, false);
    unpack_dual_real_spectrum(
        &re,
        &im,
        &mut rs.tgt_l_re,
        &mut rs.tgt_l_im,
        &mut rs.tgt_r_re,
        &mut rs.tgt_r_im,
    );
    (il, ir)
}

struct FftTables {
    bitrev: [usize; FFT_N],
    // Contiguous per-stage twiddle tables for stages half = 4, 8, 16, 32, 64, 128, 256 (total 508 entries)
    stage_cos: [f32; FFT_N - 4],
    stage_sin_fwd: [f32; FFT_N - 4],
    stage_sin_inv: [f32; FFT_N - 4],
}

fn fft_tables() -> &'static FftTables {
    static TABLES: OnceLock<FftTables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut bitrev = [0usize; FFT_N];
        for i in 0..FFT_N {
            bitrev[i] = i.reverse_bits() >> (usize::BITS - FFT_N.ilog2());
        }
        let mut stage_cos = [0.0_f32; FFT_N - 4];
        let mut stage_sin_fwd = [0.0_f32; FFT_N - 4];
        let mut stage_sin_inv = [0.0_f32; FFT_N - 4];
        let mut off = 0usize;
        let mut half = 4usize;
        while half < FFT_N {
            let len = (half << 1) as f64;
            for k in 0..half {
                let ang = -2.0 * PI * (k as f64) / len;
                let (s, c) = ang.sin_cos();
                stage_cos[off + k] = c as f32;
                stage_sin_fwd[off + k] = s as f32;
                stage_sin_inv[off + k] = (-s) as f32;
            }
            off += half;
            half <<= 1;
        }
        FftTables {
            bitrev,
            stage_cos,
            stage_sin_fwd,
            stage_sin_inv,
        }
    })
}

/// Zero-allocation in-place 512-point complex radix-2 FFT with unrolled multiplier-free stages 1 & 2
/// and contiguous per-stage twiddle slices for clean SIMD auto-vectorization.
fn fft_in_place(re: &mut [f32; FFT_N], im: &mut [f32; FFT_N], inverse: bool) {
    let tab = fft_tables();
    for i in 0..FFT_N {
        let j = tab.bitrev[i];
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let sin_sign = if inverse { -1.0_f32 } else { 1.0_f32 };
    // Stage 1 (half = 1, twiddle = 1)
    let mut s = 0usize;
    while s < FFT_N {
        let (ar, ai, br, bi) = (re[s], im[s], re[s + 1], im[s + 1]);
        re[s] = ar + br;
        im[s] = ai + bi;
        re[s + 1] = ar - br;
        im[s + 1] = ai - bi;
        s += 2;
    }
    // Stage 2 (half = 2, twiddles = 1 and -j*sin_sign)
    s = 0;
    while s < FFT_N {
        let (a0r, a0i, b0r, b0i) = (re[s], im[s], re[s + 2], im[s + 2]);
        re[s] = a0r + b0r;
        im[s] = a0i + b0i;
        re[s + 2] = a0r - b0r;
        im[s + 2] = a0i - b0i;
        let (a1r, a1i, b1r, b1i) = (re[s + 1], im[s + 1], re[s + 3], im[s + 3]);
        // W = (0, -sin_sign) => b * W = (b1i * sin_sign, -b1r * sin_sign)
        let tr = b1i * sin_sign;
        let ti = -b1r * sin_sign;
        re[s + 1] = a1r + tr;
        im[s + 1] = a1i + ti;
        re[s + 3] = a1r - tr;
        im[s + 3] = a1i - ti;
        s += 4;
    }
    // Remaining radix-2 stages using contiguous unit-stride slices
    let sin_tbl = if inverse {
        &tab.stage_sin_inv
    } else {
        &tab.stage_sin_fwd
    };
    let mut off = 0usize;
    let mut half = 4usize;
    while half < FFT_N {
        let len = half << 1;
        let wr_s = &tab.stage_cos[off..off + half];
        let wi_s = &sin_tbl[off..off + half];
        for (re_chunk, im_chunk) in re.chunks_exact_mut(len).zip(im.chunks_exact_mut(len)) {
            let (ra, rb) = re_chunk.split_at_mut(half);
            let (ia, ib) = im_chunk.split_at_mut(half);
            for k in 0..half {
                let wr = wr_s[k];
                let wi = wi_s[k];
                let br = rb[k];
                let bi = ib[k];
                let tr = br * wr - bi * wi;
                let ti = br * wi + bi * wr;
                let ar = ra[k];
                let ai = ia[k];
                rb[k] = ar - tr;
                ib[k] = ai - ti;
                ra[k] = ar + tr;
                ia[k] = ai + ti;
            }
        }
        off += half;
        half = len;
    }
    if inverse {
        const INV_N: f32 = 1.0 / FFT_N as f32;
        for i in 0..FFT_N {
            re[i] *= INV_N;
            im[i] *= INV_N;
        }
    }
}

/// Unpack two real 512-pt spectra from one packed complex FFT `Z = FFT(x_L + j * x_R)`.
#[inline]
fn unpack_dual_real_spectrum(
    z_re: &[f32; FFT_N],
    z_im: &[f32; FFT_N],
    xl_re: &mut [f32],
    xl_im: &mut [f32],
    xr_re: &mut [f32],
    xr_im: &mut [f32],
) {
    xl_re[0] = z_re[0];
    xl_im[0] = 0.0;
    xr_re[0] = z_im[0];
    xr_im[0] = 0.0;
    let nyq = FFT_N / 2;
    xl_re[nyq] = z_re[nyq];
    xl_im[nyq] = 0.0;
    xr_re[nyq] = z_im[nyq];
    xr_im[nyq] = 0.0;
    for k in 1..nyq {
        let nk = FFT_N - k;
        let ar = z_re[k];
        let ai = z_im[k];
        let br = z_re[nk];
        let bi = z_im[nk];
        xl_re[k] = 0.5 * (ar + br);
        xl_im[k] = 0.5 * (ai - bi);
        xr_re[k] = 0.5 * (ai + bi);
        xr_im[k] = 0.5 * (br - ar);
    }
}

/// Multiply dual-ear real spectra `(X_L * H_L, X_R * H_R)` and pack into `W = Y_L + j * Y_R`
/// for a single 512-pt complex IFFT returning `y_L = Re(w)`, `y_R = Im(w)`.
#[inline]
#[allow(clippy::too_many_arguments)]
fn convolve_dual_spectrum_pack(
    xl_re: &[f32; SPEC_LEN],
    xl_im: &[f32; SPEC_LEN],
    xr_re: &[f32; SPEC_LEN],
    xr_im: &[f32; SPEC_LEN],
    hl_re: &[f32; SPEC_LEN],
    hl_im: &[f32; SPEC_LEN],
    hr_re: &[f32; SPEC_LEN],
    hr_im: &[f32; SPEC_LEN],
    w_re: &mut [f32; FFT_N],
    w_im: &mut [f32; FFT_N],
) {
    // DC & Nyquist (real)
    w_re[0] = xl_re[0] * hl_re[0];
    w_im[0] = xr_re[0] * hr_re[0];
    let nyq = FFT_N / 2;
    w_re[nyq] = xl_re[nyq] * hl_re[nyq];
    w_im[nyq] = xr_re[nyq] * hr_re[nyq];
    for k in 1..nyq {
        let ylr = xl_re[k] * hl_re[k] - xl_im[k] * hl_im[k];
        let yli = xl_re[k] * hl_im[k] + xl_im[k] * hl_re[k];
        let yrr = xr_re[k] * hr_re[k] - xr_im[k] * hr_im[k];
        let yri = xr_re[k] * hr_im[k] + xr_im[k] * hr_re[k];
        // W[k] = Y_L[k] + j * Y_R[k] = (ylr - yri) + j*(yli + yrr)
        w_re[k] = ylr - yri;
        w_im[k] = yli + yrr;
        // W[N-k] = conj(Y_L[k]) + j * conj(Y_R[k]) = (ylr + yri) + j*(-yli + yrr)
        let nk = FFT_N - k;
        w_re[nk] = ylr + yri;
        w_im[nk] = yrr - yli;
    }
}

#[derive(Clone, Copy)]
struct RouteEval {
    size_gain: f32,
    dir: [f32; 3],
    diffuse: f32,
    extent: [f32; 2],
}

struct RouteState {
    motion: Option<Box<source_time::Motion>>,
    windows: Vec<(f64, f64)>,
    drain_seconds: f64,
    window_index: usize,
    route: Route,
    fixed_bed_dir: Option<[f32; 3]>,
    cursor: usize,
    hist: [f32; HIST_LEN],
    write_pos: usize,
    // Active & target frequency-domain HRIR spectra + canonical delays
    cur_l_re: [f32; SPEC_LEN],
    cur_l_im: [f32; SPEC_LEN],
    cur_r_re: [f32; SPEC_LEN],
    cur_r_im: [f32; SPEC_LEN],
    cur_tau_l: f32,
    cur_tau_r: f32,
    cur_diffuse: f32,
    cur_size_gain: f32,
    cur_dir: [f32; 3],
    ray_anchor: [f32; 3],
    cur_extent: [f32; 2],
    initialized: bool,
    // Preallocated scratch for target interpolation (zero audio-loop allocs)
    tgt_l_re: [f32; SPEC_LEN],
    tgt_l_im: [f32; SPEC_LEN],
    tgt_r_re: [f32; SPEC_LEN],
    tgt_r_im: [f32; SPEC_LEN],
    tmp_l_re: [f32; SPEC_LEN],
    tmp_l_im: [f32; SPEC_LEN],
    tmp_r_re: [f32; SPEC_LEN],
    tmp_r_im: [f32; SPEC_LEN],
    // Diffuse all-pass decorrelator
    diffuse_ap: DiffuseAllpass,
}

impl RouteState {
    // A hard direction cut belongs to the input sample. Give overlapping
    // filter tails independent histories and recycle a lane after its drain.
    // Long scores allocate by local overlap, not by the total jump count.
    fn append(routes: &mut Vec<Self>, source: &Route, rears: bool, seed: usize, d1: bool, dry_frames: usize) {
        let points = &source.positions;
        let cut = |i: usize| {
            let a = &points[i - 1];
            let b = &points[i];
            let span = if a.jump { a.interpolation.unwrap_or(0.) } else { a.duration };
            b.jump && b.interpolation.unwrap_or(0.) <= 0.
                && (a.xyz != b.xyz || a.spherical != b.spherical || a.zone_mask != b.zone_mask
                    || (i > 1 && b.time < a.time + span && points[i - 2].xyz != a.xyz))
        };
        if !d1 || source.bed || source.lfe || !(1..points.len()).any(cut) {
            routes.push(Self::new(source.clone(), rears, seed));
            return;
        }
        let mut template = source.clone();
        template.positions = Vec::new();
        let mut available = std::collections::VecDeque::<usize>::new();
        let drain = if points.iter().any(|p| p.diffuse > 0.) {
            MAX_DRAIN_FRAMES
        } else {
            // Conservative bound for the integer delay and the entire FFT window.
            dry_frames + FFT_N
        } as f64 / TARGET_SR;
        let mut from = 0;
        for to in (1..points.len()).filter(|&i| cut(i)).chain([points.len()]) {
            let start = points[from].time;
            let end = points.get(to).map_or(f64::INFINITY, |p| p.time);
            if end > start {
                // Intervals finish in score order. Keep a whole hop of
                // separation so a reused lane can start mid-block.
                let index = match available.front().copied() {
                    Some(old) if routes[old].windows.last().unwrap().1 + drain
                        + SUB_HOP as f64 / TARGET_SR <= start => available.pop_front().unwrap(),
                    _ => {
                        routes.push(Self::new(template.clone(), rears, seed));
                        routes.len() - 1
                    }
                };
                available.push_back(index);
                let lane = &mut routes[index];
                lane.drain_seconds = drain;
                lane.route.positions.extend_from_slice(&points[from..to]);
                lane.windows.push((start, end));
            }
            from = to;
        }
    }

    fn window(&mut self, t: f64) -> Option<(f64, f64, f64)> {
        if self.windows.is_empty() {
            let at = self.route.positions.first().map_or(t, |p| t.max(p.time));
            return Some((at, f64::NEG_INFINITY, f64::INFINITY));
        }
        let remaining = self.windows.get(self.window_index..)?;
        if t >= remaining.first()?.1 + self.drain_seconds {
            self.window_index += remaining.partition_point(|&(_, end)| t >= end + self.drain_seconds);
            self.initialized = false;
            self.hist.fill(0.);
            self.diffuse_ap.clear();
            self.cursor = usize::MAX;
        }
        let &(start, end) = self.windows.get(self.window_index)?;
        if t + (SUB_HOP - 1) as f64 / TARGET_SR + 1e-9 < start {
            return None;
        }
        Some((t.max(start).min(end - 2e-9), start, end))
    }

    fn new(route: Route, has_rears: bool, seed: usize) -> Self {
        let fixed_bed_dir = if route.bed && !route.lfe {
            bed_label_direction(&route.label, has_rears)
        } else {
            None
        };
        Self {
            motion: None,
            windows: Vec::new(),
            drain_seconds: 0.,
            window_index: 0,
            route,
            fixed_bed_dir,
            cursor: 0,
            hist: [0.0; HIST_LEN],
            write_pos: 0,
            cur_l_re: [0.0; SPEC_LEN],
            cur_l_im: [0.0; SPEC_LEN],
            cur_r_re: [0.0; SPEC_LEN],
            cur_r_im: [0.0; SPEC_LEN],
            cur_tau_l: BASE_DELAY_TARGET,
            cur_tau_r: BASE_DELAY_TARGET,
            cur_diffuse: 0.0,
            cur_size_gain: 1.0,
            cur_dir: [1.0, 0.0, 0.0],
            ray_anchor: [1., 0., 0.],
            cur_extent: [0.0; 2],
            initialized: false,
            tgt_l_re: [0.0; SPEC_LEN],
            tgt_l_im: [0.0; SPEC_LEN],
            tgt_r_re: [0.0; SPEC_LEN],
            tgt_r_im: [0.0; SPEC_LEN],
            tmp_l_re: [0.0; SPEC_LEN],
            tmp_l_im: [0.0; SPEC_LEN],
            tmp_r_re: [0.0; SPEC_LEN],
            tmp_r_im: [0.0; SPEC_LEN],
            diffuse_ap: DiffuseAllpass::new(seed),
        }
    }

    // Trace the listener bearing at the centre of the next angular hold.
    // Read authored metadata only. No additional PCM buffering or propagation delay.
    fn trace_direct(&mut self, at: f64, dir: [f32; 3]) -> [f32; 3] {
        let i = self.cursor;
        let p = &self.route.positions[i];
        let span = if p.jump {
            p.interpolation.unwrap_or(0.)
        } else {
            p.duration
        };
        let end = self
            .route
            .positions
            .get(i + 1)
            .map_or(p.time + span, |n| n.time.min(p.time + span));
        let end = self.windows.get(self.window_index).map_or(end, |w| end.min(w.1));
        let remaining = end - at;
        if i == 0 || remaining <= 1e-8 || p.zone_mask | self.route.zone_mask != 0 {
            return dir;
        }
        let hop = SUB_HOP as f64 / TARGET_SR;
        let dt = hop.min(remaining - 2e-9);
        let next = self.eval_at(at + dt).dir;
        self.cursor = i;
        let chord =
            ((dir[0] - next[0]).powi(2) + (dir[1] - next[1]).powi(2) + (dir[2] - next[2]).powi(2))
                .sqrt() as f64;
        if !(1e-7..0.05).contains(&chord) {
            return dir;
        }
        // Half the 0.01 chord refresh interval plus half the existing filter ramp.
        let lead = (0.005 * dt / chord + 0.5 * hop)
            .min(8. * hop)
            .min(remaining - 2e-9);
        let target = self.eval_at(at + lead).dir;
        self.cursor = i;
        // A straight Cartesian segment can pass through the listener between hops.
        let delta2 = (dir[0] - target[0]).powi(2)
            + (dir[1] - target[1]).powi(2)
            + (dir[2] - target[2]).powi(2);
        if delta2 > 0.05 * 0.05 { dir } else { target }
    }

    fn eval_at(&mut self, seconds: f64) -> RouteEval {
        let (xyz, _) = self.route.at_cursor(seconds, &mut self.cursor);
        let ([width, height, depth], diffuse_raw) = if self.route.positions.is_empty() {
            ([0.0, 0.0, 0.0], 0.0)
        } else {
            self.route.shape_at_cursor(seconds, &mut self.cursor)
        };
        let diffuse = diffuse_raw.clamp(0.0, 1.0) as f32;
        let pos = self.route.positions.get(self.cursor);
        let cart = pos.is_some_and(|p| p.spherical.is_none());
        let base_dir = if let Some(az) = self.route.room_bearing {
            spherical_deg_to_listener_unit(az, pos.and_then(|p| p.spherical).map_or(0.0, |s| s[1]))
        } else if cart && !self.route.bed {
            let [az, el, _] = crate::adm::room_to_polar(xyz);
            // Use the object bearing for D1, without the speaker-layout
            // remap that places both rear corners near the listener's sides.
            let az = if xyz[0].hypot(xyz[1]) > 1e-10 {
                (-xyz[0]).atan2(xyz[1]).to_degrees()
            } else {
                az
            };
            spherical_deg_to_listener_unit(az, el)
        } else if cart && let Some(bed_u) = self.fixed_bed_dir {
            bed_u
        } else {
            adm_xyz_to_listener_unit(xyz)
        };
        // Spherical width/height are full angles in degrees. Approximate room
        // sizes by their transverse projection, including the depth axis.
        let extent = if cart {
            let [front, left, up] = base_dir.map(f64::from);
            let h = front.hypot(left);
            let (c, s) = if h > 1e-6 {
                (front / h, left / h)
            } else {
                (1.0, 0.0)
            };
            [
                width * c.abs() + depth * s.abs(),
                height * h + up.abs() * (width * s.abs() + depth * c.abs()),
            ]
            .map(|v| (35.0 * v.clamp(0.0, 2.0)) as f32)
        } else {
            // Radial depth does not change direction in a far-field HRTF.
            [
                (width * 0.5).clamp(0.0, 180.0) as f32,
                (height * 0.5).clamp(0.0, 90.0) as f32,
            ]
        };
        let mask = self.route.zone_mask | pos.map_or(0, |p| p.zone_mask);
        let zoned = apply_zone_mask(base_dir, mask);
        let dir = zoned;
        let equal_axis_size = cart
            && !self.route.bed
            && mask == 0
            && width > 0.0
            && (width - height).abs() <= 1e-4
            && (width - depth).abs() <= 1e-4;
        // Preserve the production equal-axis size mapping.
        let size_gain = if equal_axis_size {
            let w = (width as f32).clamp(0.0, 1.0);
            (1.0 + 0.80 * (1.0 - (-2.0 * w).exp())).clamp(1.0, 1.75)
        } else {
            1.0
        };
        let effective_diffuse = if cart && !self.route.bed {
            0.0
        } else {
            diffuse
        };
        RouteEval {
            size_gain,
            dir,
            diffuse: effective_diffuse,
            extent,
        }
    }
}

// Reuse the bank lead-in plus the existing block alignment. The dry mix
// is buffered after rendering, so motion stays on the source clock.
const LFE_HALF: usize = 3 * SUB_HOP;
const MIX_PAD: usize = LFE_HALF - BASE_DELAY_TARGET as usize;
// The 41-60 Hz host probe measured +6.94 dB/ear; the FIR contributes -0.37 dB.
// The project trim is relative to its original -10 dB setting.
const D1_LFE_CALIBRATION_DB: f32 = 17.3;
struct AlignedLfe {
    kernel: [f32; LFE_HALF + 1],
    dry: [[f32; 2]; MIX_PAD],
    mono: [f32; SUB_HOP],
}

fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0_f64;
    let mut term = 1.0_f64;
    let y = (x * 0.5) * (x * 0.5);
    for m in 1..25 {
        term *= y / ((m * m) as f64);
        sum += term;
        if term < 1e-16 * sum {
            break;
        }
    }
    sum
}

impl AlignedLfe {
    fn new() -> Self {
        // Zero-phase Kaiser-windowed sinc (fc = 120 Hz, beta = 7.5) over +/- LFE_HALF taps:
        // matches the 20-120 Hz reference LFE passband within ~0.2 dB while pushing >= 1 kHz
        // stopband rejection below -93 dB (eliminating rectangular-truncation sidelobe leakage)
        // with zero added latency.
        const FC_HZ: f64 = 120.0;
        const KAISER_BETA: f64 = 7.5;
        let inv_i0_beta = 1.0 / bessel_i0(KAISER_BETA);
        let mut kernel = std::array::from_fn(|i| {
            let r = i as f64 / LFE_HALF as f64;
            let win = bessel_i0(KAISER_BETA * (1.0 - r * r).max(0.0).sqrt()) * inv_i0_beta;
            let sinc = if i == 0 {
                1.0
            } else {
                let x = 2.0 * FC_HZ * i as f64 / TARGET_SR;
                let arg = PI * x;
                arg.sin() / arg
            };
            (sinc * win) as f32
        });
        let dc = 2.0 * kernel.iter().sum::<f32>() - kernel[0];
        for v in &mut kernel {
            *v /= dc;
        }
        Self {
            kernel,
            dry: [[0.0; 2]; MIX_PAD],
            mono: [0.0; SUB_HOP],
        }
    }

    fn add(&mut self, hist: &[f32; HIST_LEN], start: usize, gain: f32) {
        let mask = HIST_LEN - 1;
        for (f, sample) in self.mono.iter_mut().enumerate() {
            let c = start + f + HIST_LEN - MIX_PAD;
            let mut sum = self.kernel[0] * hist[c & mask];
            for i in 1..=LFE_HALF {
                sum += self.kernel[i] * (hist[(c - i) & mask] + hist[(c + i) & mask]);
            }
            *sample += gain * sum;
        }
    }
}

pub struct Renderer {
    workers: Vec<parallel::Worker>,
    direct_rays: bool,
    input_channels: usize,
    hrtf: Arc<PreparedHrtf>,
    lfe_gain_linear: f32,
    aligned_lfe: Option<Box<AlignedLfe>>,
    routes: Vec<RouteState>,
    // Fixed-hop staging FIFOs for exact bit-for-bit block-size / partition invariance (zero allocs)
    in_fifo: Vec<f32>,
    in_fill: usize,
    out_fifo: [f32; SUB_HOP * 2],
    out_read: usize,
    origin_sec: Option<f64>,
    drained: bool,
    subblocks_run: u64,
    // Preallocated overlap-save FFT scratch buffers (zero allocation inside `process_into`)
    fft_re: [f32; FFT_N],
    fft_im: [f32; FFT_N],
    fft_re2: [f32; FFT_N],
    fft_im2: [f32; FFT_N],
    xl_re: [f32; SPEC_LEN],
    xl_im: [f32; SPEC_LEN],
    xr_re: [f32; SPEC_LEN],
    xr_im: [f32; SPEC_LEN],
    sub_l: [f32; SUB_HOP],
    sub_r: [f32; SUB_HOP],
}

impl Renderer {
    pub fn new(scene: &AdmScene, settings: &Settings) -> Result<Self> {
        Self::build(scene, settings, false)
    }

    /// Producer-thread renderer for dense scenes. Uses the same arithmetic
    /// and latency. The caller waits for the current hop, so keep this
    /// instance off the hardware callback.
    pub fn new_parallel(scene: &AdmScene, settings: &Settings) -> Result<Self> {
        Self::build(scene, settings, true)
    }

    fn build(scene: &AdmScene, settings: &Settings, parallel: bool) -> Result<Self> {
        ensure!(scene.channels > 0, "ADM 场景输入声道数为 0");
        ensure!(scene.sample_rate == 48000, "expected 48 kHz PCM");
        for route in &scene.routes {
            ensure!(route.channel < scene.channels, "invalid channel index");
            ensure!(!route.positions.is_empty(), "missing position");
            ensure!(
                route.positions.windows(2).all(|w| w[0].time <= w[1].time),
                "unordered positions"
            );
        }
        let hrtf = builtin_d1()?;
        let has_rears = scene.routes.iter().any(|r| {
            r.bed
                && matches!(
                    r.label.trim().to_ascii_lowercase().as_str(),
                    "lrs" | "rrs" | "lb" | "rb" | "bl" | "br"
                        | "m+135" | "m-135" | "m+150" | "m-150"
                )
        });
        let aligned_lfe = scene
            .routes
            .iter()
            .any(|r| r.lfe)
            .then(|| Box::new(AlignedLfe::new()));
        let lfe_db = -10.0_f32;
        let calibration = if aligned_lfe.is_some() {
            D1_LFE_CALIBRATION_DB
        } else {
            0.0
        };
        let lfe_gain_linear = 10.0_f32.powf((lfe_db + calibration) / 20.0);
        let mut routes = Vec::with_capacity(scene.routes.len());
        for (i, r) in scene.routes.iter().enumerate() {
            if r.channel < scene.channels {
                let begin = routes.len();
                RouteState::append(&mut routes, r, has_rears, i, true, hrtf.min_drain);
                if settings.d1_direct_rays
                    && routes.len() == begin + 1 && routes[begin].windows.is_empty()
                {
                    routes[begin].motion = source_time::Motion::for_route(r);
                }
            }
        }
        let make = |routes, aligned_lfe| Self {
            workers: Vec::new(),
            direct_rays: settings.d1_direct_rays,
            input_channels: scene.channels,
            hrtf: hrtf.clone(),
            lfe_gain_linear,
            aligned_lfe,
            routes,
            in_fifo: vec![0.0_f32; SUB_HOP * scene.channels],
            in_fill: 0,
            out_fifo: [0.0; SUB_HOP * 2],
            out_read: 0,
            origin_sec: None,
            drained: false,
            subblocks_run: 0,
            fft_re: [0.0; FFT_N],
            fft_im: [0.0; FFT_N],
            fft_re2: [0.0; FFT_N],
            fft_im2: [0.0; FFT_N],
            xl_re: [0.0; SPEC_LEN],
            xl_im: [0.0; SPEC_LEN],
            xr_re: [0.0; SPEC_LEN],
            xr_im: [0.0; SPEC_LEN],
            sub_l: [0.0; SUB_HOP],
            sub_r: [0.0; SUB_HOP],
        };
        let mut renderer = make(routes, aligned_lfe);
        if parallel
            && scene.routes.iter().filter(|r| !r.lfe).count() >= 64
        {
            parallel::configure(&mut renderer, || make(Vec::new(), None));
        }
        Ok(renderer)
    }

    /// DSP lanes including the caller. One means the serial path is active.
    pub fn processing_lanes(&self) -> usize {
        self.workers.len() + 1
    }

    pub fn input_channels(&self) -> usize {
        self.input_channels
    }

    pub fn channels(&self) -> usize {
        2
    }

    pub fn delay(&self) -> usize {
        self.hrtf.render_latency + SUB_HOP + self.aligned_lfe.as_ref().map_or(0, |_| MIX_PAD)
    }

    pub fn process_into(
        &mut self,
        samples: &[f32],
        seconds: f64,
        out: &mut [f32],
    ) -> Result<usize> {
        ensure!(
            samples.len() % self.input_channels == 0,
            "输入交错采样数不是声道数的整数倍"
        );
        let total_frames = samples.len() / self.input_channels;
        ensure!(out.len() >= total_frames * 2, "输出双耳缓冲区容量不足");
        if total_frames == 0 {
            return Ok(0);
        }
        ensure!(!self.drained, "双耳渲染器已结束");
        if self.origin_sec.is_none() {
            self.origin_sec = Some(seconds);
        }
        let in_ch = self.input_channels;
        let mut produced = 0usize;
        let mut consumed = 0usize;
        while consumed < total_frames {
            let space = SUB_HOP - self.in_fill;
            let take = (total_frames - consumed).min(space);
            // Copy `take` input frames into staging FIFO and emit `take` staged output frames
            let dst_off = self.in_fill * in_ch;
            let src_off = consumed * in_ch;
            self.in_fifo[dst_off..dst_off + take * in_ch]
                .copy_from_slice(&samples[src_off..src_off + take * in_ch]);
            let out_src = self.out_read * 2;
            let out_dst = produced * 2;
            out[out_dst..out_dst + take * 2]
                .copy_from_slice(&self.out_fifo[out_src..out_src + take * 2]);
            self.in_fill += take;
            self.out_read += take;
            consumed += take;
            produced += take;

            if self.in_fill == SUB_HOP {
                if let Err(e) = self.run_full_subblock() {
                    self.drained = true;
                    return Err(e);
                }
            }
        }
        Ok(produced * 2)
    }

    fn run_full_subblock(&mut self) -> Result<()> {
        let sub_sec = self.origin_sec.unwrap_or(0.0)
            + (self.subblocks_run as f64 * SUB_HOP as f64) / TARGET_SR;
        self.sub_l.fill(0.0);
        self.sub_r.fill(0.0);

        for worker in &self.workers {
            worker.submit(&self.in_fifo, sub_sec)?;
        }
        for route_idx in 0..self.routes.len() {
            self.render_route_subblock(route_idx, sub_sec);
        }
        for worker in &self.workers {
            worker.mix(&mut self.sub_l, &mut self.sub_r)?;
        }
        if let Some(lfe) = &mut self.aligned_lfe {
            let offset = self.subblocks_run as usize * SUB_HOP % MIX_PAD;
            for f in 0..SUB_HOP {
                let dry = &mut lfe.dry[(offset + f) % MIX_PAD];
                let [l, r] = std::mem::replace(dry, [self.sub_l[f], self.sub_r[f]]);
                self.sub_l[f] = l + lfe.mono[f];
                self.sub_r[f] = r + lfe.mono[f];
            }
            lfe.mono.fill(0.0);
        }
        for f in 0..SUB_HOP {
            self.out_fifo[f * 2] = self.sub_l[f];
            self.out_fifo[f * 2 + 1] = self.sub_r[f];
        }
        self.in_fill = 0;
        self.out_read = 0;
        self.subblocks_run += 1;
        Ok(())
    }

    pub fn tail(&mut self) -> Result<Vec<f32>> {
        if self.drained || self.origin_sec.is_none() {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity((MIN_DRAIN_FRAMES + SUB_HOP) * 2);
        let silence = vec![0.0_f32; SUB_HOP * self.input_channels];
        let mut block = vec![0.0_f32; SUB_HOP * 2];
        let mut drained = 0usize;
        let mut min_drain = (MIN_DRAIN_FRAMES + SUB_HOP).max(self.hrtf.min_drain);
        if self.aligned_lfe.is_some() {
            min_drain = (min_drain + MIX_PAD)
                .max(self.hrtf.direct_delay + MIX_PAD + LFE_HALF + 2 * SUB_HOP);
        }
        while drained < MAX_DRAIN_FRAMES {
            let cur_sec = self.origin_sec.unwrap_or(0.0)
                + ((self.subblocks_run * SUB_HOP as u64 + self.in_fill as u64) as f64) / TARGET_SR;
            let used = self.process_into(&silence, cur_sec, &mut block)?;
            let peak = block[..used]
                .iter()
                .fold(0.0_f32, |acc, &v| acc.max(v.abs()));
            out.extend_from_slice(&block[..used]);
            drained += SUB_HOP;
            if drained >= min_drain && peak < DRAIN_SILENCE_EPS {
                break;
            }
        }
        let total_frames = out.len() / 2;
        if total_frames >= TAIL_FADE_FRAMES {
            let start = total_frames - TAIL_FADE_FRAMES;
            for f in 0..TAIL_FADE_FRAMES {
                let w =
                    0.5 * (1.0 + (PI * (f as f64 + 1.0) / TAIL_FADE_FRAMES as f64).cos()) as f32;
                out[(start + f) * 2] *= w;
                out[(start + f) * 2 + 1] *= w;
            }
        }
        self.drained = true;
        Ok(out)
    }

    fn render_route_subblock(&mut self, route_idx: usize, sub_sec: f64) {
        let chunk_n = SUB_HOP;
        let in_ch = self.input_channels;
        let lfe_gain = self.lfe_gain_linear;
        let direct_delay = self.hrtf.direct_delay;

        let rs = &mut self.routes[route_idx];
        let ch = rs.route.channel;
        let is_lfe = rs.route.lfe;

        // Gate input before filtering.
        let Some((at, start, end)) = rs.window(sub_sec) else { return };
        let mut eval = rs.eval_at(at);
        let mut gain_cursor = rs.cursor;
        let start_wp = rs.write_pos;
        for f in 0..chunk_n {
            // Gate the source before filtering, never the delayed output or filter tail.
            let t = sub_sec + f as f64 / TARGET_SR;
            let gain = if t + 1e-9 >= start && t + 1e-9 < end {
                rs.route.gain_at_cursor(t, &mut gain_cursor)
            } else { 0. };
            let x = self.in_fifo[f * in_ch + ch] * gain as f32;
            rs.write_pos = (rs.write_pos + 1) & (HIST_LEN - 1);
            rs.hist[rs.write_pos] = x;
        }

        // Dedicated LFE path: latency-matched dual-mono coherent output, zero HRTF/ITD coloration.
        if is_lfe {
            self.aligned_lfe.as_mut().unwrap().add(
                &rs.hist,
                start_wp + 1 + HIST_LEN - direct_delay,
                lfe_gain,
            );
            return;
        }
        // Check if direction/extent changed significantly -> recompute target HRIR only when needed!
        if let Some(mut motion) = rs.motion.take() {
            motion.render(rs, &self.hrtf, sub_sec, eval.dir, [&mut self.sub_l, &mut self.sub_r]);
            rs.motion = Some(motion);
            return;
        }
        let trace = self.direct_rays && !rs.route.bed && rs.route.positions.len() > 1;
        let anchor = if trace { rs.ray_anchor } else { rs.cur_dir };
        let dir_dot = anchor[0] * eval.dir[0] + anchor[1] * eval.dir[1] + anchor[2] * eval.dir[2];
        let settled = trace && rs.cur_dir != eval.dir && {
            let p = &rs.route.positions[rs.cursor];
            at >= p.time
                + if p.jump {
                    p.interpolation.unwrap_or(0.)
                } else {
                    p.duration
                }
        };
        let need_new_filter = !rs.initialized
            || settled
            || dir_dot < 0.999_95
            || rs.cur_extent != eval.extent
            || (rs.cur_size_gain - eval.size_gain).abs() > 1e-4;

        let (tgt_tau_l, tgt_tau_r) = if need_new_filter {
            if trace {
                rs.ray_anchor = eval.dir;
                eval.dir = rs.trace_direct(at, eval.dir);
            }
            let (mut tl, mut tr, mut residual) = self.hrtf.eval_direction_spec(
                eval.dir,
                &mut rs.tgt_l_re,
                &mut rs.tgt_l_im,
                &mut rs.tgt_r_re,
                &mut rs.tgt_r_im,
            );
            for (axis, degrees) in eval.extent.into_iter().enumerate() {
                if degrees <= 0.0 {
                    continue;
                }
                let az = eval.dir[1].atan2(eval.dir[0]);
                let el = eval.dir[2].clamp(-1.0, 1.0).asin();
                let offset = |delta: f32| {
                    let (a, e) = if axis == 0 {
                        (az + delta, el)
                    } else {
                        (az, el + delta)
                    };
                    [e.cos() * a.cos(), e.cos() * a.sin(), e.sin()]
                };
                let u_p = offset(degrees.to_radians());
                let u_m = offset(-degrees.to_radians());
                let w_side = 0.25 * (degrees / 35.0).min(1.0);
                let w_center = 1.0 - 2.0 * w_side;
                // Track power-weighted magnitudes so angular spread never causes HF comb-filter darkening.
                let mut pow_l = [0.0_f32; SPEC_LEN];
                let mut pow_r = [0.0_f32; SPEC_LEN];
                for b in 0..SPEC_LEN {
                    pow_l[b] = w_center
                        * (rs.tgt_l_re[b] * rs.tgt_l_re[b] + rs.tgt_l_im[b] * rs.tgt_l_im[b]);
                    pow_r[b] = w_center
                        * (rs.tgt_r_re[b] * rs.tgt_r_re[b] + rs.tgt_r_im[b] * rs.tgt_r_im[b]);
                    rs.tgt_l_re[b] *= w_center;
                    rs.tgt_l_im[b] *= w_center;
                    rs.tgt_r_re[b] *= w_center;
                    rs.tgt_r_im[b] *= w_center;
                }
                tl *= w_center;
                tr *= w_center;
                residual = residual.map(|v| v * w_center);
                for u_s in [u_p, u_m] {
                    let (sl, sr, side) = self.hrtf.eval_direction_spec(
                        u_s,
                        &mut rs.tmp_l_re,
                        &mut rs.tmp_l_im,
                        &mut rs.tmp_r_re,
                        &mut rs.tmp_r_im,
                    );
                    for b in 0..SPEC_LEN {
                        pow_l[b] += w_side
                            * (rs.tmp_l_re[b] * rs.tmp_l_re[b] + rs.tmp_l_im[b] * rs.tmp_l_im[b]);
                        pow_r[b] += w_side
                            * (rs.tmp_r_re[b] * rs.tmp_r_re[b] + rs.tmp_r_im[b] * rs.tmp_r_im[b]);
                        rs.tgt_l_re[b] += w_side * rs.tmp_l_re[b];
                        rs.tgt_l_im[b] += w_side * rs.tmp_l_im[b];
                        rs.tgt_r_re[b] += w_side * rs.tmp_r_re[b];
                        rs.tgt_r_im[b] += w_side * rs.tmp_r_im[b];
                    }
                    tl += w_side * sl;
                    tr += w_side * sr;
                    residual[0] += w_side * side[0];
                    residual[1] += w_side * side[1];
                }
                for b in 0..SPEC_LEN {
                    let amp_l =
                        (rs.tgt_l_re[b] * rs.tgt_l_re[b] + rs.tgt_l_im[b] * rs.tgt_l_im[b]).sqrt();
                    let sl = (pow_l[b].sqrt() / amp_l.max(1e-15)).min(4.0);
                    rs.tgt_l_re[b] *= sl;
                    rs.tgt_l_im[b] *= sl;
                    let amp_r =
                        (rs.tgt_r_re[b] * rs.tgt_r_re[b] + rs.tgt_r_im[b] * rs.tgt_r_im[b]).sqrt();
                    let sr = (pow_r[b].sqrt() / amp_r.max(1e-15)).min(4.0);
                    rs.tgt_r_re[b] *= sr;
                    rs.tgt_r_im[b] *= sr;
                }
            }
            if (eval.size_gain - 1.0).abs() > 1e-4 {
                let sg = eval.size_gain;
                for b in 0..SPEC_LEN {
                    rs.tgt_l_re[b] *= sg;
                    rs.tgt_l_im[b] *= sg;
                    rs.tgt_r_re[b] *= sg;
                    rs.tgt_r_im[b] *= sg;
                }
            }
            finalize_delays(rs, tl, tr, residual, eval.dir, direct_delay, None)
        } else {
            (rs.cur_tau_l, rs.cur_tau_r)
        };

        if !rs.initialized {
            rs.cur_l_re = rs.tgt_l_re;
            rs.cur_l_im = rs.tgt_l_im;
            rs.cur_r_re = rs.tgt_r_re;
            rs.cur_r_im = rs.tgt_r_im;
            rs.cur_tau_l = tgt_tau_l;
            rs.cur_tau_r = tgt_tau_r;
            rs.cur_diffuse = eval.diffuse;
            rs.cur_size_gain = eval.size_gain;
            rs.cur_dir = eval.dir;
            rs.cur_extent = eval.extent;
            rs.initialized = true;
        }

        let stationary = !need_new_filter
            && (rs.cur_diffuse == 0.) == (eval.diffuse == 0.) && (rs.cur_diffuse - eval.diffuse).abs() < 1e-5;

        let newest_wp = rs.write_pos;
        let valid_start = FFT_N - chunk_n;

        // Dual-ear packed 512-pt overlap-save FFT for `cur`:
        // Re = delayed_L, Im = delayed_R -> 1 forward FFT + 1 inverse FFT for BOTH ears!
        fill_int_delay_block(&rs.hist, newest_wp, rs.cur_tau_l, &mut self.fft_re);
        fill_int_delay_block(&rs.hist, newest_wp, rs.cur_tau_r, &mut self.fft_im);
        fft_in_place(&mut self.fft_re, &mut self.fft_im, false);
        unpack_dual_real_spectrum(
            &self.fft_re,
            &self.fft_im,
            &mut self.xl_re,
            &mut self.xl_im,
            &mut self.xr_re,
            &mut self.xr_im,
        );
        convolve_dual_spectrum_pack(
            &self.xl_re,
            &self.xl_im,
            &self.xr_re,
            &self.xr_im,
            &rs.cur_l_re,
            &rs.cur_l_im,
            &rs.cur_r_re,
            &rs.cur_r_im,
            &mut self.fft_re,
            &mut self.fft_im,
        );
        fft_in_place(&mut self.fft_re, &mut self.fft_im, true);

        if stationary {
            let diff_frac = (0.35 * eval.diffuse).clamp(0.0, 0.35);
            let dir_w = (1.0 - diff_frac).sqrt();
            let diff_w = diff_frac.sqrt();
            for f in 0..chunk_n {
                let mut yl = self.fft_re[valid_start + f] * dir_w;
                let mut yr = self.fft_im[valid_start + f] * dir_w;
                if diff_w > 1e-6 {
                    let wp = (start_wp + 1 + f + HIST_LEN - direct_delay) & (HIST_LEN - 1);
                    let (dl, dr) = rs.diffuse_ap.process_stereo(rs.hist[wp]);
                    yl += dl * diff_w;
                    yr += dr * diff_w;
                }
                self.sub_l[f] += yl;
                self.sub_r[f] += yr;
            }
        } else {
            // Reuse input spectrum if integer delay did not step; otherwise recompute dual-ear FFT
            let delay_moved =
                (tgt_tau_l - rs.cur_tau_l).abs() > 0.5 || (tgt_tau_r - rs.cur_tau_r).abs() > 0.5;
            if delay_moved {
                fill_int_delay_block(&rs.hist, newest_wp, tgt_tau_l, &mut self.fft_re2);
                fill_int_delay_block(&rs.hist, newest_wp, tgt_tau_r, &mut self.fft_im2);
                fft_in_place(&mut self.fft_re2, &mut self.fft_im2, false);
                unpack_dual_real_spectrum(
                    &self.fft_re2,
                    &self.fft_im2,
                    &mut self.xl_re,
                    &mut self.xl_im,
                    &mut self.xr_re,
                    &mut self.xr_im,
                );
            }
            let (hl_re, hl_im, hr_re, hr_im) = if need_new_filter {
                (&rs.tgt_l_re, &rs.tgt_l_im, &rs.tgt_r_re, &rs.tgt_r_im)
            } else {
                (&rs.cur_l_re, &rs.cur_l_im, &rs.cur_r_re, &rs.cur_r_im)
            };
            convolve_dual_spectrum_pack(
                &self.xl_re,
                &self.xl_im,
                &self.xr_re,
                &self.xr_im,
                hl_re,
                hl_im,
                hr_re,
                hr_im,
                &mut self.fft_re2,
                &mut self.fft_im2,
            );
            fft_in_place(&mut self.fft_re2, &mut self.fft_im2, true);

            let old_df = (0.35 * rs.cur_diffuse).clamp(0.0, 0.35);
            let new_df = (0.35 * eval.diffuse).clamp(0.0, 0.35);
            let old_dir_w = (1.0 - old_df).sqrt();
            let new_dir_w = (1.0 - new_df).sqrt();
            let old_diff_w = old_df.sqrt();
            let new_diff_w = new_df.sqrt();
            let inv_n = 1.0 / chunk_n as f32;
            for f in 0..chunk_n {
                let w = (f + 1) as f32 * inv_n;
                let w0 = 1.0 - w;
                let idx = valid_start + f;
                let mut yl = self.fft_re[idx] * old_dir_w * w0 + self.fft_re2[idx] * new_dir_w * w;
                let mut yr = self.fft_im[idx] * old_dir_w * w0 + self.fft_im2[idx] * new_dir_w * w;
                let dw = old_diff_w * w0 + new_diff_w * w;
                if dw > 1e-6 {
                    let wp = (start_wp + 1 + f + HIST_LEN - direct_delay) & (HIST_LEN - 1);
                    let (dl, dr) = rs.diffuse_ap.process_stereo(rs.hist[wp]);
                    yl += dl * dw;
                    yr += dr * dw;
                }
                self.sub_l[f] += yl;
                self.sub_r[f] += yr;
            }
            if need_new_filter {
                rs.cur_l_re = rs.tgt_l_re;
                rs.cur_l_im = rs.tgt_l_im;
                rs.cur_r_re = rs.tgt_r_re;
                rs.cur_r_im = rs.tgt_r_im;
                rs.cur_tau_l = tgt_tau_l;
                rs.cur_tau_r = tgt_tau_r;
                rs.cur_dir = eval.dir;
                rs.cur_extent = eval.extent;
                rs.cur_size_gain = eval.size_gain;
            }
            if rs.cur_diffuse > 0. && eval.diffuse == 0. {
                rs.diffuse_ap.clear();
            }
            rs.cur_diffuse = eval.diffuse;
        }
    }
}

#[cfg(test)]
#[test]
fn direct_ray_tracks_authored_arc_without_preempting_jump() {
    use crate::adm::{Position, polar};
    let hop = SUB_HOP as f64 / TARGET_SR;
    let position = |time: f64, duration: f64, az: f64, jump: bool| Position {
        time,
        duration,
        xyz: polar(-az, 0.),
        spherical: Some([az, 0., 1.]),
        gain: 1.,
        jump,
        ..Default::default()
    };
    let scene = AdmScene {
        sample_rate: 48000,
        frames: 48000,
        channels: 1,
        routes: vec![Route {
            positions: vec![
                position(0., hop, 170., true),
                position(hop, 300. * hop, -170., false),
                position(301. * hop, 0.1, 60., true),
            ],
            ..Default::default()
        }],
    };
    let measure = |enabled| {
        let mut r = Renderer::new(
            &scene,
            &Settings {
                d1_direct_rays: enabled,
            },
        )
        .unwrap();
        let mut sum = 0.;
        for i in 0..302 {
            let old = r.routes[0].cur_dir;
            r.process_into(&[0.01; SUB_HOP], i as f64 * hop, &mut [0.; SUB_HOP * 2])
                .unwrap();
            let new = r.routes[usize::from(i == 301)].cur_dir;
            if i == 301 {
                // The old tail still faces rear as the new input turns left.
                assert!(r.routes[0].cur_dir[0] < -0.98);
                assert!((new[1] - 0.8660254).abs() < 1e-5);
            } else if i > 0 {
                assert!(new[0] < -0.98);
                let angle = ((old[1] + new[1]) as f64)
                    .atan2((old[0] + new[0]) as f64)
                    .to_degrees();
                let expected = 170. + 20. * (i as f64 - 0.5) / 300.;
                sum += ((angle - expected + 180.).rem_euclid(360.) - 180.).powi(2);
            }
        }
        (sum / 300.).sqrt()
    };
    let (d1, ray) = (measure(false), measure(true));
    println!("Control midpoint angular RMS degrees d1={d1} r3={ray}");
    assert!(ray < d1);
}

#[cfg(test)]
#[test]
fn ray_crossing_does_not_predict_through_the_listener() {
    let mut rs = RouteState::new(
        Route {
            positions: [0.5, -0.5]
                .into_iter()
                .enumerate()
                .map(|(i, y)| crate::adm::Position {
                    time: i as f64,
                    duration: 1.,
                    gain: 1.,
                    xyz: [1e-6, y, 0.],
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        },
        false,
        0,
    );
    let dir = rs.eval_at(1.49).dir;
    let forecast = rs.trace_direct(1.49, dir);
    assert!(
        dir[0] > 0.99 && forecast[0] > 0.99,
        "{dir:?} -> {forecast:?}"
    );
}

