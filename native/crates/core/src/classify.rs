//! Game classification: ShadowPlay file names first, then a cheap HUD colour check on a few
//! low-resolution frames, else Unknown.
//!
//! The HUD check only sorts files into groups. It is not a shot detector and never produces
//! shots. The colour regions were measured on real Apex Legends and Valorant DVRs at 640x360 and
//! are intentionally conservative: anything unclear stays Unknown for the user to sort.

use std::path::Path;

use crate::model::{GameId, GameSource};
use crate::{MediaInfo, extract_rgb_frame};

/// Resolution used for the HUD check (same scale the colour regions were measured at).
pub const HUD_WIDTH: u32 = 640;
pub const HUD_HEIGHT: u32 = 360;
/// Frames sampled at these fractions of the source duration.
pub const HUD_SAMPLE_FRACTIONS: [f64; 3] = [0.30, 0.50, 0.70];

/// Recognises ShadowPlay file names: `Apex Legends 2026...`, `Valorant 2026...`.
pub fn classify_by_filename(name: &str) -> Option<GameId> {
    let base = Path::new(name)
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if base.contains("apex legends") {
        Some(GameId::Apex)
    } else if base.contains("valorant") {
        Some(GameId::Valorant)
    } else {
        None
    }
}

/// Decides the game from one RGB24 frame, or `None` when the frame carries no clear HUD signal.
pub fn classify_frame_rgb(pixels: &[u8], width: usize, height: usize) -> Option<GameId> {
    if width < 16 || height < 16 || pixels.len() != width * height * 3 {
        return None;
    }
    let mean = pixels.iter().map(|&value| u64::from(value)).sum::<u64>() as f64
        / (pixels.len().max(1) as f64);
    if mean < 8.0 {
        return None;
    }

    let apex_hp = fraction(
        pixels,
        width,
        height,
        (0.02, 0.30, 0.82, 0.94),
        |r, g, b| r > 140 && r - g > 30 && r - b > 60,
    );
    let tl_sat = fraction(
        pixels,
        width,
        height,
        (0.01, 0.19, 0.03, 0.30),
        |r, g, b| {
            let max = r.max(g).max(b);
            let min = r.min(g).min(b);
            max - min > 55 && max > 80 && min < 200
        },
    );
    let bl_white = fraction(
        pixels,
        width,
        height,
        (0.17, 0.27, 0.87, 0.965),
        |r, g, b| r.min(g).min(b) > 200,
    );
    let v_teal = fraction(
        pixels,
        width,
        height,
        (0.24, 0.42, 0.015, 0.085),
        |r, g, b| g > r + 18 && g + 8 >= b && g > 85 && r < 190,
    );
    let v_red = fraction(
        pixels,
        width,
        height,
        (0.58, 0.76, 0.015, 0.085),
        |r, g, b| r > g + 35 && r > b + 10 && r > 90,
    );

    if v_teal >= 0.02 && v_red >= 0.06 {
        return Some(GameId::Valorant);
    }
    if v_teal < 0.012 && v_red < 0.06 && apex_hp >= 0.004 && tl_sat >= 0.08 && bl_white >= 0.03 {
        return Some(GameId::Apex);
    }
    None
}

/// Fraction of pixels inside `(x0, x1, y0, y1)` (0..1 of width/height) matching `test`.
fn fraction(
    pixels: &[u8],
    width: usize,
    height: usize,
    (x0, x1, y0, y1): (f32, f32, f32, f32),
    test: impl Fn(i32, i32, i32) -> bool,
) -> f64 {
    let px0 = ((x0 * width as f32) as usize).min(width);
    let px1 = ((x1 * width as f32) as usize).min(width);
    let py0 = ((y0 * height as f32) as usize).min(height);
    let py1 = ((y1 * height as f32) as usize).min(height);
    let total = (px1.saturating_sub(px0)) * (py1.saturating_sub(py0));
    if total == 0 {
        return 0.0;
    }
    let mut hits = 0usize;
    for y in py0..py1 {
        for x in px0..px1 {
            let index = (y * width + x) * 3;
            let (r, g, b) = (
                i32::from(pixels[index]),
                i32::from(pixels[index + 1]),
                i32::from(pixels[index + 2]),
            );
            if test(r, g, b) {
                hits += 1;
            }
        }
    }
    hits as f64 / total as f64
}

/// Cheap HUD check: samples up to three frames. Returns `None` when no frame gives a clear signal.
pub fn hud_game(ffmpeg: &Path, path: &Path, duration: f64) -> Option<GameId> {
    if !(duration.is_finite() && duration > 0.0) {
        return None;
    }
    let mut apex = false;
    for sample in HUD_SAMPLE_FRACTIONS {
        let time = (duration * sample)
            .max(0.05)
            .min((duration - 0.05).max(0.0));
        let Ok(pixels) = extract_rgb_frame(ffmpeg, path, time, HUD_WIDTH, HUD_HEIGHT) else {
            continue;
        };
        match classify_frame_rgb(&pixels, HUD_WIDTH as usize, HUD_HEIGHT as usize) {
            Some(GameId::Valorant) => return Some(GameId::Valorant),
            Some(GameId::Apex) => apex = true,
            _ => {}
        }
    }
    apex.then_some(GameId::Apex)
}

/// Classifies one file: file name first, then the HUD check when the duration is known.
pub fn classify_file(ffmpeg: &Path, path: &Path, info: Option<&MediaInfo>) -> (GameId, GameSource) {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Some(game) = classify_by_filename(&name) {
        return (game, GameSource::Filename);
    }
    if let Some(info) = info
        && let Some(game) = hud_game(ffmpeg, path, info.duration)
    {
        return (game, GameSource::Hud);
    }
    (GameId::Unknown, GameSource::None)
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = HUD_WIDTH as usize;
    const H: usize = HUD_HEIGHT as usize;

    fn canvas() -> Vec<u8> {
        // Mid-dark grey background with some texture so it is not rejected as black.
        let mut pixels = vec![40u8; W * H * 3];
        for (index, chunk) in pixels.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            let shade = 30 + (index % 40) as u8;
            chunk[0] = shade;
            chunk[1] = shade + 4;
            chunk[2] = shade + 8;
        }
        pixels
    }

    fn fill(pixels: &mut [u8], x0: usize, x1: usize, y0: usize, y1: usize, rgb: [u8; 3]) {
        for y in y0..y1 {
            for x in x0..x1 {
                let index = (y * W + x) * 3;
                pixels[index..index + 3].copy_from_slice(&rgb);
            }
        }
    }

    #[test]
    fn filename_rules_match_shadowplay_names() {
        assert_eq!(
            classify_by_filename("Apex Legends 2026.12.27 - 03.43.48.13.DVR.mp4"),
            Some(GameId::Apex)
        );
        assert_eq!(
            classify_by_filename(r"C:\clips\Valorant 2026.12.29 - 02.04.15.02.DVR.mp4"),
            Some(GameId::Valorant)
        );
        assert_eq!(
            classify_by_filename("VALORANT ranked.mp4"),
            Some(GameId::Valorant)
        );
        assert_eq!(classify_by_filename("clip-2026-12-27.mp4"), None);
        assert_eq!(classify_by_filename("apex.mp4"), None);
    }

    #[test]
    fn hud_check_separates_synthetic_apex_and_valorant_hud() {
        let mut valorant = canvas();
        // Top-centre teal and red score strips.
        fill(&mut valorant, 160, 230, 8, 28, [70, 160, 150]);
        fill(&mut valorant, 380, 470, 8, 28, [190, 70, 75]);
        assert_eq!(classify_frame_rgb(&valorant, W, H), Some(GameId::Valorant));

        let mut apex = canvas();
        // Bottom-left orange health bar, colourful minimap, white squad text.
        fill(&mut apex, 20, 180, 298, 334, [230, 120, 40]);
        fill(&mut apex, 10, 115, 14, 104, [240, 200, 30]);
        fill(&mut apex, 112, 165, 316, 344, [245, 245, 245]);
        assert_eq!(classify_frame_rgb(&apex, W, H), Some(GameId::Apex));

        assert_eq!(classify_frame_rgb(&canvas(), W, H), None);
        let black = vec![0u8; W * H * 3];
        assert_eq!(classify_frame_rgb(&black, W, H), None);
        assert_eq!(classify_frame_rgb(&[0u8; 10], W, H), None);
    }

    #[test]
    fn hud_check_needs_both_valorant_strips() {
        let mut only_teal = canvas();
        fill(&mut only_teal, 160, 230, 8, 28, [70, 160, 150]);
        assert_ne!(classify_frame_rgb(&only_teal, W, H), Some(GameId::Valorant));
    }
}
