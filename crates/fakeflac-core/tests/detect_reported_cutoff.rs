//! Rule-level tests of the reported cutoff of detection v9 (`specs/detection/rules.md` section 2,
//! "Reported cutoff", `ContentEdge`, `f_step`; sections 3 and 4; ADR-0052) on hand-built
//! measurements and hand-built parameters. Scenarios: `specs/features/detection-reported-cutoff.feature`
//! (@RF-04), "A content edge is reported as the content extent, and no verdict changes", "The v3 gap
//! evidence of a content edge does not change", "A content edge needs the edge measurements", "Older
//! params files and a disabled key keep the v8 cutoff" (the rows built on the struct), "The edge
//! step is the content edge inside the lossy range", "A lossy file with a content edge keeps its v8
//! cutoff and verdict" (@RF-15) and the code's defaults rows of the parameter scenarios. The
//! fixtures, the params files and their texts are in the audio crate
//! (`detection_reported_cutoff.rs`).
//!
//! The rule tests do not depend on the defaults: "DetectionParams v9" and "v8" are built here from
//! the values of the files (the core cannot read a file), the defaults are checked against
//! `detection-params.v9.toml` in the audio crate.
//!
//! Names chosen by the test author: `EdgeParams::content_edge_cutoff: bool`,
//! `fakeflac_core::detect::is_content_edge(&Measurements, &DetectionParams) -> bool` and
//! `fakeflac_core::detect::reported_cutoff(&StreamInfo, &Measurements, &DetectionParams) ->
//! CutoffEstimate` (section 2: by codec; `cutoff_estimate` keeps the `f_step` rule).

#![allow(clippy::expect_used)]

use fakeflac_core::detect::{
    cutoff_estimate, decide, decide_track, expected_cutoff_hz, fake_evidence, is_content_edge,
    is_edge_step, reported_cutoff, Measurements, StreamInfo,
};
use fakeflac_core::domain::EvidenceKind;
use fakeflac_core::{AudioCodec, DetectionParams, SuspicionReason, Verdict};
use SuspicionReason::{
    AmbiguousCutoff, CutoffBelowDeclared, HighBandGaps, LowHighFrequencyContent,
};
use Verdict::{Fake, Real, Suspicious};

const TOL: f32 = 0.01;

/// The values of `detection-params.v8.toml`: v9's without `content_edge_cutoff` (absent = false).
fn v8() -> DetectionParams {
    let mut p = DetectionParams {
        algorithm_version: 8,
        ..DetectionParams::default()
    };
    p.edge
        .as_mut()
        .expect("the defaults have [edge]")
        .content_edge_cutoff = false;
    p
}

/// "DetectionParams v9": the values of `detection-params.v9.toml` (v8 plus
/// `edge.content_edge_cutoff = true`).
fn v9() -> DetectionParams {
    let mut p = DetectionParams {
        algorithm_version: 9,
        ..v8()
    };
    p.edge.as_mut().expect("v8 has [edge]").content_edge_cutoff = true;
    p
}

/// The values of `detection-params.v6.toml`: v8 without `[lossy.streaming]` and the Opus rows.
fn v6() -> DetectionParams {
    let mut p = DetectionParams {
        algorithm_version: 6,
        ..v8()
    };
    let lossy = p.lossy.as_mut().expect("v8 has [lossy]");
    lossy.streaming = None;
    lossy.cutoffs.opus = None;
    p
}

/// The values of `detection-params.v5.toml`: v6 without `[edge]`.
fn v5() -> DetectionParams {
    DetectionParams {
        algorithm_version: 5,
        edge: None,
        ..v6()
    }
}

fn stream(codec: AudioCodec, sample_rate: u32, bitrate: Option<u32>) -> StreamInfo {
    StreamInfo {
        codec,
        sample_rate,
        declared_bitrate_kbps: bitrate,
        encoder_lowpass_hz: None,
    }
}

/// H, G, D, fs, fe, D_Q and R as the feature gives them; U = -90 dB and B = 0.2 dB (not full band).
fn m(h: f64, g: f64, d: f64, fs: f64, fe: f64, d_q: Option<f64>, r: Option<f64>) -> Measurements {
    Measurements {
        noise_floor_db: -95.0,
        high_frequency_db: h,
        extent_hz: fe,
        step_db: d,
        step_hz: Some(fs),
        gap_db: g,
        upper_level_db: Some(-90.0),
        upper_burst_db: Some(0.2),
        median_step_db: d_q,
        top_floor_db: None,
        residual_db: r,
    }
}

fn assert_close(actual: f32, expected: f32, what: &str) {
    assert!(
        (actual - expected).abs() < TOL,
        "{what}: {actual}, expected {expected}"
    );
}

// ---------------------------------------------------------------------------------------------
// Scenario Outline: A content edge is reported as the content extent, and no verdict changes
// ---------------------------------------------------------------------------------------------

struct Row {
    case: &'static str,
    /// H, G, D, fs, fe, D_Q, R.
    levels: (f64, f64, f64, f64, f64, f64, f64),
    edge: bool,
    verdict: Verdict,
    reasons: &'static [SuspicionReason],
    v8_cutoff: f32,
    v9_cutoff: f32,
    v9_steepness: f32,
}

const ROWS: [Row; 19] = [
    Row {
        case: "the owner's track (2026-11-21)",
        levels: (-15.6, 0.0, 7.4, 12750.0, 22050.0, 2.3, 28.5),
        edge: true,
        verdict: Real,
        reasons: &[],
        v8_cutoff: 12750.0,
        v9_cutoff: 22050.0,
        v9_steepness: 0.0,
    },
    Row {
        case: "D_Q at max_median_step_db",
        levels: (-15.6, 0.0, 7.4, 12750.0, 22050.0, 3.0, 28.5),
        edge: false,
        verdict: Real,
        reasons: &[],
        v8_cutoff: 12750.0,
        v9_cutoff: 12750.0,
        v9_steepness: 18.5,
    },
    Row {
        case: "D_Q just below max_median_step_db",
        levels: (-15.6, 0.0, 7.4, 12750.0, 22050.0, 2.99, 28.5),
        edge: true,
        verdict: Real,
        reasons: &[],
        v8_cutoff: 12750.0,
        v9_cutoff: 22050.0,
        v9_steepness: 0.0,
    },
    Row {
        case: "R just below min_residual_db",
        levels: (-15.6, 0.0, 7.4, 12750.0, 22050.0, 2.3, 14.99),
        edge: false,
        verdict: Real,
        reasons: &[],
        v8_cutoff: 12750.0,
        v9_cutoff: 12750.0,
        v9_steepness: 18.5,
    },
    Row {
        case: "R at min_residual_db",
        levels: (-15.6, 0.0, 7.4, 12750.0, 22050.0, 2.3, 15.0),
        edge: true,
        verdict: Real,
        reasons: &[],
        v8_cutoff: 12750.0,
        v9_cutoff: 22050.0,
        v9_steepness: 0.0,
    },
    Row {
        case: "D at step_suspicious_db",
        levels: (-15.6, 0.0, 7.0, 12750.0, 22050.0, 2.3, 28.5),
        edge: true,
        verdict: Real,
        reasons: &[],
        v8_cutoff: 12750.0,
        v9_cutoff: 22050.0,
        v9_steepness: 0.0,
    },
    Row {
        case: "D just below step_suspicious_db: no step",
        levels: (-15.6, 0.0, 6.99, 12750.0, 22050.0, 2.3, 28.5),
        edge: true,
        verdict: Real,
        reasons: &[],
        v8_cutoff: 22050.0,
        v9_cutoff: 22050.0,
        v9_steepness: 0.0,
    },
    Row {
        case: "V7 decides: the step keeps its cutoff",
        levels: (-15.6, 0.0, 10.0, 12750.0, 22050.0, 2.3, 28.5),
        edge: true,
        verdict: Suspicious,
        reasons: &[AmbiguousCutoff],
        v8_cutoff: 12750.0,
        v9_cutoff: 12750.0,
        v9_steepness: 25.0,
    },
    Row {
        case: "D at max_step_db (V7)",
        levels: (-15.6, 0.0, 16.0, 12750.0, 22050.0, 2.3, 28.5),
        edge: false,
        verdict: Suspicious,
        reasons: &[AmbiguousCutoff],
        v8_cutoff: 12750.0,
        v9_cutoff: 12750.0,
        v9_steepness: 40.0,
    },
    Row {
        case: "the gap rule V3 decides, fe below Nyquist",
        levels: (-15.6, 8.0, 7.4, 12750.0, 18700.0, 2.3, 28.5),
        edge: true,
        verdict: Fake,
        reasons: &[],
        v8_cutoff: 12750.0,
        v9_cutoff: 18700.0,
        v9_steepness: 0.0,
    },
    Row {
        case: "V3 decides although V7 would hold",
        levels: (-15.6, 8.0, 10.5, 12750.0, 22050.0, 2.3, 28.5),
        edge: true,
        verdict: Fake,
        reasons: &[],
        v8_cutoff: 12750.0,
        v9_cutoff: 22050.0,
        v9_steepness: 0.0,
    },
    Row {
        case: "weak gap: V5 decides",
        levels: (-15.6, 5.0, 7.4, 12750.0, 22050.0, 2.3, 28.5),
        edge: true,
        verdict: Suspicious,
        reasons: &[HighBandGaps],
        v8_cutoff: 12750.0,
        v9_cutoff: 22050.0,
        v9_steepness: 0.0,
    },
    Row {
        case: "little treble: V2 decides",
        levels: (-65.0, 0.0, 7.4, 12750.0, 22050.0, 2.3, 28.5),
        edge: true,
        verdict: Suspicious,
        reasons: &[LowHighFrequencyContent],
        v8_cutoff: 12750.0,
        v9_cutoff: 22050.0,
        v9_steepness: 0.0,
    },
    Row {
        case: "W4: EdgeStep, V6 decides",
        levels: (-20.0, -0.25, 14.22, 19450.0, 22050.0, 0.32, 17.48),
        edge: true,
        verdict: Suspicious,
        reasons: &[AmbiguousCutoff],
        v8_cutoff: 19450.0,
        v9_cutoff: 19450.0,
        v9_steepness: 35.55,
    },
    Row {
        case: "W5: EdgeStep, V6 decides",
        levels: (-20.0, -2.51, 9.88, 20150.0, 22050.0, 1.02, 22.35),
        edge: true,
        verdict: Suspicious,
        reasons: &[AmbiguousCutoff],
        v8_cutoff: 20150.0,
        v9_cutoff: 20150.0,
        v9_steepness: 24.7,
    },
    Row {
        case: "above the lossy range, V8 does not fire",
        levels: (-20.0, 0.0, 11.0, 20450.0, 22050.0, 1.0, 16.0),
        edge: true,
        verdict: Real,
        reasons: &[],
        v8_cutoff: 20450.0,
        v9_cutoff: 22050.0,
        v9_steepness: 0.0,
    },
    Row {
        case: "above the lossy range, V8 decides",
        levels: (-20.0, 0.0, 12.0, 20450.0, 22050.0, 1.0, 16.0),
        edge: true,
        verdict: Suspicious,
        reasons: &[AmbiguousCutoff],
        v8_cutoff: 20450.0,
        v9_cutoff: 20450.0,
        v9_steepness: 30.0,
    },
    Row {
        case: "fs >= ambiguous_max_cutoff_hz: V10 decides",
        levels: (-20.0, 0.0, 12.0, 20850.0, 22050.0, 1.0, 16.0),
        edge: true,
        verdict: Real,
        reasons: &[],
        v8_cutoff: 20850.0,
        v9_cutoff: 22050.0,
        v9_steepness: 0.0,
    },
    Row {
        case: "a low-pass below the lossy range",
        levels: (-15.6, 0.0, 60.0, 12750.0, 12600.0, 55.0, 0.2),
        edge: false,
        verdict: Suspicious,
        reasons: &[AmbiguousCutoff],
        v8_cutoff: 12750.0,
        v9_cutoff: 12750.0,
        v9_steepness: 150.0,
    },
];

#[test]
fn rf04_a_content_edge_is_reported_as_the_content_extent_and_no_verdict_changes() {
    let (old, new) = (v8(), v9());
    let flac = stream(AudioCodec::Flac, 44_100, None);
    for row in &ROWS {
        let (h, g, d, fs, fe, d_q, r) = row.levels;
        let x = m(h, g, d, fs, fe, Some(d_q), Some(r));
        let case = row.case;
        // ContentEdge does not read edge.content_edge_cutoff.
        assert_eq!(
            is_content_edge(&x, &new),
            row.edge,
            "{case}: v9 content edge"
        );
        assert_eq!(
            is_content_edge(&x, &old),
            row.edge,
            "{case}: v8 content edge"
        );
        for (which, p) in [("v8", &old), ("v9", &new)] {
            assert_eq!(
                decide(&x, p),
                (row.verdict, row.reasons.to_vec()),
                "{case}: {which} verdict"
            );
        }
        let verdict = row.verdict;
        assert_eq!(
            fake_evidence(&x, &old, flac.codec, None, verdict),
            fake_evidence(&x, &new, flac.codec, None, verdict),
            "{case}: the same evidence"
        );
        let c8 = reported_cutoff(&flac, &x, &old);
        let c9 = reported_cutoff(&flac, &x, &new);
        assert_close(
            c8.frequency_hz,
            row.v8_cutoff,
            &format!("{case}: v8 cutoff"),
        );
        assert_close(
            c9.frequency_hz,
            row.v9_cutoff,
            &format!("{case}: v9 cutoff"),
        );
        assert_close(
            c9.steepness_db_per_khz,
            row.v9_steepness,
            &format!("{case}: v9 steepness"),
        );
        assert_eq!(c9.noise_floor_db, -95.0, "{case}: the noise floor is F");
        // cutoff_estimate keeps the f_step rule with every params file (section 2).
        assert_eq!(cutoff_estimate(&x, &new), c8, "{case}: f_step with v9");
        assert_eq!(cutoff_estimate(&x, &old), c8, "{case}: f_step with v8");
    }
}

// ---------------------------------------------------------------------------------------------
// Scenario: The v3 gap evidence of a content edge does not change
// ---------------------------------------------------------------------------------------------

#[test]
fn rf04_the_v3_gap_evidence_of_a_content_edge_does_not_change() {
    let p = v9();
    let flac = stream(AudioCodec::Flac, 44_100, None);
    let x = m(-15.6, 8.0, 7.4, 12_750.0, 18_700.0, Some(2.3), Some(28.5));
    let d = decide_track(&flac, &x, &p);
    assert_eq!((d.verdict, d.reasons.clone()), (Fake, vec![]));
    let evidence = fake_evidence(&x, &p, flac.codec, None, d.verdict);
    assert_eq!(evidence.len(), 1, "{evidence:?}");
    assert_eq!(evidence[0].kind, EvidenceKind::GapStep);
    assert_close(evidence[0].value, 8.0, "value");
    assert_close(evidence[0].threshold, 6.0, "threshold");
    assert_close(evidence[0].margin, 2.0, "margin");
    assert_close(
        reported_cutoff(&flac, &x, &p).frequency_hz,
        18_700.0,
        "the reported cutoff",
    );
}

// ---------------------------------------------------------------------------------------------
// Scenario Outline: A content edge needs the edge measurements
// ---------------------------------------------------------------------------------------------

#[test]
fn rf04_a_content_edge_needs_the_edge_measurements() {
    // (rate, fe, D_Q, R, params)
    let rows = [
        (
            32_000,
            16_000.0,
            Some(2.3),
            None,
            "DetectionParams v9",
            v9(),
        ),
        (
            44_100,
            22_050.0,
            None,
            None,
            "detection-params.v5.toml",
            v5(),
        ),
    ];
    for (rate, fe, d_q, r, case, p) in rows {
        let x = m(-15.6, 0.0, 7.4, 12_750.0, fe, d_q, r);
        assert!(!is_content_edge(&x, &p), "{case}: not a content edge");
        assert_eq!(decide(&x, &p), (Real, vec![]), "{case}");
        let c = reported_cutoff(&stream(AudioCodec::Flac, rate, None), &x, &p);
        assert_close(c.frequency_hz, 12_750.0, &format!("{case}: cutoff"));
        assert_close(c.steepness_db_per_khz, 18.5, &format!("{case}: steepness"));
    }
}

// ---------------------------------------------------------------------------------------------
// Scenario Outline: Older params files and a disabled key keep the v8 cutoff (the rows built on the
// struct; the rows that read a file or its text are in the audio crate)
// ---------------------------------------------------------------------------------------------

#[test]
fn rf04_older_params_and_a_disabled_key_keep_the_v8_cutoff() {
    let x = m(-15.6, 0.0, 7.4, 12_750.0, 22_050.0, Some(2.3), Some(28.5));
    let flac = stream(AudioCodec::Flac, 44_100, None);
    let mut disabled = v9();
    disabled
        .edge
        .as_mut()
        .expect("v9 has [edge]")
        .content_edge_cutoff = false;
    for (case, p, cutoff) in [
        ("DetectionParams v9", v9(), 22_050.0),
        ("v8", v8(), 12_750.0),
        ("v6", v6(), 12_750.0),
        ("v9 with content_edge_cutoff false", disabled, 12_750.0),
    ] {
        assert!(is_content_edge(&x, &p), "{case}: a content edge");
        assert_eq!(decide(&x, &p), (Real, vec![]), "{case}");
        assert_close(
            reported_cutoff(&flac, &x, &p).frequency_hz,
            cutoff,
            &format!("{case}: cutoff"),
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Scenario Outline: The edge step is the content edge inside the lossy range
// ---------------------------------------------------------------------------------------------

#[test]
fn rf04_the_edge_step_is_the_content_edge_inside_the_lossy_range() {
    let rows = [
        (12_750.0, false),
        (14_450.0, false),
        (14_500.0, true),
        (19_450.0, true),
        (20_250.0, true),
        (20_300.0, false),
        (20_450.0, false),
    ];
    for (fs, edge_step) in rows {
        let x = Measurements {
            upper_level_db: Some(-47.06),
            upper_burst_db: Some(2.86),
            ..m(-20.0, -0.25, 14.22, fs, 22_050.0, Some(0.32), Some(17.48))
        };
        for (which, p) in [("v9", v9()), ("v6", v6())] {
            assert!(is_content_edge(&x, &p), "fs {fs} {which}: a content edge");
            assert_eq!(
                is_edge_step(&x, &p),
                edge_step,
                "fs {fs} {which}: edge step"
            );
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Scenario Outline: A lossy file with a content edge keeps its v8 cutoff and verdict (@RF-15)
// ---------------------------------------------------------------------------------------------

#[test]
fn rf15_a_lossy_file_with_a_content_edge_keeps_its_v8_cutoff_and_verdict() {
    let rows = [
        (AudioCodec::Mp3, 44_100, 320, 22_050.0, 20_500.0, Some(80)),
        (AudioCodec::Aac, 44_100, 256, 22_050.0, 19_000.0, Some(96)),
        (AudioCodec::Opus, 48_000, 160, 24_000.0, 20_000.0, None),
    ];
    for (codec, rate, b, fe, c_exp, estimate) in rows {
        let s = stream(codec, rate, Some(b));
        let x = m(-15.6, 0.0, 7.4, 12_750.0, fe, Some(2.3), Some(28.5));
        let case = format!("{codec:?} {b}");
        for (which, p) in [("v8", v8()), ("v9", v9())] {
            assert!(is_content_edge(&x, &p), "{case} {which}: a content edge");
            assert_eq!(expected_cutoff_hz(&s, &p), Some(c_exp), "{case} {which}");
            let d = decide_track(&s, &x, &p);
            assert_eq!(d.verdict, Suspicious, "{case} {which}");
            assert_eq!(d.reasons, [CutoffBelowDeclared], "{case} {which}");
            assert_eq!(d.estimated_source_bitrate_kbps, estimate, "{case} {which}");
            let shortfall = expected_cutoff_hz(&s, &p).map(|c| c - 12_750.0);
            assert!(
                fake_evidence(&x, &p, codec, shortfall, d.verdict).is_empty(),
                "{case} {which}: empty evidence"
            );
            let c = reported_cutoff(&s, &x, &p);
            assert_close(c.frequency_hz, 12_750.0, &format!("{case} {which}: cutoff"));
            assert_close(
                c.steepness_db_per_khz,
                18.5,
                &format!("{case} {which}: steepness"),
            );
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Scenario: Parameters come from the versioned file; Valid parameter files deserialise and validate
// (the default DetectionParams of the code)
// ---------------------------------------------------------------------------------------------

#[test]
fn rf04_the_defaults_are_v9_with_the_content_edge_cutoff() {
    let p = DetectionParams::default();
    p.validate().expect("the defaults are valid");
    assert_eq!(p.algorithm_version, 9);
    assert!(
        p.edge
            .as_ref()
            .expect("the defaults have [edge]")
            .content_edge_cutoff,
        "edge.content_edge_cutoff is true"
    );
    assert_eq!(
        p,
        v9(),
        "the defaults are v8's values plus content_edge_cutoff"
    );
}
