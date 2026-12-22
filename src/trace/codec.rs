//! Deterministic binary `.lumina-trace` v1 encoder and decoder.
//!
//! Pure safe Rust (`unsafe_code = "forbid"`), zero slice indexing
//! (`indexing_slicing = "deny"`), and strict bounds/limit validation so
//! untrusted or truncated files fail cleanly with [`TraceError`].

use super::{
    CallsiteInfo, CallsiteKind, FieldEntry, FieldValue, FrameChunk, TraceCapture,
    TraceCaptureMetadata, TraceError, TraceLevel, TraceRecord, WireframeNode,
};

/// 4-byte magic prefix for `.lumina-trace` binary captures.
pub const TRACE_MAGIC: &[u8; 4] = b"LMTR";

/// Current binary format version.
pub const TRACE_FORMAT_VERSION: u16 = 1;

const MAX_STRINGS: usize = 262_144;
const MAX_CALLSITES: usize = 65_536;
const MAX_FRAMES: usize = 262_144;
const MAX_RECORDS_PER_FRAME: usize = 1_048_576;
const MAX_FIELDS_PER_RECORD: usize = 256;
const MAX_WIREFRAME_NODES: usize = 65_536;
const MAX_STRING_BYTES: usize = 1_048_576;

/// Encodes a [`TraceCapture`] into `.lumina-trace` v1 bytes.
#[must_use]
pub fn encode_trace(capture: &TraceCapture) -> Vec<u8> {
    let mut out = Vec::with_capacity(4096);

    // Header
    out.extend_from_slice(TRACE_MAGIC);
    out.extend_from_slice(&TRACE_FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes()); // reserved flags

    // Metadata
    write_str(&mut out, &capture.metadata.app_name);
    write_str(&mut out, &capture.metadata.platform);
    out.extend_from_slice(&capture.metadata.target_fps.to_le_bytes());
    write_varint(&mut out, u64::from(capture.metadata.viewport.0));
    write_varint(&mut out, u64::from(capture.metadata.viewport.1));
    write_varint(&mut out, capture.metadata.dropped_records);
    write_varint(&mut out, capture.metadata.dropped_frames);

    // String table
    write_varint(
        &mut out,
        u64::try_from(capture.strings.len()).unwrap_or(u64::MAX),
    );
    for s in &capture.strings {
        write_str(&mut out, s);
    }

    // Callsite table
    write_varint(
        &mut out,
        u64::try_from(capture.callsites.len()).unwrap_or(u64::MAX),
    );
    for cs in &capture.callsites {
        write_varint(&mut out, u64::from(cs.name));
        write_varint(&mut out, u64::from(cs.target));
        let kind_bit: u8 = match cs.kind {
            CallsiteKind::Span => 0,
            CallsiteKind::Event => 1,
        };
        let level_bits: u8 = match cs.level {
            TraceLevel::Error => 0,
            TraceLevel::Warn => 1,
            TraceLevel::Info => 2,
            TraceLevel::Debug => 3,
            TraceLevel::Trace => 4,
        };
        let has_file: u8 = u8::from(cs.file.is_some());
        let has_line: u8 = u8::from(cs.line.is_some());
        out.push(level_bits | (kind_bit << 3) | (has_file << 4) | (has_line << 5));
        if let Some(file_idx) = cs.file {
            write_varint(&mut out, u64::from(file_idx));
        }
        if let Some(line) = cs.line {
            write_varint(&mut out, u64::from(line));
        }
    }

    // Frames
    write_varint(
        &mut out,
        u64::try_from(capture.frames.len()).unwrap_or(u64::MAX),
    );
    for frame in &capture.frames {
        encode_frame_chunk(&mut out, frame);
    }

    out
}

/// Encodes a single [`FrameChunk`] into `out`.
pub fn encode_frame_chunk(out: &mut Vec<u8>, frame: &FrameChunk) {
    write_varint(out, frame.frame_number);
    write_varint(out, frame.start_us);
    write_varint(out, frame.end_us.saturating_sub(frame.start_us));
    write_varint(out, u64::from(frame.viewport.0));
    write_varint(out, u64::from(frame.viewport.1));
    write_varint(out, u64::from(frame.dropped_before));

    write_varint(out, u64::try_from(frame.records.len()).unwrap_or(u64::MAX));
    for rec in &frame.records {
        match rec {
            TraceRecord::SpanOpen {
                wire_id,
                parent_id,
                callsite_id,
                ts_us,
                fields,
            } => {
                out.push(if parent_id.is_some() { 0x01 } else { 0x00 });
                write_varint(out, *wire_id);
                if let Some(pid) = parent_id {
                    write_varint(out, *pid);
                }
                write_varint(out, u64::from(*callsite_id));
                write_varint(out, *ts_us);
                write_fields(out, fields);
            }
            TraceRecord::SpanClose {
                wire_id,
                duration_us,
            } => {
                out.push(0x02);
                write_varint(out, *wire_id);
                write_varint(out, *duration_us);
            }
            TraceRecord::Event {
                span_id,
                callsite_id,
                ts_us,
                message,
                fields,
            } => {
                let mut tag: u8 = 0x10;
                if span_id.is_some() {
                    tag |= 0x01;
                }
                if message.is_some() {
                    tag |= 0x02;
                }
                out.push(tag);
                if let Some(sid) = span_id {
                    write_varint(out, *sid);
                }
                write_varint(out, u64::from(*callsite_id));
                write_varint(out, *ts_us);
                if let Some(msg) = message {
                    write_varint(out, u64::from(*msg));
                }
                write_fields(out, fields);
            }
        }
    }

    match &frame.wireframe {
        None => out.push(0),
        Some(nodes) => {
            out.push(1);
            write_varint(out, u64::try_from(nodes.len()).unwrap_or(u64::MAX));
            for node in nodes {
                let mut flags: u8 = 0;
                if node.parent_id.is_some() {
                    flags |= 0x01;
                }
                if node.key.is_some() {
                    flags |= 0x02;
                }
                out.push(flags);
                write_varint(out, node.view_id);
                if let Some(pid) = node.parent_id {
                    write_varint(out, pid);
                }
                if let Some(k) = node.key {
                    write_varint(out, u64::from(k));
                }
                write_varint(out, u64::from(node.role));
                for coord in node.bounds {
                    out.extend_from_slice(&coord.to_le_bytes());
                }
            }
        }
    }
}

fn write_fields(out: &mut Vec<u8>, fields: &[FieldEntry]) {
    write_varint(out, u64::try_from(fields.len()).unwrap_or(u64::MAX));
    for entry in fields {
        write_varint(out, u64::from(entry.name));
        match entry.value {
            FieldValue::I64(v) => {
                out.push(1);
                write_varint(out, zigzag_encode(v));
            }
            FieldValue::U64(v) => {
                out.push(2);
                write_varint(out, v);
            }
            FieldValue::F64(v) => {
                out.push(3);
                out.extend_from_slice(&v.to_le_bytes());
            }
            FieldValue::Bool(v) => {
                out.push(if v { 4 } else { 5 });
            }
            FieldValue::Str(idx) => {
                out.push(6);
                write_varint(out, u64::from(idx));
            }
            FieldValue::Rect(r) => {
                out.push(7);
                for coord in r {
                    out.extend_from_slice(&coord.to_le_bytes());
                }
            }
            FieldValue::ViewId(id) => {
                out.push(8);
                write_varint(out, id);
            }
        }
    }
}

/// Decodes a `.lumina-trace` v1 byte slice into a [`TraceCapture`].
///
/// # Errors
/// Returns [`TraceError`] if any header field, tag, UTF-8 string, or table
/// index is invalid or truncated.
pub fn decode_trace(bytes: &[u8]) -> Result<TraceCapture, TraceError> {
    let mut r = Reader { buf: bytes };

    let magic = r.take_array::<4>()?;
    if &magic != TRACE_MAGIC {
        return Err(TraceError::InvalidMagic);
    }
    let version = u16::from_le_bytes(r.take_array::<2>()?);
    if version != TRACE_FORMAT_VERSION {
        return Err(TraceError::UnsupportedVersion(version));
    }
    let _flags = u16::from_le_bytes(r.take_array::<2>()?);

    // Metadata
    let app_name = r.read_str()?;
    let platform = r.read_str()?;
    let target_fps = f32::from_le_bytes(r.take_array::<4>()?);
    let vp_w = r.read_varint_u32()?;
    let vp_h = r.read_varint_u32()?;
    let dropped_records = r.read_varint()?;
    let dropped_frames = r.read_varint()?;

    // Strings
    let string_count = r.read_count(MAX_STRINGS, "strings")?;
    let mut strings = Vec::with_capacity(string_count.min(1024));
    for _ in 0..string_count {
        strings.push(r.read_str()?);
    }
    let string_len = u32::try_from(strings.len()).unwrap_or(u32::MAX);

    // Callsites
    let callsite_count = r.read_count(MAX_CALLSITES, "callsites")?;
    let mut callsites = Vec::with_capacity(callsite_count.min(256));
    for idx in 0..callsite_count {
        let name = r.read_str_idx(string_len)?;
        let target = r.read_str_idx(string_len)?;
        let bits = r.take_u8()?;
        let level = match bits & 0x07 {
            0 => TraceLevel::Error,
            1 => TraceLevel::Warn,
            2 => TraceLevel::Info,
            3 => TraceLevel::Debug,
            4 => TraceLevel::Trace,
            other => return Err(TraceError::InvalidTag(other)),
        };
        let kind = if (bits & 0x08) == 0 {
            CallsiteKind::Span
        } else {
            CallsiteKind::Event
        };
        let file = if (bits & 0x10) != 0 {
            Some(r.read_str_idx(string_len)?)
        } else {
            None
        };
        let line = if (bits & 0x20) != 0 {
            Some(r.read_varint_u32()?)
        } else {
            None
        };
        callsites.push(CallsiteInfo {
            id: u32::try_from(idx).unwrap_or(u32::MAX),
            name,
            target,
            level,
            kind,
            file,
            line,
        });
    }
    let callsite_len = u32::try_from(callsites.len()).unwrap_or(u32::MAX);

    // Frames
    let frame_count = r.read_count(MAX_FRAMES, "frames")?;
    let mut frames = Vec::with_capacity(frame_count.min(256));
    for _ in 0..frame_count {
        frames.push(decode_frame_chunk(&mut r, string_len, callsite_len)?);
    }

    Ok(TraceCapture {
        metadata: TraceCaptureMetadata {
            app_name,
            platform,
            target_fps,
            viewport: (vp_w, vp_h),
            dropped_records,
            dropped_frames,
        },
        strings,
        callsites,
        frames,
    })
}

fn decode_frame_chunk(
    r: &mut Reader<'_>,
    string_len: u32,
    callsite_len: u32,
) -> Result<FrameChunk, TraceError> {
    let frame_number = r.read_varint()?;
    let start_us = r.read_varint()?;
    let dur_us = r.read_varint()?;
    let end_us = start_us.saturating_add(dur_us);
    let vp_w = r.read_varint_u32()?;
    let vp_h = r.read_varint_u32()?;
    let dropped_before = r.read_varint_u32()?;

    let rec_count = r.read_count(MAX_RECORDS_PER_FRAME, "frame records")?;
    let mut records = Vec::with_capacity(rec_count.min(256));
    for _ in 0..rec_count {
        let tag = r.take_u8()?;
        let record = match tag {
            0x00 | 0x01 => {
                let wire_id = r.read_varint()?;
                let parent_id = if tag == 0x01 {
                    Some(r.read_varint()?)
                } else {
                    None
                };
                let callsite_id = r.read_callsite_idx(callsite_len)?;
                let ts_us = r.read_varint()?;
                let fields = read_fields(r, string_len)?;
                TraceRecord::SpanOpen {
                    wire_id,
                    parent_id,
                    callsite_id,
                    ts_us,
                    fields,
                }
            }
            0x02 => {
                let wire_id = r.read_varint()?;
                let duration_us = r.read_varint()?;
                TraceRecord::SpanClose {
                    wire_id,
                    duration_us,
                }
            }
            0x10..=0x13 => {
                let span_id = if (tag & 0x01) != 0 {
                    Some(r.read_varint()?)
                } else {
                    None
                };
                let callsite_id = r.read_callsite_idx(callsite_len)?;
                let ts_us = r.read_varint()?;
                let message = if (tag & 0x02) != 0 {
                    Some(r.read_str_idx(string_len)?)
                } else {
                    None
                };
                let fields = read_fields(r, string_len)?;
                TraceRecord::Event {
                    span_id,
                    callsite_id,
                    ts_us,
                    message,
                    fields,
                }
            }
            other => return Err(TraceError::InvalidTag(other)),
        };
        records.push(record);
    }

    let has_wf = r.take_u8()?;
    let wireframe = match has_wf {
        0 => None,
        1 => {
            let count = r.read_count(MAX_WIREFRAME_NODES, "wireframe nodes")?;
            let mut nodes = Vec::with_capacity(count.min(256));
            for _ in 0..count {
                let flags = r.take_u8()?;
                let view_id = r.read_varint()?;
                let parent_id = if (flags & 0x01) != 0 {
                    Some(r.read_varint()?)
                } else {
                    None
                };
                let key = if (flags & 0x02) != 0 {
                    Some(r.read_str_idx(string_len)?)
                } else {
                    None
                };
                let role = r.read_str_idx(string_len)?;
                let bounds = [
                    f32::from_le_bytes(r.take_array::<4>()?),
                    f32::from_le_bytes(r.take_array::<4>()?),
                    f32::from_le_bytes(r.take_array::<4>()?),
                    f32::from_le_bytes(r.take_array::<4>()?),
                ];
                nodes.push(WireframeNode {
                    view_id,
                    parent_id,
                    key,
                    role,
                    bounds,
                });
            }
            Some(nodes)
        }
        other => return Err(TraceError::InvalidTag(other)),
    };

    Ok(FrameChunk {
        frame_number,
        start_us,
        end_us,
        viewport: (vp_w, vp_h),
        dropped_before,
        records,
        wireframe,
    })
}

fn read_fields(r: &mut Reader<'_>, string_len: u32) -> Result<Vec<FieldEntry>, TraceError> {
    let count = r.read_count(MAX_FIELDS_PER_RECORD, "record fields")?;
    let mut fields = Vec::with_capacity(count.min(16));
    for _ in 0..count {
        let name = r.read_str_idx(string_len)?;
        let tag = r.take_u8()?;
        let value = match tag {
            1 => FieldValue::I64(zigzag_decode(r.read_varint()?)),
            2 => FieldValue::U64(r.read_varint()?),
            3 => FieldValue::F64(f64::from_le_bytes(r.take_array::<8>()?)),
            4 => FieldValue::Bool(true),
            5 => FieldValue::Bool(false),
            6 => FieldValue::Str(r.read_str_idx(string_len)?),
            7 => FieldValue::Rect([
                f32::from_le_bytes(r.take_array::<4>()?),
                f32::from_le_bytes(r.take_array::<4>()?),
                f32::from_le_bytes(r.take_array::<4>()?),
                f32::from_le_bytes(r.take_array::<4>()?),
            ]),
            8 => FieldValue::ViewId(r.read_varint()?),
            other => return Err(TraceError::InvalidTag(other)),
        };
        fields.push(FieldEntry { name, value });
    }
    Ok(fields)
}

/// Fuzzing entry point for `.lumina-trace` binary decoding + re-encoding.
#[doc(hidden)]
pub fn fuzz_decode_trace(data: &[u8]) {
    if let Ok(capture) = decode_trace(data) {
        let reencoded = encode_trace(&capture);
        let _ = decode_trace(&reencoded);
    }
}

struct Reader<'a> {
    buf: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take_u8(&mut self) -> Result<u8, TraceError> {
        let Some((&first, rest)) = self.buf.split_first() else {
            return Err(TraceError::UnexpectedEof);
        };
        self.buf = rest;
        Ok(first)
    }

    fn take_slice(&mut self, len: usize) -> Result<&'a [u8], TraceError> {
        let Some((head, tail)) = self.buf.split_at_checked(len) else {
            return Err(TraceError::UnexpectedEof);
        };
        self.buf = tail;
        Ok(head)
    }

    fn take_array<const N: usize>(&mut self) -> Result<[u8; N], TraceError> {
        let slice = self.take_slice(N)?;
        let mut arr = [0_u8; N];
        arr.copy_from_slice(slice);
        Ok(arr)
    }

    fn read_varint(&mut self) -> Result<u64, TraceError> {
        let mut result: u64 = 0;
        let mut shift: u32 = 0;
        for _ in 0..10 {
            let byte = self.take_u8()?;
            let low = u64::from(byte & 0x7F);
            if shift == 63 && low > 1 {
                return Err(TraceError::LimitExceeded("varint overflow"));
            }
            result |= low << shift;
            if (byte & 0x80) == 0 {
                return Ok(result);
            }
            shift = shift.saturating_add(7);
        }
        Err(TraceError::LimitExceeded("varint length"))
    }

    fn read_varint_u32(&mut self) -> Result<u32, TraceError> {
        let v = self.read_varint()?;
        u32::try_from(v).map_err(|_| TraceError::LimitExceeded("u32 overflow"))
    }

    fn read_count(&mut self, max: usize, label: &'static str) -> Result<usize, TraceError> {
        let raw = self.read_varint()?;
        let count = usize::try_from(raw).map_err(|_| TraceError::LimitExceeded(label))?;
        if count > max {
            return Err(TraceError::LimitExceeded(label));
        }
        Ok(count)
    }

    fn read_str(&mut self) -> Result<String, TraceError> {
        let len = self.read_count(MAX_STRING_BYTES, "string bytes")?;
        let slice = self.take_slice(len)?;
        let s = std::str::from_utf8(slice).map_err(|_| TraceError::InvalidUtf8)?;
        Ok(s.to_owned())
    }

    fn read_str_idx(&mut self, string_len: u32) -> Result<u32, TraceError> {
        let idx = self.read_varint_u32()?;
        if idx >= string_len {
            return Err(TraceError::InvalidStringIndex(idx));
        }
        Ok(idx)
    }

    fn read_callsite_idx(&mut self, callsite_len: u32) -> Result<u32, TraceError> {
        let idx = self.read_varint_u32()?;
        if idx >= callsite_len {
            return Err(TraceError::InvalidCallsiteIndex(idx));
        }
        Ok(idx)
    }
}

fn write_str(out: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    write_varint(out, u64::try_from(bytes.len()).unwrap_or(u64::MAX));
    out.extend_from_slice(bytes);
}

fn write_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        #[allow(clippy::cast_possible_truncation)]
        let mut byte = (value & 0x7F) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
            out.push(byte);
        } else {
            out.push(byte);
            break;
        }
    }
}

#[inline]
const fn zigzag_encode(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)).cast_unsigned()
}

#[inline]
const fn zigzag_decode(v: u64) -> i64 {
    (v >> 1).cast_signed() ^ -((v & 1).cast_signed())
}
