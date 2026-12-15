# Inspector Protocol

This document describes the JSON message format used between Lumina apps and inspection tools.

## Connection

A Lumina app with devtools enabled listens on a WebSocket port (default `9229`). While a tool is connected, the app sends a full `Snapshot` after every frame it renders, so a tool always holds the current tree; tools send `Command` messages to interact with the app. A tool that connects wakes the app, and its first snapshot arrives with the next frame. With no tool connected the app builds no snapshots at all.

The tree is not sent as diffs. A rebuild gives every view a new `id`, so a diff could not match the views of two frames, and building the snapshot is most of the cost of sending it.

## Message Format

Every message is a JSON object with a `"type"` field that determines the shape.

### Snapshot (App → Tool)

Sent after every rendered frame while a tool is connected. `RequestSnapshot` wakes an idle app so one is sent.

```json
{
  "type": "Snapshot",
  "root": {
    "id": 1,
    "type_name": "Column",
    "display_label": "Main Layout",
    "bounds": [0.0, 0.0, 800.0, 600.0],
    "padding": [10.0, 10.0, 10.0, 10.0],
    "margin": [0.0, 0.0, 0.0, 0.0],
    "children": [
      {
        "id": 2,
        "type_name": "Button",
        "display_label": "Save",
        "bounds": [10.0, 10.0, 120.0, 40.0],
        "padding": [8.0, 16.0, 8.0, 16.0],
        "margin": [0.0, 0.0, 8.0, 0.0],
        "children": []
      }
    ]
  }
}
```

### Commands (Tool → App)

**RequestSnapshot** — ask for a full tree snapshot.

```json
{ "type": "Command", "method": "RequestSnapshot" }
```

**Highlight** — temporarily highlight a node in the running app (hover effect).

```json
{ "type": "Command", "method": "Highlight", "id": 2 }
```

**Select** — select a node (persistent highlight, log details).

```json
{ "type": "Command", "method": "Select", "id": 2 }
```

**ClearSelection** — clear the current highlight/selection.

```json
{ "type": "Command", "method": "ClearSelection" }
```

**SetProperty** — change a property value on a node (live editing).

```json
{
  "type": "Command",
  "method": "SetProperty",
  "id": 2,
  "key": "text",
  "value": "Cancel"
}
```

### SelectionChanged (App → Tool)

Sent when the user selects or clears an element inside the running app (via the F12 inspector or one-shot remote picking).

```json
{ "type": "SelectionChanged", "id": 2 }
```

```json
{ "type": "SelectionChanged", "id": null }
```

### Continuity recording

A tool checks that an interaction moves the UI as one thing by recording
where every view is painted on each frame around it. The exchange has an
order, because the recording's first frame is the baseline the change is
measured from:

1. The tool sends **StartContinuityRecording**.
2. The app samples the next frame it presents and answers
   **ContinuityRecordingStarted**. Input sent before this arrives can land in
   the baseline frame, and the change is never seen.
3. The tool sends the interaction (`InjectInput`) and waits for the UI to
   settle.
4. The tool sends **StopContinuityRecording**. The app samples one more
   frame and answers **ContinuityReport**, or **ContinuityFailed** when
   nothing was recording.

```json
{ "type": "Command", "method": "StartContinuityRecording" }
{ "type": "ContinuityRecordingStarted" }
{ "type": "Command", "method": "StopContinuityRecording" }
{
  "type": "ContinuityReport",
  "report": {
    "beside_motion": [],
    "instant": [{
      "name": "workshop-canvas",
      "key": "workshop-canvas",
      "frame": 1,
      "changes": ["Resized"],
      "before": [0.0, 0.0, 848.0, 720.0],
      "after": [0.0, 0.0, 1200.0, 720.0]
    }],
    "frames": 6,
    "truncated": false
  }
}
```

`beside_motion` holds jumps made while another region moved continuously:
a part that snaps beside a part that glides. `instant` holds jumps in a
recording where nothing moved, which may be a decision. The analysis is
lumina's (`lumina::tools::ContinuityRecorder`); the app runs it and sends the
result.

## Field Reference

### WidgetSnapshot

| Field | Type | Description |
|-------|------|-------------|
| `id` | `u64` | Unique identifier (from `ViewId`) |
| `type_name` | `string` | Widget type (e.g., `"Button"`, `"Column"`) |
| `display_label` | `string` | Human-readable label from accessibility attributes, role, or style |
| `bounds` | `[f32; 4]` | Absolute position and size: `[x, y, width, height]` |
| `padding` | `[f32; 4]` | Computed padding: `[top, right, bottom, left]` |
| `margin` | `[f32; 4]` | Computed margin: `[top, right, bottom, left]` |
| `children` | `WidgetSnapshot[]` | Child widgets |

## Port Convention

Default port: **9229** (configurable via `DevToolsServer::new(port)`, `AppBuilder::devtools_port(port)`, or the `LUMINA_DEVTOOLS_PORT` environment variable, which overrides configured defaults at launch). Matches the Node.js inspector port convention.

Internal highlight overlays (`__devtools_highlight` and `__inspector_highlight`) are omitted from `Snapshot` broadcasts so inspecting or highlighting an element does not pollute the exported tree.
