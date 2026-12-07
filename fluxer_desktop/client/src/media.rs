// SPDX-License-Identifier: AGPL-3.0-or-later

//! Decoded images for display: stills go to iced as they are, animated GIF
//! and WebP files are split into frames that the view steps through.

use anyhow::{Result, anyhow};
use iced::widget::image::Handle;
use image::{AnimationDecoder, ImageFormat};
use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

/// Upper bound on decoded frame memory for one animation (RGBA bytes).
const MAX_ANIMATION_BYTES: usize = 96 * 1024 * 1024;
const MAX_FRAMES: usize = 600;
/// Browsers treat very short GIF delays as 100 ms; so do we.
const MIN_FRAME_DELAY: Duration = Duration::from_millis(20);
const DEFAULT_FRAME_DELAY: Duration = Duration::from_millis(100);

#[derive(Debug)]
pub struct Animation {
    frames: Vec<(Handle, Duration)>,
    total: Duration,
}

#[derive(Clone, Debug)]
pub enum Media {
    Still(Handle),
    Animated(Arc<Animation>),
}

impl Media {
    /// The frame to show `elapsed` after the app started.
    pub fn frame(&self, elapsed: Duration) -> Handle {
        match self {
            Media::Still(handle) => handle.clone(),
            Media::Animated(animation) => animation.frame(elapsed).clone(),
        }
    }

    pub fn is_animated(&self) -> bool {
        matches!(self, Media::Animated(_))
    }
}

impl Animation {
    fn frame(&self, elapsed: Duration) -> &Handle {
        let total = self.total.as_millis().max(1);
        let mut at = (elapsed.as_millis() % total) as u64;
        for (handle, delay) in &self.frames {
            let delay = delay.as_millis() as u64;
            if at < delay {
                return handle;
            }
            at -= delay;
        }
        &self.frames[0].0
    }
}

/// Decodes downloaded bytes. Animated GIF/WebP become frame lists (scaled to
/// fit `max_side` when given); anything else is handed to iced as it is.
pub fn decode(bytes: Vec<u8>, max_side: Option<u32>) -> Result<Media> {
    match image::guess_format(&bytes) {
        Ok(ImageFormat::Gif) => {
            let decoder = image::codecs::gif::GifDecoder::new(Cursor::new(&bytes))?;
            animation_or_still(decoder.into_frames(), &bytes, max_side)
        }
        Ok(ImageFormat::WebP) => {
            let decoder = image::codecs::webp::WebPDecoder::new(Cursor::new(&bytes))?;
            if decoder.has_animation() {
                animation_or_still(decoder.into_frames(), &bytes, max_side)
            } else {
                Ok(Media::Still(Handle::from_bytes(bytes)))
            }
        }
        Ok(_) => Ok(Media::Still(Handle::from_bytes(bytes))),
        Err(error) => Err(anyhow!("unknown image format: {error}")),
    }
}

fn animation_or_still(frames: image::Frames<'_>, bytes: &[u8], max_side: Option<u32>) -> Result<Media> {
    let mut out = Vec::new();
    let mut used = 0usize;
    for frame in frames {
        let frame = frame?;
        let (numerator, denominator) = frame.delay().numer_denom_ms();
        let delay = if denominator == 0 || numerator == 0 {
            DEFAULT_FRAME_DELAY
        } else {
            Duration::from_millis(u64::from(numerator / denominator)).max(MIN_FRAME_DELAY)
        };
        let mut buffer = frame.into_buffer();
        let (mut width, mut height) = buffer.dimensions();
        if let Some(max) = max_side.filter(|max| width.max(height) > *max) {
            let scale = max as f32 / width.max(height) as f32;
            (width, height) = (((width as f32 * scale).round() as u32).max(1), ((height as f32 * scale).round() as u32).max(1));
            buffer = image::imageops::resize(&buffer, width, height, image::imageops::FilterType::Triangle);
        }
        used += buffer.as_raw().len();
        out.push((Handle::from_rgba(width, height, buffer.into_raw()), delay));
        if used > MAX_ANIMATION_BYTES || out.len() >= MAX_FRAMES {
            break;
        }
    }
    match out.len() {
        0 => Ok(Media::Still(Handle::from_bytes(bytes.to_vec()))),
        1 => Ok(Media::Still(out.pop().expect("one frame").0)),
        _ => {
            let total = out.iter().map(|(_, delay)| *delay).sum();
            Ok(Media::Animated(Arc::new(Animation { frames: out, total })))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gif(frames: u8) -> Vec<u8> {
        use image::codecs::gif::{GifEncoder, Repeat};
        use image::{Delay, Frame, RgbaImage};
        let mut bytes = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut bytes);
            encoder.set_repeat(Repeat::Infinite).unwrap();
            for i in 0..frames {
                let image = RgbaImage::from_pixel(4, 4, image::Rgba([i * 40, 0, 0, 255]));
                encoder.encode_frame(Frame::from_parts(image, 0, 0, Delay::from_numer_denom_ms(50, 1))).unwrap();
            }
        }
        bytes
    }

    #[test]
    fn animated_gifs_keep_their_frames() {
        let Media::Animated(animation) = decode(gif(3), None).unwrap() else { panic!("expected an animation") };
        assert_eq!(animation.frames.len(), 3);
        assert_eq!(animation.total, Duration::from_millis(150));
        assert!(std::ptr::eq(animation.frame(Duration::from_millis(60)), &animation.frames[1].0));
        assert!(std::ptr::eq(animation.frame(Duration::from_millis(160)), &animation.frames[0].0));
    }

    #[test]
    fn animations_scale_down_to_fit() {
        let Media::Animated(animation) = decode(gif(2), Some(2)).unwrap() else { panic!("expected an animation") };
        assert_eq!(animation.frames.len(), 2);
    }

    #[test]
    fn single_frame_gifs_are_stills() {
        assert!(matches!(decode(gif(1), None).unwrap(), Media::Still(_)));
    }
}
