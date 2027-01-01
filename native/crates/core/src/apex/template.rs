//! Portable 8-bit grayscale PGM (P5) loading and normalized cross-correlation (NCC).

#[derive(Clone, Debug)]
pub struct GrayImage {
    pub w: usize,
    pub h: usize,
    pub data: Vec<u8>,
}

impl GrayImage {
    pub fn new(w: usize, h: usize, data: Vec<u8>) -> Result<Self, String> {
        if w == 0 || h == 0 || data.len() != w * h {
            return Err(format!(
                "invalid gray image {w}x{h} with {} bytes",
                data.len()
            ));
        }
        Ok(Self { w, h, data })
    }

    pub fn parse_pgm(bytes: &[u8]) -> Result<Self, String> {
        let mut pos = 0usize;
        let mut tokens = Vec::new();
        while tokens.len() < 4 {
            // skip whitespace and PGM comments
            loop {
                while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                    pos += 1;
                }
                if pos < bytes.len() && bytes[pos] == b'#' {
                    while pos < bytes.len() && bytes[pos] != b'\n' {
                        pos += 1;
                    }
                } else {
                    break;
                }
            }
            let start = pos;
            while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if start == pos {
                return Err("truncated PGM header".into());
            }
            tokens.push(String::from_utf8_lossy(&bytes[start..pos]).to_string());
        }
        if tokens[0] != "P5" {
            return Err(format!("unsupported PGM magic {}", tokens[0]));
        }
        let w: usize = tokens[1].parse().map_err(|_| "bad PGM width")?;
        let h: usize = tokens[2].parse().map_err(|_| "bad PGM height")?;
        let max: usize = tokens[3].parse().map_err(|_| "bad PGM max value")?;
        if max != 255 {
            return Err(format!("unsupported PGM max value {max}"));
        }
        // Exactly one whitespace byte separates the header from binary data.
        if pos >= bytes.len() || !bytes[pos].is_ascii_whitespace() {
            return Err("missing PGM header/data separator".into());
        }
        pos += 1;
        let need = w.checked_mul(h).ok_or("PGM dimensions overflow")?;
        if bytes.len() < pos + need {
            return Err(format!(
                "PGM payload too short: need {need}, have {}",
                bytes.len() - pos
            ));
        }
        Self::new(w, h, bytes[pos..pos + need].to_vec())
    }
}

#[derive(Clone, Debug)]
pub struct Template {
    pub w: usize,
    pub h: usize,
    /// Template values with the template mean subtracted.
    centered: Vec<f32>,
    norm_sq: f64,
}

impl Template {
    pub fn from_gray(img: &GrayImage) -> Self {
        let n = img.data.len();
        let sum: f64 = img.data.iter().map(|&v| v as f64).sum();
        let mean = sum / n as f64;
        let mut centered = Vec::with_capacity(n);
        let mut norm_sq = 0.0f64;
        for &v in &img.data {
            let c = v as f64 - mean;
            norm_sq += c * c;
            centered.push(c as f32);
        }
        Self {
            w: img.w,
            h: img.h,
            centered,
            norm_sq,
        }
    }

    pub fn parse_pgm(bytes: &[u8]) -> Result<Self, String> {
        Ok(Self::from_gray(&GrayImage::parse_pgm(bytes)?))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Rect {
    pub x0: usize,
    pub y0: usize,
    pub x1: usize,
    pub y1: usize,
}

impl Rect {
    pub fn new(x0: usize, y0: usize, x1: usize, y1: usize) -> Result<Self, String> {
        if x0 >= x1 || y0 >= y1 {
            return Err(format!("empty search strip ({x0},{y0})..({x1},{y1})"));
        }
        Ok(Self { x0, y0, x1, y1 })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Match {
    pub score: f32,
    /// Absolute top-left in the searched frame.
    pub x: usize,
    pub y: usize,
}

/// Best normalized cross-correlation of `tmpl` inside `strip` of a frame.
///
/// `frame` is row-major 8-bit grayscale with dimensions `frame_w` x `frame_h`.
/// Windows with (near) zero variance score 0. Ties keep the first position.
pub fn best_match(
    frame: &[u8],
    frame_w: usize,
    frame_h: usize,
    strip: Rect,
    tmpl: &Template,
) -> Result<Match, String> {
    if frame.len() != frame_w * frame_h {
        return Err(format!(
            "frame buffer {} bytes does not match {}x{}",
            frame.len(),
            frame_w,
            frame_h
        ));
    }
    if strip.x1 > frame_w || strip.y1 > frame_h || strip.x0 >= frame_w || strip.y0 >= frame_h {
        return Err(format!(
            "search strip x={}..{} y={}..{} outside {}x{} frame",
            strip.x0, strip.x1, strip.y0, strip.y1, frame_w, frame_h
        ));
    }
    let rw = strip.x1 - strip.x0;
    let rh = strip.y1 - strip.y0;
    if tmpl.w > rw || tmpl.h > rh {
        return Err(format!(
            "template {}x{} larger than search strip {}x{}",
            tmpl.w, tmpl.h, rw, rh
        ));
    }

    // Integral images over the strip: sums and squared sums.
    let iw = rw + 1;
    let mut integral = vec![0i64; iw * (rh + 1)];
    let mut integral_sq = vec![0i64; iw * (rh + 1)];
    for y in 0..rh {
        let mut row_sum = 0i64;
        let mut row_sq = 0i64;
        let src_row = (strip.y0 + y) * frame_w + strip.x0;
        for x in 0..rw {
            let v = frame[src_row + x] as i64;
            row_sum += v;
            row_sq += v * v;
            let idx = (y + 1) * iw + (x + 1);
            integral[idx] = integral[y * iw + (x + 1)] + row_sum;
            integral_sq[idx] = integral_sq[y * iw + (x + 1)] + row_sq;
        }
    }
    let n = (tmpl.w * tmpl.h) as i64;
    let sqrt_n = (n as f64).sqrt();
    let mut best = Match {
        score: -1.0,
        x: strip.x0,
        y: strip.y0,
    };

    let max_y = rh - tmpl.h;
    let max_x = rw - tmpl.w;
    for wy in 0..=max_y {
        for wx in 0..=max_x {
            let a = wy * iw + wx;
            let b = a + tmpl.w;
            let c = (wy + tmpl.h) * iw + wx;
            let d = c + tmpl.w;
            let sum = integral[d] - integral[b] - integral[c] + integral[a];
            let sum_sq = integral_sq[d] - integral_sq[b] - integral_sq[c] + integral_sq[a];
            // n * sum(I^2) - sum(I)^2, exact non-negative integer.
            let var_num = sum_sq * n - sum * sum;
            if var_num <= 0 {
                continue;
            }
            let mut dot = 0.0f32;
            let abs_y = strip.y0 + wy;
            let abs_x = strip.x0 + wx;
            for ty in 0..tmpl.h {
                let img_row = &frame[(abs_y + ty) * frame_w + abs_x..][..tmpl.w];
                let t_row = &tmpl.centered[ty * tmpl.w..][..tmpl.w];
                let mut row_dot = 0.0f32;
                for tx in 0..tmpl.w {
                    row_dot += img_row[tx] as f32 * t_row[tx];
                }
                dot += row_dot;
            }
            let denom = ((var_num as f64) * tmpl.norm_sq).sqrt();
            if denom <= 0.0 {
                continue;
            }
            let score = (dot as f64 * sqrt_n / denom) as f32;
            if score > best.score {
                best = Match {
                    score,
                    x: abs_x,
                    y: abs_y,
                };
            }
        }
    }
    Ok(best)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(w: usize, h: usize, data: Vec<u8>) -> GrayImage {
        GrayImage::new(w, h, data).unwrap()
    }

    #[test]
    fn pgm_roundtrip_and_comments() {
        let mut bytes = b"P5\n# generated\n4 2\n255\n".to_vec();
        bytes.extend_from_slice(&[0, 10, 20, 30, 40, 50, 60, 70]);
        let img = GrayImage::parse_pgm(&bytes).unwrap();
        assert_eq!((img.w, img.h), (4, 2));
        assert_eq!(img.data, vec![0, 10, 20, 30, 40, 50, 60, 70]);
        assert!(GrayImage::parse_pgm(b"P5\n4 2\n255\nshort").is_err());
    }

    #[test]
    fn ncc_finds_exact_patch_and_rejects_flat() {
        let mut data = vec![0u8; 20 * 12];
        // A small distinctive pattern at (7, 4).
        let pat = [10u8, 200, 40, 180, 90, 250, 20, 150, 220, 30, 170, 110];
        for (i, &v) in pat.iter().enumerate() {
            data[(4 + i / 4) * 20 + 7 + i % 4] = v;
        }
        let tmpl = Template::from_gray(&image(4, 3, pat.to_vec()));
        let strip = Rect::new(0, 0, 20, 12).unwrap();
        let m = best_match(&data, 20, 12, strip, &tmpl).unwrap();
        assert!((m.score - 1.0).abs() < 1e-4, "score {}", m.score);
        assert_eq!((m.x, m.y), (7, 4));

        let flat = vec![42u8; 240];
        let m2 = best_match(&flat, 20, 12, strip, &tmpl).unwrap();
        assert_eq!(m2.score, -1.0);
    }

    #[test]
    fn ncc_is_affine_invariant() {
        let tmpl = Template::from_gray(&image(3, 2, vec![10, 20, 30, 40, 50, 60]));
        let data = vec![
            1, 2, 3, 4, 5, 6, 25, 45, 65, 52, 60, 85, 105, 125, 92, 3, 4, 5, 6, 7,
        ];
        let m = best_match(&data, 5, 4, Rect::new(0, 0, 5, 4).unwrap(), &tmpl).unwrap();
        assert!((m.score - 1.0).abs() < 1e-4, "score {}", m.score);
        assert_eq!((m.x, m.y), (1, 1));
    }
}
