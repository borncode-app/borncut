//! Synthetic feed frames: flat colours laid out like the game's 1080p kill feed.

use super::*;
use crate::{GameId, GameSource, MediaInfo, Project};

const YELLOW: [u8; 3] = [232, 235, 115];
const ALLY: [u8; 3] = [100, 190, 165];
const ENEMY: [u8; 3] = [238, 90, 85];

#[derive(Clone, Copy, PartialEq)]
enum Who {
    OwnKill,
    Teammate,
    OwnDeath,
    Revive,
}

fn blank() -> Vec<u8> {
    vec![90; FEED_W * FEED_H * 3]
}

fn fill(frame: &mut [u8], x: std::ops::Range<usize>, y: std::ops::Range<usize>, rgb: [u8; 3]) {
    for row in y {
        for column in x.clone() {
            let i = (row * FEED_W + column) * 3;
            frame[i..i + 3].copy_from_slice(&rgb);
        }
    }
}

/// A row in feed place `slot` (0 is the top); `name` changes the white marks on it.
fn row(frame: &mut [u8], slot: usize, who: Who, name: usize) {
    let y = 24 + slot * 39;
    let left = 190 + name * 7;
    fill(frame, left..430, y..y + 34, ALLY);
    let victim = if who == Who::Revive { ALLY } else { ENEMY };
    fill(frame, 430..556, y..y + 34, victim);
    for mark in 0..6 {
        let x = left + 60 + mark * 20 + (name * 5 + mark * 3) % 13;
        fill(frame, x..x + 6, y + 8..y + 22, [255; 3]);
    }
    if matches!(who, Who::OwnKill | Who::Revive) {
        fill(frame, left..left + 12, y..y + 34, YELLOW);
    }
    if matches!(who, Who::OwnDeath | Who::Revive) {
        fill(frame, 544..556, y..y + 34, YELLOW);
    }
}

fn frame(rows: &[(usize, Who, usize)]) -> Vec<u8> {
    let mut frame = blank();
    for &(slot, who, name) in rows {
        row(&mut frame, slot, who, name);
    }
    frame
}

fn kills(frames: &[Vec<u8>]) -> Vec<f64> {
    let mut tracker = Tracker::default();
    for (i, frame) in frames.iter().enumerate() {
        tracker.push(i as f64 / 4.0, own_kill_rows(frame));
    }
    tracker.tracks.iter().map(|t| t.first).collect()
}

#[test]
fn own_kills_count_and_teammates_deaths_and_revives_do_not() {
    assert_eq!(own_kill_rows(&frame(&[(0, Who::OwnKill, 1)])).len(), 1);
    for who in [Who::Teammate, Who::OwnDeath, Who::Revive] {
        assert!(own_kill_rows(&frame(&[(0, who, 1)])).is_empty());
    }
    let mixed = frame(&[
        (0, Who::Teammate, 1),
        (1, Who::OwnKill, 2),
        (2, Who::OwnDeath, 3),
    ]);
    let found = own_kill_rows(&mixed);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].y, 63);
}

#[test]
fn buy_menu_and_yellow_scenery_are_not_rows() {
    let mut menu = blank();
    fill(&mut menu, 0..FEED_W, 0..FEED_H, [20, 20, 24]);
    fill(&mut menu, 100..260, 40..200, ALLY);
    assert!(own_kill_rows(&menu).is_empty());
    // A wall with yellow trim: wider, taller or without the two team colours.
    let mut wall = blank();
    fill(&mut wall, 100..160, 0..300, YELLOW);
    fill(&mut wall, 300..312, 100..134, YELLOW);
    assert!(own_kill_rows(&wall).is_empty());
    assert!(own_kill_rows(&[0; 10]).is_empty());
}

#[test]
fn a_row_that_scrolls_up_is_one_kill() {
    let mut frames = vec![frame(&[(0, Who::Teammate, 1), (1, Who::OwnKill, 2)]); 8];
    frames.extend(vec![frame(&[(0, Who::OwnKill, 2)]); 8]);
    // A few frames in which the row cannot be read, then it is back.
    frames.extend(vec![blank(); 4]);
    frames.extend(vec![frame(&[(0, Who::OwnKill, 2)]); 4]);
    assert_eq!(kills(&frames), [0.0]);
}

#[test]
fn a_row_that_arrives_lit_or_is_unreadable_for_a_moment_is_one_kill() {
    // Same place, other marks: the first sample is still sliding in.
    let mut arriving = vec![frame(&[(0, Who::OwnKill, 2)])];
    let mut other = frame(&[(0, Who::OwnKill, 2)]);
    fill(&mut other, 320..420, 30..52, [255; 3]);
    arriving.insert(0, other.clone());
    arriving.extend(vec![frame(&[(0, Who::OwnKill, 2)]); 3]);
    // A glow over the row after a short gap.
    arriving.extend(vec![blank(); 2]);
    arriving.push(other);
    arriving.extend(vec![frame(&[(0, Who::OwnKill, 2)]); 3]);
    assert_eq!(kills(&arriving), [0.0]);
}

#[test]
fn two_kills_within_a_second_are_two() {
    let mut frames = vec![frame(&[(0, Who::OwnKill, 1)]); 3];
    frames.extend(vec![
        frame(&[(0, Who::OwnKill, 1), (1, Who::OwnKill, 4)]);
        3
    ]);
    assert_eq!(kills(&frames), [0.0, 0.75]);
    // The same victim again, in a new row below after the first went.
    let mut again = vec![frame(&[(0, Who::OwnKill, 1)]); 3];
    again.extend(vec![blank(); 30]);
    again.extend(vec![frame(&[(0, Who::OwnKill, 1)]); 3]);
    assert_eq!(kills(&again).len(), 2);
}

#[test]
fn shots_use_apex_timing_and_the_knock_event() {
    let output = build(&[30.0, 10.0, 12.0, 0.5], 60.0);
    assert_eq!(output.events.len(), 4);
    assert!(
        output
            .events
            .iter()
            .all(|e| e.kind == EventKind::KnockedDown && e.label == "Kill")
    );
    let shots: Vec<_> = output
        .shots
        .iter()
        .map(|s| (s.kind, s.reason.as_str(), s.start, s.end, s.enabled))
        .collect();
    let close = |a: f64, b: f64| assert!((a - b).abs() < 1e-9, "{a} {b}");
    assert_eq!(shots.len(), 3);
    close(shots[0].2, 0.0);
    close(shots[0].3, 0.8);
    assert_eq!(
        (shots[1].0, shots[1].1),
        (ShotKind::Fight, "Fight (2 kills)")
    );
    close(shots[1].2, 8.6);
    close(shots[1].3, 12.7);
    assert_eq!((shots[2].0, shots[2].1), (ShotKind::KnockedDown, "Kill"));
    close(shots[2].2, 28.45);
    close(shots[2].3, 30.05);
    assert!(shots.iter().all(|s| s.4));
}

#[test]
fn an_existing_project_analyses_its_valorant_files_and_keeps_manual_shots() {
    struct Kill;
    impl crate::GameProfile for Kill {
        fn id(&self) -> &'static str {
            "valorant"
        }
        fn game(&self) -> GameId {
            GameId::Valorant
        }
        fn version(&self) -> &'static str {
            PROFILE_VERSION
        }
        fn detect(
            &self,
            _: &Path,
            file: &MediaFile,
            _: &CancelFlag,
            _: &mut dyn FnMut(f64),
        ) -> Result<DetectOutput, DetectError> {
            Ok(build(&[20.0], file.duration))
        }
    }
    let mut project = Project::default();
    let info = MediaInfo {
        duration: 60.0,
        size: 1,
        width: 1920,
        height: 1080,
        fps: 60.0,
        has_audio: true,
    };
    let clip = std::env::temp_dir().join(format!("borncut-{} Valorant a.mp4", std::process::id()));
    std::fs::write(&clip, b"x").unwrap();
    let (file, _) = project.add_file(&clip, &info, GameId::Valorant, GameSource::Filename);
    let manual = project.add_manual_shot(&file).unwrap();
    let before = project.shot_mut(&manual).unwrap().clone();
    let opened = Project::from_json(&project.to_json().unwrap()).unwrap();
    assert!(opened.events.is_empty(), "opening never detects");
    assert_eq!(crate::analyze::pending_files(&opened, &Kill).len(), 1);
    let mut project = opened;
    let summary = crate::analyze_files(
        &mut project,
        Path::new("ffmpeg"),
        &Kill,
        &CancelFlag::new(),
        |_| {},
    );
    assert_eq!((summary.analyzed, summary.shots_added), (1, 1));
    assert_eq!(project.shots[0], before);
    assert!(project.shots[1].enabled);
    assert_eq!(project.shots[1].profile.as_deref(), Some("valorant@feed1"));
    let _ = std::fs::remove_file(clip);
}
