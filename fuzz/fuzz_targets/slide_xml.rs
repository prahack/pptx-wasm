//! Arbitrary bytes as slide 1 of a real deck. Mutating the ZIP directly rarely survives
//! deflate's CRC, so this is what reaches the XML parsers and layout.
#![no_main]

mod common;

use std::io::{Cursor, Read, Write};
use std::sync::OnceLock;

const TEMPLATE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../fixtures/generated/m4-template.pptx");
const SLIDE: &str = "ppt/slides/slide1.xml";

/// Every entry of the template deck except slide 1, read once.
fn template() -> &'static Vec<(String, Vec<u8>)> {
    static PARTS: OnceLock<Vec<(String, Vec<u8>)>> = OnceLock::new();
    PARTS.get_or_init(|| {
        let bytes = std::fs::read(TEMPLATE)
            .unwrap_or_else(|e| panic!("{TEMPLATE}: {e}; run `npm run fixtures` first"));
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).expect("template is a zip");
        (0..archive.len())
            .map(|i| {
                let mut entry = archive.by_index(i).expect("template entry");
                let mut buf = Vec::new();
                entry.read_to_end(&mut buf).expect("template entry inflates");
                (entry.name().to_string(), buf)
            })
            .filter(|(name, _)| name != SLIDE)
            .collect()
    })
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let mut out = Cursor::new(Vec::new());
    let mut w = zip::ZipWriter::new(&mut out);
    let opts: zip::write::FileOptions<'_, ()> =
        zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, bytes) in template() {
        w.start_file(name.as_str(), opts).expect("start_file");
        w.write_all(bytes).expect("write");
    }
    w.start_file(SLIDE, opts).expect("start_file");
    w.write_all(data).expect("write");
    w.finish().expect("finish");
    common::exercise(out.into_inner());
});
