//! Internal decoder for the embedded D1 bank only.
use anyhow::{Result, ensure};
pub const TARGET_SR: f64 = 48_000.0;
pub const BANK_TAPS: usize = 256;
pub const BANK_MAGIC: &[u8; 8] = b"SVHRTF02";
/// Canonical measured HRIR bank with single-accounting per-ear delays and raw ILD/notches intact.
#[derive(Clone, Debug)]
pub struct CanonicalHrtfBank {
    pub name: String,
    pub source_sha256: String,
    pub sample_rate: f64,
    pub taps: usize,
    /// Unit direction vectors in listener frame (`+X Front, +Y Left, +Z Up`).
    pub dirs: Vec<[f32; 3]>,
    /// Extra delay in 48 kHz samples (`Data.Delay`).
    pub delay_l: Vec<f32>,
    pub delay_r: Vec<f32>,
    /// Minimum delay across the bank so runtime delay line subtracts a constant baseline cleanly.
    pub min_delay: f32,
    /// Single global scalar applied to the entire bank (preserves all ILD & directional ratios).
    pub global_gain: f32,
    /// Time-aligned left/right kernels (`len = M * taps`), preserving exact measured pinna notches & ILD.
    pub hrir_l: Vec<f32>,
    pub hrir_r: Vec<f32>,
}

impl CanonicalHrtfBank {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() >= 36 && &bytes[..8] == BANK_MAGIC,
            "无效的 SVHRTF02 资产头"
        );
        let mut pos = 8usize;
        let read_u32 = |p: &mut usize| -> Result<u32> {
            ensure!(*p + 4 <= bytes.len(), "SVHRTF02 截断");
            let v = u32::from_le_bytes(bytes[*p..*p + 4].try_into().unwrap());
            *p += 4;
            Ok(v)
        };
        let read_f32 = |p: &mut usize| -> Result<f32> { Ok(f32::from_bits(read_u32(p)?)) };
        let m = read_u32(&mut pos)? as usize;
        let taps = read_u32(&mut pos)? as usize;
        let sample_rate = read_f32(&mut pos)? as f64;
        let min_delay = read_f32(&mut pos)?;
        let global_gain = read_f32(&mut pos)?;
        let name_len = read_u32(&mut pos)? as usize;
        let sha_len = read_u32(&mut pos)? as usize;
        ensure!(m >= 4 && taps >= 16 && taps <= 1024, "SVHRTF02 维度越界");
        ensure!(
            pos + name_len + sha_len <= bytes.len(),
            "SVHRTF02 字符串越界"
        );
        let name = std::str::from_utf8(&bytes[pos..pos + name_len])?.to_string();
        pos += name_len;
        let source_sha256 = std::str::from_utf8(&bytes[pos..pos + sha_len])?.to_string();
        pos += sha_len;

        let expected = m * (3 + 1 + 1 + 2 * taps) * 4;
        ensure!(pos + expected == bytes.len(), "SVHRTF02 负载长度不匹配");

        let mut dirs = Vec::with_capacity(m);
        for _ in 0..m {
            let x = read_f32(&mut pos)?;
            let y = read_f32(&mut pos)?;
            let z = read_f32(&mut pos)?;
            ensure!(
                x.is_finite() && y.is_finite() && z.is_finite(),
                "SVHRTF02 含无效方向向量"
            );
            dirs.push([x, y, z]);
        }
        let mut read_vec = |count: usize| -> Result<Vec<f32>> {
            let mut v = Vec::with_capacity(count);
            for _ in 0..count {
                let x = read_f32(&mut pos)?;
                ensure!(x.is_finite(), "SVHRTF02 含非有限浮点值");
                v.push(x);
            }
            Ok(v)
        };
        let delay_l = read_vec(m)?;
        let delay_r = read_vec(m)?;
        let hrir_l = read_vec(m * taps)?;
        let hrir_r = read_vec(m * taps)?;
        Ok(Self {
            name,
            source_sha256,
            sample_rate,
            taps,
            dirs,
            delay_l,
            delay_r,
            min_delay,
            global_gain,
            hrir_l,
            hrir_r,
        })
    }
}
