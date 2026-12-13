//! Arbitrary bytes as a `.pptx`: the ZIP reader and everything behind it.
#![no_main]

mod common;

libfuzzer_sys::fuzz_target!(|data: &[u8]| common::exercise(data.to_vec()));
