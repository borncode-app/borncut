//! BornCut command line: the same core as the app.
//!
//! Commands: scan, analyze, render, export-timeline, get-yt-dlp.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use borncut_core::export_time::{ExportEstimator, ExportJobWork};
use borncut_core::music::{FetchRequest, fetch_song, find_qjs, find_ytdlp, validate_youtube_url};
use borncut_core::profile::TestProfile;
use borncut_core::render::{
    RenderOutcome, build_montages, output_file_name, planned_jobs, render_output_tracked,
    validate_bitrate, validate_discord_target,
};
use borncut_core::timeline::{TimelineJob, export_timeline};
use borncut_core::tools::install_tools;
use borncut_core::{
    CancelFlag, DetectCache, Encoder, GameId, MontageMode, MusicRef, Platform, Project,
    QualityLevel, TimelineApp, analyze_project, default_analyze_jobs, default_output_dir,
    detect_h264_encoder, find_ffmpeg, local_data_dir, music_dir, probe_audio_duration, scan_into,
};

const HELP: &str = "\
BornCut-cli <command> [options]

Commands:
  scan <file or folder>... --project <file>
      Scan video files, classify each game and save the project.
  analyze <project> [--profile auto|test] [--jobs <n>]
      Run the shot detector for every game that has one and save the project.
      --jobs <n>  Files analyzed in parallel (default 2)
  render <project> [options]
      Render montages from the original clips.
      --out <folder>            Output folder (default: project setting or Videos\\BornCut)
      --mode all|one-game|per-game
      --game <apex-legends|valorant|unknown>   Game for one-game mode
      --name <text>             Output base name (default: project export name or project name)
      --youtube --tiktok --instagram --facebook --vertical --discord <MB>
      --timeline <premiere|vegas>
                                Render only these targets (default: project targets; --vertical = TikTok)
      --quality standard|high|highest
                                Video quality for every platform (default: project choices)
      --bitrate <Mbps>          Override every video output bitrate, 5 to 50 (Instagram caps at 25)
      --music <file or https:// YouTube link>
      --copy-media              With --timeline: copy used originals and song beside the XML
      --encoder auto|nvenc|x264
  export-timeline <project> --app premiere|vegas [options]
      Write an FCP7 XML timeline per montage that references the original clips.
      --out <folder> --mode ... --game ... --copy-media
  get-yt-dlp
      Download official yt-dlp.exe and QuickJS-NG qjs.exe (SHA-256 verified) for YouTube music.
  help
  --version
";

struct Options {
    positional: Vec<String>,
    values: HashMap<String, String>,
    flags: Vec<String>,
}

impl Options {
    fn value(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    fn has(&self, name: &str) -> bool {
        self.flags.iter().any(|flag| flag == name)
    }
}

fn parse_options(
    args: &[String],
    value_flags: &[&str],
    bool_flags: &[&str],
) -> Result<Options, String> {
    let mut options = Options {
        positional: Vec::new(),
        values: HashMap::new(),
        flags: Vec::new(),
    };
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if let Some(rest) = arg.strip_prefix("--") {
            let (name, inline) = match rest.split_once('=') {
                Some((name, value)) => (name, Some(value.to_string())),
                None => (rest, None),
            };
            if value_flags.contains(&name) {
                let value = match inline {
                    Some(value) => value,
                    None => {
                        index += 1;
                        args.get(index)
                            .cloned()
                            .ok_or_else(|| format!("--{name} needs a value."))?
                    }
                };
                options.values.insert(name.to_string(), value);
            } else if bool_flags.contains(&name) {
                options.flags.push(name.to_string());
            } else {
                return Err(format!("Unknown option --{name}."));
            }
        } else {
            options.positional.push(arg.clone());
        }
        index += 1;
    }
    Ok(options)
}

fn main() -> ExitCode {
    if let Err(message) = borncut_core::guard::check_current() {
        eprintln!("{message}");
        return ExitCode::from(3);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => ExitCode::from(code),
        Err(message) => {
            eprintln!("Error: {message}");
            ExitCode::from(2)
        }
    }
}

fn run(args: &[String]) -> Result<u8, String> {
    let Some(command) = args.first() else {
        print!("{HELP}");
        return Ok(0);
    };
    let rest = &args[1..];
    match command.as_str() {
        "help" | "--help" | "-h" => {
            print!("{HELP}");
            Ok(0)
        }
        "--version" | "-V" => {
            println!("BornCut-cli {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        "scan" => cmd_scan(rest),
        "analyze" => cmd_analyze(rest),
        "render" => cmd_render(rest),
        "export-timeline" => cmd_export_timeline(rest),
        "get-yt-dlp" => cmd_get_ytdlp(rest),
        other => Err(format!("Unknown command {other}. Run BornCut-cli help.")),
    }
}

fn require_ffmpeg() -> Result<PathBuf, String> {
    find_ffmpeg()
        .ok_or_else(|| "FFmpeg is missing. Put ffmpeg.exe next to the app or on PATH.".to_string())
}

fn parse_mode(value: &str) -> Result<MontageMode, String> {
    match value.to_ascii_lowercase().replace('_', "-").as_str() {
        "all" => Ok(MontageMode::All),
        "one-game" | "onegame" => Ok(MontageMode::OneGame),
        "per-game" | "pergame" => Ok(MontageMode::PerGame),
        _ => Err(format!("Unknown montage mode {value}.")),
    }
}

fn parse_game(value: &str) -> Result<GameId, String> {
    GameId::from_slug(value).ok_or_else(|| format!("Unknown game {value}."))
}

fn parse_app(value: &str) -> Result<TimelineApp, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "resolve" | "davinci" | "davinci-resolve" => {
            Err("DaVinci Resolve timeline export was removed. Use premiere or vegas.".to_string())
        }
        _ => TimelineApp::from_slug(value).ok_or_else(|| format!("Unknown timeline app {value}.")),
    }
}

fn cmd_scan(args: &[String]) -> Result<u8, String> {
    let options = parse_options(args, &["project"], &[])?;
    if options.positional.is_empty() {
        return Err("scan needs at least one file or folder.".to_string());
    }
    let project_path = options
        .value("project")
        .map(PathBuf::from)
        .ok_or("scan needs --project <file>.")?;
    let ffmpeg = require_ffmpeg()?;
    let mut project = if project_path.is_file() {
        Project::load(&project_path)?
    } else {
        Project::default()
    };
    let inputs: Vec<PathBuf> = options.positional.iter().map(PathBuf::from).collect();
    let summary = scan_into(
        &mut project,
        &ffmpeg,
        &inputs,
        &CancelFlag::new(),
        |progress| {
            eprint!(
                "\rScanning {}/{}: {}",
                progress.index, progress.total, progress.name
            );
        },
    );
    eprintln!();
    project
        .save(&project_path)
        .map_err(|error| format!("Couldn't save project: {error}"))?;
    println!(
        "Added {} files ({} already in the project).",
        summary.added, summary.skipped_existing
    );
    if summary.unsupported > 0 {
        println!("Skipped {} non-video files.", summary.unsupported);
    }
    for (name, message) in &summary.failed {
        println!("Failed: {name}: {message}");
    }
    print_groups(&project);
    println!("Project: {}", project_path.display());
    Ok(if summary.failed.is_empty() { 0 } else { 1 })
}

fn print_groups(project: &Project) {
    for game in GameId::ALL {
        let counts = project.group_counts(game);
        let enabled = if project.group_enabled.is_enabled(game) {
            ""
        } else {
            " [off]"
        };
        println!(
            "{}: {} files, {} shots, {} missing{enabled}",
            game.display_name(),
            counts.files,
            counts.shots,
            counts.missing
        );
    }
}

fn cmd_analyze(args: &[String]) -> Result<u8, String> {
    let options = parse_options(args, &["profile", "jobs"], &[])?;
    let project_path = options
        .positional
        .first()
        .map(PathBuf::from)
        .ok_or("analyze needs a project file.")?;
    let profile_name = options.value("profile").unwrap_or("auto");
    let jobs = match options.value("jobs") {
        Some(value) => {
            let jobs: usize = value
                .parse()
                .map_err(|_| format!("Invalid jobs value {value}."))?;
            if jobs == 0 {
                return Err("--jobs must be at least 1.".to_string());
            }
            jobs
        }
        None => default_analyze_jobs(),
    };
    let ffmpeg = require_ffmpeg()?;
    let mut project = Project::load(&project_path)?;
    let cancel = CancelFlag::new();
    let cache = DetectCache::default();
    let mut had_failure = false;
    match profile_name {
        "auto" => {
            for game in GameId::ALL {
                if project.files_in_game(game).is_empty() {
                    continue;
                }
                match borncut_core::detector_for(game) {
                    Some(profile) => {
                        let summary = analyze_project(
                            &mut project,
                            &ffmpeg,
                            profile,
                            &cancel,
                            &mut |progress| {
                                eprint!(
                                    "\r{} {}/{}: {}",
                                    progress.file_name,
                                    progress.file_index,
                                    progress.file_count,
                                    (progress.file_progress * 100.0) as u32
                                );
                            },
                            Some(&cache),
                            jobs,
                        );
                        eprintln!();
                        let mut extra = String::new();
                        if summary.already_analyzed > 0 {
                            extra.push_str(&format!(
                                ", {} already analyzed",
                                summary.already_analyzed
                            ));
                        }
                        if summary.cache_hits > 0 {
                            extra.push_str(&format!(", {} from cache", summary.cache_hits));
                        }
                        println!(
                            "{}: analyzed {}, added {} shots and {} events{}",
                            game.display_name(),
                            summary.analyzed,
                            summary.shots_added,
                            summary.events_added,
                            extra
                        );
                        for (name, message) in &summary.failed {
                            println!("Failed: {name}: {message}");
                            had_failure = true;
                        }
                    }
                    None => {
                        println!(
                            "No shot detector for {} yet. No shots were changed.",
                            game.display_name()
                        );
                    }
                }
            }
        }
        "test" => {
            let profile = TestProfile::new();
            let summary = analyze_project(
                &mut project,
                &ffmpeg,
                &profile,
                &cancel,
                &mut |progress| {
                    eprint!(
                        "\r{} {}/{}: {}",
                        progress.file_name,
                        progress.file_index,
                        progress.file_count,
                        (progress.file_progress * 100.0) as u32
                    );
                },
                Some(&cache),
                jobs,
            );
            eprintln!();
            println!(
                "Test profile (not real detection): analyzed {}, added {} shots and {} events{}",
                summary.analyzed,
                summary.shots_added,
                summary.events_added,
                if summary.cache_hits > 0 {
                    format!(" ({} from cache)", summary.cache_hits)
                } else {
                    String::new()
                }
            );
            for (name, message) in &summary.failed {
                println!("Failed: {name}: {message}");
                had_failure = true;
            }
        }
        other => return Err(format!("Unknown profile {other}. Use auto or test.")),
    }
    project
        .save(&project_path)
        .map_err(|error| format!("Couldn't save project: {error}"))?;
    print_groups(&project);
    Ok(if had_failure { 1 } else { 0 })
}

/// Resolves `--music` (a local audio file or a YouTube link) into a `MusicRef`.
fn resolve_music(value: &str, ffmpeg: &Path) -> Result<MusicRef, String> {
    let trimmed = value.trim();
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        validate_youtube_url(trimmed)?;
        let app_dir = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf));
        let ytdlp = find_ytdlp(app_dir.as_deref()).ok_or(
            "yt-dlp is missing. Run `BornCut-cli get-yt-dlp` or use the app's Get yt-dlp button.",
        )?;
        let qjs = find_qjs(app_dir.as_deref(), &ytdlp).ok_or(
            "QuickJS is missing. Run `BornCut-cli get-yt-dlp` or use the app's Get yt-dlp button.",
        )?;
        let request = FetchRequest {
            ytdlp,
            qjs,
            ffmpeg: ffmpeg.to_path_buf(),
            music_dir: music_dir(),
            url: trimmed.to_string(),
        };
        // Phases without a measured percent print their label only.
        let mut last_line = String::new();
        let fetched = fetch_song(&request, &CancelFlag::new(), |progress| {
            let line = match progress.percent {
                Some(percent) => format!("{} {:.0}%", progress.phase.label(), percent),
                None => progress.phase.label().to_string(),
            };
            if line != last_line {
                eprint!("\r{line}          ");
                last_line = line;
            }
        })
        .map_err(|error| {
            if error.details.is_empty() {
                error.message
            } else {
                format!("{} {}", error.message, error.details)
            }
        })?;
        eprintln!();
        println!(
            "Song: {} ({}){}",
            fetched.title,
            borncut_core::format_clock(fetched.duration),
            if fetched.reused {
                ", already downloaded"
            } else {
                ""
            }
        );
        return Ok(MusicRef {
            path: fetched.path,
            title: fetched.title,
            duration: fetched.duration,
            offset: 0.0,
            end: None,
            beat_markers: Vec::new(),
            source_url: Some(fetched.source_url),
        });
    }
    let path = PathBuf::from(trimmed);
    if !path.is_file() {
        return Err(format!("Song file not found: {}", path.display()));
    }
    let duration = probe_audio_duration(ffmpeg, &path)
        .map_err(|error| format!("Couldn't read the song file: {error}"))?;
    let title = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Song".to_string());
    Ok(MusicRef {
        path,
        title,
        duration,
        offset: 0.0,
        end: None,
        beat_markers: Vec::new(),
        source_url: None,
    })
}

fn apply_export_overrides(
    options: &Options,
    export: &mut borncut_core::ExportSettings,
) -> Result<(), String> {
    if let Some(mode) = options.value("mode") {
        export.montage_mode = parse_mode(mode)?;
    }
    if let Some(game) = options.value("game") {
        export.single_game = parse_game(game)?;
    }
    if let Some(out) = options.value("out") {
        export.out_dir = Some(PathBuf::from(out));
    }
    if let Some(name) = options.value("name") {
        export.export_name = name.to_string();
    }
    if let Some(quality) = options.value("quality") {
        let level = QualityLevel::from_slug(quality)
            .ok_or_else(|| format!("Unknown quality {quality}. Use standard, high or highest."))?;
        for platform in Platform::ALL {
            export.set_platform_quality(platform, level);
        }
    }
    if let Some(bitrate) = options.value("bitrate") {
        let value: f64 = bitrate
            .parse()
            .map_err(|_| format!("Invalid bitrate {bitrate}."))?;
        validate_bitrate(value)?;
        export.bitrate_override = Some(value);
    }
    let targets_given = options.has("youtube")
        || options.has("vertical")
        || options.has("tiktok")
        || options.has("instagram")
        || options.has("facebook")
        || options.has("discord")
        || options.has("timeline");
    if targets_given {
        export.set_platform_enabled(Platform::YouTube, options.has("youtube"));
        export.set_platform_enabled(
            Platform::TikTok,
            options.has("vertical") || options.has("tiktok"),
        );
        export.set_platform_enabled(Platform::Instagram, options.has("instagram"));
        export.set_platform_enabled(Platform::Facebook, options.has("facebook"));
        export.discord = options.has("discord");
        export.timeline = options.has("timeline");
    }
    if let Some(mb) = options.value("discord") {
        let value: f64 = mb
            .parse()
            .map_err(|_| format!("Invalid Discord size {mb}."))?;
        validate_discord_target(value)?;
        export.discord_mb = value;
        export.discord = true;
    }
    if let Some(app) = options.value("timeline") {
        export.timeline_app = parse_app(app)?;
        export.timeline = true;
    }
    if options.has("copy-media") {
        export.copy_media = true;
    }
    Ok(())
}

fn cmd_render(args: &[String]) -> Result<u8, String> {
    let options = parse_options(
        args,
        &[
            "out", "mode", "game", "music", "bitrate", "discord", "timeline", "encoder", "name",
            "quality",
        ],
        &[
            "youtube",
            "vertical",
            "tiktok",
            "instagram",
            "facebook",
            "copy-media",
        ],
    )?;
    let project_path = options
        .positional
        .first()
        .map(PathBuf::from)
        .ok_or("render needs a project file.")?;
    let ffmpeg = require_ffmpeg()?;
    let mut project = Project::load(&project_path)?;
    apply_export_overrides(&options, &mut project.export)?;
    let out_dir = project
        .export
        .out_dir
        .clone()
        .unwrap_or_else(default_output_dir);
    let encoder = match options.value("encoder").unwrap_or("auto") {
        "auto" => detect_h264_encoder(&ffmpeg),
        "nvenc" | "h264_nvenc" => Encoder::Nvenc,
        "x264" | "libx264" => Encoder::X264,
        other => return Err(format!("Unknown encoder {other}. Use auto, nvenc or x264.")),
    };
    let music_override = match options.value("music") {
        Some(value) => {
            let music = resolve_music(value, &ffmpeg)?;
            // Keep the project copy in step so a timeline exported in the same run gets the song.
            project.music = Some(music.clone());
            Some(music)
        }
        None => None,
    };
    let jobs = planned_jobs(&ffmpeg, encoder, &project, &out_dir, music_override);
    if jobs.is_empty() {
        return Err(
            "No shots to export. Enable shots and make sure their source files exist.".to_string(),
        );
    }
    println!(
        "Encoder: {} | Output folder: {}",
        encoder.label(),
        out_dir.display()
    );
    let cancel = CancelFlag::new();
    let mut failed = false;
    let mut work: Vec<ExportJobWork> = jobs.iter().map(ExportJobWork::from_job).collect();
    let montages = if project.export.timeline {
        build_montages(
            &project,
            project.export.montage_mode,
            project.export.single_game,
        )
    } else {
        Vec::new()
    };
    work.extend(montages.iter().map(|_| ExportJobWork::timeline()));
    let clock = Instant::now();
    let mut estimator = ExportEstimator::new(work, 0.0);
    for (job_index, job) in jobs.iter().enumerate() {
        let name = output_file_name(&job.base_name, &job.kind);
        eprintln!("Rendering {name}");
        let mut last = -1i32;
        let mut last_left: Option<String> = None;
        let outcome = render_output_tracked(job, &cancel, |event| {
            let now = clock.elapsed().as_secs_f64();
            estimator.on_event(job_index, event, now);
            let stepped = event.percent as i32;
            let left = estimator.text(now);
            if stepped != last || left != last_left {
                last = stepped;
                last_left = left.clone();
                match left {
                    Some(left) => eprint!("\r  {stepped}%  {left}"),
                    None => eprint!("\r  {stepped}%"),
                }
            }
        });
        estimator.job_finished(
            job_index,
            matches!(outcome, RenderOutcome::Done { .. }),
            clock.elapsed().as_secs_f64(),
        );
        match outcome {
            RenderOutcome::Done {
                output,
                copies,
                bytes,
                attempts,
                encoder,
                ..
            } => {
                eprintln!();
                println!(
                    "Done: {} ({}) with {} in {} attempt{}",
                    output.display(),
                    borncut_core::format_bytes(bytes),
                    encoder.label(),
                    attempts,
                    if attempts == 1 { "" } else { "s" }
                );
                for copy in copies {
                    println!("  Copied: {}", copy.display());
                }
            }
            RenderOutcome::Cancelled => {
                estimator.cancel(clock.elapsed().as_secs_f64());
                eprintln!();
                println!("Cancelled: {name}");
                failed = true;
            }
            RenderOutcome::Failed { message, details } => {
                eprintln!();
                println!("Failed: {name}: {message}");
                if !details.is_empty() {
                    println!("  {details}");
                }
                failed = true;
            }
        }
    }
    if project.export.timeline {
        let app = project.export.timeline_app;
        for (offset, montage) in montages.iter().enumerate() {
            let job = TimelineJob {
                project: &project,
                montage,
                app,
                ffmpeg: &ffmpeg,
                out_dir: &out_dir,
                copy_media: project.export.copy_media,
                sequence_name: None,
            };
            let result = export_timeline(&job, &cancel, &mut |_| {});
            estimator.job_finished(
                jobs.len() + offset,
                result.is_ok(),
                clock.elapsed().as_secs_f64(),
            );
            match result {
                Ok(report) => {
                    println!(
                        "Timeline: {} ({} shots)",
                        report.xml_path.display(),
                        report.shots
                    );
                    if let Some(media) = &report.media_dir {
                        println!(
                            "  Copied media: {} ({})",
                            media.display(),
                            borncut_core::format_bytes(report.copied_media_bytes)
                        );
                    }
                    for clip in &report.vfr_clips {
                        println!(
                            "  Note: {clip} is not 60 fps; cuts may need checking in the editor."
                        );
                    }
                }
                Err(error) => {
                    println!("Timeline failed: {} {}", error.message, error.details);
                    failed = true;
                }
            }
        }
    }
    estimator.finish(clock.elapsed().as_secs_f64());
    Ok(if failed { 1 } else { 0 })
}

fn cmd_export_timeline(args: &[String]) -> Result<u8, String> {
    let options = parse_options(
        args,
        &["app", "out", "mode", "game", "name"],
        &["copy-media"],
    )?;
    let project_path = options
        .positional
        .first()
        .map(PathBuf::from)
        .ok_or("export-timeline needs a project file.")?;
    let app = parse_app(
        options
            .value("app")
            .ok_or("export-timeline needs --app premiere|vegas.")?,
    )?;
    let ffmpeg = require_ffmpeg()?;
    let mut project = Project::load(&project_path)?;
    apply_export_overrides(&options, &mut project.export)?;
    let out_dir = project
        .export
        .out_dir
        .clone()
        .unwrap_or_else(default_output_dir);
    let copy_media = project.export.copy_media;
    let montages = build_montages(
        &project,
        project.export.montage_mode,
        project.export.single_game,
    );
    if montages.is_empty() {
        return Err(
            "No shots to export. Enable shots and make sure their source files exist.".to_string(),
        );
    }
    let cancel = CancelFlag::new();
    let mut failed = false;
    for montage in &montages {
        let job = TimelineJob {
            project: &project,
            montage,
            app,
            ffmpeg: &ffmpeg,
            out_dir: &out_dir,
            copy_media,
            sequence_name: None,
        };
        match export_timeline(&job, &cancel, &mut |_| {}) {
            Ok(report) => {
                println!(
                    "Timeline: {} ({} shots)",
                    report.xml_path.display(),
                    report.shots
                );
                println!("  {}", borncut_core::timeline::app_note(app));
                if let Some(media) = &report.media_dir {
                    println!(
                        "  Copied media: {} ({})",
                        media.display(),
                        borncut_core::format_bytes(report.copied_media_bytes)
                    );
                }
                for clip in &report.vfr_clips {
                    println!("  Note: {clip} is not 60 fps; cuts may need checking in the editor.");
                }
            }
            Err(error) => {
                println!("Timeline failed: {} {}", error.message, error.details);
                failed = true;
            }
        }
    }
    Ok(if failed { 1 } else { 0 })
}

fn cmd_get_ytdlp(args: &[String]) -> Result<u8, String> {
    let _ = parse_options(args, &[], &[])?;
    let dir = local_data_dir();
    let cancel = CancelFlag::new();
    let mut last = String::new();
    let result = install_tools(&dir, &cancel, &mut |progress| {
        let line = match progress.percent {
            Some(percent) => format!("{} {:.0}%", progress.stage, percent),
            None => progress.stage.to_string(),
        };
        if line != last {
            eprint!("\r{line}          ");
            last = line;
        }
    });
    eprintln!();
    match result {
        Ok(tools) => {
            println!(
                "yt-dlp {} -> {}",
                tools.ytdlp_version,
                tools.ytdlp.display()
            );
            println!("QuickJS {} -> {}", tools.qjs_version, tools.qjs.display());
            Ok(0)
        }
        Err(error) => {
            println!("{}", error.message);
            if !error.details.is_empty() {
                println!("{}", error.details);
            }
            Ok(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(args: &[&str]) -> Result<borncut_core::ExportSettings, String> {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        let options = parse_options(
            &args,
            &[
                "out", "mode", "game", "music", "bitrate", "discord", "timeline", "encoder",
                "name", "quality",
            ],
            &[
                "youtube",
                "vertical",
                "tiktok",
                "instagram",
                "facebook",
                "copy-media",
            ],
        )?;
        let mut export = borncut_core::ExportSettings::default();
        apply_export_overrides(&options, &mut export)?;
        Ok(export)
    }

    #[test]
    fn cli_rejects_removed_resolve_timeline_app_with_a_clear_error() {
        for value in ["resolve", "davinci", "DaVinci-Resolve"] {
            let error = parse_app(value).unwrap_err();
            assert!(
                error.contains("DaVinci Resolve timeline export was removed"),
                "{error}"
            );
            assert!(error.contains("premiere or vegas"), "{error}");
        }
        assert_eq!(parse_app("premiere").unwrap(), TimelineApp::Premiere);
        assert_eq!(parse_app("vegas").unwrap(), TimelineApp::Vegas);
        assert!(
            parse_app("final-cut")
                .unwrap_err()
                .contains("Unknown timeline app")
        );
    }

    #[test]
    fn cli_name_quality_and_targets_override_the_export_settings() {
        let export = apply(&["--name", "Night: Cut", "--quality", "high"]).unwrap();
        assert_eq!(export.export_name, "Night: Cut");
        for platform in Platform::ALL {
            assert_eq!(export.platform_quality(platform), QualityLevel::High);
        }
        assert_eq!(export.platform_mbps(Platform::YouTube), 24.0);
        assert_eq!(export.platform_mbps(Platform::TikTok), 18.0);
        assert_eq!(export.platform_mbps(Platform::Instagram), 18.0);
        assert_eq!(export.platform_mbps(Platform::Facebook), 18.0);

        let export = apply(&["--quality", "highest"]).unwrap();
        assert_eq!(export.platform_mbps(Platform::YouTube), 50.0);
        assert_eq!(export.platform_mbps(Platform::TikTok), 25.0);

        // --vertical means TikTok; new platform flags select just those targets.
        let export = apply(&["--instagram", "--tiktok"]).unwrap();
        assert!(!export.platform_enabled(Platform::YouTube));
        assert!(export.platform_enabled(Platform::TikTok));
        assert!(export.platform_enabled(Platform::Instagram));
        assert!(!export.platform_enabled(Platform::Facebook));
        assert!(!export.discord && !export.timeline);
        assert_eq!(export.platform_mbps(Platform::TikTok), 12.0);
        assert_eq!(export.platform_mbps(Platform::Instagram), 12.0);

        let export = apply(&["--vertical", "--facebook"]).unwrap();
        assert!(export.platform_enabled(Platform::TikTok));
        assert!(export.platform_enabled(Platform::Facebook));
        assert!(!export.platform_enabled(Platform::Instagram));

        assert!(apply(&["--quality", "ultra"]).is_err());
    }

    #[test]
    fn cli_bitrate_accepts_any_5_to_50_and_caps_instagram_at_25() {
        let export = apply(&["--bitrate", "33.5"]).unwrap();
        assert_eq!(export.platform_mbps(Platform::YouTube), 33.5);
        assert_eq!(export.platform_mbps(Platform::TikTok), 33.5);
        assert_eq!(export.platform_mbps(Platform::Facebook), 33.5);
        assert_eq!(export.platform_mbps(Platform::Instagram), 25.0);

        let export = apply(&["--bitrate", "5", "--quality", "high"]).unwrap();
        // A numeric --bitrate overrides the level.
        assert_eq!(export.platform_mbps(Platform::YouTube), 5.0);

        assert!(apply(&["--bitrate", "4.9"]).is_err());
        assert!(apply(&["--bitrate", "50.1"]).is_err());
        assert!(apply(&["--bitrate", "abc"]).is_err());
    }
}
