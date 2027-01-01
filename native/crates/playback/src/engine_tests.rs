//! The engine against real files, without a window: the swap chain is read back and the sound is
//! silent. Run isolated; skipped without FFmpeg.

use super::*;
use std::path::{Path, PathBuf};

fn folder(name: &str) -> PathBuf {
    let dir = PathBuf::from(std::env::var_os("BORNCUT_DATA_DIR").expect("run isolated")).join(name);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn ffmpeg_in(dir: &Path, args: &[&str]) {
    let ffmpeg = borncut_core::find_ffmpeg().expect("ffmpeg");
    let status = std::process::Command::new(ffmpeg)
        .current_dir(dir)
        .args(["-y", "-v", "error"])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "{args:?}");
}

fn clip(path: PathBuf, start: i64, frames: i64) -> Clip {
    Clip {
        audio: Default::default(),
        path,
        start,
        frames,
        source_in: 0,
        has_audio: false,
    }
}

fn plan(clips: Vec<Clip>) -> Plan {
    Plan {
        limit_game: false,
        total: clips.iter().map(|clip| clip.frames).sum(),
        clips,
        song: None,
        levels: Levels {
            game: 1.0,
            music: 1.0,
        },
    }
}

fn wait(engine: &Engine, what: &str, done: impl Fn(&Status) -> bool) -> Status {
    let until = Instant::now() + Duration::from_secs(8);
    loop {
        let status = engine.status();
        if done(&status) {
            return status;
        }
        assert!(Instant::now() < until, "{what}: {status:?}");
        thread::sleep(Duration::from_millis(5));
    }
}

/// Which of red and blue are strong at a point of the picture, in panel fractions.
fn colour(capture: &Capture, x: f64, y: f64) -> (bool, bool) {
    let column = (f64::from(capture.width) * x) as usize;
    let row = (f64::from(capture.height) * y) as usize;
    let at = (row * capture.width as usize + column) * 4;
    (capture.bgra[at + 2] > 150, capture.bgra[at] > 150)
}

#[test]
fn a_rotated_clip_is_previewed_as_it_is_exported() {
    let dir = folder("rotated-preview");
    ffmpeg_in(&dir, &["-f", "lavfi", "-i", "color=red:s=320x360:r=60:d=2", "-f", "lavfi", "-i",
        "color=blue:s=320x360:r=60:d=2", "-filter_complex", "hstack", "-pix_fmt", "yuv420p",
        "-c:v", "libx264", "flat.mp4"]);
    // Where red (the left half as stored) ends up, as (x, y) of red and of blue.
    for (turn, red, blue) in [
        ("90", (0.5, 0.9), (0.5, 0.1)),
        ("270", (0.5, 0.1), (0.5, 0.9)),
    ] {
        let name = format!("rot{turn}.mp4");
        ffmpeg_in(&dir, &["-display_rotation", turn, "-i", "flat.mp4", "-c", "copy", &name]);
        for software in [false, true] {
            let engine = Engine::new(Options {
                software,
                silent: true,
            })
            .unwrap();
            engine.load(plan(vec![clip(dir.join(&name), 0, 60)]), 10);
            wait(&engine, "first picture", |status| status.shown);
            let picture = engine.capture().unwrap();
            let what = format!("turn {turn} software {software}");
            assert_eq!(colour(&picture, red.0, red.1), (true, false), "{what}");
            assert_eq!(colour(&picture, blue.0, blue.1), (false, true), "{what}");
            assert_eq!(colour(&picture, 0.1, 0.5), (false, false), "{what}: side bars");
        }
    }
}

#[test]
fn an_unreadable_clip_is_named_and_the_others_keep_playing() {
    let dir = folder("unreadable-clip");
    ffmpeg_in(&dir, &["-f", "lavfi", "-i", "color=red:s=320x180:r=60:d=2", "-pix_fmt", "yuv420p",
        "-c:v", "libx264", "good.mp4"]);
    std::fs::write(dir.join("broken.mp4"), b"not a video").unwrap();
    let engine = Engine::new(Options {
        software: false,
        silent: true,
    })
    .unwrap();
    engine.load(
        plan(vec![
            clip(dir.join("broken.mp4"), 0, 60),
            clip(dir.join("good.mp4"), 60, 60),
        ]),
        0,
    );
    let status = wait(&engine, "the error", |status| status.error.is_some());
    assert!(status.error.unwrap().starts_with("broken.mp4: "));
    for round in 0..2 {
        engine.seek(0);
        engine.play();
        wait(&engine, "the broken clip", |status| status.error.is_some());
        let status = wait(&engine, "the good clip", |status| status.frame > 70 && status.shown);
        assert_eq!(status.error, None, "round {round}");
        assert_eq!(colour(&engine.capture().unwrap(), 0.5, 0.5), (true, false));
        wait(&engine, "the end", |status| status.ended);
    }
}

/// The software renderer has no video processor: the engine must say so, not play black.
#[test]
fn a_device_without_video_processing_is_refused() {
    let (mut device, mut context) = (None, None);
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_WARP,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
        .unwrap();
    }
    let warp = Gpu {
        device: device.unwrap(),
        context: context.unwrap(),
        manager: None,
        present: None,
    };
    assert!(Surface::new(warp).is_err());
}
