//! Property tests for `lumina-devtools` wire protocol serialization,
//! malformed/truncated frame decoding, and extreme numeric inputs.

#![cfg(not(target_arch = "wasm32"))]

use lumina_devtools::protocol::{
    InspectorCommand, LiveProperty, LivePropertyField, ProtocolMessage, SyntheticInput,
    WindowSummary, WireDebugOverlayMode,
};
use proptest::prelude::*;

fn proptest_config(default_cases: u32) -> ProptestConfig {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(default_cases);
    ProptestConfig {
        cases,
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

fn finite_f32() -> impl Strategy<Value = f32> {
    prop_oneof![
        -100_000.0f32..100_000.0,
        Just(0.0f32),
        Just(-0.0f32),
        Just(1.0f32),
        Just(f32::MAX / 4.0),
        Just(f32::MIN / 4.0),
    ]
}

fn debug_overlay_mode_strategy() -> impl Strategy<Value = WireDebugOverlayMode> {
    prop_oneof![
        Just(WireDebugOverlayMode::None),
        Just(WireDebugOverlayMode::ZIndex),
        Just(WireDebugOverlayMode::RenderLayer),
        Just(WireDebugOverlayMode::MaterialId),
        Just(WireDebugOverlayMode::Wireframe),
    ]
}

fn synthetic_input_strategy() -> impl Strategy<Value = SyntheticInput> {
    prop_oneof![
        (finite_f32(), finite_f32()).prop_map(|(x, y)| SyntheticInput::PointerMove { x, y }),
        (finite_f32(), finite_f32(), any::<u8>())
            .prop_map(|(x, y, button)| { SyntheticInput::PointerDown { x, y, button } }),
        (finite_f32(), finite_f32(), any::<u8>())
            .prop_map(|(x, y, button)| { SyntheticInput::PointerUp { x, y, button } }),
        (finite_f32(), finite_f32(), any::<u8>())
            .prop_map(|(x, y, button)| { SyntheticInput::Click { x, y, button } }),
        (
            prop::option::of(finite_f32()),
            prop::option::of(finite_f32()),
            finite_f32(),
            finite_f32(),
        )
            .prop_map(|(x, y, lines_x, lines_y)| SyntheticInput::Scroll {
                x,
                y,
                lines_x,
                lines_y,
            }),
        (
            prop_oneof![
                Just("enter".to_owned()),
                Just("escape".to_owned()),
                Just("tab".to_owned()),
                Just("a".to_owned()),
                ".{0,12}",
            ],
            prop::collection::vec(
                prop_oneof![
                    Just("shift".to_owned()),
                    Just("ctrl".to_owned()),
                    Just("alt".to_owned()),
                    Just("meta".to_owned()),
                    "[a-z]{0,8}",
                ],
                0..4
            ),
        )
            .prop_map(|(key, modifiers)| SyntheticInput::KeyPress { key, modifiers }),
        ".{0,32}".prop_map(|text| SyntheticInput::Text { text }),
    ]
}

fn live_property_strategy() -> impl Strategy<Value = LiveProperty> {
    prop_oneof![
        (0.0f32..=1.0).prop_map(LiveProperty::Opacity),
        (
            0.0f32..=128.0,
            0.0f32..=128.0,
            0.0f32..=128.0,
            0.0f32..=128.0
        )
            .prop_map(|(a, b, c, d)| LiveProperty::CornerRadius([a, b, c, d])),
        (0.0f32..=64.0).prop_map(LiveProperty::Gap),
        (0.0f32..=1.0, 0.0f32..=1.0, 0.0f32..=1.0, 0.0f32..=1.0)
            .prop_map(|(r, g, b, a)| LiveProperty::Background([r, g, b, a])),
    ]
}

fn live_property_field_strategy() -> impl Strategy<Value = LivePropertyField> {
    prop_oneof![
        Just(LivePropertyField::Background),
        Just(LivePropertyField::Opacity),
        Just(LivePropertyField::CornerRadius),
        Just(LivePropertyField::Gap),
    ]
}

fn inspector_command_strategy() -> impl Strategy<Value = InspectorCommand> {
    prop_oneof![
        Just(InspectorCommand::RequestSnapshot),
        any::<u64>().prop_map(|id| InspectorCommand::Highlight { id }),
        any::<u64>().prop_map(|id| InspectorCommand::Select { id }),
        Just(InspectorCommand::ClearSelection),
        any::<u64>().prop_map(|id| InspectorCommand::RequestNodeStyle { id }),
        (any::<u64>(), live_property_strategy())
            .prop_map(|(id, property)| InspectorCommand::SetProperty { id, property }),
        (any::<u64>(), live_property_field_strategy())
            .prop_map(|(id, field)| InspectorCommand::ClearProperty { id, field }),
        Just(InspectorCommand::ClearAllProperties),
        Just(InspectorCommand::RequestWindowInfo),
        (finite_f32(), finite_f32())
            .prop_map(|(width, height)| InspectorCommand::Resize { width, height }),
        Just(InspectorCommand::EnableFrameCapture),
        Just(InspectorCommand::DisableFrameCapture),
        debug_overlay_mode_strategy().prop_map(|mode| InspectorCommand::SetDebugOverlay { mode }),
        ("[a-z]{1,10}", prop::option::of("[a-z_]{1,12}"))
            .prop_map(|(level, target)| { InspectorCommand::EnableTracing { level, target } }),
        Just(InspectorCommand::DisableTracing),
        (any::<u64>(), synthetic_input_strategy())
            .prop_map(|(seq, input)| InspectorCommand::InjectInput { seq, input }),
        Just(InspectorCommand::CaptureScreenshot),
        Just(InspectorCommand::StartContinuityRecording),
        Just(InspectorCommand::StopContinuityRecording),
        Just(InspectorCommand::ListWindows),
        "[a-z0-9_-]{1,16}".prop_map(|window_id| InspectorCommand::SelectWindow { window_id }),
    ]
}

fn window_summary_strategy() -> impl Strategy<Value = WindowSummary> {
    (
        "[a-z0-9_-]{1,16}",
        ".{0,24}",
        any::<u32>(),
        any::<u32>(),
        (0.5f32..=4.0).prop_map(f64::from),
        any::<bool>(),
        any::<bool>(),
    )
        .prop_map(
            |(id, title, width, height, scale_factor, is_primary, is_focused)| {
                WindowSummary::new(
                    id,
                    title,
                    width,
                    height,
                    scale_factor,
                    is_primary,
                    is_focused,
                )
            },
        )
}

fn protocol_message_strategy() -> impl Strategy<Value = ProtocolMessage> {
    prop_oneof![
        inspector_command_strategy().prop_map(ProtocolMessage::Command),
        (any::<u64>(), prop::option::of(".{0,32}"))
            .prop_map(|(seq, error)| ProtocolMessage::InputAck { seq, error }),
        (
            any::<i32>(),
            any::<i32>(),
            any::<u32>(),
            any::<u32>(),
            finite_f32().prop_map(f64::from),
        )
            .prop_map(|(x, y, w, h, scale)| ProtocolMessage::WindowInfo {
                content_x: x,
                content_y: y,
                content_width: w,
                content_height: h,
                scale_factor: scale,
            }),
        (any::<u32>(), any::<u32>(), "[A-Za-z0-9+/=]{0,64}").prop_map(|(w, h, b64)| {
            ProtocolMessage::Screenshot {
                width: w,
                height: h,
                png_base64: b64,
            }
        }),
        ".{0,40}".prop_map(|reason| ProtocolMessage::ScreenshotFailed { reason }),
        Just(ProtocolMessage::ContinuityRecordingStarted),
        ".{0,40}".prop_map(|reason| ProtocolMessage::ContinuityFailed { reason }),
        prop::option::of(any::<u64>()).prop_map(|id| ProtocolMessage::SelectionChanged { id }),
        (
            prop::collection::vec(window_summary_strategy(), 0..4),
            prop::option::of("[a-z0-9_-]{1,16}"),
        )
            .prop_map(
                |(windows, selected_window_id)| ProtocolMessage::WindowList {
                    windows,
                    selected_window_id,
                }
            ),
        "[a-z0-9_-]{1,16}".prop_map(|window_id| ProtocolMessage::WindowSelected { window_id }),
        ("[a-z0-9_-]{1,16}", ".{0,40}").prop_map(|(window_id, reason)| {
            ProtocolMessage::WindowSelectFailed { window_id, reason }
        }),
    ]
}

proptest! {
    #![proptest_config(proptest_config(256))]

    /// 1. Every generated `ProtocolMessage` round-trips cleanly through JSON
    ///    with identical canonical serialization on second pass.
    #[test]
    fn protocol_message_json_round_trip(msg in protocol_message_strategy()) {
        let json1 = serde_json::to_string(&msg).expect("serialize ProtocolMessage");
        let back: ProtocolMessage =
            serde_json::from_str(&json1).expect("deserialize ProtocolMessage");
        let json2 = serde_json::to_string(&back).expect("re-serialize ProtocolMessage");
        let val1: serde_json::Value = serde_json::from_str(&json1).expect("parse json1");
        let val2: serde_json::Value = serde_json::from_str(&json2).expect("parse json2");
        prop_assert_eq!(val1, val2);
    }

    /// 2. Arbitrary truncated or mutated JSON frames NEVER panic when decoded
    ///    into `ProtocolMessage` or `InspectorCommand`.
    #[test]
    fn arbitrary_and_truncated_json_never_panics(
        msg in protocol_message_strategy(),
        cut in 0usize..256,
        garbage in prop::collection::vec(any::<u8>(), 0..128),
    ) {
        let valid = serde_json::to_string(&msg).expect("serialize");
        let cut = cut.min(valid.len());
        if valid.is_char_boundary(cut) {
            let truncated = &valid[..cut];
            let _ = serde_json::from_str::<ProtocolMessage>(truncated);
            let _ = serde_json::from_str::<InspectorCommand>(truncated);
        }
        let _ = serde_json::from_slice::<ProtocolMessage>(&garbage);
        let _ = serde_json::from_slice::<InspectorCommand>(&garbage);
    }

    /// 3. Extreme / out-of-range JSON coordinates (`u64::MAX`, `1e309`, `NaN`,
    ///    `Infinity`, `-1e40`) decode cleanly or return `Err` without panicking.
    #[test]
    fn extreme_numeric_wire_payloads_never_panic(
        x in prop_oneof![
            Just("0".to_owned()),
            Just("1e309".to_owned()),
            Just("-1e309".to_owned()),
            Just("3.4028235e38".to_owned()),
            Just("18446744073709551615".to_owned()),
            Just("null".to_owned()),
            Just("\"NaN\"".to_owned()),
            Just("\"Infinity\"".to_owned()),
        ],
        y in prop_oneof![
            Just("0".to_owned()),
            Just("1e309".to_owned()),
            Just("-3.4028235e38".to_owned()),
            Just("null".to_owned()),
        ],
        seq in prop_oneof![
            Just("0".to_owned()),
            Just("18446744073709551615".to_owned()),
            Just("99999999999999999999999999".to_owned()),
            Just("-1".to_owned()),
        ],
    ) {
        let payload = format!(
            r#"{{"type":"Command","method":"InjectInput","seq":{seq},"input":{{"kind":"click","x":{x},"y":{y},"button":0}}}}"#
        );
        let _ = serde_json::from_str::<ProtocolMessage>(&payload);
    }
}
