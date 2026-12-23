//! Preview the single-image, 32-bit DIB layout used by the cursor packs.
//! The caller verifies the download. No native cursor or shell APIs are used.
use eframe::egui::ColorImage;

const SIDE: usize = 32;
const DIRECTORY: usize = 6 + 16;
const HEADER: usize = 40;
const ROW: usize = SIDE * 4;
const BITMAP: usize = ROW * SIDE;
const MASK_ROW: usize = SIDE / 8;
const RESOURCE: usize = HEADER + BITMAP + MASK_ROW * SIDE;

pub(super) fn decode(bytes: &[u8]) -> Option<ColorImage> {
    // CUR directory, one entry, true color, hotspot inside the image.
    // Reject alternate layouts before using any offset or allocating pixels.
    if bytes.len() != DIRECTORY + RESOURCE
        || bytes[..10] != [0, 0, 2, 0, 1, 0, 32, 32, 0, 0]
        || u16::from_le_bytes(bytes[10..12].try_into().ok()?) as usize >= SIDE
        || u16::from_le_bytes(bytes[12..14].try_into().ok()?) as usize >= SIDE
        || bytes[14..18] != (RESOURCE as u32).to_le_bytes()
        || bytes[18..22] != (DIRECTORY as u32).to_le_bytes()
    {
        return None;
    }
    let (dib, data) = bytes[DIRECTORY..].split_at(HEADER);
    // BITMAPINFOHEADER includes the height of both the XOR and AND planes.
    // BI_RGB can leave biSizeImage zero or count the pixels with/without mask.
    let image_size = u32::from_le_bytes(dib[20..24].try_into().ok()?) as usize;
    if dib[..4] != (HEADER as u32).to_le_bytes()
        || dib[4..8] != (SIDE as u32).to_le_bytes()
        || dib[8..12] != (2 * SIDE as u32).to_le_bytes()
        || dib[12..20] != [1, 0, 32, 0, 0, 0, 0, 0]
        || ![0, BITMAP, data.len()].contains(&image_size)
        || dib[32..40] != [0; 8]
    {
        return None;
    }

    let (pixels, mask) = data.split_at(BITMAP);
    let has_alpha = pixels.as_chunks::<4>().0.iter().any(|p| p[3] != 0);
    let mut rgba = [0; BITMAP];
    for (y, row) in pixels.as_chunks::<ROW>().0.iter().enumerate() {
        let top = (SIDE - 1 - y) * ROW;
        for (x, pixel) in row.as_chunks::<4>().0.iter().enumerate() {
            let alpha = if has_alpha {
                pixel[3]
            } else if mask[y * MASK_ROW + x / 8] & (0x80 >> (x % 8)) == 0 {
                255
            } else {
                0
            };
            let start = top + 4 * x;
            rgba[start..start + 4].copy_from_slice(&[pixel[2], pixel[1], pixel[0], alpha]);
        }
    }
    Some(ColorImage::from_rgba_unmultiplied([SIDE, SIDE], &rgba))
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::Color32;

    fn fixture() -> Vec<u8> {
        let mut cursor = vec![0; 4286];
        cursor[..14].copy_from_slice(&[0, 0, 2, 0, 1, 0, 32, 32, 0, 0, 2, 0, 2, 0]);
        cursor[14..18].copy_from_slice(&4264u32.to_le_bytes());
        cursor[18..22].copy_from_slice(&22u32.to_le_bytes());
        cursor[22..38].copy_from_slice(&[40, 0, 0, 0, 32, 0, 0, 0, 64, 0, 0, 0, 1, 0, 32, 0]);
        cursor[42..46].copy_from_slice(&4224u32.to_le_bytes());
        cursor
    }

    #[test]
    fn bottom_up_bgra_preserves_alpha() {
        let mut cursor = fixture();
        cursor[62..66].copy_from_slice(&[30, 20, 10, 255]);
        cursor[4154..4158].copy_from_slice(&[0, 0, 255, 128]);
        let image = decode(&cursor).unwrap();
        assert_eq!(image.size, [32, 32]);
        assert_eq!(image[(0, 31)], Color32::from_rgb(10, 20, 30));
        assert_eq!(
            image[(31, 0)],
            Color32::from_rgba_unmultiplied(255, 0, 0, 128)
        );
        assert_eq!(image[(1, 0)], Color32::TRANSPARENT);
    }

    #[test]
    fn no_alpha_uses_bottom_up_most_significant_bit_first_mask() {
        let mut cursor = fixture();
        cursor[42..46].fill(0);
        cursor[4158] = 0x80;
        cursor[4285] = 1;
        let image = decode(&cursor).unwrap();
        assert_eq!(image[(0, 31)], Color32::TRANSPARENT);
        assert_eq!(image[(1, 31)], Color32::BLACK);
        assert_eq!(image[(31, 0)], Color32::TRANSPARENT);
    }

    #[test]
    fn rejects_malformed_or_unsupported_layouts() {
        let cursor = fixture();
        for len in [0, 6, 22, 62, 4158, 4285] {
            assert!(decode(&cursor[..len]).is_none());
        }
        for offset in [
            0, 2, 4, 6, 7, 8, 9, 10, 12, 14, 18, 22, 26, 30, 34, 36, 38, 42, 54,
        ] {
            let mut bad = cursor.clone();
            bad[offset] = 255;
            assert!(decode(&bad).is_none(), "offset {offset}");
        }
        let mut trailing = cursor;
        trailing.push(0);
        assert!(decode(&trailing).is_none());
    }
}
