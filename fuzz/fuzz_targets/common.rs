use pptx_core::dl::{Fit, View};
use pptx_core::text::StubMeasure;

/// Drives every stage after the bytes: open, lay out each slide, walk each display list.
pub fn exercise(bytes: Vec<u8>) {
    let Ok(pres) = pptx_core::open(bytes) else {
        return;
    };
    let view = View {
        viewport_w: 960.0,
        viewport_h: 540.0,
        dpr: 1.0,
        fit: Fit::Contain,
        zoom: 1.0,
        pan_x: 0.0,
        pan_y: 0.0,
    };
    for index in 0..pres.slide_count().min(32) {
        if let Some(dl) = pptx_core::layout::layout_slide(&pres, index, &StubMeasure) {
            pptx_renderer::record::trace(&dl, &view);
        }
    }
}
