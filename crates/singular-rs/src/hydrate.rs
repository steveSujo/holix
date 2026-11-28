use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use singular_core_verified::coords::{validate_coordinate, Coordinate};
use singular_core_verified::retrieval::allow_raw_hydration;

use crate::persist::StreamingHash64;
use crate::store::IndexStore;

/// Hard upper bound on a single lazy disk hydration read (`4 MiB`).
pub const DEFAULT_MAX_HYDRATE_BYTES: u64 = 4 * 1024 * 1024;

/// Errors emitted during lazy disk hydration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HydrateError {
    DiscoveryModeBlocked,
    UnknownProjection,
    UnknownAsset,
    InvalidCoordinate,
    UnsupportedCoordinate,
    SpanExceedsMaxBytes,
    StaleFileLength,
    StaleContentHash,
    Io(String),
}

/// Validates discovery gate, coordinate bounds, and `max_hydrate_bytes`, returning `(offset, len)`.
pub fn hydrate_span_bounds(
    coord: Coordinate,
    payload_len: u64,
    discovery_mode: bool,
    max_hydrate_bytes: u64,
) -> Result<(u64, u64), HydrateError> {
    if !allow_raw_hydration(discovery_mode) {
        return Err(HydrateError::DiscoveryModeBlocked);
    }
    if !validate_coordinate(coord, payload_len) {
        return Err(HydrateError::InvalidCoordinate);
    }
    let (offset, len) = match coord {
        Coordinate::TextRange {
            start_char,
            end_char,
        } => (start_char, end_char - start_char),
        Coordinate::BinarySpan {
            byte_offset,
            length,
        } => (byte_offset, length),
        Coordinate::PdfRegion { .. } | Coordinate::MediaTimestamp { .. } => {
            return Err(HydrateError::UnsupportedCoordinate);
        }
    };
    let end = offset
        .checked_add(len)
        .ok_or(HydrateError::InvalidCoordinate)?;
    if end > payload_len {
        return Err(HydrateError::InvalidCoordinate);
    }
    if len > max_hydrate_bytes {
        return Err(HydrateError::SpanExceedsMaxBytes);
    }
    Ok((offset, len))
}

/// Lazily reads only the exact byte span for `proj_id` from disk, failing closed on discovery mode,
/// stale file lengths, content-hash mismatches, or spans exceeding `max_hydrate_bytes`.
pub fn hydrate_projection(
    store: &IndexStore,
    proj_id: u32,
    discovery_mode: bool,
    max_hydrate_bytes: u64,
    expected_hash: Option<u64>,
) -> Result<Vec<u8>, HydrateError> {
    let proj = store
        .projection(proj_id)
        .ok_or(HydrateError::UnknownProjection)?;
    let asset = store
        .asset(proj.asset_id)
        .ok_or(HydrateError::UnknownAsset)?;

    let (offset, len) = hydrate_span_bounds(
        proj.coord,
        asset.payload_len,
        discovery_mode,
        max_hydrate_bytes,
    )?;

    let mut file = File::open(&asset.uri).map_err(|e| HydrateError::Io(e.to_string()))?;
    let actual_len = file
        .metadata()
        .map_err(|e| HydrateError::Io(e.to_string()))?
        .len();
    if actual_len != asset.payload_len {
        return Err(HydrateError::StaleFileLength);
    }

    if let Some(expected) = expected_hash {
        let mut hasher = StreamingHash64::default();
        let mut chunk = [0u8; 8192];
        loop {
            let n = file
                .read(&mut chunk)
                .map_err(|e| HydrateError::Io(e.to_string()))?;
            if n == 0 {
                break;
            }
            hasher.update(&chunk[..n]);
        }
        if hasher.finish() != expected {
            return Err(HydrateError::StaleContentHash);
        }
    }

    file.seek(SeekFrom::Start(offset))
        .map_err(|e| HydrateError::Io(e.to_string()))?;
    let cap = usize::try_from(len).map_err(|_| HydrateError::SpanExceedsMaxBytes)?;
    let mut out = Vec::with_capacity(cap);
    file.take(len)
        .read_to_end(&mut out)
        .map_err(|e| HydrateError::Io(e.to_string()))?;
    if out.len() as u64 != len {
        return Err(HydrateError::StaleFileLength);
    }
    Ok(out)
}

#[cfg(kani)]
#[kani::proof]
#[kani::unwind(2)]
fn verify_hydrate_gate_no_panic() {
    let payload_len: u64 = kani::any();
    let offset: u64 = kani::any();
    let len: u64 = kani::any();
    let discovery_mode: bool = kani::any();
    let max_bytes: u64 = kani::any();

    let coord = Coordinate::BinarySpan {
        byte_offset: offset,
        length: len,
    };
    let res = hydrate_span_bounds(coord, payload_len, discovery_mode, max_bytes);
    if discovery_mode {
        assert!(res == Err(HydrateError::DiscoveryModeBlocked));
    }
    if let Ok((out_off, out_len)) = res {
        assert!(out_off == offset);
        assert!(out_len == len);
        assert!(out_len <= max_bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::{hydrate_projection, HydrateError, DEFAULT_MAX_HYDRATE_BYTES};
    use crate::persist::content_hash_64;
    use crate::store::{AssetRecord, FoldedProjection, IndexStore};
    use singular_core_verified::coords::{Coordinate, Modality};
    use singular_core_verified::tokens::TokenKind;

    #[test]
    fn rejects_discovery_mode_stale_file_and_oversized_span() {
        let tmp = std::env::temp_dir().join("singular_m7_hydrate_test.txt");
        let payload = b"hello singular world";
        std::fs::write(&tmp, payload).unwrap();
        let hash = content_hash_64(payload);

        let mut store = IndexStore::new();
        store
            .register_asset(AssetRecord {
                asset_id: 1,
                modality: Modality::Text,
                payload_len: payload.len() as u64,
                uri: tmp.to_string_lossy().into_owned(),
                mtime_ms: 0,
            })
            .unwrap();
        store
            .insert_projection(FoldedProjection {
                id: 1,
                asset_id: 1,
                modality: Modality::Text,
                extractor_id: 1,
                coord: Coordinate::TextRange {
                    start_char: 6,
                    end_char: 14,
                },
                layer_tokens: vec![2],
                kinds: vec![TokenKind::Semantic],
                label: String::new(),
            })
            .unwrap();

        assert_eq!(
            hydrate_projection(&store, 1, true, DEFAULT_MAX_HYDRATE_BYTES, Some(hash)),
            Err(HydrateError::DiscoveryModeBlocked)
        );
        assert_eq!(
            hydrate_projection(&store, 1, false, 4, Some(hash)),
            Err(HydrateError::SpanExceedsMaxBytes)
        );
        assert_eq!(
            hydrate_projection(&store, 1, false, DEFAULT_MAX_HYDRATE_BYTES, Some(hash)),
            Ok(b"singular".to_vec())
        );

        // Same-length in-place edit caught by content hash.
        std::fs::write(&tmp, b"hello XXXXXXXX world").unwrap();
        assert_eq!(
            hydrate_projection(&store, 1, false, DEFAULT_MAX_HYDRATE_BYTES, Some(hash)),
            Err(HydrateError::StaleContentHash)
        );

        // Truncated file caught by length check.
        std::fs::write(&tmp, b"short").unwrap();
        assert_eq!(
            hydrate_projection(&store, 1, false, DEFAULT_MAX_HYDRATE_BYTES, None),
            Err(HydrateError::StaleFileLength)
        );

        let _ = std::fs::remove_file(&tmp);
    }
}
