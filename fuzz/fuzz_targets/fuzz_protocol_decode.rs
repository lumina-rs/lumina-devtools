#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    lumina_devtools::fuzz_decode_frame(data);
});
