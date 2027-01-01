//! Stand-in for yt-dlp used by music tests. Reads `fake-ytdlp.cfg` beside the executable (copy
//! the exe into a temp folder per test) and records its arguments in `args.txt` beside the exe.

use std::env;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process;
use std::thread;
use std::time::Duration;

fn main() {
    let exe = env::current_exe().unwrap();
    let dir = exe.parent().unwrap().to_path_buf();
    let args: Vec<String> = env::args().skip(1).collect();
    let recorded = args
        .iter()
        .map(|arg| arg.replace('\n', "<NL>"))
        .collect::<Vec<_>>()
        .join("\n");
    let _ = fs::write(dir.join("args.txt"), &recorded);

    let run_number = {
        let path = dir.join("run_count.txt");
        let previous = fs::read_to_string(&path)
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok())
            .unwrap_or(0);
        let next = previous + 1;
        let _ = fs::write(&path, next.to_string());
        next
    };
    let _ = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("calls.log"))
        .and_then(|mut file| writeln!(file, "{}", recorded.replace('\n', " ")));
    let config = fs::read_to_string(dir.join("fake-ytdlp.cfg")).unwrap_or_default();
    let setting = |key: &str| -> Option<String> {
        config
            .lines()
            .find_map(|line| line.strip_prefix(key).map(|rest| rest.to_string()))
    };
    let mut mode = setting("mode=").unwrap_or_else(|| "ok".to_string());
    if let Some(item) = setting("sequence=").and_then(|sequence| {
        sequence
            .split(',')
            .nth((run_number - 1) as usize)
            .map(str::to_string)
    }) && !item.trim().is_empty()
    {
        mode = item.trim().to_string();
    }
    let id = setting("id=").unwrap_or_else(|| "dQw4w9WgXcQ".to_string());
    let early_error = |mode: &str| -> Option<String> {
        match mode {
            "signin" => Some(format!(
                "ERROR: [youtube] {id}: Sign in to confirm you're not a bot. Use --cookies-from-browser or --cookies for the authentication."
            )),
            "private" => Some(format!(
                "ERROR: [youtube] {id}: Private video. Sign in if you've been granted access to this video"
            )),
            "fail" => Some("ERROR: something went wrong while downloading".to_string()),
            _ => None,
        }
    };
    let title = setting("title=").unwrap_or_else(|| "My Song".to_string());
    let duration = setting("duration=")
        .and_then(|value| value.trim().parse::<f64>().ok())
        .unwrap_or(200.0);
    let temp_dir: PathBuf = args
        .iter()
        .position(|arg| arg == "--paths")
        .and_then(|index| args.get(index + 1))
        .map(PathBuf::from)
        .unwrap_or_else(env::temp_dir);

    // Like real yt-dlp: without --encoding utf-8 the title goes out in the console code page,
    // which drops Hangul, Kana and emoji. The argument decides, not the environment.
    let utf8_requested = args
        .windows(2)
        .any(|pair| pair[0] == "--encoding" && pair[1] == "utf-8");
    let shown_title: String = if utf8_requested {
        title.clone()
    } else {
        title.chars().filter(|c| c.is_ascii()).collect()
    };
    // Video downloads (stream.rs): the lookup prints `info.json`, a download writes `source.mp4`.
    if args.iter().any(|arg| arg == "--dump-single-json") {
        if let Some(error) = early_error(&mode) {
            eprintln!("{error}");
            process::exit(1);
        }
        match fs::read_to_string(dir.join("info.json")) {
            Ok(json) => println!("{}", json.replace(['\r', '\n'], "")),
            Err(_) => {
                eprintln!("{}", setting("error=").unwrap_or_default());
                process::exit(1);
            }
        }
        return;
    }
    if args.iter().any(|arg| arg == "--format") {
        if let Some(error) = early_error(&mode) {
            eprintln!("{error}");
            process::exit(1);
        }
        println!("__BORNCUT_PROG__ 40.0%");
        let _ = std::io::stdout().flush();
        let _ = fs::write(temp_dir.join("source.mp4.part"), b"partial");
        match mode.as_str() {
            "hang" => {
                if let Some(ffmpeg) = std::env::var_os("BORNCUT_FAKE_VIDEO_CHILD") {
                    let child = std::process::Command::new(ffmpeg)
                        .args([
                            "-nostdin",
                            "-re",
                            "-f",
                            "lavfi",
                            "-i",
                            "color=s=32x32",
                            "-t",
                            "90",
                            "-f",
                            "null",
                            "NUL",
                        ])
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn()
                        .unwrap();
                    fs::write(
                        dir.join("download.pids"),
                        format!("{} {}", process::id(), child.id()),
                    )
                    .unwrap();
                }
                thread::sleep(Duration::from_secs(30));
                process::exit(1);
            }
            "offline" => {
                eprintln!("ERROR: unable to download video data: <urlopen error timed out>");
                process::exit(1);
            }
            _ => {}
        }
        if let Some(fixture) = std::env::var_os("BORNCUT_FAKE_VIDEO") {
            fs::copy(fixture, temp_dir.join("source.mp4")).unwrap();
        } else {
            fs::write(temp_dir.join("source.mp4"), b"FAKE_MP4").unwrap();
        }
        println!("__BORNCUT_PROG__ 100.0%");
        return;
    }
    if let Some(error) = early_error(&mode) {
        eprintln!("{error}");
        process::exit(1);
    }
    let meta = format!("__BORNCUT_META__{id}\t{shown_title}\t{duration}");
    let _ = fs::write(dir.join("temp.txt"), temp_dir.display().to_string());
    match mode.as_str() {
        "convert_hang" => {
            // Reaches the conversion phase, leaves a partial MP3 and stalls there.
            println!("{meta}");
            println!("__BORNCUT_PROG__ 100.0%");
            println!(
                "[ExtractAudio] Destination: {}",
                temp_dir.join(format!("{id}.mp3")).display()
            );
            let _ = std::io::stdout().flush();
            let _ = fs::write(temp_dir.join(format!("{id}.mp3")), b"partial");
            thread::sleep(Duration::from_secs(30));
            process::exit(1);
        }
        "sleep" | "hang" => {
            if mode == "hang" {
                thread::sleep(Duration::from_secs(30));
                process::exit(1);
            }
            println!("{meta}");
            println!("__BORNCUT_PROG__ 10.0%");
            let _ = std::io::stdout().flush();
            let partial = temp_dir.join(format!("{id}.mp3.part"));
            let _ = fs::write(&partial, b"partial");
            thread::sleep(Duration::from_secs(30));
            process::exit(1);
        }
        "fail" => {
            eprintln!("ERROR: something went wrong while downloading");
            process::exit(1);
        }
        "needs_update" => {
            eprintln!(
                "ERROR: [youtube] {id}: Unable to extract nsig function from player; please report this issue"
            );
            process::exit(1);
        }
        "live" => {
            eprintln!("ERROR: [youtube] {id}: This live event will begin in 2 hours");
            process::exit(1);
        }
        "toobig" => {
            eprintln!("ERROR: File is larger than max-filesize (400.00M > 300.00M)");
            process::exit(1);
        }
        "no_meta" => {
            println!("__BORNCUT_PROG__ 100.0%");
            process::exit(0);
        }
        "no_file" => {
            println!("{meta}");
            println!("__BORNCUT_PROG__ 100.0%");
            println!(
                "[ExtractAudio] Destination: {}",
                temp_dir.join(format!("{id}.mp3")).display()
            );
            process::exit(0);
        }
        _ => {}
    }
    if mode == "na_percent" {
        // Progress values that are not numbers; the real percents that follow must still show.
        println!("__BORNCUT_PROG__ N/A");
        println!("__BORNCUT_PROG__ junk%");
        println!("__BORNCUT_PROG__");
        let _ = std::io::stdout().flush();
    }
    if mode == "bad_bytes" {
        // A line that is not valid UTF-8 (a legacy code page byte) before the metadata.
        let _ = std::io::stdout().write_all(b"caf\xff\n");
    }
    println!("{meta}");
    let _ = std::io::stdout().flush();
    for percent in ["12.5%", "50.0%", "100.0%"] {
        println!("__BORNCUT_PROG__ {percent}");
        let _ = std::io::stdout().flush();
    }
    println!(
        "[ExtractAudio] Destination: {}",
        temp_dir.join(format!("{id}.mp3")).display()
    );
    let mp3 = temp_dir.join(format!("{id}.mp3"));
    let _ = fs::write(&mp3, format!("DURATION={duration:.3}\nAUDIO=1\nFAKE_MP3\n"));
}
