use crate::{CaptureOptions, PlatformError, Rendered};
use PlatformError::SessionUnavailable;

pub fn render(
    pixels: &[u8],
    width: u32,
    height: u32,
    options: CaptureOptions,
) -> Result<Rendered, PlatformError> {
    let bytes = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or(SessionUnavailable)?;
    if bytes != pixels.len() || bytes == 0 {
        return Err(SessionUnavailable);
    }
    // A 32-bit top-down DIB has no row padding. The high byte is undefined.
    let out = options.max_width.unwrap_or(width).min(width);
    if out == 0 {
        return Err(PlatformError::InvalidInput);
    }
    let rows = ((height as u64 * out as u64 + width as u64 / 2) / width as u64).max(1) as u32;
    let mut rgb = Vec::new();
    rgb.try_reserve_exact(out as usize * rows as usize * 3)
        .map_err(|_| SessionUnavailable)?;
    if out == width {
        for bgr in pixels.as_chunks::<4>().0 {
            rgb.extend_from_slice(&[bgr[2], bgr[1], bgr[0]]);
        }
    } else {
        // Area average to preserve small strokes and separators on dense displays.
        let scale = |n: u32, src: u32, dest: u32| (n as u64 * src as u64 / dest as u64) as usize;
        for y in 0..rows {
            for x in 0..out {
                let mut sum = [0u64; 3];
                let mut count = 0;
                for j in scale(y, height, rows)..scale(y + 1, height, rows) {
                    for i in scale(x, width, out)..scale(x + 1, width, out) {
                        let k = 4 * (j * width as usize + i);
                        for c in 0..3 {
                            sum[c] += pixels[k + 2 - c] as u64
                        }
                        count += 1;
                    }
                }
                rgb.extend(sum.map(|v| ((v + count / 2) / count) as u8));
            }
        }
    }
    let (width, height) = (out, rows);
    let mut png = Vec::new();
    if options.jpeg {
        let edge = |n: u32| u16::try_from(n).map_err(|_| PlatformError::InvalidInput);
        jpeg_encoder::Encoder::new(&mut png, 85)
            .encode(
                &rgb,
                edge(width)?,
                edge(height)?,
                jpeg_encoder::ColorType::Rgb,
            )
            .map_err(|_| SessionUnavailable)?;
        return Ok(Rendered {
            bytes: png,
            width,
            height,
        });
    }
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
    Ok(Rendered {
        bytes: png,
        width,
        height,
    })
}

#[test]
fn primary_colors_round_trip_without_alpha_or_row_flip() {
    let pixels = [0, 0, 255, 0, 0, 255, 0, 1, 255, 0, 0, 0, 255, 255, 255, 0];
    let image = render(&pixels, 2, 2, Default::default()).unwrap();
    let mut reader = png::Decoder::new(std::io::Cursor::new(image.bytes))
        .read_info()
        .unwrap();
    let mut decoded = [0; 12];
    let frame = reader.next_frame(&mut decoded).unwrap();
    assert_eq!((frame.width, frame.height), (2, 2));
    assert_eq!(decoded, [255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255]);
    assert!(render(&pixels, 3, 2, Default::default()).is_err());
    for jpeg in [true, false] {
        let opts = CaptureOptions {
            jpeg,
            max_width: Some(1),
            cursor: false,
        };
        let small = render(&pixels, 2, 2, opts).unwrap();
        assert_eq!((small.width, small.height), (1, 1));
        if jpeg {
            assert!(
                small.bytes.starts_with(&[255, 216, 255]) && small.bytes.ends_with(&[255, 217])
            );
        } else {
            let mut reader = png::Decoder::new(std::io::Cursor::new(small.bytes))
                .read_info()
                .unwrap();
            let mut result = [0; 3];
            reader.next_frame(&mut result).unwrap();
            assert_eq!(result, [128; 3]);
        }
    }
}
