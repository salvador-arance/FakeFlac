//! Fixture-level and parameter-file scenarios of
//! `specs/features/detection-reported-cutoff.feature` (@RF-04, detection v9): the synthetic signals
//! of `specs/detection/fixtures.md`, "Reported cutoff" (generators in `tests/common/mod.rs`),
//! analysed with the parameters of `detection-params.v8.toml` ("v8") and of
//! `detection-params.v9.toml` ("DetectionParams v9", the defaults), and the rows of the rule-level
//! scenarios that name a params file or its text. The rule-level scenarios on hand-built
//! measurements and hand-built parameters are in
//! `crates/fakeflac-core/tests/detect_reported_cutoff.rs`; the real run in the app is in
//! `src-tauri/tests/run_analysis_reported_cutoff.rs`. Spec: `specs/detection/rules.md` section 2
//! ("Reported cutoff", `ContentEdge`, `f_step`), sections 3 and 4; ADR-0052.
//!
//! The "test stage confirms these measurements first" scenarios are split in two: the
//! `precondition_*` tests check the measurements with the v6 measurement code alone (they pass as
//! soon as the generators are right; if they do not hold, the spec returns to G1), and the other
//! half checks `ContentEdge` and the reported cutoff.
//!
//! Names chosen by the test author (compile-only stubs until the implement stage):
//! `fakeflac_core::params::EdgeParams::content_edge_cutoff: bool` (serde default `false`),
//! `fakeflac_core::detect::is_content_edge(&Measurements, &DetectionParams) -> bool` and
//! `fakeflac_core::detect::reported_cutoff(&StreamInfo, &Measurements, &DetectionParams) ->
//! CutoffEstimate` (the cutoff of section 2 by codec; `cutoff_estimate` keeps `f_step`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{entry, fixture, lossy_fixture, opus, Container};
use fakeflac_audio::SymphoniaAnalyzer;
use fakeflac_core::analysis::analyze_track;
use fakeflac_core::detect::{
    decide, is_content_edge, measure, reported_cutoff, Measurements, StreamInfo,
};
use fakeflac_core::ports::SpectrumAnalyzer;
use fakeflac_core::{
    AudioCodec, DetectionParams, SuspicionReason, TrackAnalysis, TrackError, Verdict,
};
use std::path::{Path, PathBuf};
use SuspicionReason::{AmbiguousCutoff, LowHighFrequencyContent};

const V9: &str = "detection-params.v9.toml";
const KEY_LINE: &str = "content_edge_cutoff = true";

fn spec_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../specs/detection")
        .join(name)
}

fn spec_text(name: &str) -> String {
    std::fs::read_to_string(spec_path(name)).unwrap()
}

/// The parameters of `specs/detection/detection-params.v{version}.toml`, deserialised and validated.
fn file(version: u32) -> DetectionParams {
    from_text(&spec_text(&format!("detection-params.v{version}.toml")))
}

fn from_text(text: &str) -> DetectionParams {
    let p: DetectionParams = toml::from_str(text).unwrap();
    p.validate().expect("a valid params file");
    p
}

fn v8() -> DetectionParams {
    file(8)
}

/// "DetectionParams v9": the parameters of `detection-params.v9.toml`, which the defaults must equal
/// (`rf04_parameters_come_from_the_versioned_file`).
fn v9() -> DetectionParams {
    file(9)
}

/// The text of the v9 file with the `content_edge_cutoff = true` of its key line (in `[edge]`)
/// replaced by `new`; the header comment that quotes the key is left alone.
fn v9_with(new: &str) -> String {
    let mut replaced = 0;
    let text: String = spec_text(V9)
        .lines()
        .map(|l| {
            if l.trim_start().starts_with(KEY_LINE) {
                replaced += 1;
                format!("{}\n", l.replacen(KEY_LINE, new, 1))
            } else {
                format!("{l}\n")
            }
        })
        .collect();
    assert_eq!(replaced, 1, "the v9 file has one line {KEY_LINE:?}");
    text
}

/// The text of the v9 file without the line that holds `content_edge_cutoff = true`.
fn v9_without_the_key_line() -> String {
    spec_text(V9)
        .lines()
        .filter(|l| !l.trim_start().starts_with("content_edge_cutoff"))
        .map(|l| format!("{l}\n"))
        .collect()
}

fn analyze_path(path: &Path, params: &DetectionParams) -> TrackAnalysis {
    analyze_track(&SymphoniaAnalyzer, &entry(path), params)
}

fn analyze(name: &str, params: &DetectionParams) -> TrackAnalysis {
    analyze_path(&fixture(name, Container::Flac), params)
}

fn measurements(name: &str, params: &DetectionParams) -> Measurements {
    let path = fixture(name, Container::Flac);
    let probe = SymphoniaAnalyzer.analyze(&path, params).unwrap();
    measure(&probe.spectrum.expect("the fixture has spectra"), params)
}

fn cutoff_hz(a: &TrackAnalysis) -> f32 {
    a.cutoff
        .as_ref()
        .expect("a cutoff is reported")
        .frequency_hz
}

// ---- Scenario Outline: Older params files and a disabled key keep the v8 cutoff -----------------
// (the rows that name a params file or its text; the measurements of the owner's track)

fn owners_track() -> Measurements {
    Measurements {
        noise_floor_db: -95.0,
        high_frequency_db: -15.6,
        extent_hz: 22_050.0,
        step_db: 7.4,
        step_hz: Some(12_750.0),
        gap_db: 0.0,
        upper_level_db: Some(-90.0),
        upper_burst_db: Some(0.2),
        median_step_db: Some(2.3),
        top_floor_db: None,
        residual_db: Some(28.5),
    }
}

fn flac_44k() -> StreamInfo {
    StreamInfo {
        codec: AudioCodec::Flac,
        sample_rate: 44_100,
        declared_bitrate_kbps: None,
        encoder_lowpass_hz: None,
    }
}

#[test]
fn rf04_older_params_files_and_a_disabled_key_keep_the_v8_cutoff() {
    let m = owners_track();
    let rows: [(&str, DetectionParams, f32); 5] = [
        ("DetectionParams v9", v9(), 22_050.0),
        ("detection-params.v8.toml", v8(), 12_750.0),
        ("detection-params.v6.toml", file(6), 12_750.0),
        (
            "v9 with content_edge_cutoff = false",
            from_text(&v9_with("content_edge_cutoff = false")),
            12_750.0,
        ),
        (
            "v9 without the content_edge_cutoff line",
            from_text(&v9_without_the_key_line()),
            12_750.0,
        ),
    ];
    for (case, p, cutoff) in rows {
        assert!(is_content_edge(&m, &p), "{case}: a content edge");
        assert_eq!(decide(&m, &p), (Verdict::Real, vec![]), "{case}");
        let c = reported_cutoff(&flac_44k(), &m, &p);
        assert!(
            (c.frequency_hz - cutoff).abs() < 0.01,
            "{case}: cutoff {}, expected {cutoff}",
            c.frequency_hz
        );
    }
}

// ---- Scenario Outline: Reported-cutoff fixtures -----------------------------------------------

fn reported_cutoff_fixture(
    id: &str,
    verdict: Verdict,
    reasons: &[SuspicionReason],
    v8_cutoff: f32,
    v9_cutoff: f32,
) {
    let (old, new) = (analyze(id, &v8()), analyze(id, &v9()));
    for (which, a) in [("v8", &old), ("v9", &new)] {
        assert_eq!(a.verdict, verdict, "{id} {which}: {a:#?}");
        assert_eq!(a.reasons, reasons, "{id} {which}: reasons");
    }
    assert_eq!(old.evidence, new.evidence, "{id}: the same evidence");
    for (which, a, expected) in [("v8", &old, v8_cutoff), ("v9", &new, v9_cutoff)] {
        let c = cutoff_hz(a);
        assert!(
            (c - expected).abs() <= 200.0,
            "{id} {which}: cutoff {c}, expected {expected} ± 200"
        );
    }
}

#[test]
fn rf04_reported_cutoff_fixture_edge_bump12k5() {
    reported_cutoff_fixture("edge_bump12k5", Verdict::Real, &[], 12_750.0, 22_050.0);
}
#[test]
fn rf04_reported_cutoff_fixture_edge_bump12k5_lp12k7() {
    reported_cutoff_fixture(
        "edge_bump12k5_lp12k7",
        Verdict::Suspicious,
        &[LowHighFrequencyContent],
        12_750.0,
        12_750.0,
    );
}
#[test]
fn rf04_reported_cutoff_fixture_shelf12k7() {
    reported_cutoff_fixture("shelf12k7", Verdict::Real, &[], 12_750.0, 12_750.0);
}
#[test]
fn rf04_reported_cutoff_fixture_edge_bump19k3() {
    reported_cutoff_fixture(
        "edge_bump19k3",
        Verdict::Suspicious,
        &[AmbiguousCutoff],
        19_450.0,
        19_450.0,
    );
}

// ---- Scenario: The content-edge fixture is a content edge below the lossy range -----------------

#[test]
fn rf04_precondition_edge_bump12k5_measurements() {
    let m = measurements("edge_bump12k5", &v9());
    let fs = m.step_hz.expect("fs defined");
    eprintln!(
        "edge_bump12k5: fs {fs}, D {}, D_Q {:?}, R {:?}, fe {}",
        m.step_db, m.median_step_db, m.residual_db, m.extent_hz
    );
    assert!((12_650.0..=12_850.0).contains(&fs), "fs {fs}");
    assert!((7.0..10.0).contains(&m.step_db), "D {}", m.step_db);
    let d_q = m.median_step_db.expect("D_Q defined");
    assert!(d_q < 3.0, "D_Q {d_q}");
    let r = m.residual_db.expect("R defined");
    assert!(r >= 15.0, "R {r}");
    assert_eq!(m.extent_hz, 22_050.0, "fe");
}

#[test]
fn rf04_the_content_edge_fixture_is_a_content_edge_below_the_lossy_range() {
    let p = v9();
    let m = measurements("edge_bump12k5", &p);
    assert!(is_content_edge(&m, &p), "edge_bump12k5 is a content edge");
    let a = analyze("edge_bump12k5", &p);
    let c = a.cutoff.as_ref().expect("a cutoff is reported");
    assert_eq!(c.frequency_hz, 22_050.0, "{a:#?}");
    assert_eq!(c.steepness_db_per_khz, 0.0, "{a:#?}");
}

// ---- Scenario Outline: The control fixtures are not content edges -------------------------------

#[test]
fn rf04_precondition_shelf12k7_measurements() {
    let m = measurements("shelf12k7", &v9());
    let fs = m.step_hz.expect("fs defined");
    eprintln!(
        "shelf12k7: fs {fs}, D {}, D_Q {:?}, R {:?}, fe {}",
        m.step_db, m.median_step_db, m.residual_db, m.extent_hz
    );
    assert!((12_650.0..=12_850.0).contains(&fs), "fs {fs}");
    assert!((7.0..10.0).contains(&m.step_db), "D {}", m.step_db);
    let d_q = m.median_step_db.expect("D_Q defined");
    assert!(d_q >= 3.0, "D_Q {d_q}");
}

#[test]
fn rf04_precondition_edge_bump12k5_lp12k7_measurements() {
    let m = measurements("edge_bump12k5_lp12k7", &v9());
    let fs = m.step_hz.expect("fs defined");
    eprintln!(
        "edge_bump12k5_lp12k7: fs {fs}, D {}, D_Q {:?}, R {:?}, fe {}",
        m.step_db, m.median_step_db, m.residual_db, m.extent_hz
    );
    assert!((12_650.0..=12_850.0).contains(&fs), "fs {fs}");
    assert!(m.step_db >= 16.0, "D {}", m.step_db);
}

#[test]
fn rf04_the_control_fixtures_are_not_content_edges() {
    let p = v9();
    for id in ["shelf12k7", "edge_bump12k5_lp12k7"] {
        let m = measurements(id, &p);
        assert!(!is_content_edge(&m, &p), "{id} is not a content edge");
    }
}

// ---- Scenario: v9 gives the v8 results on every other fixture (@RF-14 @RF-15) -------------------

/// Every synthetic signal of `specs/detection/fixtures.md` (FLAC).
const SIGNALS: [&str; 27] = [
    "full_band",
    "lp16k",
    "lp19k",
    "lp20k",
    "lp16k_96k",
    "gradual",
    "low_hf",
    "bass_tone_lp16k",
    "silence",
    "short",
    "corrupt",
    "lp16k_unknown_length",
    "lp16k_dither",
    "lp20k_floor",
    "sfb21_gaps",
    "sfb21_gaps_weak",
    "hf_bursts",
    "sfb21_gaps_lp20k5",
    "sfb21_gaps_aa21k",
    "shelf19k5",
    "shelf19k5_bursts",
    "edge_bump19k3",
    "edge_bump19k3_lp19k5",
    "holes_lp19k5",
    "edge_bump12k5",
    "edge_bump12k5_lp12k7",
    "shelf12k7",
];

/// Every lossy fixture of `specs/detection/lossy-fixtures.md` sections 2.1 and 2.2.
fn lossy_files() -> Vec<PathBuf> {
    let text = include_str!("../../../specs/detection/lossy-fixtures.md");
    let (_, rest) = text.split_once("## 2. Fixtures").unwrap();
    let (section, _) = rest
        .split_once("## 3. What the test stage confirms")
        .unwrap();
    section
        .lines()
        .filter_map(|line| {
            let fields = line.strip_prefix("| `")?;
            let (id, _) = fields.split_once("` |")?;
            Some(if id.starts_with("opus_") {
                opus::fixture(id)
            } else {
                lossy_fixture(id)
            })
        })
        .collect()
}

#[test]
fn rf04_v9_gives_the_v8_results_on_every_other_fixture() {
    let (old_params, new_params) = (v8(), v9());
    let files: Vec<(String, PathBuf)> = SIGNALS
        .iter()
        .map(|n| (n.to_string(), fixture(n, Container::Flac)))
        .chain(
            lossy_files()
                .into_iter()
                .map(|p| (p.display().to_string(), p)),
        )
        .collect();
    assert!(files.len() > SIGNALS.len(), "the lossy fixtures are listed");
    let mut failures = Vec::new();
    for (name, path) in &files {
        let (old, new) = (
            analyze_path(path, &old_params),
            analyze_path(path, &new_params),
        );
        let same_but_cutoff = old.verdict == new.verdict
            && old.reasons == new.reasons
            && old.evidence == new.evidence
            && old.error == new.error
            && old.estimated_source_bitrate_kbps == new.estimated_source_bitrate_kbps;
        let cutoff_as_expected = if name == "edge_bump12k5" {
            old.cutoff != new.cutoff
        } else {
            old.cutoff == new.cutoff
        };
        if !same_but_cutoff
            || !cutoff_as_expected
            || old.algorithm_version != 8
            || new.algorithm_version != 9
        {
            failures.push(format!("{name}: v8 {old:?} / v9 {new:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// ---- Scenario Outline: Without spectra there is no cutoff to report (@RNF-04) -------------------

#[test]
fn rf04_without_spectra_there_is_no_cutoff_to_report() {
    let p = v9();
    let silence = analyze("silence", &p);
    assert_eq!(silence.verdict, Verdict::Suspicious, "{silence:#?}");
    assert_eq!(silence.reasons, [LowHighFrequencyContent]);
    assert_eq!(silence.cutoff, None);
    let corrupt = analyze("corrupt", &p);
    assert_eq!(corrupt.verdict, Verdict::Error);
    assert!(
        matches!(corrupt.error, Some(TrackError::CorruptStream(_))),
        "{:?}",
        corrupt.error
    );
    assert_eq!(corrupt.cutoff, None);
    let short = analyze("short", &p);
    assert_eq!(short.verdict, Verdict::Error);
    assert_eq!(short.error, Some(TrackError::TooShort));
    assert_eq!(short.cutoff, None);
}

// ---- Scenario: Parameters come from the versioned file ------------------------------------------

#[test]
fn rf04_parameters_come_from_the_versioned_file() {
    let defaults = DetectionParams::default();
    assert_eq!(defaults, v9(), "the defaults are detection-params.v9.toml");
    // Their sections and values other than edge.content_edge_cutoff are those of v8.
    let mut without = defaults.clone();
    without.algorithm_version = 8;
    without
        .edge
        .as_mut()
        .expect("the defaults have [edge]")
        .content_edge_cutoff = false;
    assert_eq!(without, v8());
    for name in ["lp16k", "edge_bump12k5", "silence", "short", "corrupt"] {
        assert_eq!(analyze(name, &defaults).algorithm_version, 9, "{name}");
    }
}

// ---- Scenario Outline: Valid parameter files deserialise and validate --------------------------

fn content_edge_cutoff(p: &DetectionParams) -> Option<bool> {
    p.edge.as_ref().map(|e| e.content_edge_cutoff)
}

#[test]
fn rf04_valid_parameter_files_and_their_content_edge_cutoff() {
    assert_eq!(content_edge_cutoff(&v9()), Some(true), "v9");
    assert_eq!(content_edge_cutoff(&v8()), Some(false), "v8: absent");
    assert_eq!(content_edge_cutoff(&file(6)), Some(false), "v6: absent");
    assert_eq!(content_edge_cutoff(&file(5)), None, "v5: no [edge]");
    assert_eq!(
        content_edge_cutoff(&from_text(&v9_with("content_edge_cutoff = false"))),
        Some(false),
        "v9 with false"
    );
    let defaults = DetectionParams::default();
    defaults.validate().expect("the defaults are valid");
    assert_eq!(content_edge_cutoff(&defaults), Some(true), "the defaults");
}

// ---- Scenario Outline: An invalid content_edge_cutoff is rejected when the file is deserialised --

fn rejected(text: &str, what: &str) {
    let e = toml::from_str::<DetectionParams>(text)
        .expect_err("rejected by deserialisation")
        .to_string();
    assert!(e.contains(what), "the error names {what:?}: {e}");
}

#[test]
fn rf04_content_edge_cutoff_set_to_an_integer_is_rejected() {
    rejected(&v9_with("content_edge_cutoff = 1"), "content_edge_cutoff");
}
#[test]
fn rf04_content_edge_cutoff_set_to_a_string_is_rejected() {
    rejected(
        &v9_with("content_edge_cutoff = \"yes\""),
        "content_edge_cutoff",
    );
}
#[test]
fn rf04_content_edge_cutoff_moved_to_the_verdict_section_is_rejected() {
    let text =
        v9_without_the_key_line().replacen("[verdict]", "[verdict]\ncontent_edge_cutoff = true", 1);
    assert!(text.contains("[verdict]\ncontent_edge_cutoff = true"));
    rejected(&text, "content_edge_cutoff");
}
#[test]
fn rf04_a_misspelt_content_edge_cutoff_is_rejected() {
    rejected(&v9_with("content_edge_cutof = true"), "content_edge_cutof");
}
