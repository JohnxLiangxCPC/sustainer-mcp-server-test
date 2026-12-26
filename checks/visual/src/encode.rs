use crate::{PlatformError, Screenshot};
use PlatformError::SessionUnavailable;

pub fn bgra_to_png(pixels: &[u8], width: u32, height: u32) -> Result<Screenshot, PlatformError> {
    let bytes = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or(SessionUnavailable)?;
    if bytes != pixels.len() || bytes == 0 {
        return Err(SessionUnavailable);
    }
    // A 32-bit top-down DIB has no row padding. The high byte is undefined.
    let mut rgb = Vec::new();
    rgb.try_reserve_exact(bytes / 4 * 3)
        .map_err(|_| SessionUnavailable)?;
    for bgr in pixels.as_chunks::<4>().0 {
        rgb.extend_from_slice(&[bgr[2], bgr[1], bgr[0]]);
    }
    let mut png = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().map_err(|_| SessionUnavailable)?;
        writer
            .write_image_data(&rgb)
            .map_err(|_| SessionUnavailable)?;
        writer.finish().map_err(|_| SessionUnavailable)?;
    }
    Ok(Screenshot { png, width, height })
}

#[test]
fn primary_colors_round_trip_without_alpha_or_row_flip() {
    let pixels = [0, 0, 255, 0, 0, 255, 0, 1, 255, 0, 0, 0, 255, 255, 255, 0];
    let image = bgra_to_png(&pixels, 2, 2).unwrap();
    let mut reader = png::Decoder::new(std::io::Cursor::new(image.png))
        .read_info()
        .unwrap();
    let mut decoded = [0; 12];
    let frame = reader.next_frame(&mut decoded).unwrap();
    assert_eq!((frame.width, frame.height), (2, 2));
    assert_eq!(decoded, [255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255]);
    assert!(bgra_to_png(&pixels, 3, 2).is_err());
}
