//! Embedded Apex round-3 detector profile (`poc-4`; all thresholds and geometry) and a
//! tiny flat-JSON reader. Values mirror the POC's `profile.json` byte for byte.

use std::collections::HashMap;

pub const EMBEDDED_PROFILE_JSON: &str = include_str!("profile.json");
pub const EMBEDDED_KD_PGM: &[u8] = include_bytes!("knocked_down_half.pgm");
pub const EMBEDDED_ELIM_PGM: &[u8] = include_bytes!("eliminated_half.pgm");
pub const EMBEDDED_ASSIST_PREFIX_PGM: &[u8] = include_bytes!("assist_prefix_half.pgm");

#[derive(Clone, Debug)]
pub enum Scalar {
    Num(f64),
    Str(String),
}

pub fn parse_flat_json(input: &str) -> Result<HashMap<String, Scalar>, String> {
    let s = input.trim();
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let skip_ws = |i: &mut usize| {
        while *i < bytes.len() && bytes[*i].is_ascii_whitespace() {
            *i += 1;
        }
    };
    skip_ws(&mut i);
    if i >= bytes.len() || bytes[i] != b'{' {
        return Err("expected '{' at start of JSON object".into());
    }
    i += 1;
    let mut map = HashMap::new();
    loop {
        skip_ws(&mut i);
        if i >= bytes.len() {
            return Err("unterminated JSON object".into());
        }
        if bytes[i] == b'}' {
            i += 1;
            break;
        }
        if bytes[i] != b'"' {
            return Err(format!("expected quoted key at byte {i}"));
        }
        let (key, ni) = parse_json_string(s, i)?;
        i = ni;
        skip_ws(&mut i);
        if i >= bytes.len() || bytes[i] != b':' {
            return Err(format!("expected ':' after key {key}"));
        }
        i += 1;
        skip_ws(&mut i);
        if i >= bytes.len() {
            return Err("missing JSON value".into());
        }
        let scalar = if bytes[i] == b'"' {
            let (v, ni) = parse_json_string(s, i)?;
            i = ni;
            Scalar::Str(v)
        } else {
            let start = i;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && bytes[i] != b','
                && bytes[i] != b'}'
            {
                i += 1;
            }
            let tok = &s[start..i];
            let n: f64 = tok
                .parse()
                .map_err(|_| format!("invalid number {tok:?} for key {key}"))?;
            Scalar::Num(n)
        };
        map.insert(key, scalar);
        skip_ws(&mut i);
        if i < bytes.len() && bytes[i] == b',' {
            i += 1;
            continue;
        }
        if i < bytes.len() && bytes[i] == b'}' {
            i += 1;
            break;
        }
        return Err(format!("expected ',' or '}}' at byte {i}"));
    }
    skip_ws(&mut i);
    if i != bytes.len() {
        return Err("trailing content after JSON object".into());
    }
    Ok(map)
}

fn parse_json_string(s: &str, start: usize) -> Result<(String, usize), String> {
    let bytes = s.as_bytes();
    if bytes.get(start) != Some(&b'"') {
        return Err("expected string".into());
    }
    let mut i = start + 1;
    let mut out = String::new();
    while i < bytes.len() {
        match bytes[i] {
            b'"' => return Ok((out, i + 1)),
            b'\\' => {
                i += 1;
                if i >= bytes.len() {
                    return Err("unterminated escape".into());
                }
                let ch = match bytes[i] {
                    b'"' => '"',
                    b'\\' => '\\',
                    b'/' => '/',
                    b'n' => '\n',
                    b'r' => '\r',
                    b't' => '\t',
                    other => other as char,
                };
                out.push(ch);
                i += 1;
            }
            _ => {
                let ch = s[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    Err("unterminated string".into())
}

/// Detector parameters from `profile.json` (name kept from the POC).
#[derive(Clone, Debug)]
pub struct Profile {
    pub version: String,
    pub game: String,
    pub fps: u32,
    pub sample_fps: f64,
    pub kd_threshold: f32,
    pub elim_threshold: f32,
    pub assist_threshold: f32,
    pub assist_kd_gate: f32,
    pub merge_gap_sec: f64,
    pub fight_gap_sec: f64,
    pub duplicate_gap_sec: f64,
    pub duplicate_x_tol: f64,
    pub pre_iso_sec: f64,
    pub post_iso_sec: f64,
    pub pre_elim_sec: f64,
    pub post_elim_sec: f64,
    pub pre_margin_sec: f64,
    pub post_multi_sec: f64,
    pub fight_lookback_sec: f64,
    pub continuity_quiet_sec: f64,
    pub activity_gap_sec: f64,
    pub min_shot_sec: f64,
    pub elim_collapse_sec: f64,
    pub elim_validate_window_sec: f64,
    pub ammo_threshold: u8,
    pub ammo_event_delta: u32,
    pub damage_threshold: u8,
    pub damage_event_delta: u32,
    pub audio_diff_db: f64,
    pub gunfire_events_min: u32,
    pub kd_strip_x0: usize,
    pub kd_strip_x1: usize,
    pub elim_strip_x0: usize,
    pub elim_strip_x1: usize,
    pub strip_y0: usize,
    pub strip_y1: usize,
    pub assist_dx_min: isize,
    pub assist_dx_max: isize,
    pub assist_dy: isize,
    pub ammo_roi_x0: usize,
    pub ammo_roi_y0: usize,
    pub ammo_roi_x1: usize,
    pub ammo_roi_y1: usize,
    pub damage_roi_x0: usize,
    pub damage_roi_y0: usize,
    pub damage_roi_x1: usize,
    pub damage_roi_y1: usize,
}

impl Profile {
    pub fn embedded() -> Result<Self, String> {
        Self::from_json(EMBEDDED_PROFILE_JSON)
    }

    pub fn from_json(json: &str) -> Result<Self, String> {
        let map = parse_flat_json(json)?;
        let num = |k: &str| -> Result<f64, String> {
            match map.get(k) {
                Some(Scalar::Num(v)) => Ok(*v),
                _ => Err(format!("profile missing numeric key {k}")),
            }
        };
        let text = |k: &str| -> Result<String, String> {
            match map.get(k) {
                Some(Scalar::Str(v)) => Ok(v.clone()),
                _ => Err(format!("profile missing string key {k}")),
            }
        };
        let p = Profile {
            version: text("version")?,
            game: text("game")?,
            fps: num("fps")? as u32,
            sample_fps: num("sample_fps")?,
            kd_threshold: num("kd_threshold")? as f32,
            elim_threshold: num("elim_threshold")? as f32,
            assist_threshold: num("assist_threshold")? as f32,
            assist_kd_gate: num("assist_kd_gate")? as f32,
            merge_gap_sec: num("merge_gap_sec")?,
            fight_gap_sec: num("fight_gap_sec")?,
            duplicate_gap_sec: num("duplicate_gap_sec")?,
            duplicate_x_tol: num("duplicate_x_tol")?,
            pre_iso_sec: num("pre_iso_sec")?,
            post_iso_sec: num("post_iso_sec")?,
            pre_elim_sec: num("pre_elim_sec")?,
            post_elim_sec: num("post_elim_sec")?,
            pre_margin_sec: num("pre_margin_sec")?,
            post_multi_sec: num("post_multi_sec")?,
            fight_lookback_sec: num("fight_lookback_sec")?,
            continuity_quiet_sec: num("continuity_quiet_sec")?,
            activity_gap_sec: num("activity_gap_sec")?,
            min_shot_sec: num("min_shot_sec")?,
            elim_collapse_sec: num("elim_collapse_sec")?,
            elim_validate_window_sec: num("elim_validate_window_sec")?,
            ammo_threshold: num("ammo_threshold")? as u8,
            ammo_event_delta: num("ammo_event_delta")? as u32,
            damage_threshold: num("damage_threshold")? as u8,
            damage_event_delta: num("damage_event_delta")? as u32,
            audio_diff_db: num("audio_diff_db")?,
            gunfire_events_min: num("gunfire_events_min")? as u32,
            kd_strip_x0: num("kd_strip_x0")? as usize,
            kd_strip_x1: num("kd_strip_x1")? as usize,
            elim_strip_x0: num("elim_strip_x0")? as usize,
            elim_strip_x1: num("elim_strip_x1")? as usize,
            strip_y0: num("strip_y0")? as usize,
            strip_y1: num("strip_y1")? as usize,
            assist_dx_min: num("assist_dx_min")? as isize,
            assist_dx_max: num("assist_dx_max")? as isize,
            assist_dy: num("assist_dy")? as isize,
            ammo_roi_x0: num("ammo_roi_x0")? as usize,
            ammo_roi_y0: num("ammo_roi_y0")? as usize,
            ammo_roi_x1: num("ammo_roi_x1")? as usize,
            ammo_roi_y1: num("ammo_roi_y1")? as usize,
            damage_roi_x0: num("damage_roi_x0")? as usize,
            damage_roi_y0: num("damage_roi_y0")? as usize,
            damage_roi_x1: num("damage_roi_x1")? as usize,
            damage_roi_y1: num("damage_roi_y1")? as usize,
        };
        if p.fps == 0 || !(p.sample_fps > 0.0 && p.sample_fps.is_finite()) {
            return Err("profile fps and sample_fps must be positive".into());
        }
        for (name, v) in [
            ("kd_threshold", p.kd_threshold),
            ("elim_threshold", p.elim_threshold),
            ("assist_threshold", p.assist_threshold),
            ("assist_kd_gate", p.assist_kd_gate),
        ] {
            if !(0.0..=1.0).contains(&v) {
                return Err(format!("profile {name} must be within 0..1"));
            }
        }
        Ok(p)
    }

    pub fn to_pretty_string(&self) -> String {
        format!(
            "{{\n  \"version\": \"{}\",\n  \"game\": \"{}\",\n  \"fps\": {},\n  \"sample_fps\": {},\n  \"kd_threshold\": {},\n  \"elim_threshold\": {},\n  \"assist_threshold\": {},\n  \"assist_kd_gate\": {},\n  \"merge_gap_sec\": {},\n  \"fight_gap_sec\": {},\n  \"duplicate_gap_sec\": {},\n  \"duplicate_x_tol\": {},\n  \"pre_iso_sec\": {},\n  \"post_iso_sec\": {},\n  \"pre_elim_sec\": {},\n  \"post_elim_sec\": {},\n  \"pre_margin_sec\": {},\n  \"post_multi_sec\": {},\n  \"fight_lookback_sec\": {},\n  \"continuity_quiet_sec\": {},\n  \"activity_gap_sec\": {},\n  \"min_shot_sec\": {},\n  \"elim_collapse_sec\": {},\n  \"elim_validate_window_sec\": {},\n  \"ammo_threshold\": {},\n  \"ammo_event_delta\": {},\n  \"damage_threshold\": {},\n  \"damage_event_delta\": {},\n  \"audio_diff_db\": {},\n  \"gunfire_events_min\": {},\n  \"kd_strip_x0\": {},\n  \"kd_strip_x1\": {},\n  \"elim_strip_x0\": {},\n  \"elim_strip_x1\": {},\n  \"strip_y0\": {},\n  \"strip_y1\": {},\n  \"assist_dx_min\": {},\n  \"assist_dx_max\": {},\n  \"assist_dy\": {},\n  \"ammo_roi_x0\": {},\n  \"ammo_roi_y0\": {},\n  \"ammo_roi_x1\": {},\n  \"ammo_roi_y1\": {},\n  \"damage_roi_x0\": {},\n  \"damage_roi_y0\": {},\n  \"damage_roi_x1\": {},\n  \"damage_roi_y1\": {}\n}}",
            self.version,
            self.game,
            self.fps,
            self.sample_fps,
            self.kd_threshold,
            self.elim_threshold,
            self.assist_threshold,
            self.assist_kd_gate,
            self.merge_gap_sec,
            self.fight_gap_sec,
            self.duplicate_gap_sec,
            self.duplicate_x_tol,
            self.pre_iso_sec,
            self.post_iso_sec,
            self.pre_elim_sec,
            self.post_elim_sec,
            self.pre_margin_sec,
            self.post_multi_sec,
            self.fight_lookback_sec,
            self.continuity_quiet_sec,
            self.activity_gap_sec,
            self.min_shot_sec,
            self.elim_collapse_sec,
            self.elim_validate_window_sec,
            self.ammo_threshold,
            self.ammo_event_delta,
            self.damage_threshold,
            self.damage_event_delta,
            self.audio_diff_db,
            self.gunfire_events_min,
            self.kd_strip_x0,
            self.kd_strip_x1,
            self.elim_strip_x0,
            self.elim_strip_x1,
            self.strip_y0,
            self.strip_y1,
            self.assist_dx_min,
            self.assist_dx_max,
            self.assist_dy,
            self.ammo_roi_x0,
            self.ammo_roi_y0,
            self.ammo_roi_x1,
            self.ammo_roi_y1,
            self.damage_roi_x0,
            self.damage_roi_y0,
            self.damage_roi_x1,
            self.damage_roi_y1
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_profile_loads() {
        let p = Profile::embedded().unwrap();
        assert_eq!(p.version, "poc-4");
        assert_eq!(p.game, "apex");
        assert_eq!(p.fps, 60);
        assert!((p.sample_fps - 4.0).abs() < 1e-9);
        assert!(p.kd_strip_x1 > p.kd_strip_x0);
        assert!((p.assist_threshold - 0.62).abs() < 1e-6);
        assert!((p.assist_kd_gate - 0.35).abs() < 1e-6);
        assert!((p.fight_gap_sec - 5.25).abs() < 1e-9);
        assert!((p.pre_iso_sec - 1.55).abs() < 1e-9);
        assert!((p.post_iso_sec - 0.05).abs() < 1e-9);
        assert!((p.pre_margin_sec - 1.4).abs() < 1e-9);
        assert!((p.post_multi_sec - 0.7).abs() < 1e-9);
        assert!((p.fight_lookback_sec - 7.5).abs() < 1e-9);
        assert!((p.continuity_quiet_sec - 1.5).abs() < 1e-9);
        assert!((p.activity_gap_sec - 2.0).abs() < 1e-9);
        assert!((p.min_shot_sec - 0.8).abs() < 1e-9);
        assert!((p.elim_collapse_sec - 6.5).abs() < 1e-9);
        assert_eq!(p.ammo_threshold, 230);
        assert_eq!(p.ammo_event_delta, 45);
        assert_eq!(p.damage_threshold, 235);
        assert_eq!(p.damage_event_delta, 500);
        assert!((p.audio_diff_db - (-27.0)).abs() < 1e-9);
        assert_eq!(p.gunfire_events_min, 2);
        assert_eq!(
            (p.assist_dx_min, p.assist_dx_max, p.assist_dy),
            (-52, -40, 2)
        );
        assert_eq!(
            (p.ammo_roi_x0, p.ammo_roi_y0, p.ammo_roi_x1, p.ammo_roi_y1),
            (850, 478, 892, 507)
        );
        assert_eq!(
            (
                p.damage_roi_x0,
                p.damage_roi_y0,
                p.damage_roi_x1,
                p.damage_roi_y1
            ),
            (430, 210, 530, 330)
        );
    }

    #[test]
    fn flat_json_parses_numbers_strings_and_whitespace() {
        let m = parse_flat_json("{ \"a\": 1.5, \"b\": \"x y\" }").unwrap();
        assert!(matches!(m.get("a"), Some(Scalar::Num(v)) if (*v - 1.5).abs() < 1e-9));
        assert!(matches!(m.get("b"), Some(Scalar::Str(v)) if v == "x y"));
        assert!(parse_flat_json("[1,2]").is_err());
    }

    #[test]
    fn pretty_profile_roundtrips_all_fields() {
        let p = Profile::embedded().unwrap();
        let text = p.to_pretty_string();
        let q = Profile::from_json(&text).unwrap();
        assert_eq!(p.version, q.version);
        assert_eq!(p.game, q.game);
        assert_eq!(p.fps, q.fps);
        assert_eq!(p.sample_fps, q.sample_fps);
        assert_eq!(p.kd_threshold, q.kd_threshold);
        assert_eq!(p.elim_threshold, q.elim_threshold);
        assert_eq!(p.assist_threshold, q.assist_threshold);
        assert_eq!(p.assist_kd_gate, q.assist_kd_gate);
        assert_eq!(p.merge_gap_sec, q.merge_gap_sec);
        assert_eq!(p.fight_gap_sec, q.fight_gap_sec);
        assert_eq!(p.duplicate_gap_sec, q.duplicate_gap_sec);
        assert_eq!(p.duplicate_x_tol, q.duplicate_x_tol);
        assert_eq!(p.pre_iso_sec, q.pre_iso_sec);
        assert_eq!(p.post_iso_sec, q.post_iso_sec);
        assert_eq!(p.pre_elim_sec, q.pre_elim_sec);
        assert_eq!(p.post_elim_sec, q.post_elim_sec);
        assert_eq!(p.pre_margin_sec, q.pre_margin_sec);
        assert_eq!(p.post_multi_sec, q.post_multi_sec);
        assert_eq!(p.fight_lookback_sec, q.fight_lookback_sec);
        assert_eq!(p.continuity_quiet_sec, q.continuity_quiet_sec);
        assert_eq!(p.activity_gap_sec, q.activity_gap_sec);
        assert_eq!(p.min_shot_sec, q.min_shot_sec);
        assert_eq!(p.elim_collapse_sec, q.elim_collapse_sec);
        assert_eq!(p.elim_validate_window_sec, q.elim_validate_window_sec);
        assert_eq!(p.ammo_threshold, q.ammo_threshold);
        assert_eq!(p.ammo_event_delta, q.ammo_event_delta);
        assert_eq!(p.damage_threshold, q.damage_threshold);
        assert_eq!(p.damage_event_delta, q.damage_event_delta);
        assert_eq!(p.audio_diff_db, q.audio_diff_db);
        assert_eq!(p.gunfire_events_min, q.gunfire_events_min);
        assert_eq!(p.kd_strip_x0, q.kd_strip_x0);
        assert_eq!(p.kd_strip_x1, q.kd_strip_x1);
        assert_eq!(p.elim_strip_x0, q.elim_strip_x0);
        assert_eq!(p.elim_strip_x1, q.elim_strip_x1);
        assert_eq!(p.strip_y0, q.strip_y0);
        assert_eq!(p.strip_y1, q.strip_y1);
        assert_eq!(p.assist_dx_min, q.assist_dx_min);
        assert_eq!(p.assist_dx_max, q.assist_dx_max);
        assert_eq!(p.assist_dy, q.assist_dy);
        assert_eq!(p.ammo_roi_x0, q.ammo_roi_x0);
        assert_eq!(p.ammo_roi_y0, q.ammo_roi_y0);
        assert_eq!(p.ammo_roi_x1, q.ammo_roi_x1);
        assert_eq!(p.ammo_roi_y1, q.ammo_roi_y1);
        assert_eq!(p.damage_roi_x0, q.damage_roi_x0);
        assert_eq!(p.damage_roi_y0, q.damage_roi_y0);
        assert_eq!(p.damage_roi_x1, q.damage_roi_x1);
        assert_eq!(p.damage_roi_y1, q.damage_roi_y1);
    }

    #[test]
    fn rejects_missing_key_bad_threshold_and_bad_fps() {
        assert!(Profile::from_json("{}").is_err());
        let p = Profile::embedded().unwrap();
        let missing_game = p.to_pretty_string().replace("\"game\": \"apex\",\n", "");
        assert!(Profile::from_json(&missing_game).is_err());
        let mut bad = p.clone();
        bad.assist_threshold = 1.5;
        assert!(Profile::from_json(&bad.to_pretty_string()).is_err());
        let mut bad_fps = p;
        bad_fps.fps = 0;
        assert!(Profile::from_json(&bad_fps.to_pretty_string()).is_err());
    }
}
