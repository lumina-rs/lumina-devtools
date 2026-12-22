//! Perfetto / Chrome Trace Event JSON exporter for [`TraceSession`].
//!
//! Produces standard Chrome Trace Event format (`{"traceEvents":[...]}`) that
//! opens directly in `ui.perfetto.dev` and `chrome://tracing`.

use std::io::Write;

use serde_json::{Map, Value, json};

use super::{TraceError, TraceSession};

/// Exports `session` as a Perfetto / Chrome Trace Event JSON string.
#[must_use]
pub fn export_chrome_trace_json(session: &TraceSession) -> String {
    let mut buf = Vec::with_capacity(4096);
    if write_chrome_trace_json(session, &mut buf).is_ok() {
        String::from_utf8(buf).unwrap_or_default()
    } else {
        String::from("{\"traceEvents\":[]}")
    }
}

/// Writes `session` as Perfetto / Chrome Trace Event JSON to `writer`.
///
/// # Errors
/// Returns [`TraceError::Io`] if writing fails.
pub fn write_chrome_trace_json(
    session: &TraceSession,
    writer: &mut impl Write,
) -> Result<(), TraceError> {
    let mut events: Vec<Value> = Vec::new();

    // Thread metadata names
    events.push(json!({
        "ph": "M",
        "pid": 1,
        "tid": 1,
        "name": "thread_name",
        "args": { "name": "Lumina Main" }
    }));
    events.push(json!({
        "ph": "M",
        "pid": 1,
        "tid": 2,
        "name": "thread_name",
        "args": { "name": "Lumina GPU Passes" }
    }));

    for frame in session.frames() {
        for span in &frame.spans {
            let mut args = Map::new();
            args.insert("target".into(), Value::String(span.target.clone()));
            args.insert(
                "level".into(),
                Value::String(span.level.as_str().to_owned()),
            );
            args.insert("frame".into(), json!(frame.frame_number));
            for (k, v) in &span.fields {
                args.insert(k.clone(), Value::String(v.clone()));
            }
            events.push(json!({
                "name": span.name,
                "cat": span.phase.label(),
                "ph": "X",
                "ts": frame.start_us.saturating_add(span.start_offset_us),
                "dur": span.duration_us,
                "pid": 1,
                "tid": 1,
                "args": Value::Object(args),
            }));

            for ev in &span.pinned_events {
                let mut ev_args = Map::new();
                ev_args.insert("target".into(), Value::String(ev.target.clone()));
                ev_args.insert("level".into(), Value::String(ev.level.as_str().to_owned()));
                for (k, v) in &ev.fields {
                    ev_args.insert(k.clone(), Value::String(v.clone()));
                }
                events.push(json!({
                    "name": ev.message,
                    "cat": ev.target,
                    "ph": "i",
                    "s": "t",
                    "ts": frame.start_us.saturating_add(ev.offset_us),
                    "pid": 1,
                    "tid": 1,
                    "args": Value::Object(ev_args),
                }));
            }
        }

        // GPU pass track (tid = 2)
        let mut gpu_cursor_us = frame.start_us as f64;
        for pass in &frame.gpu_passes {
            events.push(json!({
                "name": pass.label,
                "cat": "GPU",
                "ph": "X",
                "ts": gpu_cursor_us,
                "dur": pass.gpu_us,
                "pid": 1,
                "tid": 2,
                "args": { "frame": frame.frame_number },
            }));
            gpu_cursor_us += pass.gpu_us;
        }

        // Counter track: damage rects, layout diff, quad uploads
        let total_quads: u32 = frame
            .quad_uploads
            .iter()
            .fold(0_u32, |acc, q| acc.saturating_add(q.instances));
        let total_batches: u32 = frame
            .quad_uploads
            .iter()
            .fold(0_u32, |acc, q| acc.saturating_add(q.batches));
        events.push(json!({
            "name": "Frame Counters",
            "ph": "C",
            "ts": frame.start_us,
            "pid": 1,
            "args": {
                "damage_rects": frame.damage_rects.len(),
                "quad_instances": total_quads,
                "quad_batches": total_batches,
                "text_cache_misses": frame.text_cache_misses,
                "shelf_evictions": frame.shelf_evictions,
            }
        }));
    }

    let doc = json!({
        "displayTimeUnit": "ms",
        "traceEvents": events,
    });
    serde_json::to_writer(writer, &doc)
        .map_err(|err| TraceError::Io(std::io::Error::other(err)))?;
    Ok(())
}
