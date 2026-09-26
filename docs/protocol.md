# Inspector Protocol

This document describes the JSON message format used between Lumina apps and inspection tools.

## Connection

A Lumina app with devtools enabled listens on a WebSocket port (default `9229`). Tools connect and immediately receive a full `Snapshot` message. After that, the app pushes `Event` messages as the UI changes, and tools can send `Command` messages to interact with the app.

## Message Format

Every message is a JSON object with a `"type"` field that determines the shape.

### Snapshot (App → Tool)

Sent on initial connection and in response to `RequestSnapshot`.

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

### Events (App → Tool)

Incremental updates pushed as the UI changes.

**TreeRebuilt** — the tree structure changed significantly; request a new snapshot.

```json
{ "type": "Event", "event": "TreeRebuilt" }
```

**NodeAdded** — a new node was inserted.

```json
{
  "type": "Event",
  "event": "NodeAdded",
  "parent_id": 1,
  "node": { "id": 5, "type_name": "TextInput", "display_label": "Search", ... }
}
```

**NodeRemoved** — a node was removed.

```json
{ "type": "Event", "event": "NodeRemoved", "id": 5 }
```

**PropertyChanged** — a property value changed on a node.

```json
{
  "type": "Event",
  "event": "PropertyChanged",
  "id": 2,
  "key": "display_label",
  "value": "Save As"
}
```

**LayoutChanged** — a node's layout bounds changed (e.g., after resize).

```json
{
  "type": "Event",
  "event": "LayoutChanged",
  "id": 2,
  "bounds": [10.0, 10.0, 140.0, 40.0]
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

Default port: **9229** (configurable). Matches the Node.js inspector port convention.
