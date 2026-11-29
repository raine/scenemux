//! Still images: downscaling captures, marking regions, cropping and PNG
//! output.

use std::path::Path;

use anyhow::{Context as _, Result, bail};
use image::RgbaImage;

use crate::render::{Frame, HEIGHT, SCALE, WIDTH};

/// Region marks are drawn in this colour.
pub const MARK: [u8; 3] = [0xff, 0x2d, 0x6f];

/// A rectangle in frame (CSS pixel) coordinates. With `w` and `h` both 0 it
/// is a point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn is_point(&self) -> bool {
        self.w == 0.0 && self.h == 0.0
    }
}

fn to_image(frame: Frame) -> Result<RgbaImage> {
    RgbaImage::from_raw(frame.width, frame.height, frame.rgba)
        .context("frame buffer has the wrong size")
}

/// A 2x capture scaled to 1920×1080 with a Lanczos-3 filter.
pub fn downscale(frame: Frame) -> Result<RgbaImage> {
    use fast_image_resize::{
        FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer, images::Image,
    };
    if (frame.width, frame.height) == (WIDTH, HEIGHT) {
        return to_image(frame);
    }
    let src = Image::from_vec_u8(frame.width, frame.height, frame.rgba, PixelType::U8x4)?;
    let mut dst = Image::new(WIDTH, HEIGHT, PixelType::U8x4);
    // Captures are opaque, so there's no alpha to weight by.
    let opts = ResizeOptions::new()
        .resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3))
        .use_alpha(false);
    Resizer::new().resize(&src, &mut dst, &opts)?;
    RgbaImage::from_raw(WIDTH, HEIGHT, dst.into_vec()).context("resized buffer has the wrong size")
}

/// The region cut from a 2x capture at full resolution, so small text stays
/// legible. The region is rounded and clamped to the frame first.
pub fn crop(frame: Frame, r: Rect) -> Result<RgbaImage> {
    let img = to_image(frame)?;
    let clamp = |v: f64, lo: f64, hi: f64| v.max(lo).min(hi);
    let x = clamp(r.x.round(), 0.0, (WIDTH - 1) as f64) as u32;
    let y = clamp(r.y.round(), 0.0, (HEIGHT - 1) as f64) as u32;
    let w = clamp(r.w.round(), 1.0, (WIDTH - x) as f64) as u32;
    let h = clamp(r.h.round(), 1.0, (HEIGHT - y) as f64) as u32;
    let k = img.width() / WIDTH;
    if k == 0 {
        bail!("capture is smaller than the frame");
    }
    debug_assert_eq!(k, SCALE);
    Ok(image::imageops::crop_imm(&img, x * k, y * k, w * k, h * k).to_image())
}

/// `img` scaled down with a Lanczos-3 filter so its longer edge is at most
/// `max_edge` pixels, keeping its aspect ratio; a smaller image is returned
/// as it is.
pub fn fit(img: RgbaImage, max_edge: u32) -> Result<RgbaImage> {
    use fast_image_resize::{
        FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer, images::Image,
    };
    let (w, h) = img.dimensions();
    let long = w.max(h);
    if max_edge == 0 || long <= max_edge {
        return Ok(img);
    }
    let k = max_edge as f64 / long as f64;
    let (nw, nh) = (
        ((w as f64 * k).round() as u32).max(1),
        ((h as f64 * k).round() as u32).max(1),
    );
    let src = Image::from_vec_u8(w, h, img.into_raw(), PixelType::U8x4)?;
    let mut dst = Image::new(nw, nh, PixelType::U8x4);
    let opts = ResizeOptions::new()
        .resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3))
        .use_alpha(false);
    Resizer::new().resize(&src, &mut dst, &opts)?;
    RgbaImage::from_raw(nw, nh, dst.into_vec()).context("resized buffer has the wrong size")
}

/// Outlines a region (a 5px rounded rectangle) or circles a point, in place.
pub fn mark(img: &mut RgbaImage, r: Rect) -> Result<()> {
    use tiny_skia::{LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform};
    let (w, h) = img.dimensions();
    let path = if r.is_point() {
        PathBuilder::from_circle(r.x as f32, r.y as f32, 22.0)
    } else {
        rounded_rect(r.x as f32, r.y as f32, r.w as f32, r.h as f32, 6.0)
    };
    let Some(path) = path else { return Ok(()) };
    // Captures are opaque, so straight and premultiplied RGBA coincide.
    let mut pm = Pixmap::from_vec(
        std::mem::take(img).into_raw(),
        tiny_skia::IntSize::from_wh(w, h).context("empty image")?,
    )
    .context("pixmap")?;
    let mut paint = Paint::default();
    paint.set_color_rgba8(MARK[0], MARK[1], MARK[2], 255);
    paint.anti_alias = true;
    let stroke = Stroke {
        width: 5.0,
        line_cap: LineCap::Butt,
        line_join: LineJoin::Miter,
        ..Default::default()
    };
    pm.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    *img = RgbaImage::from_raw(w, h, pm.take()).context("pixmap size")?;
    Ok(())
}

/// An SVG-style `<rect rx>`: negative sizes flip the rectangle, and the
/// radius is limited to half of each side.
fn rounded_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let (x, w) = if w < 0.0 { (x + w, -w) } else { (x, w) };
    let (y, h) = if h < 0.0 { (y + h, -h) } else { (y, h) };
    let r = r.min(w / 2.0).min(h / 2.0);
    // Cubic approximation of a quarter circle.
    let k = r * 0.552_284_8;
    let mut p = tiny_skia::PathBuilder::new();
    p.move_to(x + r, y);
    p.line_to(x + w - r, y);
    p.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    p.line_to(x + w, y + h - r);
    p.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    p.line_to(x + r, y + h);
    p.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    p.line_to(x, y + r);
    p.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    p.close();
    p.finish()
}

/// Writes a PNG atomically: to a temporary file beside `out`, then renamed,
/// so `out` is never a partial image.
pub fn write_png(img: &RgbaImage, out: &Path) -> Result<()> {
    let dir = out.parent().context("output has no directory")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let tmp = crate::scene::output_tempfile(dir, ".scenemux-", ".png")?;
    {
        let mut w = std::io::BufWriter::new(tmp.as_file());
        img.write_to(&mut w, image::ImageFormat::Png)?;
        std::io::Write::flush(&mut w)?;
    }
    tmp.persist(out)
        .with_context(|| format!("writing {}", out.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(w: u32, h: u32) -> Frame {
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                rgba.extend_from_slice(&[(x % 256) as u8, (y % 256) as u8, 40, 255]);
            }
        }
        Frame {
            width: w,
            height: h,
            rgba,
        }
    }

    #[test]
    fn fit_caps_the_long_edge() {
        let img = RgbaImage::new(2000, 500);
        assert_eq!(fit(img, 1568).unwrap().dimensions(), (1568, 392));
        let img = RgbaImage::new(400, 900);
        assert_eq!(fit(img, 300).unwrap().dimensions(), (133, 300));
        let img = RgbaImage::new(100, 50);
        assert_eq!(fit(img, 1568).unwrap().dimensions(), (100, 50));
    }

    #[test]
    fn downscale_halves_a_2x_capture() {
        let img = downscale(frame(WIDTH * 2, HEIGHT * 2)).unwrap();
        assert_eq!(img.dimensions(), (WIDTH, HEIGHT));
    }

    #[test]
    fn crop_clamps_to_the_frame() {
        let f = frame(WIDTH * 2, HEIGHT * 2);
        let c = crop(
            f.clone(),
            Rect {
                x: 10.4,
                y: 20.6,
                w: 100.0,
                h: 50.0,
            },
        )
        .unwrap();
        assert_eq!(c.dimensions(), (200, 100));
        assert_eq!(c.get_pixel(0, 0).0, [20, 42, 40, 255]);
        // Off the right and bottom edges: clamped to what's left.
        let c = crop(
            f.clone(),
            Rect {
                x: 1900.0,
                y: 1070.0,
                w: 100.0,
                h: 100.0,
            },
        )
        .unwrap();
        assert_eq!(c.dimensions(), (40, 20));
        // Negative origin and zero size: at least one pixel.
        let c = crop(
            f,
            Rect {
                x: -5.0,
                y: -5.0,
                w: 0.0,
                h: 0.0,
            },
        )
        .unwrap();
        assert_eq!(c.dimensions(), (2, 2));
    }

    #[test]
    fn marks_draw_in_the_mark_colour() {
        let mut img = RgbaImage::from_pixel(WIDTH, HEIGHT, image::Rgba([0, 0, 0, 255]));
        mark(
            &mut img,
            Rect {
                x: 100.0,
                y: 100.0,
                w: 200.0,
                h: 100.0,
            },
        )
        .unwrap();
        // On the top edge, inside the region, and outside it.
        assert_eq!(img.get_pixel(200, 100).0, [MARK[0], MARK[1], MARK[2], 255]);
        assert_eq!(img.get_pixel(200, 150).0, [0, 0, 0, 255]);
        assert_eq!(img.get_pixel(200, 90).0, [0, 0, 0, 255]);
        let mut img = RgbaImage::from_pixel(WIDTH, HEIGHT, image::Rgba([0, 0, 0, 255]));
        mark(
            &mut img,
            Rect {
                x: 500.0,
                y: 500.0,
                w: 0.0,
                h: 0.0,
            },
        )
        .unwrap();
        assert_eq!(img.get_pixel(522, 500).0, [MARK[0], MARK[1], MARK[2], 255]);
        assert_eq!(img.get_pixel(500, 500).0, [0, 0, 0, 255]);
    }

    #[test]
    fn png_is_written_atomically() {
        let d = tempfile::tempdir().unwrap();
        let out = d.path().join("sub/x.png");
        let img = RgbaImage::from_pixel(4, 3, image::Rgba([1, 2, 3, 255]));
        write_png(&img, &out).unwrap();
        let back = image::open(&out).unwrap().to_rgba8();
        assert_eq!(back, img);
        let names: Vec<_> = std::fs::read_dir(d.path().join("sub"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("x.png")]);
    }
}
