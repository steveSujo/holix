use crate::coords::BoundingBox;

/// Rasterized PDF page dimensions in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageDims {
    pub width: u32,
    pub height: u32,
}

/// Pixel-space tile rectangle on a rasterized PDF page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Normalized `0..=1000` bounding box emitted by Mirage OCR.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MirageBBox {
    pub x1: u16,
    pub y1: u16,
    pub x2: u16,
    pub y2: u16,
}

/// Computes `width * height * 3` in `u64` so Lean 4 proofs remain pointer-width independent.
pub fn checked_rgb_len(width: u32, height: u32) -> Option<u64> {
    let area = match u64::from(width).checked_mul(u64::from(height)) {
        Some(v) => v,
        None => return None,
    };
    area.checked_mul(3)
}

/// Generates overlapping page tiles in a single flat loop, returning `None` if `out` is too small.
pub fn compute_tile_grid(
    page: PageDims,
    tile_size: u32,
    overlap: u32,
    out: &mut [TileRect],
) -> Option<usize> {
    if tile_size == 0 || overlap >= tile_size || page.width == 0 || page.height == 0 {
        return None;
    }
    let step = match tile_size.checked_sub(overlap) {
        Some(v) => v,
        None => return None,
    };
    let mut x: u32 = 0;
    let mut y: u32 = 0;
    let mut count: usize = 0;

    while y < page.height {
        if count >= out.len() {
            return None;
        }
        let rem_w = page.width.saturating_sub(x);
        let rem_h = page.height.saturating_sub(y);
        let tile_w = if rem_w < tile_size { rem_w } else { tile_size };
        let tile_h = if rem_h < tile_size { rem_h } else { tile_size };

        match out.get_mut(count) {
            Some(slot) => {
                *slot = TileRect {
                    x,
                    y,
                    width: tile_w,
                    height: tile_h,
                };
            }
            None => return None,
        }
        count = count.saturating_add(1);

        let next_x_in_row = match x.checked_add(step) {
            Some(nx) => nx < page.width,
            None => false,
        };
        if next_x_in_row {
            x = match x.checked_add(step) {
                Some(nx) => nx,
                None => break,
            };
        } else {
            x = 0;
            y = match y.checked_add(step) {
                Some(ny) => ny,
                None => break,
            };
        }
    }

    Some(count)
}

fn scale_coord(origin: u32, span: u32, norm: u16) -> Option<u32> {
    let prod = match u64::from(span).checked_mul(u64::from(norm)) {
        Some(v) => v,
        None => return None,
    };
    let scaled = match prod.checked_div(1000) {
        Some(v) => v,
        None => return None,
    };
    let abs = match u64::from(origin).checked_add(scaled) {
        Some(v) => v,
        None => return None,
    };
    if abs > u64::from(u32::MAX) {
        return None;
    }
    #[allow(clippy::cast_possible_truncation)]
    let narrowed = abs as u32;
    Some(narrowed)
}

/// Maps a Mirage `0..=1000` tile-local box back to clamped page coordinates with non-zero area.
pub fn map_tile_bbox(tile: TileRect, raw: MirageBBox, page: PageDims) -> Option<BoundingBox> {
    if raw.x1 >= raw.x2 || raw.y1 >= raw.y2 || raw.x2 > 1000 || raw.y2 > 1000 {
        return None;
    }
    let abs_x1 = match scale_coord(tile.x, tile.width, raw.x1) {
        Some(v) => v,
        None => return None,
    };
    let abs_y1 = match scale_coord(tile.y, tile.height, raw.y1) {
        Some(v) => v,
        None => return None,
    };
    let abs_x2_raw = match scale_coord(tile.x, tile.width, raw.x2) {
        Some(v) => v,
        None => return None,
    };
    let abs_y2_raw = match scale_coord(tile.y, tile.height, raw.y2) {
        Some(v) => v,
        None => return None,
    };

    if abs_x1 >= page.width || abs_y1 >= page.height {
        return None;
    }
    let abs_x2 = if abs_x2_raw > page.width {
        page.width
    } else {
        abs_x2_raw
    };
    let abs_y2 = if abs_y2_raw > page.height {
        page.height
    } else {
        abs_y2_raw
    };

    let width = match abs_x2.checked_sub(abs_x1) {
        Some(v) => v,
        None => return None,
    };
    let height = match abs_y2.checked_sub(abs_y1) {
        Some(v) => v,
        None => return None,
    };
    if width == 0 || height == 0 {
        return None;
    }

    Some(BoundingBox {
        x: abs_x1,
        y: abs_y1,
        width,
        height,
    })
}

#[cfg(test)]
mod tests {
    use super::{
        checked_rgb_len, compute_tile_grid, map_tile_bbox, MirageBBox, PageDims, TileRect,
    };

    #[test]
    fn rgb_len_rejects_overflow_and_computes_exact() {
        assert_eq!(checked_rgb_len(512, 512), Some(786_432));
        assert_eq!(checked_rgb_len(u32::MAX, u32::MAX), None);
    }

    #[test]
    fn tile_grid_clamps_edges_and_fails_on_small_buffer() {
        let page = PageDims {
            width: 800,
            height: 600,
        };
        let mut tiles = [TileRect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        }; 8];
        let count = compute_tile_grid(page, 512, 64, &mut tiles);
        assert_eq!(count, Some(4));
        assert_eq!(
            tiles.get(1).copied(),
            Some(TileRect {
                x: 448,
                y: 0,
                width: 352,
                height: 512
            })
        );

        let mut tiny = [TileRect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        }; 2];
        assert_eq!(compute_tile_grid(page, 512, 64, &mut tiny), None);
    }

    #[test]
    fn map_tile_bbox_rejects_invalid_and_clamps_page() {
        let page = PageDims {
            width: 600,
            height: 600,
        };
        let tile = TileRect {
            x: 400,
            y: 400,
            width: 300,
            height: 300,
        };
        assert_eq!(
            map_tile_bbox(
                tile,
                MirageBBox {
                    x1: 0,
                    y1: 0,
                    x2: 1001,
                    y2: 500
                },
                page
            ),
            None
        );
        assert_eq!(
            map_tile_bbox(
                tile,
                MirageBBox {
                    x1: 500,
                    y1: 100,
                    x2: 500,
                    y2: 200
                },
                page
            ),
            None
        );
        assert_eq!(
            map_tile_bbox(
                tile,
                MirageBBox {
                    x1: 0,
                    y1: 0,
                    x2: 1,
                    y2: 1
                },
                page
            ),
            None
        );
        let mapped = map_tile_bbox(
            tile,
            MirageBBox {
                x1: 100,
                y1: 100,
                x2: 1000,
                y2: 1000,
            },
            page,
        );
        assert!(mapped.is_some());
        if let Some(b) = mapped {
            assert_eq!(b.x, 430);
            assert_eq!(b.y, 430);
            assert_eq!(b.width, 170);
            assert_eq!(b.height, 170);
        }
    }
}
