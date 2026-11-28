use singular_core_verified::coords::Coordinate;
use singular_core_verified::pdf::tile_geom::{
    checked_rgb_len, compute_tile_grid, map_tile_bbox, MirageBBox, PageDims, TileRect,
};

use crate::parser::RasterPage;

/// Plans overlapping page tiles in a bounded buffer, returning `None` on invalid geometry or small `max_tiles`.
pub fn plan_page_tiles(
    dims: PageDims,
    tile_size: u32,
    overlap: u32,
    max_tiles: usize,
) -> Option<Vec<TileRect>> {
    if max_tiles == 0 {
        return None;
    }
    let mut buf = vec![
        TileRect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        };
        max_tiles
    ];
    let count = compute_tile_grid(dims, tile_size, overlap, &mut buf)?;
    buf.truncate(count);
    Some(buf)
}

/// Extracts an RGB24 sub-buffer for `tile` from `page`, failing closed on out-of-bounds geometry.
pub fn extract_tile_rgb(page: &RasterPage, tile: TileRect) -> Option<Vec<u8>> {
    if tile.width == 0 || tile.height == 0 {
        return None;
    }
    let tile_x_end = tile.x.checked_add(tile.width)?;
    let tile_y_end = tile.y.checked_add(tile.height)?;
    if tile_x_end > page.dims.width || tile_y_end > page.dims.height {
        return None;
    }

    let expected_page_len = checked_rgb_len(page.dims.width, page.dims.height)?;
    if page.rgb.len() as u64 != expected_page_len {
        return None;
    }
    let out_len_u64 = checked_rgb_len(tile.width, tile.height)?;
    let out_len = usize::try_from(out_len_u64).ok()?;

    let page_stride = usize::try_from(page.dims.width).ok()?.checked_mul(3)?;
    let row_bytes = usize::try_from(tile.width).ok()?.checked_mul(3)?;
    let x_byte_off = usize::try_from(tile.x).ok()?.checked_mul(3)?;
    let y_start = usize::try_from(tile.y).ok()?;
    let height = usize::try_from(tile.height).ok()?;

    let mut out = Vec::with_capacity(out_len);
    for dy in 0..height {
        let row = y_start.checked_add(dy)?;
        let row_start = row.checked_mul(page_stride)?.checked_add(x_byte_off)?;
        let row_end = row_start.checked_add(row_bytes)?;
        let slice = page.rgb.get(row_start..row_end)?;
        out.extend_from_slice(slice);
    }
    Some(out)
}

/// Maps a normalized `0..=1000` Mirage OCR box inside `tile` to a page-level `Coordinate::PdfRegion`.
pub fn map_ocr_box(
    page_index: u32,
    tile: TileRect,
    raw: MirageBBox,
    dims: PageDims,
) -> Option<Coordinate> {
    let bbox = map_tile_bbox(tile, raw, dims)?;
    Some(Coordinate::PdfRegion {
        page: page_index,
        bbox,
    })
}

#[cfg(kani)]
#[kani::proof]
#[kani::unwind(18)]
fn verify_tiler_bounds_no_panic() {
    let width: u32 = kani::any();
    let height: u32 = kani::any();
    kani::assume(width > 0 && width <= 4);
    kani::assume(height > 0 && height <= 4);

    let tile_size: u32 = kani::any();
    let overlap: u32 = kani::any();
    kani::assume(tile_size > 0 && tile_size <= 4);
    kani::assume(overlap < tile_size);

    let dims = PageDims { width, height };
    let tiles = plan_page_tiles(dims, tile_size, overlap, 16);
    if let Some(tiles) = tiles {
        let rgb_len = (width * height * 3) as usize;
        if let Ok(page) = RasterPage::new(dims, vec![0u8; rgb_len]) {
            if let Some(first) = tiles.first().copied() {
                if let Some(tile_rgb) = extract_tile_rgb(&page, first) {
                    assert!(checked_rgb_len(first.width, first.height) == Some(tile_rgb.len() as u64));
                }
                let raw = MirageBBox {
                    x1: kani::any(),
                    y1: kani::any(),
                    x2: kani::any(),
                    y2: kani::any(),
                };
                let _ = map_ocr_box(0, first, raw, dims);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{extract_tile_rgb, map_ocr_box, plan_page_tiles};
    use crate::parser::RasterPage;
    use singular_core_verified::coords::{BoundingBox, Coordinate};
    use singular_core_verified::pdf::tile_geom::{MirageBBox, PageDims, TileRect};

    #[test]
    fn extracts_tile_rgb_and_maps_mirage_bbox() {
        let dims = PageDims {
            width: 4,
            height: 4,
        };
        let mut rgb = vec![0u8; 4 * 4 * 3];
        // Mark pixel (2, 1) with distinct RGB bytes.
        let idx = (4 + 2) * 3;
        rgb[idx] = 10;
        rgb[idx + 1] = 20;
        rgb[idx + 2] = 30;
        let page = RasterPage::new(dims, rgb).unwrap();

        let tiles = plan_page_tiles(dims, 2, 0, 8).unwrap();
        assert_eq!(tiles.len(), 4);

        let tile = TileRect {
            x: 2,
            y: 1,
            width: 2,
            height: 2,
        };
        let sub = extract_tile_rgb(&page, tile).unwrap();
        assert_eq!(sub.len(), 2 * 2 * 3);
        assert_eq!(&sub[0..3], &[10, 20, 30]);

        let coord = map_ocr_box(
            3,
            tile,
            MirageBBox {
                x1: 0,
                y1: 0,
                x2: 500,
                y2: 1000,
            },
            dims,
        )
        .unwrap();
        assert_eq!(
            coord,
            Coordinate::PdfRegion {
                page: 3,
                bbox: BoundingBox {
                    x: 2,
                    y: 1,
                    width: 1,
                    height: 2,
                },
            }
        );
    }
}
