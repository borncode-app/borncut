//! Deterministic stand-in for FFmpeg for integration tests. Behaviour is driven by directives in
//! the input files (`DURATION=`, `FAIL_RENDER=1`, ...), so tests stay parallel-safe.

use std::env;
use std::fs;
use std::io::Write;
use std::process;
use std::thread;
use std::time::Duration;

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.iter().any(|arg| arg == "-version") {
        println!("ffmpeg version fake-ffmpeg");
        return;
    }
    // Metadata probe: ffmpeg -hide_banner -i <path>
    if args.len() == 4 && args[1] == "-hide_banner" && args[2] == "-i" {
        probe(&args[3]);
    }
    // NVENC one-frame probe: lavfi color source to null.
    if args.windows(2).any(|w| w[0] == "-f" && w[1] == "lavfi")
        && args.iter().any(|arg| arg.contains("color=black"))
    {
        process::exit(0);
    }
    // Full decode check: ffmpeg -v error -xerror -i <path> -f null -
    if args.iter().any(|arg| arg == "-xerror")
        && args.windows(2).any(|w| w[0] == "-f" && w[1] == "null")
        && args.last().is_some_and(|last| last == "-")
    {
        let input = input_after(&args, "-i");
        let content = input
            .and_then(|path| fs::read_to_string(path).ok())
            .unwrap_or_default();
        if content.contains("CORRUPT") {
            eprintln!("Invalid NAL unit size (corrupt stream)");
            process::exit(1);
        }
        process::exit(0);
    }
    // Apex grayscale preview pipe: ... -f rawvideo -pix_fmt gray pipe:1 (960x540 at 4 fps).
    if args.windows(2).any(|w| w[0] == "-f" && w[1] == "rawvideo")
        && args
            .windows(2)
            .any(|w| w[0] == "-pix_fmt" && w[1] == "gray")
    {
        gray_frames(&args);
        return;
    }
    // Apex audio pipe: ... -ac 1 -ar 8000 -f s16le pipe:1.
    if args.windows(2).any(|w| w[0] == "-f" && w[1] == "s16le") {
        pcm_audio(&args);
        return;
    }
    // Raw HUD frame: ... -frames:v 1 -vf scale=W:H -f rawvideo -pix_fmt rgb24 pipe:1
    if args.windows(2).any(|w| w[0] == "-f" && w[1] == "rawvideo") {
        hud_frame(&args);
        return;
    }
    let output = args.last().cloned().unwrap_or_default();
    // Thumbnail: -frames:v 1 -vf ... -q:v 4 <jpg>
    if args.windows(2).any(|w| w[0] == "-frames:v" && w[1] == "1") {
        let content = input_after(&args, "-i")
            .and_then(|path| fs::read_to_string(path).ok())
            .unwrap_or_default();
        if content.contains("THUMB_FAIL") {
            eprintln!("Error opening output file");
            process::exit(1);
        }
        fs::write(&output, b"fake-jpeg").unwrap();
        return;
    }
    // Montage render: ... -filter_complex_script <file> ... -t <duration> <output>
    let Some(script_path) = value_after(&args, "-filter_complex_script") else {
        eprintln!("fake-ffmpeg: unsupported arguments: {}", args.join(" "));
        process::exit(2);
    };
    let script = fs::read_to_string(&script_path).unwrap_or_default();
    let mut directives = String::new();
    let mut index = 0;
    while index + 1 < args.len() {
        if args[index] == "-i"
            && !args[index + 1].starts_with("anullsrc")
            && let Ok(content) = fs::read_to_string(&args[index + 1])
        {
            directives.push_str(&content);
            directives.push('\n');
        }
        index += 1;
    }
    if directives.contains("FAIL_RENDER") {
        eprintln!("Error opening output file: Permission denied");
        process::exit(1);
    }
    let duration = last_value(&args, "-t")
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(1.0);
    let (width, height) = parse_scale(&script).unwrap_or((1920, 1080));
    let video_kbps = last_value(&args, "-b:v")
        .or_else(|| value_after(&args, "-b:v"))
        .and_then(|value| value.trim_end_matches('k').parse::<f64>().ok())
        .unwrap_or(0.0);
    let audio_kbps = value_after(&args, "-b:a")
        .and_then(|value| value.trim_end_matches('k').parse::<f64>().ok())
        .unwrap_or(0.0);
    let is_nvenc = args.iter().any(|arg| arg == "h264_nvenc");
    let factor_key = if is_nvenc {
        "NVENC_FACTOR="
    } else {
        "X264_FACTOR="
    };
    let factor = directives
        .lines()
        .find_map(|line| line.strip_prefix(factor_key)?.trim().parse::<f64>().ok());
    let slow = directives.contains("SLEEP_RENDER");
    let corrupt = directives.contains("CORRUPT_RENDER");
    let mut metadata = format!("DURATION={duration:.3}\nWIDTH={width}\nHEIGHT={height}\nAUDIO=1\n");
    if corrupt {
        metadata.push_str("CORRUPT=1\n");
    }
    if slow {
        fs::write(&output, &metadata).unwrap();
        for step in 0..=60 {
            let seconds = duration * f64::from(step) / 60.0;
            eprint!("frame={step} time={seconds:.2}\r");
            let _ = std::io::stderr().flush();
            thread::sleep(Duration::from_millis(50));
        }
    } else {
        for (step, fraction) in [0.0, 0.2, 0.4, 0.6, 0.8, 1.0].into_iter().enumerate() {
            let seconds = duration * fraction;
            eprint!("frame={step} time={seconds:.2} bitrate={video_kbps:.0}kbits/s\r");
            let _ = std::io::stderr().flush();
            thread::sleep(Duration::from_millis(4));
        }
    }
    fs::write(&output, &metadata).unwrap();
    if let Some(factor) = factor {
        let total = ((video_kbps + audio_kbps) * 125.0 * duration * factor) as u64;
        let file = fs::OpenOptions::new().write(true).open(&output).unwrap();
        let _ = file.set_len(total.max(metadata.len() as u64));
    }
}

fn input_after(args: &[String], flag: &str) -> Option<String> {
    value_after(args, flag)
}

fn value_after(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|arg| arg == flag)
        .and_then(|index| args.get(index + 1))
        .cloned()
}

fn last_value(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .rposition(|arg| arg == flag)
        .and_then(|index| args.get(index + 1))
        .cloned()
}

fn parse_scale(script: &str) -> Option<(u32, u32)> {
    let start = script.find("scale=")? + "scale=".len();
    parse_colon_pair(&script[start..])
}

fn probe(path: &str) {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(_) => {
            eprintln!("No such file or directory");
            process::exit(1);
        }
    };
    // Later directives override earlier ones (so `AUDIO=0` after `AUDIO=1` wins).
    let value = |key: &str| -> Option<String> {
        content
            .lines()
            .rev()
            .find_map(|line| line.strip_prefix(key).map(|rest| rest.trim().to_string()))
    };
    let Some(duration) = value("DURATION=").and_then(|text| text.parse::<f64>().ok()) else {
        eprintln!("Invalid data found when processing input");
        process::exit(1);
    };
    let width: u32 = value("WIDTH=").and_then(|v| v.parse().ok()).unwrap_or(1920);
    let height: u32 = value("HEIGHT=")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1080);
    let fps: f64 = value("FPS=").and_then(|v| v.parse().ok()).unwrap_or(60.0);
    let has_audio = value("AUDIO=").map(|v| v != "0").unwrap_or(true);
    let hours = (duration / 3600.0).floor() as u32;
    let minutes = ((duration % 3600.0) / 60.0).floor() as u32;
    let seconds = duration % 60.0;
    eprintln!("Input #0, mov,mp4, from '{path}':");
    eprintln!(
        "  Duration: {hours:02}:{minutes:02}:{seconds:05.2}, start: 0.000000, bitrate: 50000 kb/s"
    );
    eprintln!(
        "  Stream #0:0[0x1](und): Video: h264 (High), yuv420p(tv, progressive), {width}x{height} [SAR 1:1 DAR 16:9], 50000 kb/s, {fps} fps, {fps} tbr, 1k tbn (default)"
    );
    if has_audio {
        eprintln!(
            "  Stream #0:1[0x2](und): Audio: aac (LC), 48000 Hz, stereo, fltp, 191 kb/s (default)"
        );
    }
    process::exit(1);
}

fn hud_frame(args: &[String]) {
    let Some(filter) = value_after(args, "-vf") else {
        process::exit(1);
    };
    let (width, height) = parse_colon_pair(&filter).unwrap_or((640, 360));
    let content = input_after(args, "-i")
        .and_then(|path| fs::read_to_string(path).ok())
        .unwrap_or_default();
    let mut pixels = vec![0u8; width as usize * height as usize * 3];
    for (index, chunk) in pixels.as_chunks_mut::<3>().0.iter_mut().enumerate() {
        let shade = 36 + (index % 12) as u8;
        chunk[0] = shade;
        chunk[1] = shade + 4;
        chunk[2] = shade + 8;
    }
    let fill = |pixels: &mut [u8], x0: f64, x1: f64, y0: f64, y1: f64, rgb: [u8; 3]| {
        let px0 = (x0 * f64::from(width)) as usize;
        let px1 = (x1 * f64::from(width)) as usize;
        let py0 = (y0 * f64::from(height)) as usize;
        let py1 = (y1 * f64::from(height)) as usize;
        for y in py0..py1.min(height as usize) {
            for x in px0..px1.min(width as usize) {
                let index = (y * width as usize + x) * 3;
                pixels[index..index + 3].copy_from_slice(&rgb);
            }
        }
    };
    let hud = content
        .lines()
        .find_map(|line| line.strip_prefix("HUD=").map(str::trim))
        .unwrap_or("none");
    match hud {
        "valorant" => {
            fill(&mut pixels, 0.24, 0.42, 0.015, 0.085, [70, 160, 150]);
            fill(&mut pixels, 0.58, 0.76, 0.015, 0.085, [190, 70, 75]);
        }
        "apex" => {
            fill(&mut pixels, 0.02, 0.30, 0.82, 0.94, [230, 120, 40]);
            fill(&mut pixels, 0.01, 0.19, 0.03, 0.30, [240, 200, 30]);
            fill(&mut pixels, 0.17, 0.27, 0.87, 0.965, [245, 245, 245]);
        }
        _ => {}
    }
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    let _ = lock.write_all(&pixels);
    let _ = lock.flush();
}

fn parse_colon_pair(text: &str) -> Option<(u32, u32)> {
    let rest = text.strip_prefix("scale=").unwrap_or(text);
    let (w, after) = rest.split_once(':')?;
    let w: u32 = w.parse().ok()?;
    let h_digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
    let h: u32 = h_digits.parse().ok()?;
    (w > 0 && h > 0).then_some((w, h))
}

fn input_content(args: &[String]) -> String {
    input_after(args, "-i")
        .and_then(|path| fs::read_to_string(path).ok())
        .unwrap_or_default()
}

fn directive(content: &str, key: &str) -> Option<String> {
    content
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix(key).map(|rest| rest.trim().to_string()))
}

/// Apex video scan: flat 960x540 grayscale frames. `GRAY_FRAMES=` sets the frame count
/// (default 1), `GRAY_FAIL` exits with a decode error, `GRAY_TRUNCATE` leaves a partial
/// frame and `GRAY_STALL` keeps the pipe open after the frames so cancellation must kill us.
fn gray_frames(args: &[String]) {
    const HALF_W: usize = 960;
    const HALF_H: usize = 540;
    let content = input_content(args);
    if content.contains("GRAY_FAIL") {
        eprintln!("Error opening input: fake gray decode failure");
        process::exit(1);
    }
    let frames: usize = directive(&content, "GRAY_FRAMES=")
        .and_then(|value| value.parse().ok())
        .unwrap_or(1);
    let frame = vec![0u8; HALF_W * HALF_H];
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    for _ in 0..frames {
        if lock.write_all(&frame).is_err() {
            return;
        }
        let _ = lock.flush();
    }
    if content.contains("GRAY_TRUNCATE") {
        let _ = lock.write_all(&frame[..frame.len() / 2]);
        let _ = lock.flush();
    }
    if content.contains("GRAY_STALL") {
        // Bounded so a broken test cannot hang forever; the detector must kill us first.
        for _ in 0..600 {
            thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Apex audio scan: silent (or `PCM_LOUD` alternating) s16le PCM. `PCM_BYTES=` sets the
/// byte count (default 3200 = 0.2 s at 8 kHz); `AUDIO_PIPE_FAIL` exits with an error.
fn pcm_audio(args: &[String]) {
    let content = input_content(args);
    if content.contains("AUDIO_PIPE_FAIL") {
        eprintln!("Error opening input: fake audio decode failure");
        process::exit(1);
    }
    let bytes: usize = directive(&content, "PCM_BYTES=")
        .and_then(|value| value.parse().ok())
        .unwrap_or(3200);
    let loud = content.contains("PCM_LOUD");
    let mut pcm = Vec::with_capacity(bytes);
    let mut sample_index = 0usize;
    while pcm.len() + 2 <= bytes {
        let value: i16 = if loud {
            if sample_index.is_multiple_of(2) {
                30000
            } else {
                -30000
            }
        } else {
            0
        };
        pcm.extend_from_slice(&value.to_le_bytes());
        sample_index += 1;
    }
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    let _ = lock.write_all(&pcm);
    let _ = lock.flush();
    if content.contains("PCM_STALL") {
        for _ in 0..600 {
            thread::sleep(Duration::from_millis(50));
        }
    }
}
