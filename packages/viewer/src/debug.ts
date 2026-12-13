/**
 * pptx-wasm/debug: diagnostics for telling a layout bug from a rasterisation bug.
 *
 * Outside the 1.0 compatibility promise. Output formats may change in any release.
 */

import { innerOf, type Presentation } from './presentation.js';

/** A textual dump of a slide's draw commands, or `''` for a destroyed deck or bad index. */
export function debugTrace(deck: Presentation, index: number, width: number, height: number): string {
  return innerOf(deck, index)?.debugTrace(index, width, height) ?? '';
}

/** What a WebGPU backend would need to draw this slide, or `''` for a bad index. */
export function gpuRequirements(deck: Presentation, index: number): string {
  return innerOf(deck, index)?.gpuRequirements(index) ?? '';
}
