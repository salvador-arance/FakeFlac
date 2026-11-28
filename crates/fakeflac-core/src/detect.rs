//! Detection rules (RF-03, RF-04, RF-15): the v6 rules for lossless files (v4 plus the edge step,
//! `specs/detection/rules.md`) with the reported cutoff of v9 (content edge, ADR-0052), and the v5
//! rules L0 to L6 for lossy files, which estimate the source bitrate, with rule L6a of v7
//! (`specs/detection/lossy-source.md`). Pure functions: no I/O, every number comes from
//! `DetectionParams`.

use crate::domain::{
    AudioCodec, CutoffEstimate, EvidenceKind, FakeEvidence, SuspicionReason, TrackError, Verdict,
};
use crate::params::{CutoffRow, DetectionParams, LossyParams, StreamingCodec, StreamingParams};
use crate::spectrum::BandSpectra;

/// Tolerance for comparing frequencies and levels that come out of floating-point arithmetic.
const EPS: f64 = 1e-9;

/// Measurements of section 2 of the spec. Levels are relative to `L_ref`; `gap_db` is a
/// difference of levels of the median spectrum.
#[derive(Debug, Clone, PartialEq)]
pub struct Measurements {
    /// `F`: noise floor (reported, not used to decide).
    pub noise_floor_db: f64,
    /// `H`: high-frequency content.
    pub high_frequency_db: f64,
    /// `fe`: content extent in Hz (Nyquist when the content reaches the top).
    pub extent_hz: f64,
    /// `D`: depth of the deepest cutoff step, 0 when there is none.
    pub step_db: f64,
    /// `fs`: centre of the transition band of that step; `None` when `D` is 0.
    pub step_hz: Option<f64>,
    /// `G`: gap step at `gaps.edge_hz`.
    pub gap_db: f64,
    /// `U`: upper level (median of `M - L_ref` in the upper window); `None` when undefined.
    pub upper_level_db: Option<f64>,
    /// `B`: upper burstiness (median of `M - Q` in the upper window); `None` when undefined.
    pub upper_burst_db: Option<f64>,
    /// `D_Q` (v6): the step on the median spectrum at `fs`; `None` when undefined.
    pub median_step_db: Option<f64>,
    /// `F_top` (v6): the top floor; `None` when undefined.
    pub top_floor_db: Option<f64>,
    /// `R` (v6): the post-step residual; `None` when undefined.
    pub residual_db: Option<f64>,
}

/// Outcome of the rules for one analysed (decodable, long enough) track.
#[derive(Debug, Clone, PartialEq)]
pub struct Detection {
    pub verdict: Verdict,
    pub reasons: Vec<SuspicionReason>,
    pub cutoff: Option<CutoffEstimate>,
}

/// Section 2: measurements on the band spectra.
pub fn measure(spectra: &BandSpectra, params: &DetectionParams) -> Measurements {
    let bands = &params.bands;
    let nyquist = spectra.nyquist_hz();
    let band_hz = spectra.band_hz;
    let count = spectra.mean_db.len().min(spectra.median_db.len());
    let centre = |b: usize| spectra.centre_hz(b);
    // Bands whose centre lies in `[lo, hi]`.
    let in_range = |lo: f64, hi: f64| -> Vec<usize> {
        (0..count)
            .filter(|&b| centre(b) >= lo - EPS && centre(b) <= hi + EPS)
            .collect()
    };

    // L_ref: median of M over the reference bands; every level below is relative to it.
    let ref_values: Vec<f64> = in_range(bands.ref_band_low_hz, bands.ref_band_high_hz)
        .into_iter()
        .map(|b| spectra.mean_db[b])
        .collect();
    let l_ref = median(&ref_values);
    let m: Vec<f64> = spectra.mean_db[..count].iter().map(|v| v - l_ref).collect();

    // `top`: last band whose centre is at or below `nyquist - nyquist_guard_hz`.
    let top_hz = nyquist - bands.nyquist_guard_hz;
    let top = (0..count).rev().find(|&b| centre(b) <= top_hz + EPS);

    // Noise floor F and high-frequency content H.
    let floor_values: Vec<f64> = in_range(bands.ref_band_low_hz, top_hz)
        .into_iter()
        .map(|b| m[b])
        .collect();
    let noise_floor_db = percentile(&floor_values, bands.noise_floor_percentile);
    let hf_values: Vec<f64> = in_range(bands.hf_band_low_hz, bands.hf_band_high_hz)
        .into_iter()
        .map(|b| m[b])
        .collect();
    let high_frequency_db = median(&hf_values);

    // Content extent `fe`: scanning down from `top`, the first run of content bands that is wide
    // enough. It is the lower edge of the highest band of the run (Nyquist if it starts at `top`).
    let extent_hz = top.map_or(0.0, |top| {
        let threshold = -params.extent.content_drop_db;
        let min_bands =
            ((params.extent.content_min_width_hz / band_hz - EPS).ceil() as usize).max(1);
        let mut run = 0usize;
        let mut run_top = top;
        for b in (0..=top).rev() {
            if m[b] > threshold {
                if run == 0 {
                    run_top = b;
                }
                run += 1;
                if run >= min_bands {
                    return if run_top == top {
                        nyquist
                    } else {
                        run_top as f64 * band_hz
                    };
                }
            } else {
                run = 0;
            }
        }
        0.0
    });

    // Cutoff step `D` at `fs` on the mean spectrum.
    let w = params.step.window_bands as usize;
    let mean_of =
        |from: usize, to: usize| m[from..=to].iter().sum::<f64>() / (to - from + 1) as f64;
    let mut best: Option<(f64, usize)> = None;
    if let (Some(top), true) = (top, w > 0) {
        let search_top = nyquist - params.step.search_top_margin_hz;
        // Bands whose windows would run off the spectrum are not candidates. With v2 parameters this
        // never drops one: search_top_margin_hz >= window_bands * band_hz + nyquist_guard_hz.
        for i in 2 * w..count.saturating_sub(w) {
            let c = centre(i);
            if c < params.step.search_low_hz - EPS || c > search_top + EPS {
                continue;
            }
            let below = mean_of(i - w, i - 1);
            let above = mean_of(i + 1, i + w);
            let slope = (mean_of(i - 2 * w, i - w - 1) - below).max(0.0);
            let d = below - above - slope;
            let rebound = (i + w + 1..=top).any(|b| m[b] > above + params.step.rebound_db);
            if !rebound && d > 0.0 && best.is_none_or(|(bd, _)| d > bd + EPS) {
                best = Some((d, i));
            }
        }
    }
    let (step_db, step_hz) = match best {
        Some((d, i)) => (d, Some(centre(i))),
        None => (0.0, None),
    };

    // Gap step `G` at `gaps.edge_hz` on the median spectrum.
    let (e, g) = (params.gaps.edge_hz, params.gaps.band_hz);
    let q = |lo: f64, hi: f64| -> f64 {
        let values: Vec<f64> = (0..count)
            .filter(|&b| centre(b) >= lo && centre(b) < hi)
            .map(|b| spectra.median_db[b])
            .collect();
        median(&values)
    };
    let gap_db = if nyquist < e + g {
        0.0
    } else {
        (q(e - g, e) - q(e, e + g)) - (q(e - 2.0 * g, e - g) - q(e - g, e)).max(0.0)
    };

    // Upper window (v3): bands with centre in `[low_hz, high_hz)` at or below `top`.
    let (upper_level_db, upper_burst_db) = match (&params.full_band, top) {
        (Some(fb), Some(top)) => {
            // Half-open bounds are exact: band centres are `(b + 0.5) * band_hz`, as in `q()`.
            let window: Vec<usize> = (0..=top)
                .filter(|&b| centre(b) >= fb.low_hz && centre(b) < fb.high_hz)
                .collect();
            if window.is_empty() {
                (None, None)
            } else {
                let levels: Vec<f64> = window.iter().map(|&b| m[b]).collect();
                let bursts: Vec<f64> = window
                    .iter()
                    .map(|&b| spectra.mean_db[b] - spectra.median_db[b])
                    .collect();
                (Some(median(&levels)), Some(median(&bursts)))
            }
        }
        _ => (None, None),
    };

    // Edge measurements (v6): D_Q, F_top and R, only at the `fs` chosen on `M`.
    let (median_step_db, top_floor_db, residual_db) = match (&params.edge, best, top) {
        (Some(edge), Some((_, i)), top) => {
            let mq = |from: usize, to: usize| {
                spectra.median_db[from..=to].iter().sum::<f64>() / (to - from + 1) as f64
            };
            let below_q = mq(i - w, i - 1);
            let above_q = mq(i + 1, i + w);
            let slope_q = (mq(i - 2 * w, i - w - 1) - below_q).max(0.0);
            let d_q = below_q - above_q - slope_q;
            let window: Vec<f64> = top.map_or_else(Vec::new, |top| {
                (0..=top)
                    .filter(|&b| centre(b) >= edge.floor_low_hz && centre(b) < edge.floor_high_hz)
                    .map(|b| m[b])
                    .collect()
            });
            if window.is_empty() {
                (Some(d_q), None, None)
            } else {
                let f_top = median(&window).max(edge.floor_min_db - l_ref);
                (Some(d_q), Some(f_top), Some(mean_of(i + 1, i + w) - f_top))
            }
        }
        _ => (None, None, None),
    };

    Measurements {
        noise_floor_db,
        high_frequency_db,
        extent_hz,
        step_db,
        step_hz,
        gap_db,
        upper_level_db,
        upper_burst_db,
        median_step_db,
        top_floor_db,
        residual_db,
    }
}

/// Section 2, `EdgeStep` (v6): the params have `[edge]`, `fs` is in the lossy range, `D_Q` and `R`
/// are defined, `D_Q < max_median_step_db`, `R >= min_residual_db` and `D < max_step_db`.
pub fn is_edge_step(m: &Measurements, params: &DetectionParams) -> bool {
    let (Some(edge), Some(fs), Some(d_q), Some(r)) =
        (&params.edge, m.step_hz, m.median_step_db, m.residual_db)
    else {
        return false;
    };
    let v = &params.verdict;
    fs >= v.lossy_min_cutoff_hz
        && fs < v.fake_max_cutoff_hz
        && d_q < edge.max_median_step_db
        && r >= edge.min_residual_db
        && m.step_db < edge.max_step_db
}

/// Section 2, `ContentEdge` (v9): `EdgeStep` without `InRange(fs)`: the params have `[edge]`, `fs`,
/// `D_Q` and `R` are defined, `D_Q < max_median_step_db`, `R >= min_residual_db` and
/// `D < max_step_db`. It does not read `edge.content_edge_cutoff`.
pub fn is_content_edge(m: &Measurements, params: &DetectionParams) -> bool {
    let (Some(edge), Some(_), Some(d_q), Some(r)) =
        (&params.edge, m.step_hz, m.median_step_db, m.residual_db)
    else {
        return false;
    };
    d_q < edge.max_median_step_db && r >= edge.min_residual_db && m.step_db < edge.max_step_db
}

/// Section 2, "Reported cutoff" (v9): the cutoff a track reports, by codec. For a lossless codec,
/// `fe` with steepness 0 when `ContentCutoff` holds (the params have `edge.content_edge_cutoff =
/// true`, `D >= step_suspicious_db`, `ContentEdge`, and the verdict was not decided by V6, V7 or V8);
/// otherwise, and for every lossy codec, `cutoff_estimate` (the step cutoff `f_step`).
pub fn reported_cutoff(
    stream: &StreamInfo,
    m: &Measurements,
    params: &DetectionParams,
) -> CutoffEstimate {
    if stream.codec.is_lossy() {
        cutoff_estimate(m, params)
    } else {
        lossless_cutoff(m, params)
    }
}

/// The reported cutoff of a lossless track (section 2): `fe` and 0 when `ContentCutoff` holds,
/// otherwise `cutoff_estimate`.
fn lossless_cutoff(m: &Measurements, params: &DetectionParams) -> CutoffEstimate {
    if is_content_cutoff(m, params) {
        CutoffEstimate {
            frequency_hz: m.extent_hz as f32,
            steepness_db_per_khz: 0.0,
            noise_floor_db: m.noise_floor_db as f32,
        }
    } else {
        cutoff_estimate(m, params)
    }
}

/// Section 2, `ContentCutoff` (v9), for a lossless track.
fn is_content_cutoff(m: &Measurements, params: &DetectionParams) -> bool {
    params.edge.as_ref().is_some_and(|e| e.content_edge_cutoff)
        && m.step_db >= params.verdict.step_suspicious_db
        && is_content_edge(m, params)
        && decided_rule(m, params) != LosslessRule::AmbiguousStep
}

/// Section 2, "Reported cutoff": `fs` and its steepness when `D >= step_suspicious_db`,
/// otherwise `fe` and 0. `noise_floor_db` is `F`. `params.fft.band_hz` must equal the `band_hz` of the spectra
/// that produced `m` (the audio adapter builds them from it).
pub fn cutoff_estimate(m: &Measurements, params: &DetectionParams) -> CutoffEstimate {
    let (frequency_hz, steepness_db_per_khz) = match reported_step_hz(m, params) {
        Some(fs) => {
            let span_khz = f64::from(params.step.window_bands + 1) * params.fft.band_hz / 1000.0;
            (fs, m.step_db / span_khz)
        }
        _ => (m.extent_hz, 0.0),
    };
    CutoffEstimate {
        frequency_hz: frequency_hz as f32,
        steepness_db_per_khz: steepness_db_per_khz as f32,
        noise_floor_db: m.noise_floor_db as f32,
    }
}

fn reported_step_hz(m: &Measurements, params: &DetectionParams) -> Option<f64> {
    m.step_hz
        .filter(|_| m.step_db >= params.verdict.step_suspicious_db)
}

/// Section 2, `FullBand`: the params have a `[full_band]` section, `U` and `B` are defined and
/// reach their minimums and (v4) the cutoff step is not `LossyStep`. Without the section it is
/// `false` whatever `U` and `B` are.
pub fn is_full_band(m: &Measurements, params: &DetectionParams) -> bool {
    match (&params.full_band, m.upper_level_db, m.upper_burst_db) {
        (Some(fb), Some(u), Some(b)) => {
            let v = &params.verdict;
            let lossy_step = match (fb.max_lossy_step_db, m.step_hz) {
                (Some(max), Some(fs)) => {
                    fs >= v.lossy_min_cutoff_hz && fs < v.fake_max_cutoff_hz && m.step_db >= max
                }
                _ => false,
            };
            u >= fb.min_level_db && b >= fb.min_burst_db && !lossy_step
        }
        _ => false,
    }
}

fn in_lossy_range(m: &Measurements, params: &DetectionParams) -> bool {
    let v = &params.verdict;
    m.step_hz
        .is_some_and(|fs| fs >= v.lossy_min_cutoff_hz && fs < v.fake_max_cutoff_hz)
}

/// The V3 and V4 conditions, in rule order.
fn lossless_fake_rules(m: &Measurements, params: &DetectionParams, in_range: bool) -> (bool, bool) {
    let v = &params.verdict;
    let full_band = is_full_band(m, params);
    (
        !full_band && m.gap_db >= v.gap_fake_db,
        !full_band && m.step_db >= v.step_fake_db && in_range && !is_edge_step(m, params),
    )
}

/// The row of section 3 that decided a lossless verdict, grouped by outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LosslessRule {
    /// V2.
    LowHighFrequency,
    /// V3, V4.
    Fake,
    /// V5.
    Gaps,
    /// V6, V7, V8.
    AmbiguousStep,
    /// V9.
    Gradual,
    /// V10.
    Real,
}

/// Section 3, rows V2 to V10, evaluated in order: the first that holds.
fn decided_rule(m: &Measurements, params: &DetectionParams) -> LosslessRule {
    let v = &params.verdict;
    let d = m.step_db;
    let fs = m.step_hz;
    let in_range = in_lossy_range(m, params);
    let (gap_fake, cutoff_fake) = lossless_fake_rules(m, params, in_range);
    if m.high_frequency_db < v.low_hf_threshold_db {
        LosslessRule::LowHighFrequency
    } else if gap_fake || cutoff_fake {
        LosslessRule::Fake
    } else if m.gap_db >= v.gap_suspicious_db {
        LosslessRule::Gaps
    } else if (d >= v.step_suspicious_db && in_range)
        || (d >= v.step_low_suspicious_db && fs.is_some_and(|f| f < v.lossy_min_cutoff_hz))
        || (d >= v.step_high_suspicious_db
            && fs.is_some_and(|f| f >= v.fake_max_cutoff_hz && f < v.ambiguous_max_cutoff_hz))
    {
        LosslessRule::AmbiguousStep
    } else if d < v.step_suspicious_db && m.extent_hz < v.gradual_min_cutoff_hz {
        LosslessRule::Gradual
    } else {
        LosslessRule::Real
    }
}

/// Section 3, rows V2 to V10, evaluated in order (V1 is decided before the spectra exist).
pub fn decide(m: &Measurements, params: &DetectionParams) -> (Verdict, Vec<SuspicionReason>) {
    match decided_rule(m, params) {
        LosslessRule::LowHighFrequency => (
            Verdict::Suspicious,
            vec![SuspicionReason::LowHighFrequencyContent],
        ),
        LosslessRule::Fake => (Verdict::Fake, vec![]),
        LosslessRule::Gaps => (Verdict::Suspicious, vec![SuspicionReason::HighBandGaps]),
        LosslessRule::AmbiguousStep => {
            (Verdict::Suspicious, vec![SuspicionReason::AmbiguousCutoff])
        }
        LosslessRule::Gradual => (Verdict::Suspicious, vec![SuspicionReason::GradualRolloff]),
        LosslessRule::Real => (Verdict::Real, vec![]),
    }
}

/// Sections 1 (silence) and 3: verdict and reported cutoff of a lossless track. `None` means every
/// frame was silent.
pub fn detect(spectra: Option<&BandSpectra>, params: &DetectionParams) -> Detection {
    let Some(spectra) = spectra else {
        return Detection {
            verdict: Verdict::Suspicious,
            reasons: vec![SuspicionReason::LowHighFrequencyContent],
            cutoff: None,
        };
    };
    let m = measure(spectra, params);
    let (verdict, reasons) = decide(&m, params);
    Detection {
        verdict,
        reasons,
        cutoff: Some(lossless_cutoff(&m, params)),
    }
}

/// What the stream declares (`specs/detection/lossy-source.md` section 2) that the verdict needs.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamInfo {
    pub codec: AudioCodec,
    pub sample_rate: u32,
    /// Declared bitrate `b` in kbps; `None` for lossless codecs.
    pub declared_bitrate_kbps: Option<u32>,
    /// The LAME tag's low-pass in Hz (`L_tag` before the range check).
    pub encoder_lowpass_hz: Option<u32>,
}

/// Verdict of a track by codec: the lossless rules of rules.md for `pcm`, `flac` and `alac`, the
/// lossy rules L0, L2 to L6 of lossy-source.md section 4 otherwise.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackDecision {
    pub verdict: Verdict,
    pub reasons: Vec<SuspicionReason>,
    pub estimated_source_bitrate_kbps: Option<u32>,
    /// Set only with `Verdict::Error` (rule L0: `UnsupportedFormat`).
    pub error: Option<TrackError>,
}

/// Table rows of a lossy codec; `None` for a lossless codec or a codec without rows.
fn cutoff_rows(codec: AudioCodec, params: &DetectionParams) -> Option<&[CutoffRow]> {
    let cutoffs = &params.lossy.as_ref()?.cutoffs;
    match codec {
        AudioCodec::Mp3 => Some(cutoffs.mp3.as_slice()),
        AudioCodec::Aac => Some(cutoffs.aac.as_slice()),
        AudioCodec::Opus => cutoffs.opus.as_deref(),
        AudioCodec::Pcm | AudioCodec::Flac | AudioCodec::Alac => None,
    }
}

/// Lossy-source.md section 3: the expected cutoff `c_exp` in Hz; `None` when `T(codec, b)` is
/// undefined (a declared bitrate below the table, or a lossless codec).
pub fn expected_cutoff_hz(stream: &StreamInfo, params: &DetectionParams) -> Option<f64> {
    let rows = cutoff_rows(stream.codec, params)?;
    let b = stream.declared_bitrate_kbps?;
    let table = rows
        .iter()
        .rev()
        .find(|r| r.bitrate_kbps <= b)
        .map(|r| r.cutoff_hz)?;
    let nyquist = f64::from(stream.sample_rate) / 2.0;
    let mut c_exp = table.min(nyquist - params.step.search_top_margin_hz);
    // L_tag only lowers c_exp, and only when it lies in [first row's cutoff, nyquist].
    if let (Some(tag), Some(first)) = (stream.encoder_lowpass_hz, rows.first()) {
        let tag = f64::from(tag);
        if tag >= first.cutoff_hz && tag <= nyquist {
            c_exp = c_exp.min(tag);
        }
    }
    Some(c_exp)
}

fn shortfall_hz(stream: &StreamInfo, params: &DetectionParams, cutoff_hz: f64) -> Option<f64> {
    expected_cutoff_hz(stream, params).map(|c| c - cutoff_hz)
}

pub(crate) fn measured_shortfall_hz(
    stream: &StreamInfo,
    m: &Measurements,
    params: &DetectionParams,
) -> Option<f64> {
    shortfall_hz(
        stream,
        params,
        reported_step_hz(m, params).unwrap_or(m.extent_hz),
    )
}

/// Rule L0 as data: the `[lossy]` section and the table rows of a lossy codec, `Ok(None)` for a
/// lossless codec, or the `UnsupportedFormat` error when these params cannot judge the codec.
fn lossy_table(
    codec: AudioCodec,
    params: &DetectionParams,
) -> Result<Option<(&LossyParams, &[CutoffRow])>, TrackError> {
    let name = match codec {
        AudioCodec::Pcm | AudioCodec::Flac | AudioCodec::Alac => return Ok(None),
        AudioCodec::Mp3 => "mp3",
        AudioCodec::Aac => "aac",
        AudioCodec::Opus => "opus",
    };
    let lossy = params.lossy.as_ref().ok_or_else(|| {
        TrackError::UnsupportedFormat("these DetectionParams have no [lossy] section".into())
    })?;
    let rows = cutoff_rows(codec, params).ok_or_else(|| {
        TrackError::UnsupportedFormat(format!("no [lossy.cutoffs] rows for {name}"))
    })?;
    Ok(Some((lossy, rows)))
}

/// Rule L0: `Some(error)` when a lossy codec cannot be judged with these params. Depends only on the
/// codec and the params, never on the probe or the spectra, so it comes before every other rule.
pub fn lossy_unsupported(codec: AudioCodec, params: &DetectionParams) -> Option<TrackError> {
    lossy_table(codec, params).err()
}

/// The guards that come before any spectral rule (lossy-source.md section 4, after L1a): L0, then L1b
/// (too short, then a long-enough lossy stream with no declared bitrate). Shared by `analyze_track` and
/// the calibration tool so both sequence them the same way (ADR-0036).
pub fn track_guard(
    codec: Option<AudioCodec>,
    duration_ms: u64,
    declared_bitrate_kbps: Option<u32>,
    params: &DetectionParams,
) -> Option<TrackError> {
    if let Some(e) = codec.and_then(|c| lossy_unsupported(c, params)) {
        return Some(e);
    }
    if (duration_ms as f64) < params.input.min_duration_s * 1000.0 {
        return Some(TrackError::TooShort);
    }
    if codec.is_some_and(AudioCodec::is_lossy) && declared_bitrate_kbps.is_none() {
        return Some(TrackError::CorruptStream("no bitrate".into()));
    }
    None
}

fn unsupported(error: TrackError) -> TrackDecision {
    TrackDecision {
        verdict: Verdict::Error,
        reasons: Vec::new(),
        estimated_source_bitrate_kbps: None,
        error: Some(error),
    }
}

/// Lossy-source.md section 5, rules L3 to L5: `min(b, r*)`, `r*` the row nearest to `fc` (the lower
/// bitrate on a tie).
fn shortfall_estimate(rows: &[CutoffRow], fc: f64, b: u32) -> u32 {
    let mut nearest: Option<(f64, u32)> = None;
    for r in rows {
        let dist = (r.cutoff_hz - fc).abs();
        if nearest.is_none_or(|(best, _)| dist < best) {
            nearest = Some((dist, r.bitrate_kbps));
        }
    }
    nearest.map_or(b, |(_, kbps)| kbps.min(b))
}

/// Lossy-source.md section 11.2, `StreamingRate`: the codec is listed, the decoded sample rate is
/// one of the listed rates, `b >= min_declared_bitrate_kbps` and `min_cutoff_hz <= fc <
/// max_cutoff_hz`. Lossless codecs and Opus are never listed.
pub fn is_streaming_rate(
    s: &StreamingParams,
    stream: &StreamInfo,
    b: Option<u32>,
    fc: f64,
) -> bool {
    let codec = match stream.codec {
        AudioCodec::Mp3 => StreamingCodec::Mp3,
        AudioCodec::Aac => StreamingCodec::Aac,
        AudioCodec::Opus | AudioCodec::Pcm | AudioCodec::Flac | AudioCodec::Alac => return false,
    };
    s.codecs.contains(&codec)
        && s.sample_rates_hz.contains(&stream.sample_rate)
        && b.is_some_and(|b| b >= s.min_declared_bitrate_kbps)
        && fc >= s.min_cutoff_hz
        && fc < s.max_cutoff_hz
}

fn lossy_fake_rule(shortfall: f64, step_db: f64, params: &LossyParams) -> bool {
    shortfall >= params.fake_shortfall_hz - EPS && step_db >= params.fake_min_step_db
}

/// Lossy-source.md sections 4 and 5, and rules.md section 3 for the lossless codecs.
pub fn decide_track(
    stream: &StreamInfo,
    m: &Measurements,
    params: &DetectionParams,
) -> TrackDecision {
    let (lossy, rows) = match lossy_table(stream.codec, params) {
        Ok(Some(table)) => table,
        Ok(None) => {
            let (verdict, reasons) = decide(m, params);
            return TrackDecision {
                verdict,
                reasons,
                estimated_source_bitrate_kbps: None,
                error: None,
            };
        }
        // L0
        Err(e) => return unsupported(e),
    };
    let decision = |verdict, reasons, estimate| TrackDecision {
        verdict,
        reasons,
        estimated_source_bitrate_kbps: estimate,
        error: None,
    };
    // L2
    if m.high_frequency_db < params.verdict.low_hf_threshold_db {
        return decision(
            Verdict::Suspicious,
            vec![SuspicionReason::LowHighFrequencyContent],
            None,
        );
    }
    let b = stream.declared_bitrate_kbps;
    // L4's reason uses the step depth even when fs is missing.
    let step_counts = m.step_db >= params.verdict.step_suspicious_db;
    // fc: the reported cutoff frequency.
    let fc = reported_step_hz(m, params).unwrap_or(m.extent_hz);
    let shortfall = shortfall_hz(stream, params, fc);
    if let (Some(s), Some(b)) = (shortfall, b) {
        let estimate = (stream.codec != AudioCodec::Opus).then(|| shortfall_estimate(rows, fc, b));
        // L3
        if lossy_fake_rule(s, m.step_db, lossy) {
            return decision(Verdict::Fake, vec![], estimate);
        }
        // L4, L5
        if s >= lossy.suspicious_shortfall_hz - EPS {
            let reason = if step_counts {
                SuspicionReason::CutoffBelowDeclared
            } else {
                SuspicionReason::GradualRolloff
            };
            return decision(Verdict::Suspicious, vec![reason], estimate);
        }
    }
    // L6a (v7): only splits L6, so it never overrides an earlier rule.
    if lossy
        .streaming
        .as_ref()
        .is_some_and(|st| is_streaming_rate(st, stream, b, fc))
    {
        return decision(
            Verdict::Suspicious,
            vec![SuspicionReason::StreamingSampleRate],
            None,
        );
    }
    // L6
    decision(Verdict::Real, vec![], b)
}

/// Evidence for RF-17, from the same inputs that produced `verdict`. Only `Fake` carries evidence.
/// For lossy codecs, `shortfall` is the unrounded difference used in L3.
pub fn fake_evidence(
    m: &Measurements,
    params: &DetectionParams,
    codec: AudioCodec,
    shortfall: Option<f64>,
    verdict: Verdict,
) -> Vec<FakeEvidence> {
    if verdict != Verdict::Fake {
        return Vec::new();
    }
    if codec.is_lossy() {
        return match params.lossy.as_ref().zip(shortfall) {
            Some((lossy, s)) if lossy_fake_rule(s, m.step_db, lossy) => vec![
                evidence_item(EvidenceKind::Shortfall, s, lossy.fake_shortfall_hz),
                evidence_item(EvidenceKind::CutoffStep, m.step_db, lossy.fake_min_step_db),
            ],
            _ => Vec::new(),
        };
    }
    let (gap_fake, cutoff_fake) = lossless_fake_rules(m, params, in_lossy_range(m, params));
    let mut evidence = Vec::new();
    if gap_fake {
        evidence.push(evidence_item(
            EvidenceKind::GapStep,
            m.gap_db,
            params.verdict.gap_fake_db,
        ));
    }
    if cutoff_fake {
        evidence.push(evidence_item(
            EvidenceKind::CutoffStep,
            m.step_db,
            params.verdict.step_fake_db,
        ));
    }
    evidence
}

fn evidence_item(kind: EvidenceKind, value: f64, threshold: f64) -> FakeEvidence {
    let margin = if value == threshold {
        // Also handles equal signed infinities, whose subtraction would yield NaN.
        0.0
    } else if kind == EvidenceKind::Shortfall {
        (value - threshold).max(0.0)
    } else {
        value - threshold
    };
    let limit = f64::from(f32::MAX);
    let finite_f32 = |v: f64| v.clamp(-limit, limit) as f32;
    FakeEvidence {
        kind,
        value: finite_f32(value),
        threshold: finite_f32(threshold),
        margin: finite_f32(margin),
    }
}

/// Outcome of the rules for one analysed track of any codec (silence included).
#[derive(Debug, Clone, PartialEq)]
pub struct TrackDetection {
    pub verdict: Verdict,
    pub reasons: Vec<SuspicionReason>,
    pub cutoff: Option<CutoffEstimate>,
    pub estimated_source_bitrate_kbps: Option<u32>,
    pub error: Option<TrackError>,
}

/// Dispatch by codec: measure, then the lossless rules or the lossy rules. `None` spectra means
/// every frame was silent (rule L0 still comes first for lossy codecs).
pub fn detect_track(
    spectra: Option<&BandSpectra>,
    stream: &StreamInfo,
    params: &DetectionParams,
) -> TrackDetection {
    detect_track_with_measurements(spectra, stream, params).0
}

pub(crate) fn detect_track_with_measurements(
    spectra: Option<&BandSpectra>,
    stream: &StreamInfo,
    params: &DetectionParams,
) -> (TrackDetection, Option<Measurements>) {
    if let Some(e) = lossy_unsupported(stream.codec, params) {
        return (
            TrackDetection {
                verdict: Verdict::Error,
                reasons: Vec::new(),
                cutoff: None,
                estimated_source_bitrate_kbps: None,
                error: Some(e),
            },
            None,
        );
    }
    let Some(spectra) = spectra else {
        let d = detect(None, params);
        return (
            TrackDetection {
                verdict: d.verdict,
                reasons: d.reasons,
                cutoff: None,
                estimated_source_bitrate_kbps: None,
                error: None,
            },
            None,
        );
    };
    let m = measure(spectra, params);
    let d = decide_track(stream, &m, params);
    (
        TrackDetection {
            verdict: d.verdict,
            reasons: d.reasons,
            cutoff: Some(reported_cutoff(stream, &m, params)),
            estimated_source_bitrate_kbps: d.estimated_source_bitrate_kbps,
            error: d.error,
        },
        Some(m),
    )
}

fn median(values: &[f64]) -> f64 {
    percentile(values, 50.0)
}

/// Nearest-index percentile (`round(p · (n − 1))`; the upper middle value for an even-count
/// median); 0 for an empty slice.
fn percentile(values: &[f64], pct: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let rank = ((pct / 100.0) * (sorted.len() - 1) as f64).round() as usize;
    sorted[rank.min(sorted.len() - 1)]
}
