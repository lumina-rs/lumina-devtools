# Inspector Protocol

This document describes the JSON message format used between Lumina apps and inspection tools.

## Connection

A desktop Lumina app with devtools enabled listens on a WebSocket port (default `9229`). Browser (`wasm32`) apps reverse the TCP direction because browsers cannot bind a listening socket: the desktop tool (such as Lumina Builder in **Listen for Browser** mode or `lumina-mcp`'s `listen` tool) binds `127.0.0.1:9229`, and the browser app dials out via `WasmDevToolsClient` (`?devtools=<port|url|off>`). Once connected, both directions speak the exact same JSON protocol — including live snapshots, property editing, synthetic input replay, continuity recording, and swapchain screenshots. While a tool is connected, the app sends a full `Snapshot` after every frame it renders, so a tool always holds the current tree; tools send `Command` messages to interact with the app. A tool that connects wakes the app, and its first snapshot arrives with the next frame. When the last tool disconnects, the transport wakes the app so stale remote highlights and live overrides clear immediately; with no tool connected the app builds no snapshots at all.

The tree is not sent as diffs. A rebuild gives every view a new `id`, so a diff could not match the views of two frames, and building the snapshot is most of the cost of sending it.

## Message Format

Every message is a JSON object with a `"type"` field that determines the shape.

### Snapshot (App → Tool)

Sent after every rendered frame while a tool is connected. `RequestSnapshot` wakes an idle app so one is sent. Internal highlight overlays (`__devtools_highlight`, `__inspector_highlight`) are excluded so highlighting an element does not pollute the tree.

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
        "role": "Button",
        "label": "Save",
        "children": []
      }
    ]
  }
}
```

### Inspection Commands (Tool → App)

**RequestSnapshot** — ask for a full tree snapshot.

```json
{ "type": "Command", "method": "RequestSnapshot" }
```

**Highlight** — temporarily highlight a node in the running app (hover box model).

```json
{ "type": "Command", "method": "Highlight", "id": 2 }
```

**Select** — select a node (persistent selection highlight, synced with the F12 inspector when enabled).

```json
{ "type": "Command", "method": "Select", "id": 2 }
```

**ClearSelection** — clear the current remote highlight and selection.

```json
{ "type": "Command", "method": "ClearSelection" }
```

**RequestNodeStyle** — request the authored editable style properties and active live-override state for a single node (keeping per-frame `Snapshot` payloads lean).

```json
{ "type": "Command", "method": "RequestNodeStyle", "id": 2 }
```

**SetProperty** — apply a typed live-editing property patch to a node. Colors use sRGBA `[r, g, b, a]` in `0.0..=1.0`. Overrides apply immediately without a rebuild, persist across reactive rebuilds by stable key, and clear automatically when the last tool disconnects.

```json
{
  "type": "Command",
  "method": "SetProperty",
  "id": 2,
  "property": { "field": "padding", "value": [8.0, 16.0, 8.0, 16.0] }
}
```

```json
{
  "type": "Command",
  "method": "SetProperty",
  "id": 2,
  "property": { "field": "width", "value": { "px": 240.0 } }
}
```

**ClearProperty** — clear one live-editing override on a node, restoring its underlying base value.

```json
{
  "type": "Command",
  "method": "ClearProperty",
  "id": 2,
  "field": "padding"
}
```

**ClearAllProperties** — clear every active live-editing override across the running app.

```json
{ "type": "Command", "method": "ClearAllProperties" }
```

### NodeStyle / NodeStyleNotFound (App → Tool)

Sent in response to `RequestNodeStyle`, and pushed automatically after `SetProperty` or `ClearProperty` mutates the targeted node. `NodeStyleNotFound` is sent if `id` is no longer present in the live tree.

```json
{
  "type": "NodeStyle",
  "style": {
    "id": 2,
    "key_stability": "explicit",
    "padding": [8.0, 16.0, 8.0, 16.0],
    "margin": [0.0, 0.0, 8.0, 0.0],
    "gap": 0.0,
    "width": { "px": 120.0 },
    "height": { "px": 40.0 },
    "min_width": "auto",
    "min_height": "auto",
    "max_width": "auto",
    "max_height": "auto",
    "flex_direction": "row",
    "justify_content": "center",
    "align_items": "center",
    "flex_grow": 0.0,
    "flex_shrink": 1.0,
    "background": [0.23, 0.51, 0.96, 1.0],
    "border_width": 0.0,
    "border_color": [0.0, 0.0, 0.0, 0.0],
    "corner_radius": [6.0, 6.0, 6.0, 6.0],
    "opacity": 1.0,
    "text": "Save",
    "font_size": 14.0,
    "text_color": [1.0, 1.0, 1.0, 1.0],
    "overridden_fields": ["padding"],
    "total_override_count": 1
  }
}
```

```json
{ "type": "NodeStyleNotFound", "id": 999 }
```

### SelectionChanged (App → Tool)

Sent when the user selects or clears an element inside the running app (via the F12 inspector panel or one-shot remote picking).

```json
{ "type": "SelectionChanged", "id": 2 }
```

```json
{ "type": "SelectionChanged", "id": null }
```

### Input, Window & Screenshots

**InjectInput** (Tool → App) / **InputAck** (App → Tool) — replays pointer (`PointerMove`, `PointerDown`, `PointerUp`, `Click`), `Scroll`, `KeyPress`, or `Text` input in window-content logical coordinates. `InputAck` carries the matching `seq` (and an optional `error` string if rejected) once the frame that dispatched the input has rendered.

```json
{ "type": "Command", "method": "InjectInput", "seq": 1, "input": { "input": "Click", "x": 64.0, "y": 24.0, "button": 0 } }
{ "type": "InputAck", "seq": 1 }
```

**RequestWindowInfo** / **WindowInfo** & **Resize** — query the window content origin, physical size, and display scale factor, or request a new logical content size.

```json
{ "type": "Command", "method": "RequestWindowInfo" }
{ "type": "WindowInfo", "content_x": 0, "content_y": 0, "content_width": 1600, "content_height": 1200, "scale_factor": 2.0 }
{ "type": "Command", "method": "Resize", "width": 1024.0, "height": 768.0 }
```

**CaptureScreenshot** (Tool → App) / **Screenshot** or **ScreenshotFailed** (App → Tool) — reads back the next presented swapchain frame as base64-encoded PNG.

```json
{ "type": "Command", "method": "CaptureScreenshot" }
{ "type": "Screenshot", "width": 1600, "height": 1200, "png_base64": "..." }
```

**ListWindows** / **WindowList** & **SelectWindow** / **WindowSelected** or **WindowSelectFailed** — discover all open application windows and switch which window receives snapshots, synthetic input, inspection commands, resizes, and swapchain screenshots. Single-window apps synthesize a single `"primary"` window automatically.

```json
{ "type": "Command", "method": "ListWindows" }
{
  "type": "WindowList",
  "windows": [
    { "id": "primary", "title": "Main", "width": 1600, "height": 1200, "scale_factor": 2.0, "is_primary": true, "is_focused": true },
    { "id": "window-2", "title": "Inspector", "width": 800, "height": 1000, "scale_factor": 2.0, "is_primary": false, "is_focused": false }
  ],
  "selected_window_id": "primary"
}
{ "type": "Command", "method": "SelectWindow", "window_id": "window-2" }
{ "type": "WindowSelected", "window_id": "window-2" }
{ "type": "WindowSelectFailed", "window_id": "missing", "reason": "window not found" }
```

### Profiling, Debug Overlays & Tracing

**EnableFrameCapture** / **DisableFrameCapture** (Tool → App) → **FrameCapture** (App → Tool) — toggles per-frame compositor pass/GPU timing streams, including optional `profile` (`WireFrameProfile`: CPU wall time, named phase spans, damage region count/area, delta buffer upload stats, and text-cache hits/misses when built with `profiler`).

```json
{ "type": "Command", "method": "EnableFrameCapture" }
{ "type": "Command", "method": "DisableFrameCapture" }
```

**SetDebugOverlay** (Tool → App) — switches the GPU compositor debug overlay (`"none"`, `"z_index"`, `"render_layer"`, `"material_id"`, `"wireframe"`; requires the `debug-overlay` feature).

```json
{ "type": "Command", "method": "SetDebugOverlay", "mode": "wireframe" }
```

**EnableTracing** / **DisableTracing** (Tool → App) → **SpanOpen**, **SpanClose**, **TracingEvent** (App → Tool) — toggles forwarding from `TracingForwarder`.

```json
{ "type": "Command", "method": "EnableTracing", "level": "debug", "target": "lumina::compositor" }
{ "type": "Command", "method": "DisableTracing" }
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
| `role` | `string?` | Semantic accessibility role (omitted for generic containers) |
| `label` | `string?` | Explicit accessibility label |
| `text` | `string?` | Rendered text content |
| `value` | `string?` | Published value (masked to bullets for password fields) |
| `disabled` | `bool?` | Present when disabled |
| `expanded` | `bool?` | Expansion state (menus, accordions, tree rows) |
| `selected` | `bool?` | Selection state (tabs, list items) |
| `checked` | `bool?` | Checked state (checkboxes, toggles) |
| `focused` | `bool?` | Present when the element currently holds keyboard focus |

## Port Convention

Default port: **9229** (configurable via `DevToolsServer::new(port)`, `AppBuilder::devtools_port(port)`, or the `LUMINA_DEVTOOLS_PORT` environment variable, which overrides configured defaults at launch). Matches the Node.js inspector port convention.

Internal highlight overlays (`__devtools_highlight` and `__inspector_highlight`) are omitted from `Snapshot` broadcasts so inspecting or highlighting an element does not pollute the exported tree.
