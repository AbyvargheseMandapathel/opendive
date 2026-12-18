//! Screen capture for the planner: grab the primary display, shrink it, encode
//! it as JPEG, and remember how to map picture coordinates back to the screen.

use base64::Engine;
use xcap::image::{codecs::jpeg::JpegEncoder, imageops, DynamicImage, ExtendedColorType};
use xcap::Monitor;

const MAX_WIDTH: u32 = 1280;
const JPEG_QUALITY: u8 = 70;

static LATEST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The id of the newest screenshot. A pointer command is only valid against this one.
pub fn latest_id() -> u64 {
    LATEST.load(std::sync::atomic::Ordering::SeqCst)
}

pub struct Frame {
    /// Identifies this exact screenshot, so a click cannot land on a picture the model did not see.
    pub id: u64,
    pub jpeg_b64: String,
    /// Size of the picture the model sees.
    pub w: u32,
    pub h: u32,
    screen_w: u32,
    screen_h: u32,
    origin_x: i32,
    origin_y: i32,
}

impl Frame {
    /// Map a point in the picture to a screen pixel, clamped to the display.
    pub fn to_screen(&self, x: i32, y: i32) -> (i32, i32) {
        let sx = x.clamp(0, self.w as i32 - 1) as f64 * self.screen_w as f64 / self.w as f64;
        let sy = y.clamp(0, self.h as i32 - 1) as f64 * self.screen_h as f64 / self.h as f64;
        (self.origin_x + sx.round() as i32, self.origin_y + sy.round() as i32)
    }
}

#[cfg(test)]
pub fn test_frame() -> Frame {
    Frame { id: 0, jpeg_b64: String::new(), w: 100, h: 100, screen_w: 200, screen_h: 200, origin_x: 0, origin_y: 0 }
}

pub fn grab() -> Result<Frame, String> {
    let monitors = Monitor::all().map_err(|e| format!("screen capture failed: {e}"))?;
    let mon = monitors
        .iter()
        .find(|m| m.is_primary().unwrap_or(false))
        .or_else(|| monitors.first())
        .ok_or("no display found")?;
    let shot = mon.capture_image().map_err(|e| format!("screen capture failed: {e}"))?;
    let (sw, sh) = (shot.width(), shot.height());
    let (w, h) = if sw > MAX_WIDTH { (MAX_WIDTH, (sh as f64 * MAX_WIDTH as f64 / sw as f64).round() as u32) } else { (sw, sh) };
    let small = imageops::resize(&shot, w, h, imageops::FilterType::Triangle);
    let rgb = DynamicImage::ImageRgba8(small).to_rgb8();
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, JPEG_QUALITY)
        .encode(rgb.as_raw(), w, h, ExtendedColorType::Rgb8)
        .map_err(|e| format!("could not encode the screenshot: {e}"))?;
    let id = LATEST.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    Ok(Frame {
        id,
        jpeg_b64: base64::engine::general_purpose::STANDARD.encode(&jpeg),
        w,
        h,
        screen_w: sw,
        screen_h: sh,
        origin_x: mon.x().unwrap_or(0),
        origin_y: mon.y().unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_points_back_to_the_screen() {
        let f = Frame { id: 0, jpeg_b64: String::new(), w: 1280, h: 720, screen_w: 2560, screen_h: 1440, origin_x: 0, origin_y: 0 };
        assert_eq!(f.to_screen(640, 360), (1280, 720));
        assert_eq!(f.to_screen(-5, 99999), (0, 1438));
    }
}
