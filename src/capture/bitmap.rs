//! Legacy bitmap damage in *output* pixels, before strip splitting.
//!
//! IronRDP installs a framebuffer for its own diff only when one update is
//! the entire desktop. The first paint above 1280×720 is split for mstsc, so
//! that cache is usually absent on a tablet. SCK may mark the entire screen
//! dirty on a small change, and scaled captures carry source-space damage.
//! Compare the actual output here, including after skipped capture samples.

use crate::refine::{diff_frames, TileGrid, TileRect};

/// Each rectangle requires a separate encoder job and writer turn. Limit
/// fragmentation on stippled backgrounds and scattered animations.
const MAX_RECTS: usize = 64;

/// Reject fractional or invalid bounds instead of rounding away changed pixels.
pub(super) fn native_rect(
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    width: u16,
    height: u16,
) -> Option<TileRect> {
    ([x, y, w, h]
        .into_iter()
        .all(|v| v >= 0.0 && v.fract() == 0.0)
        && w > 0.0
        && h > 0.0
        && x + w <= f64::from(width)
        && y + h <= f64::from(height))
    .then_some(TileRect {
        x: x as u16,
        y: y as u16,
        w: w as u16,
        h: h as u16,
    })
}

pub(super) fn damage(
    prev: Option<&[u8]>,
    cur: &[u8],
    stride: usize,
    width: u16,
    height: u16,
    native: Option<&[TileRect]>,
) -> Vec<TileRect> {
    let full = TileRect {
        x: 0,
        y: 0,
        w: width,
        h: height,
    };
    let Some(prev) = prev else {
        // First paint, reopened stream, or a change in size/stride.
        return vec![full];
    };
    let Some(rects) = native.filter(|rs| !rs.is_empty() && rs.len() <= MAX_RECTS) else {
        return compare(prev, cur, stride, full);
    };
    // Multiple samples can describe the same pixels. Bound duplicate work.
    let area = |r: &TileRect| u64::from(r.w) * u64::from(r.h);
    if rects.iter().map(area).sum::<u64>() > area(&full) {
        return compare(prev, cur, stride, full);
    }
    let mut out = Vec::new();
    for &r in rects {
        if area(&r) <= 4096 {
            // A tiny native hint needs no tile grid or expansion. SCK can
            // report the same pixels twice even when nothing has changed.
            let len = usize::from(r.w) * 4;
            if (r.y..r.y + r.h).any(|y| {
                let x = usize::from(y) * stride + usize::from(r.x) * 4;
                match (prev.get(x..x + len), cur.get(x..x + len)) {
                    (Some(a), Some(b)) => a != b,
                    _ => true,
                }
            }) {
                out.push(r);
            }
        } else {
            let parts = compare(prev, cur, stride, r);
            // Dense redraws rarely benefit from extra encoder jobs.
            if parts.iter().map(area).sum::<u64>() * 4 >= area(&r) * 3 {
                out.push(r);
            } else {
                out.extend(parts);
            }
        }
        if out.len() > MAX_RECTS {
            return compare(prev, cur, stride, full);
        }
    }
    out
}

// Preserve the pixel buffer's stride. Only the origin and extent change.
fn compare(prev: &[u8], cur: &[u8], stride: usize, r: TileRect) -> Vec<TileRect> {
    let offset = usize::from(r.y) * stride + usize::from(r.x) * 4;
    let (Some(a), Some(b)) = (prev.get(offset..), cur.get(offset..)) else {
        return vec![r];
    };
    let grid = diff_frames(Some(a), b, stride, r.w.into(), r.h.into(), None);
    if grid.is_full() {
        return vec![r];
    }
    let mut parts = merged_rects(&grid);
    for part in &mut parts {
        part.x += r.x;
        part.y += r.y;
    }
    parts
}

/// Join equal horizontal runs in adjacent rows, keeping disjoint columns
/// separate. TileGrid::rects is in increasing y, then x order.
fn merged_rects(grid: &TileGrid) -> Vec<TileRect> {
    let mut out: Vec<TileRect> = Vec::new();
    for rect in grid.rects() {
        if let Some(above) = out
            .iter_mut()
            .rev()
            .find(|r| r.y + r.h == rect.y && r.x == rect.x && r.w == rect.w)
        {
            above.h += rect.h;
        } else {
            if out.len() == MAX_RECTS {
                return band_rects(grid);
            }
            out.push(rect);
        }
    }
    out
}

/// Pathological fragmentation: bound each of at most MAX_RECTS horizontal
/// bands by its actual changed pixels. The boxes never overlap, so even a
/// checkerboard costs at most one full frame. Strips are split afterwards.
fn band_rects(grid: &TileGrid) -> Vec<TileRect> {
    let (_, height) = grid.size();
    let band_height = (height as usize).div_ceil(MAX_RECTS);
    let mut bands: [Option<TileRect>; MAX_RECTS] = [None; MAX_RECTS];
    for rect in grid.rects() {
        let band = &mut bands[usize::from(rect.y) / band_height];
        if let Some(b) = band {
            let right = (b.x + b.w).max(rect.x + rect.w);
            b.x = b.x.min(rect.x);
            b.w = right - b.x;
            b.h = rect.y + rect.h - b.y;
        } else {
            *band = Some(rect);
        }
    }
    bands.into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(rects: &[TileRect]) -> usize {
        rects
            .iter()
            .map(|r| usize::from(r.w) * usize::from(r.h))
            .sum()
    }

    #[test]
    fn native_fast_path_preserves_tiny_rects_but_rejects_bad_hints() {
        let hint = |x, y, w, h| native_rect(x, y, w, h, 1920, 1080);
        let caret = [hint(1919.0, 1060.0, 1.0, 20.0).unwrap()];
        assert_eq!(caret[0].w, 1);
        let hints = Some(caret.as_slice());
        assert_eq!(damage(Some(&[]), &[], 0, 1920, 1080, hints), caret);
        assert_eq!(area(&damage(None, &[], 0, 1920, 1080, hints)), 1920 * 1080);
        for invalid in [
            hint(0.0, 0.0, 1921.0, 64.0),
            hint(1919.0, 0.0, 2.0, 1.0),
            hint(2.5, 0.0, 2.0, 1.0),
            hint(-1.0, 0.0, 1.0, 1.0),
            hint(f64::NAN, 0.0, 1.0, 1.0),
            hint(0.0, 0.0, 0.0, 1.0),
        ] {
            assert!(invalid.is_none());
        }
    }

    #[test]
    fn native_rects_preserve_offsets_and_padding_and_skip_repeats() {
        let (w, h) = (701, 509);
        let stride = 701 * 4 + 16;
        let mut prev = vec![0u8; stride * 509];
        let mut cur = prev.clone();
        let a = TileRect {
            x: 1,
            y: 3,
            w: 2,
            h: 20,
        };
        let b = TileRect {
            x: 76,
            y: 51,
            w: 625,
            h: 458,
        };
        cur[3 * stride + 4] = 1;
        cur[508 * stride + 700 * 4] = 2;
        let out = damage(Some(&prev), &cur, stride, w, h, Some(&[a, b]));
        assert_eq!(out[0], a);
        assert!(area(&out) < 4096);
        for r in out {
            for y in r.y..r.y + r.h {
                let pos = usize::from(y) * stride + usize::from(r.x) * 4;
                let range = pos..pos + usize::from(r.w) * 4;
                prev[range.clone()].copy_from_slice(&cur[range]);
            }
        }
        assert_eq!(cur, prev);
        assert!(damage(Some(&prev), &cur, stride, w, h, Some(&[a, b])).is_empty());
    }

    #[test]
    fn native_caret_and_clock_keep_their_exact_bounds() {
        let (w, h) = (1024, 768);
        let stride = 1024 * 4;
        let prev = vec![0; stride * 768];
        let mut cur = prev.clone();
        let caret = native_rect(7.0, 400.0, 2.0, 26.0, w, h).unwrap();
        let clock = native_rect(940.0, 0.0, 84.0, 24.0, w, h).unwrap();
        cur[425 * stride + 8 * 4] = 1;
        cur[1023 * 4] = 2;
        let hints = [caret, clock];
        let dirty = Some(hints.as_slice());
        assert_eq!(damage(Some(&prev), &cur, stride, w, h, dirty), hints);
        assert!(damage(Some(&cur), &cur, stride, w, h, dirty).is_empty());
    }

    #[test]
    fn sparse_change_in_large_native_rect_uses_only_its_local_tiles() {
        let (w, h) = (256, 160);
        let stride = 256 * 4 + 20;
        let prev = vec![0; stride * 160];
        let mut cur = prev.clone();
        // More than 4096 pixels, with a tile origin distinct from the desktop's.
        let r = native_rect(13.0, 9.0, 128.0, 96.0, w, h).unwrap();
        let hints = [r];
        let dirty = Some(hints.as_slice());
        // Sentinels just outside the hint catch scans past its right or bottom edge.
        cur[9 * stride + 141 * 4] = 1;
        cur[105 * stride + 13 * 4] = 2;
        assert!(damage(Some(&prev), &cur, stride, w, h, dirty).is_empty());

        // Change the bottom-right pixel of the hint, in its last 32x32 tile.
        cur[104 * stride + 140 * 4] = 3;
        let tile = native_rect(109.0, 73.0, 32.0, 32.0, w, h).unwrap();
        assert_eq!(damage(Some(&prev), &cur, stride, w, h, dirty), [tile]);
    }

    #[test]
    fn dense_native_damage_stays_together_but_excess_hints_use_the_full_diff() {
        let (w, h) = (256, 128);
        let stride = 256 * 4;
        let prev = vec![0; stride * 128];
        let mut cur = prev.clone();
        let r = native_rect(32.0, 0.0, 128.0, 128.0, w, h).unwrap();
        // Three of four tile columns change within this rectangle.
        for y in 0..128 {
            cur[y * stride + 32 * 4..y * stride + 128 * 4].fill(1);
        }
        let out = damage(Some(&prev), &cur, stride, w, h, Some(&[r]));
        assert_eq!(out, [r]);
        let many = [r; MAX_RECTS + 1];
        let expected = damage(Some(&prev), &cur, stride, w, h, None);
        let actual = damage(Some(&prev), &cur, stride, w, h, Some(&many));
        assert_eq!(actual, expected);
        assert!(area(&actual) < area(&out));
    }

    #[test]
    fn scaled_tablet_update_avoids_retransmitting_the_whole_frame() {
        let (w, h) = (2048, 1536);
        let stride = usize::from(w) * 4 + 32;
        let mut cur = vec![0; stride * usize::from(h)];
        let prev = cur.clone();
        cur[usize::from(w) * 4] = 99; // row padding
        assert!(damage(Some(&prev), &cur, stride, w, h, None).is_empty());

        // 8×20 glyph, wholly inside a single tile. The encoder sees one
        // 32×32 patch (1/3072 of the pixels) even without SCK damage.
        for y in 100..120 {
            cur[y * stride + 100 * 4..y * stride + 108 * 4].fill(0xff);
        }
        let rects = damage(Some(&prev), &cur, stride, w, h, None);
        assert_eq!(
            rects,
            vec![TileRect {
                x: 96,
                y: 96,
                w: 32,
                h: 32
            }]
        );
        assert_eq!(area(&rects) * 3072, 2048 * 1536);
    }

    #[test]
    fn merges_runs_vertically_and_keeps_changes_across_skips() {
        let (w, h) = (320, 256);
        let stride = usize::from(w) * 4;
        let prev = vec![0; stride * usize::from(h)];
        let mut cur = prev.clone();
        // Two widely separated columns change on different skipped samples.
        for y in 32..192 {
            cur[y * stride + 10 * 4] = 1;
            cur[y * stride + 290 * 4] = 2;
        }
        assert_eq!(
            damage(Some(&prev), &cur, stride, w, h, None),
            vec![
                TileRect {
                    x: 0,
                    y: 32,
                    w: 32,
                    h: 160
                },
                TileRect {
                    x: 288,
                    y: 32,
                    w: 32,
                    h: 160
                }
            ]
        );
    }

    #[test]
    fn fragmented_damage_is_bounded_and_exact_after_replay_on_odd_sizes() {
        let (w, h) = (1283, 2305);
        let stride = usize::from(w) * 4;
        let mut client = vec![0; stride * usize::from(h)];
        let mut cur = client.clone();
        let grid = TileGrid::new(w.into(), h.into());
        let (cols, rows) = grid.cols_rows();
        for y in 0..rows {
            for x in 0..cols {
                if (x + y) % 2 == 0 {
                    let r = grid.tile_rect(x, y);
                    cur[usize::from(r.y) * stride + usize::from(r.x) * 4] = 42;
                }
            }
        }
        *cur.last_mut().unwrap() = 7;
        let rects = damage(Some(&client), &cur, stride, w, h, None);
        assert!(rects.len() <= MAX_RECTS);
        assert!(area(&rects) <= usize::from(w) * usize::from(h));
        for r in rects {
            for y in r.y..r.y + r.h {
                let start = usize::from(y) * stride + usize::from(r.x) * 4;
                let range = start..start + usize::from(r.w) * 4;
                client[range.clone()].copy_from_slice(&cur[range]);
            }
        }
        assert_eq!(client, cur);
    }
}
