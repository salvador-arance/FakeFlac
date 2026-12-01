//! App layer of `specs/features/detection-reported-cutoff.feature` (@RF-04 @RNF-09 @RNF-05),
//! "A content edge in a real run with Unicode names": a real run of `run::run_analysis_kept` with
//! the symphonia analyzer and the default parameters (detection v9, `specs/detection/rules.md`
//! section 2, "Reported cutoff"; ADR-0052), then the CSV export of that run.
//!
//! The two files are the synthetic signals `edge_bump12k5` and `edge_bump12k5_lp12k7` of
//! `specs/detection/fixtures.md`, "Reported cutoff", generated here from their definitions (44.1 kHz,
//! 16-bit mono, 30 s rounded down to whole 4096-frame FLAC blocks, −12 dBFS RMS then a −1 dBFS peak
//! limit, plain rounding). The `src-tauri` crate has no FFT dependency, so the frequency-domain
//! steps use the radix-2 FFT below over 2^21 points: the noise is built as in the audio crate's
//! `shaped_noise` (one inverse FFT of a spectrum with random phases, truncated), and the exact
//! band-limit and low-pass are applied to the signal zero-padded to 2^21 points (the analysis skips
//! the first and last 5 % of the track, so the truncation at the ends is never analysed). The audio
//! crate measures the same definitions (`crates/fakeflac-audio/tests/detection_reported_cutoff.rs`).
//!
//! Audio files are generated inside the test; the analysed folder and the CSV are inside the
//! test's own folder in `std::env::temp_dir()`, never the repository or the corpus (ADR-0022).

#![allow(clippy::expect_used, clippy::unwrap_used)]

#[path = "../../crates/fakeflac-export/tests/common/mod.rs"]
mod csv_support;

use csv_support::{col, read_csv};
use fakeflac_core::AnalysisSlot;
use fakeflac_lib::dto::{self, ProgressEvent, Verdict};
use fakeflac_lib::run::{begin_export, export_csv, run_analysis_kept, ExportState};
use rand::{RngExt, SeedableRng};
use rand_chacha::ChaCha8Rng;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

const RATE: u32 = 44_100;
const FFT_LEN: usize = 1 << 21;

/// The test's own folder inside the system temporary folder, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> TempDir {
        let dir = std::env::temp_dir()
            .join("fakeflac-tests")
            .join(format!("app-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create dir");
        TempDir(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// --- Signals (fixtures.md, "Reported cutoff") ----------------------------------------------------

#[derive(Clone, Copy)]
struct C {
    re: f64,
    im: f64,
}

/// In-place radix-2 FFT of a power-of-two length; `inverse` uses `exp(+i…)` and does not scale.
fn fft(a: &mut [C], inverse: bool) {
    let n = a.len();
    assert!(n.is_power_of_two());
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            a.swap(i, j);
        }
    }
    let sign = if inverse { 1.0 } else { -1.0 };
    let twiddles: Vec<C> = (0..n / 2)
        .map(|k| {
            let angle = sign * 2.0 * std::f64::consts::PI * k as f64 / n as f64;
            C {
                re: angle.cos(),
                im: angle.sin(),
            }
        })
        .collect();
    let mut len = 2;
    while len <= n {
        let half = len / 2;
        let step = n / len;
        for start in (0..n).step_by(len) {
            for k in 0..half {
                let w = twiddles[k * step];
                let u = a[start + k];
                let x = a[start + k + half];
                let v = C {
                    re: x.re * w.re - x.im * w.im,
                    im: x.re * w.im + x.im * w.re,
                };
                a[start + k] = C {
                    re: u.re + v.re,
                    im: u.im + v.im,
                };
                a[start + k + half] = C {
                    re: u.re - v.re,
                    im: u.im - v.im,
                };
            }
        }
        len <<= 1;
    }
}

/// Signal length: 30 s rounded down to a multiple of the FLAC block size (fixtures.md, "Length").
fn frames() -> usize {
    (RATE as usize * 30) / 4096 * 4096
}

fn bin_hz(k: usize) -> f64 {
    k as f64 * f64::from(RATE) / FFT_LEN as f64
}

/// Noise with magnitude response `gain(f)` and random phases (the audio crate's `shaped_noise`).
fn shaped_noise(gain: impl Fn(f64) -> f64, seed: u64) -> Vec<f64> {
    let n = FFT_LEN;
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let mut spectrum = vec![C { re: 0.0, im: 0.0 }; n];
    for k in 1..n / 2 {
        let phase = rng.random::<f64>() * 2.0 * std::f64::consts::PI;
        let g = gain(bin_hz(k));
        spectrum[k] = C {
            re: g * phase.cos(),
            im: g * phase.sin(),
        };
        spectrum[n - k] = C {
            re: g * phase.cos(),
            im: -g * phase.sin(),
        };
    }
    fft(&mut spectrum, true);
    spectrum.iter().take(frames()).map(|c| c.re).collect()
}

/// Keeps only the DFT bins (over the zero-padded signal) whose frequency satisfies `keep`.
fn filter_exact(x: &[f64], keep: impl Fn(f64) -> bool) -> Vec<f64> {
    let n = FFT_LEN;
    let mut a: Vec<C> = x
        .iter()
        .map(|&re| C { re, im: 0.0 })
        .chain(std::iter::repeat(C { re: 0.0, im: 0.0 }))
        .take(n)
        .collect();
    fft(&mut a, false);
    for (k, c) in a.iter_mut().enumerate() {
        if !keep(bin_hz(k.min(n - k))) {
            *c = C { re: 0.0, im: 0.0 };
        }
    }
    fft(&mut a, true);
    a.iter().take(x.len()).map(|c| c.re / n as f64).collect()
}

fn pink(f: f64) -> f64 {
    if f >= 20.0 {
        1.0 / f.sqrt()
    } else {
        0.0
    }
}

fn db_to_gain(db: f64) -> f64 {
    10f64.powf(db / 20.0)
}

/// "The 13 kHz roll-off base": 0 dB below 13 kHz, -3 dB per kHz above it.
fn rolloff13k_db(f: f64) -> f64 {
    if f < 13_000.0 {
        0.0
    } else {
        -3.0 * (f - 13_000.0) / 1000.0
    }
}

/// "The short gate": gain 1 during the last 0.25 s of every 2 s, 0 the rest, 5 ms raised-cosine
/// ramps outside the open window.
fn short_gate(t: f64) -> f64 {
    const RAMP: f64 = 0.005;
    let start = 2.0 - 0.25;
    let blend = |x: f64| 0.5 * (1.0 - (std::f64::consts::PI * x).cos());
    if t >= start {
        1.0
    } else if t >= start - RAMP {
        blend((t - (start - RAMP)) / RAMP)
    } else if t < RAMP {
        1.0 - blend(t / RAMP)
    } else {
        0.0
    }
}

/// `edge_bump12k5` before its levels: the roll-off base plus the gated bump, exactly band-limited
/// to [12400, 12700) Hz, 17 dB above the base's band level at 12.55 kHz while open.
fn edge_bump12k5() -> Vec<f64> {
    let base = shaped_noise(|f| pink(f) * db_to_gain(rolloff13k_db(f)), 19);
    let source = shaped_noise(|f| pink(f) * db_to_gain(rolloff13k_db(12_550.0) + 17.0), 20);
    let gated: Vec<f64> = source
        .iter()
        .enumerate()
        .map(|(i, v)| v * short_gate(i as f64 / f64::from(RATE) % 2.0))
        .collect();
    let bump = filter_exact(&gated, |f| (12_400.0..12_700.0).contains(&f));
    base.iter().zip(&bump).map(|(b, x)| b + x).collect()
}

/// −12 dBFS RMS, then scaled down so the peak is at most −1 dBFS; 16-bit plain rounding.
fn levels(mut x: Vec<f64>) -> Vec<i32> {
    let rms = (x.iter().map(|v| v * v).sum::<f64>() / x.len() as f64).sqrt();
    let k = db_to_gain(-12.0) / rms;
    x.iter_mut().for_each(|v| *v *= k);
    let peak = x.iter().fold(0.0f64, |m, v| m.max(v.abs()));
    let limit = db_to_gain(-1.0);
    if peak > limit {
        let k = limit / peak;
        x.iter_mut().for_each(|v| *v *= k);
    }
    let full = f64::from(i16::MAX);
    x.iter().map(|v| (v * full).round() as i32).collect()
}

fn put_flac(dir: &Path, file: &str, samples: &[i32]) -> PathBuf {
    use flacenc::component::BitRepr;
    use flacenc::error::Verify;
    std::fs::create_dir_all(dir).expect("create album");
    let path = dir.join(file);
    let config = flacenc::config::Encoder::default()
        .into_verified()
        .expect("flacenc config");
    let source = flacenc::source::MemSource::from_samples(samples, 1, 16, RATE as usize);
    let stream = flacenc::encode_with_fixed_block_size(&config, source, config.block_size)
        .expect("flacenc encode");
    let mut sink = flacenc::bitsink::ByteSink::new();
    stream.write(&mut sink).expect("flacenc write");
    std::fs::write(&path, sink.as_slice()).expect("write synthetic FLAC");
    path
}

fn snapshot(path: &Path) -> (u64, SystemTime, u64) {
    let m = std::fs::metadata(path).unwrap();
    let mut h = DefaultHasher::new();
    std::fs::read(path).unwrap().hash(&mut h);
    (m.len(), m.modified().unwrap(), h.finish())
}

// --- Scenario: A content edge in a real run with Unicode names (@RF-04 @RNF-09 @RNF-05) ----------

#[test]
fn rf04_a_content_edge_in_a_real_run_with_unicode_names() {
    let dir = TempDir::new("rf04-content-edge");
    let root = dir.0.join("Álbum ″Ñandú″");
    let names = ["01 – Canción ‘x’.flac", "02 – Ópera «Ça va» 🎵.flac"];
    let edge = edge_bump12k5();
    let lowpassed = filter_exact(&edge, |f| f <= 12_700.0);
    let files = [
        put_flac(&root, names[0], &levels(edge)),
        put_flac(&root, names[1], &levels(lowpassed)),
    ];
    let before = files.each_ref().map(|f| snapshot(f));

    let slot = AnalysisSlot::new();
    let state = ExportState::new();
    let events = Mutex::new(Vec::new());
    run_analysis_kept(&slot, &state, &root, &|e| {
        events.lock().unwrap().push(e);
        true
    })
    .expect("run ok");
    let events = events.into_inner().unwrap();
    let done: Vec<&dto::TrackAnalysis> = events
        .iter()
        .filter_map(|e| match e {
            ProgressEvent::TrackDone { analysis, .. } => Some(analysis),
            _ => None,
        })
        .collect();
    assert_eq!(done.len(), 2);
    let of = |name: &str| {
        *done
            .iter()
            .find(|a| a.info.path.ends_with(name))
            .unwrap_or_else(|| panic!("no trackDone for {name}"))
    };

    // "01 – Canción ‘x’.flac": real, no reasons, cutoff 22050 Hz with steepness 0, version 9.
    let first = of(names[0]);
    assert_eq!(first.verdict, Verdict::Real, "{first:#?}");
    assert!(first.reasons.is_empty(), "{first:#?}");
    let c = first.cutoff.as_ref().expect("a cutoff");
    assert_eq!(c.frequency_hz, 22_050.0, "{first:#?}");
    assert_eq!(c.steepness_db_per_khz, 0.0, "{first:#?}");
    assert_eq!(first.algorithm_version, 9);

    // "02 – Ópera «Ça va» 🎵.flac": cutoff 12750 ± 200 Hz, version 9.
    let second = of(names[1]);
    let hz = second.cutoff.as_ref().expect("a cutoff").frequency_hz;
    assert!((hz - 12_750.0).abs() <= 200.0, "cutoff {hz}: {second:#?}");
    assert_eq!(second.algorithm_version, 9);

    // The CSV of the run: cutoff_hz "22050" in the row of the first file.
    let csv_path = dir.0.join("export.csv");
    let (snapshot_of_run, guard) = begin_export(&slot, &state).expect("begin export");
    export_csv(&snapshot_of_run, &csv_path).expect("export");
    drop(guard);
    let records = read_csv(&std::fs::read(&csv_path).unwrap());
    let row = records[1..]
        .iter()
        .find(|r| r[col("file")] == names[0])
        .expect("the row of the first file");
    assert_eq!(row[col("cutoff_hz")], "22050");

    // Every path equals the name on disk, code point for code point.
    let on_disk: Vec<String> = std::fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    for (name, file) in names.iter().zip(&files) {
        let a = of(name);
        assert_eq!(a.info.path, file.to_str().unwrap());
        let file_name = Path::new(&a.info.path)
            .file_name()
            .unwrap()
            .to_str()
            .unwrap();
        assert!(on_disk.iter().any(|n| n == file_name), "{file_name}");
        assert_eq!(
            file_name.chars().collect::<Vec<_>>(),
            name.chars().collect::<Vec<_>>()
        );
    }
    // The files are unchanged.
    assert_eq!(files.each_ref().map(|f| snapshot(f)), before);
}
