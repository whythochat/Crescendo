//! AI vocal removal via neural stem separation (UVR MDX-Net, run with ONNX
//! Runtime). Phase cancellation can't remove vocals from wide/stereo mixes;
//! this separates the instrumental spectrally, ignoring where the vocal sits in
//! the stereo field.
//!
//! The model, STFT/ISTFT, and chunking mirror UVR's MDX-Net pipeline
//! (`seanghay/uvr-mdx-infer`): 44.1 kHz, n_fft 6144, hop 1024, a stereo complex
//! spectrogram packed as 4 channels `[L_re, L_im, R_re, R_im]` (first `dim_f`
//! bins) in, the instrumental spectrogram out. Separation is offline
//! (seconds→a minute per track) and the result is cached.

use anyhow::{anyhow, Context, Result};
use directories::ProjectDirs;
use ort::session::Session;
use ort::value::Tensor;
use rustfft::{num_complex::Complex, Fft, FftPlanner};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The model runs at 44.1 kHz.
pub const MODEL_SR: usize = 44100;
const N_FFT: usize = 6144;
const HOP: usize = 1024;
const MODEL_FILE: &str = "UVR-MDX-NET-Inst_HQ_3.onnx";
const MODEL_URL: &str =
    "https://huggingface.co/seanghay/uvr_models/resolve/main/UVR-MDX-NET-Inst_HQ_3.onnx";

/// Where the downloaded model lives (`…/Crescendo/models/…onnx`).
pub fn model_path() -> Option<PathBuf> {
    let dirs = ProjectDirs::from("com", "Crescendo", "Crescendo")?;
    Some(dirs.data_dir().join("models").join(MODEL_FILE))
}

// --- on-disk stem cache -----------------------------------------------------
//
// Separated stems are cached so a song is only separated once, ever. Both stems
// are stored 16-bit in one file (`CRS1` magic + frame count + interleaved
// instrumental then vocals), keyed by the source path + its mtime.

const STEMS_MAGIC: &[u8; 4] = b"CRS1";

fn cache_key(track: &Path) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    track.to_string_lossy().hash(&mut h);
    if let Ok(mtime) = std::fs::metadata(track).and_then(|m| m.modified()) {
        if let Ok(d) = mtime.duration_since(std::time::UNIX_EPOCH) {
            d.as_secs().hash(&mut h);
        }
    }
    h.finish()
}

fn stems_cache_path(track: &Path) -> Option<PathBuf> {
    let dirs = ProjectDirs::from("com", "Crescendo", "Crescendo")?;
    Some(
        dirs.data_dir()
            .join("cache")
            .join(format!("{:016x}.stems", cache_key(track))),
    )
}

/// Load cached stems (instrumental, vocals) for a track, if present.
pub fn load_stems(track: &Path) -> Option<(Vec<f32>, Vec<f32>)> {
    let path = stems_cache_path(track)?;
    let bytes = std::fs::read(&path).ok()?;
    if bytes.len() < 8 || &bytes[..4] != STEMS_MAGIC {
        return None;
    }
    let n = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    let samples = n * 2; // stereo
    let need = 8 + samples * 2 * 2; // two stems, i16
    if bytes.len() < need {
        return None;
    }
    let read_stem = |off: usize| -> Vec<f32> {
        (0..samples)
            .map(|i| {
                let b = off + i * 2;
                i16::from_le_bytes([bytes[b], bytes[b + 1]]) as f32 / 32767.0
            })
            .collect()
    };
    let inst = read_stem(8);
    let voc = read_stem(8 + samples * 2);
    Some((inst, voc))
}

/// Cache separated stems for a track (best effort; errors are ignored).
pub fn save_stems(track: &Path, inst: &[f32], voc: &[f32]) {
    let Some(path) = stems_cache_path(track) else {
        return;
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let n = (inst.len() / 2) as u32;
    let mut out = Vec::with_capacity(8 + inst.len() * 2 + voc.len() * 2);
    out.extend_from_slice(STEMS_MAGIC);
    out.extend_from_slice(&n.to_le_bytes());
    for stem in [inst, voc] {
        for &s in stem {
            let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    std::fs::write(&path, out).ok();
}

/// Download the model if it isn't already on disk. `progress(done, total)` is
/// called periodically (total is 0 if unknown). Downloads to a temp file and
/// renames on success so a partial download can't be mistaken for a good one.
pub fn ensure_model(mut progress: impl FnMut(u64, u64)) -> Result<PathBuf> {
    let path = model_path().context("no data directory for the model")?;
    if path.is_file() {
        return Ok(path);
    }
    std::fs::create_dir_all(path.parent().unwrap()).ok();
    let tmp = path.with_extension("onnx.part");

    let resp = ureq::get(MODEL_URL)
        .call()
        .map_err(|e| anyhow!("model download failed: {e}"))?;
    let total: u64 = resp
        .header("Content-Length")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let mut reader = resp.into_reader();
    let mut file = std::fs::File::create(&tmp)?;
    let mut buf = [0u8; 65536];
    let mut done: u64 = 0;
    use std::io::{Read, Write};
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        done += n as u64;
        progress(done, total);
    }
    file.flush()?;
    drop(file);
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

/// A loaded MDX-Net separator. Not `Sync` (ort `Session::run` needs `&mut`), so
/// it lives on a single background worker thread.
pub struct Separator {
    session: Session,
    input_name: String,
    output_name: String,
    dim_f: usize,
    dim_t: usize,
    // Precomputed forward/inverse FFTs and the analysis window.
    fwd: Arc<dyn Fft<f32>>,
    inv: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
}

impl Separator {
    pub fn load(model_path: &Path) -> Result<Self> {
        let session = Session::builder()
            .map_err(|e| anyhow!("ort init: {e}"))?
            .with_intra_threads(num_cpus().max(1))
            .map_err(|e| anyhow!("ort threads: {e}"))?
            .commit_from_file(model_path)
            .map_err(|e| anyhow!("load model: {e}"))?;

        let in_outlet = &session.inputs()[0];
        let input_name = in_outlet.name().to_string();
        let shape = in_outlet
            .dtype()
            .tensor_shape()
            .context("model input is not a tensor")?;
        // Expected [1, 4, dim_f, dim_t].
        let dim_f = shape[2] as usize;
        let dim_t = shape[3] as usize;
        let output_name = session.outputs()[0].name().to_string();

        let mut planner = FftPlanner::<f32>::new();
        let fwd = planner.plan_fft_forward(N_FFT);
        let inv = planner.plan_fft_inverse(N_FFT);
        let window: Vec<f32> = (0..N_FFT)
            .map(|n| 0.5 * (1.0 - (std::f32::consts::TAU * n as f32 / N_FFT as f32).cos()))
            .collect();

        Ok(Self {
            session,
            input_name,
            output_name,
            dim_f,
            dim_t,
            fwd,
            inv,
            window,
        })
    }

    fn chunk_size(&self) -> usize {
        HOP * (self.dim_t - 1)
    }

    /// Separate the instrumental from an interleaved-stereo 44.1 kHz buffer.
    /// Returns interleaved stereo at 44.1 kHz, same length as the input.
    pub fn separate(&mut self, stereo: &[f32], mut progress: impl FnMut(f32)) -> Result<Vec<f32>> {
        let n = stereo.len() / 2;
        let (mut left, mut right) = (Vec::with_capacity(n), Vec::with_capacity(n));
        for i in 0..n {
            left.push(stereo[i * 2]);
            right.push(stereo[i * 2 + 1]);
        }

        let trim = N_FFT / 2;
        let chunk = self.chunk_size();
        let step = chunk - 2 * trim;
        let pad = step - (n % step);

        // Pad: `trim` zeros front, `pad + trim` zeros back (matches the reference).
        let padded_len = trim + n + pad + trim;
        let mut lp = vec![0.0f32; padded_len];
        let mut rp = vec![0.0f32; padded_len];
        lp[trim..trim + n].copy_from_slice(&left);
        rp[trim..trim + n].copy_from_slice(&right);

        let mut out_l: Vec<f32> = Vec::with_capacity(n + pad);
        let mut out_r: Vec<f32> = Vec::with_capacity(n + pad);

        let total_windows = ((n + pad) as f32 / step as f32).ceil().max(1.0);
        let mut wi = 0usize;
        let mut i = 0usize;
        while i < n + pad {
            let lw = &lp[i..i + chunk];
            let rw = &rp[i..i + chunk];

            // Pack the 4-channel [1,4,dim_f,dim_t] spectrogram input.
            let mut input = vec![0.0f32; 4 * self.dim_f * self.dim_t];
            self.stft_into(lw, &mut input, 0);
            self.stft_into(rw, &mut input, 2);

            let tensor = Tensor::from_array((
                vec![1i64, 4, self.dim_f as i64, self.dim_t as i64],
                input,
            ))
            .map_err(|e| anyhow!("build input: {e}"))?;
            let spec: Vec<f32> = {
                let outputs = self
                    .session
                    .run(ort::inputs![self.input_name.as_str() => tensor])
                    .map_err(|e| anyhow!("inference: {e}"))?;
                outputs[self.output_name.as_str()]
                    .try_extract_tensor::<f32>()
                    .map_err(|e| anyhow!("extract output: {e}"))?
                    .1
                    .to_vec()
            };

            // Instrumental time-domain for this window (length = chunk).
            let tl = self.istft(&spec, 0);
            let tr = self.istft(&spec, 2);

            // Keep the middle `step` samples (drop `trim` from each edge).
            out_l.extend_from_slice(&tl[trim..chunk - trim]);
            out_r.extend_from_slice(&tr[trim..chunk - trim]);

            wi += 1;
            progress((wi as f32 / total_windows).min(1.0));
            i += step;
        }

        out_l.truncate(n);
        out_r.truncate(n);
        let mut out = vec![0.0f32; n * 2];
        for i in 0..n {
            out[i * 2] = out_l[i];
            out[i * 2 + 1] = out_r[i];
        }
        Ok(out)
    }

    /// STFT one window into the packed input buffer at channel base `cbase`
    /// (0 → writes re at ch0, im at ch1). Matches `torch.stft(center=True)` with
    /// reflect padding and a periodic Hann window.
    fn stft_into(&self, x: &[f32], out: &mut [f32], cbase: usize) {
        let trim = N_FFT / 2;
        let mut buf = vec![Complex::<f32>::new(0.0, 0.0); N_FFT];
        for t in 0..self.dim_t {
            for k in 0..N_FFT {
                // Padded position t*hop + k maps back through reflect padding.
                let src = t as isize * HOP as isize + k as isize - trim as isize;
                let s = x[reflect_index(src, x.len())];
                buf[k] = Complex::new(s * self.window[k], 0.0);
            }
            self.fwd.process(&mut buf);
            // Keep the first dim_f bins → channels (cbase = re, cbase+1 = im).
            for f in 0..self.dim_f {
                let re_idx = ((cbase * self.dim_f + f) * self.dim_t) + t;
                let im_idx = (((cbase + 1) * self.dim_f + f) * self.dim_t) + t;
                out[re_idx] = buf[f].re;
                out[im_idx] = buf[f].im;
            }
        }
    }

    /// ISTFT one channel (`cbase` = 0 for L, 2 for R) of the model output back to
    /// time. Matches `torch.istft(center=True)`: windowed overlap-add with a
    /// window² envelope normalization, center padding trimmed off.
    fn istft(&self, spec: &[f32], cbase: usize) -> Vec<f32> {
        let n_bins = N_FFT / 2 + 1;
        let ola_len = (self.dim_t - 1) * HOP + N_FFT;
        let mut ola = vec![0.0f32; ola_len];
        let mut env = vec![0.0f32; ola_len];
        let mut buf = vec![Complex::<f32>::new(0.0, 0.0); N_FFT];

        for t in 0..self.dim_t {
            // Rebuild the Hermitian spectrum: bins 0..dim_f from the model, the
            // rest (up to n_bins) zero-padded, then the conjugate mirror.
            for k in 0..N_FFT {
                buf[k] = Complex::new(0.0, 0.0);
            }
            for f in 0..self.dim_f {
                let re = spec[((cbase * self.dim_f + f) * self.dim_t) + t];
                let im = spec[(((cbase + 1) * self.dim_f + f) * self.dim_t) + t];
                buf[f] = Complex::new(re, im);
            }
            for k in n_bins..N_FFT {
                let m = N_FFT - k;
                buf[k] = buf[m].conj();
            }
            self.inv.process(&mut buf);
            let scale = 1.0 / N_FFT as f32;
            let base = t * HOP;
            for k in 0..N_FFT {
                let w = self.window[k];
                ola[base + k] += buf[k].re * scale * w;
                env[base + k] += w * w;
            }
        }

        for i in 0..ola_len {
            if env[i] > 1e-8 {
                ola[i] /= env[i];
            }
        }
        // Trim the center padding → length chunk_size.
        let trim = N_FFT / 2;
        ola[trim..ola_len - trim].to_vec()
    }
}

/// Reflect an index into `[0, n)` (numpy 'reflect': mirror without repeating
/// the endpoints), so `torch.stft`'s reflect padding matches.
#[inline]
fn reflect_index(i: isize, n: usize) -> usize {
    if n == 1 {
        return 0;
    }
    let m = 2 * (n as isize - 1);
    let mut j = i % m;
    if j < 0 {
        j += m;
    }
    if j >= n as isize {
        j = m - j;
    }
    j as usize
}

/// Resample interleaved audio to 44.1 kHz stereo (linear interpolation). Mono is
/// duplicated to both channels. Used to feed the model, which expects 44.1 kHz.
pub fn to_model_stereo(samples: &[f32], channels: usize, src_rate: f64) -> Vec<f32> {
    let ch = channels.max(1);
    let n = samples.len() / ch;
    let get = |frame: usize, c: usize| -> f32 {
        if ch == 1 {
            samples[frame]
        } else {
            samples[frame * ch + c.min(ch - 1)]
        }
    };
    if (src_rate - MODEL_SR as f64).abs() < 1.0 {
        let mut out = vec![0.0f32; n * 2];
        for i in 0..n {
            out[i * 2] = get(i, 0);
            out[i * 2 + 1] = get(i, 1);
        }
        return out;
    }
    let ratio = src_rate / MODEL_SR as f64;
    let out_n = ((n as f64) / ratio).floor() as usize;
    let mut out = vec![0.0f32; out_n * 2];
    for i in 0..out_n {
        let pos = i as f64 * ratio;
        let i0 = pos.floor() as usize;
        let frac = (pos - i0 as f64) as f32;
        let i1 = (i0 + 1).min(n.saturating_sub(1));
        for c in 0..2 {
            let a = get(i0.min(n.saturating_sub(1)), c);
            let b = get(i1, c);
            out[i * 2 + c] = a + (b - a) * frac;
        }
    }
    out
}

fn num_cpus() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
}
