//! Integration and property tests for `lumina_devtools::trace`.

#![cfg(feature = "trace-capture")]

use lumina_devtools::trace::{
    AnomalyKind, CallsiteInfo, CallsiteKind, DominantPhase, FRAME_SPAN_NAME, FieldEntry,
    FieldValue, FrameChunk, SwimlaneTrack, TRACE_MAGIC, TraceAnalyzerConfig, TraceBudget,
    TraceCapture, TraceCaptureMetadata, TraceError, TraceLevel, TraceRecord, TraceRingConfig,
    TraceRingLayer, TraceSession, WireframeNode, decode_trace, encode_trace,
    export_chrome_trace_json, fuzz_decode_trace,
};
use proptest::prelude::*;
use tracing_subscriber::layer::SubscriberExt;

#[test]
fn ring_captures_full_frame_hierarchy_and_indexes_all_lenses() {
    let (layer, handle) = TraceRingLayer::new(
        TraceRingConfig::default()
            .with_app_name("test-app")
            .with_target_fps(60.0),
    );
    let subscriber = tracing_subscriber::registry().with(layer);

    tracing::subscriber::with_default(subscriber, || {
        // Frame 1: layout churn, damage rect, drag interaction, quad/text uploads, user span
        {
            let _frame = tracing::trace_span!(
                FRAME_SPAN_NAME,
                frame = 1_u64,
                width = 1280_u32,
                height = 720_u32
            )
            .entered();
            {
                let _layout = tracing::trace_span!(
                    "ViewTree::compute_layout_with_text",
                    width = 1280.0_f64,
                    height = 720.0_f64
                )
                .entered();
                {
                    let _diff = tracing::debug_span!("view_tree_diff_with_text").entered();
                    tracing::debug!(
                        created = 4_u32,
                        style_updated = 2_u32,
                        children_updated = 1_u32,
                        fully_reused = 93_u32,
                        "layout diff with text complete"
                    );
                }
            }
            tracing::trace!(
                x = 120_u32,
                y = 40_u32,
                w = 320_u32,
                h = 64_u32,
                "Damage region marked"
            );
            tracing::trace!(view_id = 77_u64, "DragInteraction — entered target");
            tracing::trace!(
                instances = 140_u32,
                batches = 3_u32,
                has_blur = true,
                material_count = 2_u32,
                buffer = "foreground",
                "quad buffer upload"
            );
            tracing::trace!(glyphs = 512_u32, pipeline = "styled", "text buffer upload");
            tracing::debug!(y = 64_u32, glyphs = 18_u32, "Evicted a glyph atlas shelf");
            {
                let _user = tracing::info_span!("fetch_orders", count = 12_u64).entered();
                tracing::info!("loaded orders");
            }
        }

        // Frame 2: emits 1-frame-delayed GPU timings belonging to Frame 1
        {
            let _frame = tracing::trace_span!(
                FRAME_SPAN_NAME,
                frame = 2_u64,
                width = 1280_u32,
                height = 720_u32
            )
            .entered();
            tracing::debug!(
                frame = 2_u64,
                gpu_frame = 1_u64,
                gpu_us = 1850.5_f64,
                pass = "shape_pass",
                "GPU pass timing"
            );
            tracing::debug!(
                frame = 2_u64,
                gpu_frame = 1_u64,
                gpu_total_us = 1850.5_f64,
                passes = 1_u32,
                "GPU frame timing"
            );
        }
    });

    // Freeze and verify nothing is captured while disarmed
    handle.set_armed(false);
    assert!(!handle.is_armed());

    let raw = handle.freeze_capture();
    assert_eq!(raw.metadata.app_name, "test-app");
    assert_eq!(raw.frames.len(), 2);

    // Binary round-trip
    let encoded = encode_trace(&raw);
    assert_eq!(&encoded[..4], TRACE_MAGIC);
    let decoded = decode_trace(&encoded).expect("valid trace must decode");
    assert_eq!(raw, decoded);

    // Indexed session verification
    let session = decoded.into_session();
    assert_eq!(session.frames().len(), 2);

    let f1 = session.frame(0).unwrap();
    assert_eq!(f1.frame_number, 1);
    assert_eq!(f1.viewport, (1280, 720));
    assert_eq!(f1.damage_rects, vec![[120.0, 40.0, 320.0, 64.0]]);
    let diff = f1.diff_stats.expect("layout diff parsed");
    assert_eq!(diff.created, 4);
    assert_eq!(diff.fully_reused, 93);
    assert!((diff.reuse_ratio() - 0.93).abs() < 1e-4);
    assert_eq!(f1.quad_uploads.len(), 1);
    assert_eq!(f1.quad_uploads[0].instances, 140);
    assert_eq!(f1.quad_uploads[0].batches, 3);
    assert!(f1.quad_uploads[0].has_blur);
    assert_eq!(f1.quad_uploads[0].material_count, 2);
    assert_eq!(f1.text_uploads.len(), 1);
    assert_eq!(f1.text_uploads[0].glyphs, 512);
    assert_eq!(f1.shelf_evictions, 1);

    // Delayed GPU timings from Frame 2 must align onto Frame 1
    assert_eq!(f1.gpu_passes.len(), 1);
    assert_eq!(f1.gpu_passes[0].label, "shape_pass");
    assert!((f1.gpu_passes[0].gpu_us - 1850.5).abs() < 1e-6);
    assert!((f1.gpu_total_us.unwrap() - 1850.5).abs() < 1e-6);

    // User app span appears in flamegraph
    assert!(f1.spans.iter().any(|s| s.name == "fetch_orders"));

    // Anomaly pins & state-machine swimlanes
    assert!(
        f1.anomalies
            .iter()
            .any(|a| a.kind == AnomalyKind::LayoutChurn)
    );
    assert!(
        f1.anomalies
            .iter()
            .any(|a| a.kind == AnomalyKind::CacheChurn)
    );
    assert!(
        f1.anomalies
            .iter()
            .any(|a| a.kind == AnomalyKind::Interaction)
    );
    assert_eq!(session.swimlanes().len(), 1);
    assert_eq!(session.swimlanes()[0].track, SwimlaneTrack::Drag);
    assert_eq!(session.swimlanes()[0].view_id, Some(77));

    // Perfetto / Chrome Trace JSON export produces valid JSON with CPU + GPU + Counter events
    let chrome_json = export_chrome_trace_json(&session);
    let parsed: serde_json::Value =
        serde_json::from_str(&chrome_json).expect("valid Chrome Trace JSON");
    let events = parsed["traceEvents"].as_array().expect("traceEvents array");
    assert!(
        events
            .iter()
            .any(|e| e["name"] == "fetch_orders" && e["ph"] == "X")
    );
    assert!(
        events
            .iter()
            .any(|e| e["name"] == "shape_pass" && e["cat"] == "GPU")
    );
    assert!(
        events
            .iter()
            .any(|e| e["name"] == "Frame Counters" && e["ph"] == "C")
    );
}

#[test]
fn ring_eviction_caps_memory_and_tracks_drops() {
    let cfg = TraceRingConfig {
        max_bytes: 4096, // tight cap to force eviction
        ..TraceRingConfig::default()
    };
    let (layer, handle) = TraceRingLayer::new(cfg);
    let subscriber = tracing_subscriber::registry().with(layer);

    tracing::subscriber::with_default(subscriber, || {
        for frame in 0_u64..80 {
            let _f =
                tracing::trace_span!(FRAME_SPAN_NAME, frame, width = 800_u32, height = 600_u32)
                    .entered();
            for i in 0_u32..10 {
                tracing::trace!(x = i, y = i, w = 10_u32, h = 10_u32, "Damage region marked");
            }
        }
    });

    let (sealed, bytes, dropped_frames, dropped_records) = handle.stats();
    assert!(
        sealed > 0 && sealed < 80,
        "expected ring eviction, got {sealed} frames"
    );
    assert!(bytes <= 4096, "ring exceeded byte cap: {bytes}");
    assert!(dropped_frames > 0);
    assert!(dropped_records > 0);

    let capture = handle.freeze_capture();
    assert_eq!(capture.metadata.dropped_frames, dropped_frames);
    assert_eq!(capture.metadata.dropped_records, dropped_records);
    let session = capture.into_session();
    assert!(session.frames().iter().any(|f| {
        f.anomalies
            .iter()
            .any(|a| a.kind == AnomalyKind::DroppedRecords)
    }));
}

#[test]
fn disarmed_recorder_ignores_new_events() {
    let cfg = TraceRingConfig {
        start_armed: false,
        ..TraceRingConfig::default()
    };
    let (layer, handle) = TraceRingLayer::new(cfg);
    let subscriber = tracing_subscriber::registry().with(layer);

    tracing::subscriber::with_default(subscriber, || {
        {
            let _f = tracing::trace_span!(
                FRAME_SPAN_NAME,
                frame = 1_u64,
                width = 640_u32,
                height = 480_u32
            )
            .entered();
            tracing::info!("should not be recorded");
        }
        assert!(handle.freeze_capture().frames.is_empty());

        handle.set_armed(true);
        {
            let _f = tracing::trace_span!(
                FRAME_SPAN_NAME,
                frame = 2_u64,
                width = 640_u32,
                height = 480_u32
            )
            .entered();
            tracing::info!("recorded");
        }
    });
    assert_eq!(handle.freeze_capture().frames.len(), 1);
}

#[test]
fn decoder_rejects_corrupt_and_truncated_payloads_cleanly() {
    assert!(matches!(decode_trace(&[]), Err(TraceError::UnexpectedEof)));
    assert!(matches!(
        decode_trace(b"NOPE\x01\x00\x00\x00"),
        Err(TraceError::InvalidMagic)
    ));
    assert!(matches!(
        decode_trace(b"LMTR\x63\x00\x00\x00"),
        Err(TraceError::UnsupportedVersion(99))
    ));

    // Truncate every prefix of a valid capture and ensure clean error, never panic.
    let capture = TraceCapture {
        metadata: TraceCaptureMetadata::default(),
        strings: vec![
            "lumina.frame".into(),
            "lumina::engine".into(),
            "Root".into(),
        ],
        callsites: vec![CallsiteInfo {
            id: 0,
            name: 0,
            target: 1,
            level: TraceLevel::Trace,
            kind: CallsiteKind::Span,
            file: None,
            line: Some(12),
        }],
        frames: vec![FrameChunk {
            frame_number: 1,
            start_us: 100,
            end_us: 2500,
            viewport: (1280, 720),
            dropped_before: 0,
            records: vec![
                TraceRecord::SpanOpen {
                    wire_id: 1,
                    parent_id: None,
                    callsite_id: 0,
                    ts_us: 100,
                    fields: vec![FieldEntry {
                        name: 0,
                        value: FieldValue::Rect([1.0, 2.0, 3.0, 4.0]),
                    }],
                },
                TraceRecord::SpanClose {
                    wire_id: 1,
                    duration_us: 2400,
                },
            ],
            wireframe: Some(vec![WireframeNode {
                view_id: 1,
                parent_id: None,
                key: Some(0),
                role: 2,
                bounds: [0.0, 0.0, 1280.0, 720.0],
            }]),
        }],
    };
    let encoded = encode_trace(&capture);
    for len in 0..encoded.len() {
        assert!(decode_trace(&encoded[..len]).is_err());
    }
    let session = TraceSession::from_capture(decode_trace(&encoded).unwrap());
    assert_eq!(
        session.frames()[0].dominant_phase,
        DominantPhase::Compositor
    );
    assert!(session.wireframe_for_frame(0).is_some());
}

proptest! {
    #[test]
    fn proptest_codec_roundtrip(
        frame_num in any::<u64>(),
        start_us in 0_u64..1_000_000_000,
        dur_us in 0_u64..100_000,
        i_val in any::<i64>(),
        u_val in any::<u64>(),
        b_val in any::<bool>(),
        view_id in any::<u64>(),
        rect in proptest::array::uniform4(-10_000.0_f32..10_000.0_f32),
    ) {
        let mut metadata = TraceCaptureMetadata::default();
        metadata.app_name = "prop-app".into();
        metadata.platform = "test".into();
        metadata.target_fps = 120.0;
        metadata.viewport = (1920, 1080);
        metadata.dropped_records = 3;
        metadata.dropped_frames = 1;
        let capture = TraceCapture {
            metadata,
            strings: vec![
                "lumina.frame".into(),
                "lumina::engine".into(),
                "i".into(),
                "u".into(),
                "b".into(),
                "v".into(),
                "r".into(),
            ],
            callsites: vec![CallsiteInfo {
                id: 0,
                name: 0,
                target: 1,
                level: TraceLevel::Debug,
                kind: CallsiteKind::Span,
                file: Some(1),
                line: Some(42),
            }],
            frames: vec![FrameChunk {
                frame_number: frame_num,
                start_us,
                end_us: start_us + dur_us,
                viewport: (1920, 1080),
                dropped_before: 2,
                records: vec![
                    TraceRecord::SpanOpen {
                        wire_id: 1,
                        parent_id: None,
                        callsite_id: 0,
                        ts_us: start_us,
                        fields: vec![
                            FieldEntry { name: 2, value: FieldValue::I64(i_val) },
                            FieldEntry { name: 3, value: FieldValue::U64(u_val) },
                            FieldEntry { name: 4, value: FieldValue::Bool(b_val) },
                            FieldEntry { name: 5, value: FieldValue::ViewId(view_id) },
                            FieldEntry { name: 6, value: FieldValue::Rect(rect) },
                        ],
                    },
                    TraceRecord::SpanClose { wire_id: 1, duration_us: dur_us },
                ],
                wireframe: Some(vec![WireframeNode {
                    view_id,
                    parent_id: None,
                    key: Some(0),
                    role: 1,
                    bounds: rect,
                }]),
            }],
        };

        let bytes = encode_trace(&capture);
        let decoded = decode_trace(&bytes).expect("round-trip decode failed");
        prop_assert_eq!(capture, decoded);
    }

    #[test]
    fn proptest_fuzz_decode_never_panics(data in proptest::collection::vec(any::<u8>(), 0..512)) {
        fuzz_decode_trace(&data);
    }
}

#[test]
fn user_instrumentation_markers_custom_swimlanes_counters_and_analyzer_rules() {
    let (layer, handle) = TraceRingLayer::new(TraceRingConfig::default().with_app_name("user-app"));
    let subscriber = tracing_subscriber::registry().with(layer);

    tracing::subscriber::with_default(subscriber, || {
        let _frame = tracing::trace_span!(
            FRAME_SPAN_NAME,
            frame = 1_u64,
            width = 800_u32,
            height = 600_u32
        )
        .entered();
        handle.mark("opened settings");
        {
            let _sync = tracing::info_span!("sync_inbox").entered();
            tracing::info!(
                lumina.swimlane = "Network",
                endpoint = "/v1/inbox",
                "sync complete"
            );
            tracing::info!(
                lumina.counter = "active_nodes",
                value = 1420_u64,
                max = 2000_u64,
                unit = "nodes"
            );
            tracing::warn!(lumina.anomaly = "token_refresh_slow", "refreshed auth");
        }
    });

    let capture = handle.freeze_capture();
    let cfg = TraceAnalyzerConfig::default().with_phase_rule("sync_inbox", DominantPhase::Input);
    let session = capture.into_session_with_config(cfg);

    let custom_tracks = session.custom_swimlane_tracks();
    assert_eq!(custom_tracks, vec!["Markers", "Network"]);
    assert!(session.swimlanes().iter().any(|e| {
        e.track == SwimlaneTrack::Custom
            && e.track_name() == "Markers"
            && e.label == "opened settings"
    }));
    assert!(session.swimlanes().iter().any(|e| {
        e.track == SwimlaneTrack::Custom
            && e.track_name() == "Network"
            && e.label == "sync complete"
    }));

    let f0 = session.frame(0).expect("frame 0");
    assert_eq!(f0.custom_counters.len(), 1);
    assert_eq!(f0.custom_counters[0].name, "active_nodes");
    assert!((f0.custom_counters[0].value - 1420.0).abs() < 0.01);
    assert_eq!(f0.custom_counters[0].unit.as_deref(), Some("nodes"));
    assert!(f0.anomalies.iter().any(|a| a.kind == AnomalyKind::Marker));
    assert!(
        f0.anomalies
            .iter()
            .any(|a| { a.kind == AnomalyKind::UserAnomaly && a.label == "token_refresh_slow" })
    );
    assert!(
        f0.spans
            .iter()
            .any(|s| s.name == "sync_inbox" && s.phase == DominantPhase::Input),
        "custom phase rule must override default App phase"
    );
}

#[test]
fn spike_trigger_fires_outside_lock_and_respects_cooldown() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::Duration;

    let fired = Arc::new(AtomicUsize::new(0));
    let fired_cb = Arc::clone(&fired);
    let (layer, _handle) = TraceRingLayer::new(TraceRingConfig::default().on_frame_spike(
        0.5,
        Duration::from_secs(60),
        move |info, capture| {
            assert!(info.duration_us > info.threshold_us);
            assert!(!capture.frames.is_empty());
            fired_cb.fetch_add(1, Ordering::SeqCst);
        },
    ));
    let subscriber = tracing_subscriber::registry().with(layer);

    tracing::subscriber::with_default(subscriber, || {
        for frame_no in 1..=2_u64 {
            let _frame = tracing::trace_span!(FRAME_SPAN_NAME, frame = frame_no).entered();
            std::thread::sleep(Duration::from_millis(2));
        }
    });

    assert_eq!(
        fired.load(Ordering::SeqCst),
        1,
        "spike trigger should fire on first spike and respect cooldown on second"
    );
}

#[test]
fn redact_strings_scrubs_user_payloads_while_preserving_diagnostics() {
    let (layer, handle) = TraceRingLayer::new(TraceRingConfig::default());
    let subscriber = tracing_subscriber::registry().with(layer);

    tracing::subscriber::with_default(subscriber, || {
        let _frame = tracing::trace_span!(FRAME_SPAN_NAME, frame = 1_u64).entered();
        let _span = tracing::info_span!(
            "load_document",
            secret_path = "/Users/alice/tax-return-2026.pdf"
        )
        .entered();
        tracing::info!(
            user_email = "alice@example.com",
            "Opened private document tax-return-2026.pdf"
        );
        tracing::trace!(
            instances = 12_u32,
            batches = 1_u32,
            has_blur = false,
            material_count = 1_u32,
            buffer = "foreground",
            "quad buffer upload"
        );
    });

    let redacted = handle.freeze_capture().redact_strings();
    let encoded = encode_trace(&redacted);
    let decoded = decode_trace(&encoded).expect("redacted capture must decode");

    // Sensitive user strings must not survive anywhere in the string table.
    assert!(
        !decoded
            .strings
            .iter()
            .any(|s| s.contains("alice") || s.contains("tax-return")),
        "PII leaked into redacted string table: {:?}",
        decoded.strings
    );

    // Structural callsites and Lumina diagnostic telemetry must survive intact.
    let session = decoded.into_session();
    let f0 = session.frame(0).expect("frame 0");
    assert!(f0.spans.iter().any(|s| s.name == "load_document"));
    assert_eq!(f0.quad_uploads.len(), 1);
    assert_eq!(f0.quad_uploads[0].buffer, "foreground");
    assert_eq!(f0.quad_uploads[0].instances, 12);
}

#[test]
fn hotspots_ab_diff_and_ci_budget_checks() {
    let make_capture = |span_dur_us: u64, created_nodes: u32| -> TraceSession {
        let mut metadata = TraceCaptureMetadata::default();
        metadata.app_name = "bench".to_owned();
        metadata.target_fps = 60.0;
        let capture = TraceCapture {
            metadata,
            strings: vec![
                FRAME_SPAN_NAME.to_owned(),
                "lumina".to_owned(),
                "render_list".to_owned(),
                "layout diff complete".to_owned(),
                "created".to_owned(),
                "fully_reused".to_owned(),
            ],
            callsites: vec![
                CallsiteInfo {
                    id: 0,
                    name: 0,
                    target: 1,
                    level: TraceLevel::Trace,
                    kind: CallsiteKind::Span,
                    file: None,
                    line: None,
                },
                CallsiteInfo {
                    id: 1,
                    name: 2,
                    target: 1,
                    level: TraceLevel::Debug,
                    kind: CallsiteKind::Span,
                    file: None,
                    line: None,
                },
                CallsiteInfo {
                    id: 2,
                    name: 3,
                    target: 1,
                    level: TraceLevel::Debug,
                    kind: CallsiteKind::Event,
                    file: None,
                    line: None,
                },
            ],
            frames: vec![FrameChunk {
                frame_number: 1,
                start_us: 0,
                end_us: span_dur_us + 500,
                viewport: (1280, 720),
                dropped_before: 0,
                records: vec![
                    TraceRecord::SpanOpen {
                        wire_id: 1,
                        parent_id: None,
                        callsite_id: 0,
                        ts_us: 0,
                        fields: vec![],
                    },
                    TraceRecord::SpanOpen {
                        wire_id: 2,
                        parent_id: Some(1),
                        callsite_id: 1,
                        ts_us: 100,
                        fields: vec![],
                    },
                    TraceRecord::Event {
                        span_id: Some(2),
                        callsite_id: 2,
                        ts_us: 150,
                        message: Some(3),
                        fields: vec![
                            FieldEntry {
                                name: 4,
                                value: FieldValue::U64(u64::from(created_nodes)),
                            },
                            FieldEntry {
                                name: 5,
                                value: FieldValue::U64(100),
                            },
                        ],
                    },
                    TraceRecord::SpanClose {
                        wire_id: 2,
                        duration_us: span_dur_us,
                    },
                    TraceRecord::SpanClose {
                        wire_id: 1,
                        duration_us: span_dur_us + 500,
                    },
                ],
                wireframe: None,
            }],
        };
        capture.into_session()
    };

    let baseline = make_capture(10_000, 12);
    let candidate = make_capture(3_000, 0);

    let hotspots = candidate.hotspots();
    assert_eq!(hotspots.len(), 1);
    assert_eq!(hotspots[0].name, "render_list");
    assert_eq!(hotspots[0].self_us, 3_000);

    let diff = candidate.diff_against(&baseline);
    assert_eq!(diff.median_frame_delta_us, -7_000);
    assert!(diff.candidate_reuse_ratio > diff.baseline_reuse_ratio);
    assert!(
        diff.span_deltas
            .iter()
            .any(|d| d.name == "render_list" && d.delta_us == -7_000)
    );

    let tight_budget = TraceBudget::default()
        .max_p95_ms(5.0)
        .max_layout_churn_frames(0);
    assert!(candidate.check_budget(&tight_budget).is_ok());
    let errs = baseline
        .check_budget(&tight_budget)
        .expect_err("slow baseline should fail tight budget");
    assert_eq!(errs.len(), 2);
}
