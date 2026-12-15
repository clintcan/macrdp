//! RemoteFX Progressive payloads for EGFX clients without AVC.
//!
//! Each changed 64×64 tile is a self-contained TILE_SIMPLE (MS-RDPEGFX
//! 2.2.4.2.1.5.3). The reference is the source of the last *queued* frame.
//! A dropped capture therefore costs no decoder state or lost damage.

use anyhow::{ensure, Result};
use ironrdp_graphics::progressive::{
    encode_first_pass, rgba_to_ycbcr, COEFFICIENTS_PER_COMPONENT, TILE_DIM,
};
use ironrdp_pdu::codecs::rfx::progressive::{
    encode_progressive_stream, ComponentCodecQuant, ProgressiveBlock, ProgressiveContextPdu,
    ProgressiveFrameBeginPdu, ProgressiveFrameEndPdu, ProgressiveRegion, ProgressiveSyncPdu,
    ProgressiveTile, TileSimple,
};
use ironrdp_pdu::codecs::rfx::RfxRectangle;

const TILE: usize = TILE_DIM as usize;

// Matches MAX_REGION_CLIPPING_WORK in ironrdp_graphics::progressive.
const MAX_REGION_CLIPPING_WORK: u64 = 1 << 20;

// The usual RemoteFX base factors in *progressive* band order. IronRDP's
// rgba_to_ycbcr returns centered integer samples and encode_first_pass
// divides by 2^(factor - 6). No fixed-point shift is needed here. The zero
// LOSSLESS table is only the extra progressive quantization for TILE_SIMPLE.
const BASE: ComponentCodecQuant = ComponentCodecQuant {
    ll3: 6,
    hl3: 6,
    lh3: 6,
    hh3: 6,
    hl2: 7,
    lh2: 7,
    hh2: 8,
    hl1: 8,
    lh1: 8,
    hh1: 9,
};

/// Plan the entire region before encoding so a fragmented delta can be
/// widened without throwing away compressed tiles or encoding them twice.
fn damage_rects(
    width: u16,
    height: u16,
    bgra: &[u8],
    previous: Option<&[u8]>,
) -> Vec<RfxRectangle> {
    let full = RfxRectangle {
        x: 0,
        y: 0,
        width,
        height,
    };
    let Some(reference) = previous else {
        return vec![full];
    };
    let stride = usize::from(width) * 4;
    let mut dirty_tiles = 0u64;
    let mut rects: Vec<RfxRectangle> = Vec::new();
    for y in (0..height).step_by(TILE) {
        let h = (height - y).min(TILE_DIM);
        for x in (0..width).step_by(TILE) {
            let w = (width - x).min(TILE_DIM);
            let start = usize::from(y) * stride + usize::from(x) * 4;
            let unchanged = (0..usize::from(h)).all(|row| {
                let i = start + row * stride;
                let end = i + usize::from(w) * 4;
                bgra[i..end] == reference[i..end]
            });
            if unchanged {
                continue;
            }
            dirty_tiles += 1;

            // MS-RDPEGFX 2.2.4.2.1.5 requires all rectangles to be covered
            // by tiles. Merge adjacent tiles on a row, never across holes.
            if let Some(last) = rects.last_mut() {
                if last.y == y && last.x + last.width == x {
                    last.width += w;
                    continue;
                }
            }
            rects.push(RfxRectangle {
                x,
                y,
                width: w,
                height: h,
            });
        }
    }
    if dirty_tiles == u64::from(width.div_ceil(TILE_DIM)) * u64::from(height.div_ceil(TILE_DIM)) {
        return vec![full];
    }

    // The decoder scans existing runs on each insertion, then the union
    // once per tile. Disjoint horizontal runs give an upper bound on both.
    let runs = rects.len() as u64;
    let work = runs * (runs + 1) / 2 + runs * dirty_tiles;
    if work <= MAX_REGION_CLIPPING_WORK {
        return rects;
    }
    // The bounding box keeps the tile-aligned origin and clipped edges.
    // The encoder will include every intervening tile from the current image.
    let (mut left, mut top, mut right, mut bottom) = (width, height, 0, 0);
    for rect in rects {
        left = left.min(rect.x);
        top = top.min(rect.y);
        right = right.max(rect.x + rect.width);
        bottom = bottom.max(rect.y + rect.height);
    }
    vec![RfxRectangle {
        x: left,
        y: top,
        width: right - left,
        height: bottom - top,
    }]
}

/// Encode a tightly packed top-down BGRA frame. Start each surface with
/// `previous = None` and index 0. Retain the previous snapshot and index
/// on an empty result or if the transport declines the update.
pub(crate) fn encode(
    width: u16,
    height: u16,
    bgra: &[u8],
    previous: Option<&[u8]>,
    frame_index: u32,
) -> Result<Option<Vec<u8>>> {
    let stride = usize::from(width) * 4;
    ensure!(
        width != 0 && height != 0 && stride.checked_mul(usize::from(height)) == Some(bgra.len()),
        "invalid Progressive frame dimensions or BGRA length"
    );
    let previous = previous.filter(|p| p.len() == bgra.len());
    if previous == Some(bgra) {
        return Ok(None);
    }
    let rects = damage_rects(width, height, bgra, previous);
    // Keep compressed planes together. Build borrowing PDU fields only
    // after the buffer has finished growing. A component length is a u16.
    let mut planes = Vec::new();
    let mut offsets = Vec::new();
    let mut scratch = vec![0; usize::from(u16::MAX)];
    for rect in &rects {
        let right = rect.x + rect.width;
        let bottom = rect.y + rect.height;
        for y in (rect.y..bottom).step_by(TILE) {
            let h = (bottom - y).min(TILE_DIM);
            for x in (rect.x..right).step_by(TILE) {
                let w = (right - x).min(TILE_DIM);
                let start = usize::from(y) * stride + usize::from(x) * 4;
                let bounds = encode_tile(&bgra[start..], stride, w, h, &mut scratch, &mut planes)?;
                offsets.push((x / TILE_DIM, y / TILE_DIM, bounds));
            }
        }
    }
    let tiles = offsets
        .into_iter()
        .map(|(x_idx, y_idx, [y, cb, cr, end])| {
            ProgressiveTile::Simple(TileSimple {
                quant_idx_y: 0,
                quant_idx_cb: 0,
                quant_idx_cr: 0,
                x_idx,
                y_idx,
                flags: 0,
                y_data: &planes[y..cb],
                cb_data: &planes[cb..cr],
                cr_data: &planes[cr..end],
                tail_data: &[],
            })
        })
        .collect();
    let mut blocks = Vec::with_capacity(5);
    if frame_index == 0 {
        blocks.push(ProgressiveBlock::Sync(ProgressiveSyncPdu));
        blocks.push(ProgressiveBlock::Context(ProgressiveContextPdu {
            context_id: 0,
            tile_size: TILE_DIM,
            flags: 0,
        }));
    }
    blocks.push(ProgressiveBlock::FrameBegin(ProgressiveFrameBeginPdu {
        frame_index,
        region_count: 1,
    }));
    blocks.push(ProgressiveBlock::Region(ProgressiveRegion {
        tile_size: TILE_DIM as u8,
        rects,
        quant_vals: vec![BASE],
        quant_prog_vals: vec![],
        flags: 0,
        tiles,
    }));
    blocks.push(ProgressiveBlock::FrameEnd(ProgressiveFrameEndPdu));
    Ok(Some(encode_progressive_stream(&blocks)?))
}

/// Extend partial tiles by repeating their last pixel and scanline. Black
/// padding would create an artificial high-contrast edge inside the DWT.
fn encode_tile(
    bgra: &[u8],
    stride: usize,
    width: u16,
    height: u16,
    scratch: &mut [u8],
    planes: &mut Vec<u8>,
) -> Result<[usize; 4]> {
    let mut rgba = [0; TILE * TILE * 4];
    for (row, dst) in rgba.chunks_exact_mut(TILE * 4).enumerate() {
        let start = row.min(usize::from(height) - 1) * stride;
        let src = &bgra[start..start + usize::from(width) * 4];
        let last = &src[src.len() - 4..];
        let pixels = src.chunks_exact(4).chain(std::iter::repeat(last));
        for (out, pixel) in dst.chunks_exact_mut(4).zip(pixels) {
            out.copy_from_slice(&[pixel[2], pixel[1], pixel[0], 255]);
        }
    }
    let mut components = [[0i16; COEFFICIENTS_PER_COMPONENT]; 3];
    let [y, cb, cr] = &mut components;
    rgba_to_ycbcr(&rgba, y, cb, cr);
    let mut bounds = [planes.len(); 4];
    for (component, end) in components.iter_mut().zip(&mut bounds[1..]) {
        let len = encode_first_pass(
            component,
            scratch,
            &BASE,
            &ComponentCodecQuant::LOSSLESS,
            false,
        )?;
        planes.extend_from_slice(&scratch[..len]);
        // RLGR may leave padding bits in the final byte unwritten.
        scratch[..len].fill(0);
        *end = planes.len();
    }
    Ok(bounds)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironrdp_graphics::progressive::ProgressiveDecoder;
    use ironrdp_pdu::codecs::rfx::progressive::decode_progressive_stream;
    use ironrdp_pdu::geometry::ExclusiveRectangle;

    #[test]
    fn first_frame_round_trips_bgra_and_clips_partial_tiles() {
        let (w, h) = (65u16, 67u16);
        let colors = [
            [37, 112, 225],
            [155, 38, 10],
            [18, 185, 60],
            [237, 163, 125],
        ];
        let mut image = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let [b, g, r] = colors[usize::from(y / TILE_DIM * 2 + x / TILE_DIM)];
                image.extend_from_slice(&[b, g, r, 0]);
            }
        }
        let data = encode(w, h, &image, None, 0).unwrap().unwrap();
        let blocks = decode_progressive_stream(&data).unwrap();
        assert!(matches!(
            blocks.as_slice(),
            [
                ProgressiveBlock::Sync(_),
                ProgressiveBlock::Context(_),
                ProgressiveBlock::FrameBegin(_),
                ProgressiveBlock::Region(_),
                ProgressiveBlock::FrameEnd(_),
            ]
        ));
        let tiles = ProgressiveDecoder::new()
            .decode_bitmap(1, 0, w, h, &data)
            .unwrap();
        assert_eq!(tiles.len(), 4);
        for tile in tiles {
            let left = tile.x_idx * TILE_DIM;
            let top = tile.y_idx * TILE_DIM;
            assert_eq!(
                tile.update_rectangles,
                [ExclusiveRectangle {
                    left,
                    top,
                    right: w.min(left + TILE_DIM),
                    bottom: h.min(top + TILE_DIM)
                }]
            );
            let [b, g, r] = colors[usize::from(tile.y_idx * 2 + tile.x_idx)];
            for px in tile.pixels.chunks_exact(4) {
                for (&actual, expected) in px.iter().zip([r, g, b, 255]) {
                    assert!(
                        actual.abs_diff(expected) <= 2,
                        "decoded {px:?} for {r} {g} {b}"
                    );
                }
            }
        }
    }

    #[test]
    fn sparse_change_skips_holes_and_needs_no_previous_decode() {
        let (w, h) = (193u16, 65u16);
        let before = vec![255; usize::from(w) * usize::from(h) * 4];
        assert!(encode(w, h, &before, Some(&before), 1).unwrap().is_none());
        let mut after = before.clone();
        // Two neighbors, a gap, the right edge and the bottom-right pixel.
        for i in [0, 64, 192, 193 * 65 - 1] {
            after[i * 4] = 0;
        }
        let data = encode(w, h, &after, Some(&before), 7).unwrap().unwrap();
        let blocks = decode_progressive_stream(&data).unwrap();
        let [ProgressiveBlock::FrameBegin(begin), ProgressiveBlock::Region(region), ProgressiveBlock::FrameEnd(_)] =
            blocks.as_slice()
        else {
            panic!("unexpected progressive delta");
        };
        assert_eq!(begin.frame_index, 7);
        assert_eq!(
            region.rects,
            [
                RfxRectangle {
                    x: 0,
                    y: 0,
                    width: 128,
                    height: 64
                },
                RfxRectangle {
                    x: 192,
                    y: 0,
                    width: 1,
                    height: 64
                },
                RfxRectangle {
                    x: 192,
                    y: 64,
                    width: 1,
                    height: 1
                },
            ]
        );
        let tiles = ProgressiveDecoder::new()
            .decode_bitmap(1, 0, w, h, &data)
            .unwrap();
        let mut coords: Vec<_> = tiles.iter().map(|t| (t.x_idx, t.y_idx)).collect();
        coords.sort_unstable();
        assert_eq!(coords, [(0, 0), (1, 0), (3, 0), (3, 1)]);
    }

    #[test]
    fn fragmented_4k_delta_decodes_within_clipping_budget() {
        // Skip the first tile row and column. The remaining 59×33
        // checkerboard has 974 isolated runs, over the decoder's budget.
        let (w, h) = (3840u16, 2160u16);
        let stride = usize::from(w) * 4;
        let before = vec![128; stride * usize::from(h)];
        let mut after = before.clone();
        for y in TILE_DIM..h {
            for x in (TILE_DIM..w).step_by(TILE) {
                if (x / TILE_DIM + y / TILE_DIM).is_multiple_of(2) {
                    let start = usize::from(y) * stride + usize::from(x) * 4;
                    after[start..start + TILE * 4].fill(220);
                }
            }
        }
        let data = encode(w, h, &after, Some(&before), 1).unwrap().unwrap();
        let blocks = decode_progressive_stream(&data).unwrap();
        let ProgressiveBlock::Region(region) = &blocks[1] else {
            panic!("missing progressive region");
        };
        assert_eq!(
            region.rects,
            [RfxRectangle {
                x: TILE_DIM,
                y: TILE_DIM,
                width: w - TILE_DIM,
                height: h - TILE_DIM,
            }]
        );
        let tiles = ProgressiveDecoder::new()
            .decode_bitmap(1, 0, w, h, &data)
            .unwrap();
        assert_eq!(tiles.len(), 59 * 33);
        for tile in tiles {
            // Every hole must have real pixels, including the clipped last row.
            let left = tile.x_idx * TILE_DIM;
            let top = tile.y_idx * TILE_DIM;
            assert_eq!(
                tile.update_rectangles,
                [ExclusiveRectangle {
                    left,
                    top,
                    right: left + TILE_DIM,
                    bottom: h.min(top + TILE_DIM),
                }]
            );
            let expected = if (tile.x_idx + tile.y_idx) % 2 == 0 {
                220
            } else {
                128
            };
            assert!(tile.pixels[0].abs_diff(expected) <= 2);
        }
    }

    #[test]
    fn invalid_frame_is_rejected_and_wrong_size_reference_reseeds() {
        assert!(encode(0, 1, &[], None, 0).is_err());
        assert!(encode(8, 1, &[0; 31], None, 0).is_err());
        let data = encode(1, 1, &[200; 4], Some(&[]), 1).unwrap().unwrap();
        let tiles = ProgressiveDecoder::new()
            .decode_bitmap(1, 0, 1, 1, &data)
            .unwrap();
        assert_eq!(tiles.len(), 1);
    }

    #[test]
    fn synthetic_ui_payload_sizes() {
        // Text-like strokes on a gently shaded panel and a blinking caret.
        // Counts codec payload bytes only, before DVC, ZGFX and transport.
        let mut panel = Vec::new();
        for y in 0..320 {
            for x in 0..512 {
                let value = if (32..450).contains(&x) && y % 24 < 12 && x % 9 < 5 {
                    40
                } else {
                    230 + (y / 16) as u8
                };
                panel.extend_from_slice(&[value, value, value, 255]);
            }
        }
        let seed = encode(512, 320, &panel, None, 0).unwrap().unwrap();
        let mut blink = panel.clone();
        for row in 24..38 {
            let i = (row * 512 + 451) * 4;
            blink[i..i + 3].fill(0);
        }
        let delta = encode(512, 320, &blink, Some(&panel), 1).unwrap().unwrap();
        // Optional independent decoder check in scripts/test-progressive-freerdp.sh.
        if let Some(dir) = std::env::var_os("MACRDP_PROGRESSIVE_FIXTURES") {
            let dir = std::path::PathBuf::from(dir);
            std::fs::write(dir.join("panel.rfx"), &seed).unwrap();
            std::fs::write(dir.join("caret.rfx"), &delta).unwrap();
            // A grayscale panel alone cannot expose swapped chroma planes.
            let mut color = blink.clone();
            for row in 256..320 {
                let start = row * 512 * 4;
                for px in color[start..start + 64 * 4].chunks_exact_mut(4) {
                    px.copy_from_slice(&[37, 112, 225, 255]);
                }
            }
            let swatch = encode(512, 320, &color, Some(&blink), 2).unwrap().unwrap();
            std::fs::write(dir.join("swatch.rfx"), swatch).unwrap();
        }
        println!(
            "synthetic UI bytes: BGRA {}, Progressive {}, caret {}",
            panel.len(),
            seed.len(),
            delta.len()
        );
        assert!(seed.len() < panel.len() / 4);
        assert!(delta.len() < seed.len() / 4);
    }
}
