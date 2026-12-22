//! Pictures: the bytes a provider fetched, decoded once, bounded, and scaled down to what a
//! message can show (docs/images.md). Front-ends draw [`Picture`]s; the view only says what each
//! one is and whether it is ready.

use craft_image_codecs::{DecodeOptions, Format, Limits, decode_as_with, detect};

/// Longest side a picture keeps after decoding, in pixels: wider than any message column at 2×.
pub const MAX_SIDE: u32 = 1600;
/// Largest file the engine will decode.
const MAX_BYTES: usize = 32 << 20;
/// Largest width or height a picture may declare before scaling.
const MAX_DIM: u32 = 16_384;
/// Largest picture the decoder may produce before scaling (16 megapixels).
const MAX_PIXELS: u64 = 16_000_000;
/// Maximum decoded pixel allocation budget (64 MiB) before downscaling to [`MAX_SIDE`].
const MAX_ALLOC: u64 = 64 << 20;

/// Web/chat image formats accepted from untrusted messages and link previews.
const fn is_allowed_format(format: Format) -> bool {
    matches!(format, Format::Png | Format::Jpeg | Format::WebP | Format::Gif | Format::Bmp | Format::Ico | Format::Avif)
}

/// A decoded picture: straight (not premultiplied) RGBA, 8 bits per channel, rows top to bottom.
#[derive(Clone, PartialEq, Eq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Picture").field("width", &self.width).field("height", &self.height).finish_non_exhaustive()
    }
}

/// Decode `bytes` (standard web/chat raster formats) and scale it to fit [`MAX_SIDE`].
///
/// # Errors
/// Why the picture can't be shown, in words for the person.
pub fn decode(bytes: &[u8]) -> Result<Picture, String> {
    if bytes.is_empty() {
        return Err("the picture is empty".into());
    }
    if bytes.len() > MAX_BYTES {
        return Err(format!("the picture is larger than {} MB", MAX_BYTES >> 20));
    }
    let format = detect(bytes).ok_or_else(|| "can't read the picture: unrecognised format".to_string())?;
    if !is_allowed_format(format) {
        return Err(format!("can't read the picture: {} images are not supported", format.name()));
    }
    let limits = Limits { max_width: MAX_DIM, max_height: MAX_DIM, max_pixels: MAX_PIXELS, max_alloc: MAX_ALLOC };
    let image =
        decode_as_with(format, bytes, &DecodeOptions { limits, ..DecodeOptions::default() }).map_err(|e| format!("can't read the picture: {e}"))?;
    let (width, height) = image.dimensions();
    if width == 0 || height == 0 {
        return Err("the picture has no pixels".into());
    }
    let rgba = image.to_rgba8();
    if rgba.len() != (width as usize) * (height as usize) * 4 {
        return Err("can't read the picture: its pixels don't match its size".into());
    }
    Ok(fit(Picture { width, height, rgba }, MAX_SIDE))
}

/// `p` scaled down (never up) so neither side exceeds `max`, averaging the pixels each new one
/// covers.
pub fn fit(p: Picture, max: u32) -> Picture {
    let longest = p.width.max(p.height);
    if longest <= max || max == 0 {
        return p;
    }
    let w = scaled(p.width, max, longest);
    let h = scaled(p.height, max, longest);
    let mut out = vec![0u8; (w as usize) * (h as usize) * 4];
    for y in 0..h {
        let (y0, y1) = span(y, h, p.height);
        for x in 0..w {
            let (x0, x1) = span(x, w, p.width);
            let mut sum = [0u64; 4];
            for sy in y0..y1 {
                let row = (sy as usize) * (p.width as usize);
                for sx in x0..x1 {
                    let i = (row + sx as usize) * 4;
                    let a = u64::from(p.rgba[i + 3]);
                    // Weight colour by alpha, so transparent pixels don't darken the edges.
                    for (s, &v) in sum.iter_mut().zip(&p.rgba[i..i + 3]) {
                        *s += u64::from(v) * a;
                    }
                    sum[3] += a;
                }
            }
            let n = u64::from(y1 - y0) * u64::from(x1 - x0);
            let o = ((y as usize) * (w as usize) + x as usize) * 4;
            for (dst, s) in out[o..o + 3].iter_mut().zip(sum) {
                *dst = s.checked_div(sum[3]).map_or(0, |v| u8::try_from(v).unwrap_or(u8::MAX));
            }
            out[o + 3] = u8::try_from(sum[3] / n.max(1)).unwrap_or(u8::MAX);
        }
    }
    Picture { width: w, height: h, rgba: out }
}

/// `side` × `max` / `longest`, rounded, at least 1.
fn scaled(side: u32, max: u32, longest: u32) -> u32 {
    let s = (u64::from(side) * u64::from(max) + u64::from(longest) / 2) / u64::from(longest.max(1));
    u32::try_from(s).unwrap_or(side).clamp(1, side.max(1))
}

/// The source pixels `[start, end)` that output pixel `i` of `out` covers, out of `src`.
fn span(i: u32, out: u32, src: u32) -> (u32, u32) {
    let start = u64::from(i) * u64::from(src) / u64::from(out);
    let end = (u64::from(i + 1) * u64::from(src)).div_ceil(u64::from(out));
    let start = u32::try_from(start).unwrap_or(src.saturating_sub(1));
    let end = u32::try_from(end).unwrap_or(src).clamp(start + 1, src.max(start + 1));
    (start, end)
}

#[cfg(test)]
mod tests {
    use super::{Picture, decode, fit};

    #[test]
    fn large_pictures_shrink_to_fit_and_keep_their_shape() {
        let p = Picture { width: 4000, height: 1000, rgba: vec![200; 4000 * 1000 * 4] };
        let small = fit(p, 1600);
        assert!(small.width <= 1600 && small.height <= 1600);
        assert_eq!(small.width / small.height, 4, "the same shape");
        assert_eq!(small.rgba.len(), (small.width * small.height * 4) as usize);
        assert!(small.rgba.iter().all(|&v| v == 200), "an even picture stays even");
    }

    #[test]
    fn hostile_files_are_refused_with_a_reason() {
        let png_header = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\x7f\xff\xff\xff\x7f\xff\xff\xff\x08\x06\0\0\0";
        for bytes in [&b""[..], b"not a picture", png_header, &[0xff, 0xd8, 0xff, 0xe0, 0, 0x10][..]] {
            let e = decode(bytes).expect_err("refused");
            assert!(!e.is_empty());
        }
    }

    #[test]
    fn non_web_formats_are_rejected_before_decoding() {
        let tiff_le = b"II*\0\x08\0\0\0\0\0\0\0";
        let exr = b"\x76\x2f\x31\x01\x02\0\0\0\0\0\0\0";
        for bytes in [&tiff_le[..], &exr[..]] {
            let err = decode(bytes).expect_err("exotic format must be rejected");
            assert!(err.contains("not supported"), "unexpected error: {err}");
        }
    }

    #[test]
    fn oversized_png_dimensions_are_rejected_by_pixel_limit() {
        fn crc32(data: &[u8]) -> u32 {
            let mut crc = 0xffff_ffffu32;
            for &b in data {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
                }
            }
            !crc
        }
        // Valid 5000x5000 (25 MP > MAX_PIXELS) PNG IHDR with valid CRC.
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(b"IHDR");
        ihdr.extend_from_slice(&5000u32.to_be_bytes());
        ihdr.extend_from_slice(&5000u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(&ihdr);
        png.extend_from_slice(&crc32(&ihdr).to_be_bytes());
        let err = decode(&png).expect_err("25 MP PNG must be rejected before allocating pixels");
        assert!(err.contains("can't read the picture"), "unexpected error: {err}");
    }
}
