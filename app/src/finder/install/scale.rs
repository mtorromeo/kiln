//! Resizes downloaded PNG images to the size Onion's `pngScale` gives them,
//! with no tool of the firmware.
//!
//! `pngScale src dst 250 360` sets the width to 250 and the height in
//! proportion, and when that height is over 360 it sets the height to 360
//! and the width in proportion. Small images grow to that size too. [`fit`]
//! computes the same size, so MainUI shows the same images as before.
//!
//! The decoder hands over one row at a time, and each row is resized across
//! at once, so only the narrow intermediate image is in memory. An interlaced
//! PNG comes in seven passes and is decoded whole, up to [`FRAME_LIMIT`].
//! Both passes weigh each pixel by its alpha, so transparent pixels add no
//! colour to the pixels next to them.

use std::io::Cursor;

use anyhow::{Context, bail};

/// Widest and tallest image read. Bigger ones are not game images.
const MAX_SIDE: u32 = 8192;
/// Largest interlaced image decoded at once, in bytes.
const FRAME_LIMIT: usize = 16 << 20;

/// The size `pngScale` gives a `w`×`h` image for a `max_w`×`max_h` box.
pub fn fit_size(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let (w, h, max_w, max_h) = (w as u64, h as u64, max_w as u64, max_h as u64);
    let (mut dw, mut dh) = (max_w, h * max_w / w);
    if dh > max_h {
        dh = max_h;
        dw = w * dh / h;
    }
    (dw.max(1) as u32, dh.max(1) as u32)
}

/// Resizes the PNG `data` to [`fit_size`]. Returns `None` when the image
/// already has that size, so the caller saves the file as it came.
pub fn fit(data: &[u8], max_w: u32, max_h: u32) -> anyhow::Result<Option<Vec<u8>>> {
    let mut decoder = png::Decoder::new(Cursor::new(data));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    decoder.set_limits(png::Limits { bytes: FRAME_LIMIT });
    let mut reader = decoder.read_info().context("reading the PNG header")?;
    let info = reader.info();
    let (sw, sh, interlaced) = (info.width, info.height, info.interlaced);
    if sw == 0 || sh == 0 {
        bail!("empty image");
    }
    if sw > MAX_SIDE || sh > MAX_SIDE {
        bail!("image too large: {sw}×{sh}");
    }
    let (dw, dh) = fit_size(sw, sh, max_w, max_h);
    if (dw, dh) == (sw, sh) {
        return Ok(None);
    }
    let channels = match reader.output_color_type().0 {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Indexed => bail!("indexed colours were not expanded"),
    };

    let across = taps(sw, dw);
    let mut mid = Vec::with_capacity(dw as usize * 4 * sh as usize);
    let mut rgba = vec![0u8; sw as usize * 4];
    let mut push = |row: &[u8]| {
        to_rgba(row, channels, &mut rgba);
        resize_row(&rgba, &across, &mut mid);
    };
    if interlaced {
        let size = reader.output_buffer_size().context("image too large")?;
        if size > FRAME_LIMIT {
            bail!("interlaced image too large: {sw}×{sh}");
        }
        let mut frame = vec![0; size];
        let out = reader.next_frame(&mut frame).context("decoding the PNG")?;
        for row in frame.chunks_exact(out.line_size).take(sh as usize) {
            push(row);
        }
    } else {
        while let Some(row) = reader.next_row().context("decoding the PNG")? {
            push(row.data());
        }
    }
    if mid.len() != dw as usize * 4 * sh as usize {
        bail!("the PNG has fewer rows than its header says");
    }

    let alpha = channels == 2 || channels == 4;
    let out = resize_columns(&mid, dw as usize, &taps(sh, dh), alpha);
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, dw, dh);
    encoder.set_color(if alpha {
        png::ColorType::Rgba
    } else {
        png::ColorType::Rgb
    });
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Balanced);
    let mut writer = encoder.write_header().context("writing the PNG")?;
    writer.write_image_data(&out).context("writing the PNG")?;
    writer.finish().context("writing the PNG")?;
    Ok(Some(png))
}

/// The source pixels of one destination pixel and their weights.
struct Tap {
    start: usize,
    weights: Vec<f32>,
}

/// A triangle filter from `src` pixels to `dst` pixels. When it shrinks, the
/// triangle is as wide as the pixels it covers, so every source pixel counts.
/// When it grows, it is one pixel wide on each side, which is a linear blend.
fn taps(src: u32, dst: u32) -> Vec<Tap> {
    let ratio = src as f32 / dst as f32;
    let radius = ratio.max(1.0);
    (0..dst)
        .map(|i| {
            let centre = (i as f32 + 0.5) * ratio;
            let start = (centre - radius).floor().max(0.0) as usize;
            let end = ((centre + radius).ceil() as usize).min(src as usize);
            let mut weights: Vec<f32> = (start..end)
                .map(|x| (1.0 - (x as f32 + 0.5 - centre).abs() / radius).max(0.0))
                .collect();
            let sum: f32 = weights.iter().sum();
            if sum > 0.0 {
                weights.iter_mut().for_each(|w| *w /= sum);
                Tap { start, weights }
            } else {
                let nearest = (centre as usize).min(src as usize - 1);
                Tap {
                    start: nearest,
                    weights: vec![1.0],
                }
            }
        })
        .collect()
}

fn to_rgba(row: &[u8], channels: usize, out: &mut [u8]) {
    for (p, o) in row.chunks_exact(channels).zip(out.as_chunks_mut::<4>().0) {
        o.copy_from_slice(&match channels {
            1 => [p[0], p[0], p[0], 255],
            2 => [p[0], p[0], p[0], p[1]],
            3 => [p[0], p[1], p[2], 255],
            _ => [p[0], p[1], p[2], p[3]],
        });
    }
}

/// Blends the RGBA pixels `px`, each with its weight, by their alpha.
fn blend<'a>(px: impl Iterator<Item = (&'a [u8], f32)>) -> [u8; 4] {
    let mut acc = [0f32; 4];
    for (p, w) in px {
        let a = w * p[3] as f32;
        acc[0] += a * p[0] as f32;
        acc[1] += a * p[1] as f32;
        acc[2] += a * p[2] as f32;
        acc[3] += a;
    }
    if acc[3] <= 0.0 {
        return [0; 4];
    }
    let c = |v: f32| (v / acc[3]).round().clamp(0.0, 255.0) as u8;
    [
        c(acc[0]),
        c(acc[1]),
        c(acc[2]),
        acc[3].round().clamp(0.0, 255.0) as u8,
    ]
}

/// Resizes one RGBA row across and appends it to `out`.
fn resize_row(row: &[u8], taps: &[Tap], out: &mut Vec<u8>) {
    for tap in taps {
        let px = tap
            .weights
            .iter()
            .enumerate()
            .map(|(k, &w)| (&row[(tap.start + k) * 4..][..4], w));
        out.extend_from_slice(&blend(px));
    }
}

/// Resizes the RGBA rows of `mid`, `width` pixels each, down the columns.
/// The result is RGBA when `alpha` is set and RGB otherwise.
fn resize_columns(mid: &[u8], width: usize, taps: &[Tap], alpha: bool) -> Vec<u8> {
    let stride = width * 4;
    let channels = if alpha { 4 } else { 3 };
    let mut out = Vec::with_capacity(width * taps.len() * channels);
    for tap in taps {
        for x in 0..width {
            let px = tap
                .weights
                .iter()
                .enumerate()
                .map(|(k, &w)| (&mid[(tap.start + k) * stride + x * 4..][..4], w));
            out.extend_from_slice(&blend(px)[..channels]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(w: u32, h: u32, color: png::ColorType, data: &[u8]) -> Vec<u8> {
        let mut png = Vec::new();
        let mut enc = png::Encoder::new(&mut png, w, h);
        enc.set_color(color);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().unwrap();
        writer.write_image_data(data).unwrap();
        writer.finish().unwrap();
        png
    }

    fn decode(png: &[u8]) -> (u32, u32, png::ColorType, Vec<u8>) {
        let mut reader = png::Decoder::new(Cursor::new(png)).read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let frame = reader.next_frame(&mut buf).unwrap();
        buf.truncate(frame.buffer_size());
        (frame.width, frame.height, frame.color_type, buf)
    }

    #[test]
    fn sizes_match_png_scale() {
        assert_eq!(fit_size(500, 700, 250, 360), (250, 350));
        assert_eq!(fit_size(500, 1000, 250, 360), (180, 360));
        assert_eq!(fit_size(160, 144, 250, 360), (250, 225));
        assert_eq!(fit_size(1, 5000, 250, 360), (1, 360));
        assert_eq!(fit_size(5000, 1, 250, 360), (250, 1));
    }

    #[test]
    fn shrinks_a_wide_image_to_the_box() {
        let (w, h) = (1000, 500);
        let data: Vec<u8> = (0..w * h).flat_map(|_| [200, 100, 50]).collect();
        let png = encode(w, h, png::ColorType::Rgb, &data);
        let out = fit(&png, 250, 360).unwrap().expect("resized");
        let (dw, dh, color, px) = decode(&out);
        assert_eq!((dw, dh, color), (250, 125, png::ColorType::Rgb));
        assert!(px.chunks(3).all(|p| p == [200, 100, 50]));
    }

    #[test]
    fn shrinks_a_tall_image_to_the_box() {
        let (w, h) = (300, 1200);
        let data = vec![80; (w * h) as usize];
        let png = encode(w, h, png::ColorType::Grayscale, &data);
        let out = fit(&png, 250, 360).unwrap().expect("resized");
        let (dw, dh, color, px) = decode(&out);
        assert_eq!((dw, dh, color), (90, 360, png::ColorType::Rgb));
        assert!(px.iter().all(|&v| v == 80));
    }

    #[test]
    fn grows_a_small_image_like_png_scale() {
        let (w, h) = (160, 144);
        let data: Vec<u8> = (0..w * h).flat_map(|_| [10, 20, 30, 255]).collect();
        let png = encode(w, h, png::ColorType::Rgba, &data);
        let (dw, dh, color, _) = decode(&fit(&png, 250, 360).unwrap().expect("resized"));
        assert_eq!((dw, dh, color), (250, 225, png::ColorType::Rgba));
    }

    #[test]
    fn keeps_an_image_of_the_right_size() {
        let data = vec![0; 250 * 360 * 3];
        let png = encode(250, 360, png::ColorType::Rgb, &data);
        assert!(fit(&png, 250, 360).unwrap().is_none());
    }

    #[test]
    fn transparent_pixels_add_no_colour() {
        // Left half opaque red, right half transparent green.
        let (w, h) = (1000, 100);
        let data: Vec<u8> = (0..h)
            .flat_map(|_| {
                (0..w).flat_map(|x| {
                    if x < w / 2 {
                        [255, 0, 0, 255]
                    } else {
                        [0, 255, 0, 0]
                    }
                })
            })
            .collect();
        let png = encode(w, h, png::ColorType::Rgba, &data);
        let (dw, _, _, px) = decode(&fit(&png, 250, 360).unwrap().expect("resized"));
        let row = &px[..dw as usize * 4];
        for p in row.chunks(4).filter(|p| p[3] > 0) {
            assert_eq!(&p[..3], [255, 0, 0]);
        }
        assert_eq!(row[3], 255);
        assert_eq!(row[row.len() - 1], 0);
    }

    #[test]
    fn reads_interlaced_and_grey_alpha_images() {
        // The png crate writes no interlaced images. ImageMagick made this one:
        // magick -size 500x400 xc:'graya(120,1)' -define png:color-type=4
        // -define png:bit-depth=8 -interlace PNG interlaced-grey-alpha.png
        let png = include_bytes!("../../../tests/fixtures/interlaced-grey-alpha.png");
        assert_eq!(png[28], 1, "the fixture is interlaced");
        let (dw, dh, color, px) = decode(&fit(png, 250, 360).unwrap().expect("resized"));
        assert_eq!((dw, dh, color), (250, 200, png::ColorType::Rgba));
        assert!(px.chunks(4).all(|p| p == [120, 120, 120, 255]));
    }

    #[test]
    fn rejects_broken_data() {
        let data = vec![0; 1000 * 500 * 3];
        let mut png = encode(1000, 500, png::ColorType::Rgb, &data);
        png.truncate(png.len() / 2);
        assert!(fit(&png, 250, 360).is_err());
        assert!(fit(b"\x89PNG\r\n\x1a\nnot really", 250, 360).is_err());
    }

    #[test]
    fn rejects_huge_images() {
        let data = vec![0; 9000];
        let png = encode(9000, 1, png::ColorType::Grayscale, &data);
        assert!(fit(&png, 250, 360).is_err());
    }
}
