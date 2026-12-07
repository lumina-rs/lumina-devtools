//! Drives a running Lumina app over the devtools protocol, end to end.
//!
//! Ignored by default: it needs an app started with the `devtools` feature
//! listening on the devtools port. Run one, then:
//!
//! ```bash
//! LUMINA_LIVE_CLICK="Submit" LUMINA_LIVE_TYPE="hello" LUMINA_LIVE_OUT=/tmp/shot.png \
//!     cargo test --features mcp --test live_app -- --ignored --nocapture
//! ```
//!
//! - `LUMINA_LIVE_URL` — devtools WebSocket (default `ws://127.0.0.1:9229`)
//! - `LUMINA_LIVE_CLICK` — label of an element to click (optional)
//! - `LUMINA_LIVE_CLICKS` — how many times to click it, `2` for a
//!   double-click (default 1)
//! - `LUMINA_LIVE_TYPE` — text to type after clicking (optional)
//! - `LUMINA_LIVE_KEY` — a key to press last, e.g. `Enter` (optional)
//! - `LUMINA_LIVE_OUT` — where to write the window screenshot (optional)
//! - `LUMINA_LIVE_CONTINUITY` — set to record a continuity report around the
//!   click and typing, and print it (optional)
//!
//! The widget tree is printed before and after the interaction so the
//! effect can be checked by eye; the screenshot is the app's own frame
//! readback, so it works on Wayland without any OS screenshot tool.

#![cfg(feature = "mcp")]

use lumina_devtools::SyntheticInput;
use lumina_devtools::mcp::ws_client::{DevToolsClient, element_center, find_element_by_label};
use lumina_devtools::protocol::WidgetSnapshot;

fn describe(node: &WidgetSnapshot, depth: usize, out: &mut String) {
    let label = node
        .label
        .clone()
        .or_else(|| node.text.clone())
        .unwrap_or_default();
    let value = node
        .value
        .as_ref()
        .map(|v| format!(" value={v:?}"))
        .unwrap_or_default();
    out.push_str(&format!(
        "{}[{}] {} {:?}{value} @ ({:.0},{:.0} {:.0}x{:.0})\n",
        "  ".repeat(depth),
        node.id,
        node.type_name,
        label,
        node.bounds[0],
        node.bounds[1],
        node.bounds[2],
        node.bounds[3]
    ));
    for child in &node.children {
        describe(child, depth + 1, out);
    }
}

/// Waits until two widget snapshots 300 ms apart match: the UI has settled.
async fn settle(client: &DevToolsClient) {
    let mut last = String::new();
    for _ in 0..20 {
        let snapshot = client.request_snapshot().await.expect("snapshot");
        let json = serde_json::to_string(&snapshot).expect("serialize snapshot");
        if json == last {
            return;
        }
        last = json;
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }
    println!("(the UI had not settled after 6 s)");
}

#[tokio::test]
#[ignore = "needs a running Lumina app built with the devtools feature"]
async fn drive_running_app() {
    let url =
        std::env::var("LUMINA_LIVE_URL").unwrap_or_else(|_| "ws://127.0.0.1:9229".to_string());
    let client = DevToolsClient::connect(&url)
        .await
        .expect("connect to the app's devtools server");

    let before = client.request_snapshot().await.expect("initial snapshot");
    let mut text = String::new();
    describe(&before, 0, &mut text);
    println!("--- tree before ---\n{text}");

    let continuity = std::env::var_os("LUMINA_LIVE_CONTINUITY").is_some();
    if continuity {
        client
            .start_continuity()
            .await
            .expect("continuity recording started");
    }

    if let Ok(label) = std::env::var("LUMINA_LIVE_CLICK") {
        let target = find_element_by_label(&before, &label)
            .unwrap_or_else(|| panic!("no element labelled {label:?}"));
        let (x, y) = element_center(&target.bounds);
        let clicks: u32 = std::env::var("LUMINA_LIVE_CLICKS")
            .ok()
            .and_then(|n| n.parse().ok())
            .unwrap_or(1);
        for _ in 0..clicks {
            client
                .inject_input(SyntheticInput::Click { x, y, button: 0 })
                .await
                .expect("click acknowledged");
        }
        println!("clicked {label:?} {clicks}× at ({x:.0}, {y:.0})");
    }

    if let Ok(typed) = std::env::var("LUMINA_LIVE_TYPE") {
        client
            .inject_input(SyntheticInput::Text {
                text: typed.clone(),
            })
            .await
            .expect("text acknowledged");
        println!("typed {typed:?}");
    }

    if let Ok(key) = std::env::var("LUMINA_LIVE_KEY") {
        client
            .inject_input(SyntheticInput::KeyPress {
                key: key.clone(),
                modifiers: Vec::new(),
            })
            .await
            .expect("key acknowledged");
        println!("pressed {key:?}");
    }

    if continuity {
        settle(&client).await;
        let report = client.stop_continuity().await.expect("continuity report");
        println!("--- continuity ---\n{report}");
    }

    let after = client
        .request_snapshot()
        .await
        .expect("snapshot after input");
    let mut text = String::new();
    describe(&after, 0, &mut text);
    println!("--- tree after ---\n{text}");

    let png = client
        .capture_screenshot()
        .await
        .expect("app frame readback");
    let img = image::load_from_memory(&png).expect("valid PNG");
    println!(
        "screenshot: {}x{} ({} bytes)",
        img.width(),
        img.height(),
        png.len()
    );
    assert!(img.width() > 0 && img.height() > 0);

    if let Ok(out) = std::env::var("LUMINA_LIVE_OUT") {
        std::fs::write(&out, &png).expect("write screenshot");
        println!("wrote {out}");
    }
}
