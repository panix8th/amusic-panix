//! Artwork: decoded once, at the sizes Tempo shows, never kept larger.
//!
//! * cover: the Now Playing image, at its physical pixel size;
//! * thumb: the player bar image;
//! * backdrop: a tiny, pre-blurred copy that the window scales up behind
//!   Now Playing (blur is done once here, never live).

use image::{RgbaImage, imageops::FilterType};
use slint::{Rgba8Pixel, SharedPixelBuffer};

pub struct Art {
    pub cover: SharedPixelBuffer<Rgba8Pixel>,
    pub thumb: SharedPixelBuffer<Rgba8Pixel>,
    pub backdrop: SharedPixelBuffer<Rgba8Pixel>,
}

fn to_buffer(img: &RgbaImage) -> SharedPixelBuffer<Rgba8Pixel> {
    SharedPixelBuffer::clone_from_slice(img.as_raw(), img.width(), img.height())
}

fn square(img: &RgbaImage, px: u32, filter: FilterType) -> RgbaImage {
    let (w, h) = img.dimensions();
    let side = w.min(h);
    let cropped = image::imageops::crop_imm(img, (w - side) / 2, (h - side) / 2, side, side).to_image();
    if side == px { cropped } else { image::imageops::resize(&cropped, px, px, filter) }
}

/// Separable box blur, `passes` times (three passes look like a Gaussian).
fn box_blur(img: &mut RgbaImage, radius: u32, passes: u32) {
    let (w, h) = img.dimensions();
    let r = radius as i64;
    for _ in 0..passes {
        for horizontal in [true, false] {
            let src = img.clone();
            for y in 0..h as i64 {
                for x in 0..w as i64 {
                    let mut sum = [0u32; 4];
                    let mut n = 0u32;
                    for d in -r..=r {
                        let (sx, sy) = if horizontal { (x + d, y) } else { (x, y + d) };
                        if sx < 0 || sy < 0 || sx >= w as i64 || sy >= h as i64 {
                            continue;
                        }
                        let p = src.get_pixel(sx as u32, sy as u32).0;
                        for (acc, v) in sum.iter_mut().zip(p) {
                            *acc += v as u32;
                        }
                        n += 1;
                    }
                    let px = img.get_pixel_mut(x as u32, y as u32);
                    for (out, total) in px.0.iter_mut().zip(sum) {
                        *out = (total / n.max(1)) as u8;
                    }
                }
            }
        }
    }
}

/// Decode JPEG or PNG bytes and produce the three sizes.
pub fn process(bytes: &[u8], cover_px: u32, thumb_px: u32) -> Result<Art, String> {
    let img = image::load_from_memory(bytes).map_err(|e| format!("artwork: {e}"))?.to_rgba8();
    if img.width() == 0 || img.height() == 0 {
        return Err("artwork: empty image".into());
    }
    // Never upscale: a small source stays small (the window scales it for display).
    let cover_px = cover_px.clamp(64, 1200).min(img.width().min(img.height()));
    let cover = square(&img, cover_px, FilterType::CatmullRom);
    let thumb = square(&cover, thumb_px.clamp(32, 256).min(cover_px), FilterType::Triangle);
    let mut backdrop = square(&cover, 36, FilterType::Triangle);
    box_blur(&mut backdrop, 3, 3);
    Ok(Art { cover: to_buffer(&cover), thumb: to_buffer(&thumb), backdrop: to_buffer(&backdrop) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = RgbaImage::from_fn(w, h, |x, y| image::Rgba([(x * 7) as u8, (y * 5) as u8, 128, 255]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn makes_three_square_sizes() {
        let art = process(&png(400, 300), 320, 96).unwrap();
        assert_eq!((art.cover.width(), art.cover.height()), (300, 300));
        assert_eq!((art.thumb.width(), art.thumb.height()), (96, 96));
        assert_eq!((art.backdrop.width(), art.backdrop.height()), (36, 36));
        assert!(process(b"not an image", 320, 96).is_err());
    }

    #[test]
    fn blur_keeps_flat_colour() {
        let mut img = RgbaImage::from_pixel(8, 8, image::Rgba([10, 20, 30, 255]));
        box_blur(&mut img, 2, 3);
        assert_eq!(img.get_pixel(4, 4).0, [10, 20, 30, 255]);
    }
}
