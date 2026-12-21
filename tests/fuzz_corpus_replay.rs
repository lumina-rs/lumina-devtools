//! Stable CI regression replay for `fuzz/corpus/fuzz_protocol_decode/`.

#![cfg(not(target_arch = "wasm32"))]

use std::path::Path;

#[test]
fn replay_protocol_decode_corpus() {
    let corpus_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("fuzz/corpus/fuzz_protocol_decode");
    if !corpus_dir.exists() {
        // Excluded from published crates.io tarballs.
        return;
    }

    let mut replayed = 0usize;
    for entry in std::fs::read_dir(&corpus_dir).expect("read fuzz corpus dir") {
        let path = entry.expect("dir entry").path();
        if path.is_file() {
            let bytes = std::fs::read(&path).expect("read corpus file");
            lumina_devtools::fuzz_decode_frame(&bytes);
            replayed += 1;
        }
    }
    assert!(
        replayed > 0,
        "expected at least one seed in {}",
        corpus_dir.display()
    );
}
