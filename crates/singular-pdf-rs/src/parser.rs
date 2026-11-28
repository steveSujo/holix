use singular_core_verified::pdf::pdf_bounds::{
    check_pdf_access, has_pdf_header, validate_pdf_span, PdfAccessVerdict,
};
use singular_core_verified::pdf::tile_geom::{checked_rgb_len, PageDims};

/// Errors emitted when validating or rasterizing a PDF document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdfAccessError {
    MissingHeader,
    EncryptedPdf,
    InvalidXrefSpan,
    InvalidPageBuffer,
    RasterizeFailed,
}

/// Validated RGB24 raster buffer for a single PDF page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RasterPage {
    pub dims: PageDims,
    pub rgb: Vec<u8>,
}

impl RasterPage {
    /// Constructs a `RasterPage` only when `rgb` matches `checked_rgb_len(dims.width, dims.height)`.
    pub fn new(dims: PageDims, rgb: Vec<u8>) -> Result<Self, PdfAccessError> {
        if dims.width == 0 || dims.height == 0 {
            return Err(PdfAccessError::InvalidPageBuffer);
        }
        match checked_rgb_len(dims.width, dims.height) {
            Some(expected) if expected == rgb.len() as u64 => Ok(Self { dims, rgb }),
            _ => Err(PdfAccessError::InvalidPageBuffer),
        }
    }
}

/// Pure trait boundary for PDF page rasterizers such as `hayro`.
pub trait PageRasterizer {
    fn page_count(&self, bytes: &[u8]) -> Result<u32, PdfAccessError>;
    fn rasterize_page(&self, bytes: &[u8], page_index: u32) -> Result<RasterPage, PdfAccessError>;
}

/// Validates `%PDF-` header, fails closed on `/Encrypt`, and checks optional XRef byte spans.
pub fn inspect_pdf_bytes(
    bytes: &[u8],
    has_encrypt_dict: bool,
    xref_span: Option<(u64, u64)>,
) -> Result<(), PdfAccessError> {
    if !has_pdf_header(bytes) {
        return Err(PdfAccessError::MissingHeader);
    }
    if check_pdf_access(has_encrypt_dict) == PdfAccessVerdict::EncryptedRejected {
        return Err(PdfAccessError::EncryptedPdf);
    }
    if let Some((offset, len)) = xref_span {
        if !validate_pdf_span(offset, len, bytes.len() as u64) {
            return Err(PdfAccessError::InvalidXrefSpan);
        }
    }
    Ok(())
}

/// Feature-gated `hayro` pure-Rust PDF rasterizer implementing `PageRasterizer`.
#[cfg(feature = "hayro-raster")]
#[derive(Debug, Default, Clone, Copy)]
pub struct HayroRasterizer;

#[cfg(feature = "hayro-raster")]
impl PageRasterizer for HayroRasterizer {
    fn page_count(&self, bytes: &[u8]) -> Result<u32, PdfAccessError> {
        let pdf = hayro::hayro_syntax::Pdf::new(std::sync::Arc::new(bytes.to_vec()))
            .map_err(|_| PdfAccessError::RasterizeFailed)?;
        u32::try_from(pdf.pages().len()).map_err(|_| PdfAccessError::RasterizeFailed)
    }

    fn rasterize_page(&self, bytes: &[u8], page_index: u32) -> Result<RasterPage, PdfAccessError> {
        let pdf = hayro::hayro_syntax::Pdf::new(std::sync::Arc::new(bytes.to_vec()))
            .map_err(|_| PdfAccessError::RasterizeFailed)?;
        let pages = pdf.pages();
        let page = pages
            .get(page_index as usize)
            .ok_or(PdfAccessError::RasterizeFailed)?;
        let cache = hayro::RenderCache::new();
        let pixmap = hayro::render(
            page,
            &cache,
            &hayro::hayro_interpret::InterpreterSettings::default(),
            &hayro::RenderSettings::default(),
            &hayro::PixmapSettings::default(),
        );
        let width = u32::from(pixmap.width());
        let height = u32::from(pixmap.height());
        let rgba = pixmap.data();
        let mut rgb = Vec::with_capacity(rgba.len() * 3);
        for px in rgba {
            rgb.push(px.r);
            rgb.push(px.g);
            rgb.push(px.b);
        }
        RasterPage::new(PageDims { width, height }, rgb)
    }
}

#[cfg(kani)]
#[kani::proof]
#[kani::unwind(7)]
fn verify_inspect_pdf_bytes_no_panic() {
    let buf: [u8; 8] = kani::any();
    let len: usize = kani::any();
    kani::assume(len <= buf.len());
    let has_encrypt_dict: bool = kani::any();
    let use_xref: bool = kani::any();
    let offset: u64 = kani::any();
    let span_len: u64 = kani::any();

    let xref = if use_xref {
        Some((offset, span_len))
    } else {
        None
    };
    let res = inspect_pdf_bytes(&buf[..len], has_encrypt_dict, xref);
    if has_encrypt_dict && len >= 5 && &buf[..5] == b"%PDF-" {
        assert!(res == Err(PdfAccessError::EncryptedPdf));
    }
}

#[cfg(test)]
mod tests {
    use super::{inspect_pdf_bytes, PdfAccessError, RasterPage};
    use singular_core_verified::pdf::tile_geom::PageDims;

    #[test]
    fn rejects_missing_header_and_encrypted_pdf() {
        assert_eq!(
            inspect_pdf_bytes(b"NOTPDF", false, None),
            Err(PdfAccessError::MissingHeader)
        );
        assert_eq!(
            inspect_pdf_bytes(b"%PDF-1.7\n", true, None),
            Err(PdfAccessError::EncryptedPdf)
        );
        assert_eq!(
            inspect_pdf_bytes(b"%PDF-1.7\n", false, Some((0, 9))),
            Ok(())
        );
        assert_eq!(
            inspect_pdf_bytes(b"%PDF-1.7\n", false, Some((5, 5))),
            Err(PdfAccessError::InvalidXrefSpan)
        );
    }

    #[test]
    fn validates_raster_page_rgb_length() {
        let dims = PageDims {
            width: 2,
            height: 3,
        };
        assert!(RasterPage::new(dims, vec![0u8; 18]).is_ok());
        assert_eq!(
            RasterPage::new(dims, vec![0u8; 17]),
            Err(PdfAccessError::InvalidPageBuffer)
        );
        assert_eq!(
            RasterPage::new(
                PageDims {
                    width: 0,
                    height: 3
                },
                Vec::new()
            ),
            Err(PdfAccessError::InvalidPageBuffer)
        );
    }
}
