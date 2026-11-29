/// Maximum token window for Needle 3 attention (`<= 1024`).
pub const NEEDLE_MAX_WINDOW: u32 = 1024;

/// Contiguous slice of OCR lines packed into one Needle 3 inference window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowSlice {
    pub start_idx: usize,
    pub count: usize,
    pub used_tokens: u32,
}

/// Packs OCR line token counts starting at `start_idx` without exceeding `NEEDLE_MAX_WINDOW`.
pub fn pack_needle_window(
    line_tokens: &[u32],
    start_idx: usize,
    schema_overhead: u32,
    system_tokens: u32,
) -> Option<WindowSlice> {
    let base = match schema_overhead.checked_add(system_tokens) {
        Some(v) => v,
        None => return None,
    };
    if base > NEEDLE_MAX_WINDOW || start_idx >= line_tokens.len() {
        return None;
    }

    let mut used = base;
    let mut count: usize = 0;
    let mut i = start_idx;

    while i < line_tokens.len() {
        match line_tokens.get(i) {
            Some(tok) => match used.checked_add(*tok) {
                Some(next) => {
                    if next > NEEDLE_MAX_WINDOW {
                        if count == 0 {
                            return None;
                        }
                        break;
                    }
                    used = next;
                    count = count.saturating_add(1);
                }
                None => return None,
            },
            None => break,
        }
        i = i.saturating_add(1);
    }

    Some(WindowSlice {
        start_idx,
        count,
        used_tokens: used,
    })
}

#[cfg(test)]
mod tests {
    use super::{pack_needle_window, WindowSlice, NEEDLE_MAX_WINDOW};

    #[test]
    fn packs_exact_1024_and_progresses() {
        let lines = [500, 400, 300];
        let w1 = pack_needle_window(&lines, 0, 100, 24);
        assert_eq!(
            w1,
            Some(WindowSlice {
                start_idx: 0,
                count: 2,
                used_tokens: NEEDLE_MAX_WINDOW
            })
        );
        let w2 = pack_needle_window(&lines, 2, 100, 24);
        assert_eq!(
            w2,
            Some(WindowSlice {
                start_idx: 2,
                count: 1,
                used_tokens: 424
            })
        );
    }

    #[test]
    fn rejects_overhead_or_oversized_single_line() {
        assert_eq!(pack_needle_window(&[10], 0, 1000, 25), None);
        assert_eq!(pack_needle_window(&[1000, 10], 0, 20, 10), None);
    }
}
