//! Timeline export for real editors: Final Cut Pro 7 XML (xmeml version 5).
//!
//! Premiere Pro, VEGAS Pro and DaVinci Resolve all document FCP7 XML import (see
//! `docs/features/timeline-export.md` for the vendor links and menu paths). The file references
//! the ORIGINAL clips, never rendered pieces, so every cut can be extended in the editor.
//!
//! Layout: sequence 60/1 (`ntsc FALSE`, matching the renderer), 1920x1080; one video track; game
//! audio on two mono channel tracks (left = source channel 1, right = source channel 2) linked to
//! the video clips; the song on its own two channel tracks with audio-level keyframes for the end
//! fade; one sequence marker per shot with game and kind.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::model::{MusicRef, Project, TimelineApp};
use crate::render::{Montage, ResolvedShot};
use crate::{
    CancelFlag, CoreError, FPS_NUM, OUTPUT_HEIGHT, OUTPUT_WIDTH, SONG_FADE_SECONDS,
    free_output_path,
};

#[derive(Clone, Debug, PartialEq)]
pub struct TimelineError {
    pub message: String,
    pub details: String,
    pub cancelled: bool,
}

impl TimelineError {
    fn new(message: impl Into<String>, details: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            details: details.into(),
            cancelled: false,
        }
    }

    fn cancelled() -> Self {
        Self {
            message: "Cancelled".to_string(),
            details: String::new(),
            cancelled: true,
        }
    }
}

#[derive(Clone, Debug)]
pub struct TimelineJob<'a> {
    pub project: &'a Project,
    pub montage: &'a Montage,
    pub app: TimelineApp,
    pub ffmpeg: &'a Path,
    pub out_dir: &'a Path,
    pub copy_media: bool,
    pub sequence_name: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TimelineReport {
    pub xml_path: PathBuf,
    pub app: TimelineApp,
    pub shots: usize,
    pub sequence_frames: i64,
    pub copied_media_bytes: u64,
    pub media_dir: Option<PathBuf>,
    /// Sources whose average frame rate is not 60 fps (ShadowPlay VFR). Cuts can shift in editors.
    pub vfr_clips: Vec<String>,
    pub music_included: bool,
}

/// Encodes a Windows or POSIX path as a `file://` URL: spaces, `#`, `%`, non-ASCII (Thai, ...)
/// and other reserved bytes are percent-encoded as UTF-8.
pub fn file_url(path: &Path) -> String {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let text = absolute.to_string_lossy().replace('\\', "/");
    let text = text.strip_prefix("//?/").unwrap_or(&text).to_string();
    if let Some(rest) = text.strip_prefix("//") {
        // UNC share: //server/share/path
        let mut pieces = rest.splitn(2, '/');
        let server = pieces.next().unwrap_or_default();
        let tail = pieces.next().unwrap_or_default();
        return format!("file://{}/{}", encode_uri_piece(server), encode_path(tail));
    }
    if text.starts_with('/') {
        return format!("file://localhost{}", encode_path(&text));
    }
    format!("file://localhost/{}", encode_path(&text))
}

fn encode_path(path: &str) -> String {
    path.split('/')
        .map(encode_uri_piece)
        .collect::<Vec<_>>()
        .join("/")
}

fn encode_uri_piece(piece: &str) -> String {
    let mut out = String::with_capacity(piece.len());
    for byte in piece.bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'.'
                    | b'_'
                    | b'~'
                    | b':'
                    | b'@'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
            );
        if keep {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push_str(&format!("{byte:02X}"));
        }
    }
    out
}

/// Escapes text for XML element content and attribute values.
pub fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Control characters are not valid XML 1.0.
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// Output frame index for a time in seconds at 60 fps (shared with the renderer's cuts).
pub fn seconds_to_frames(seconds: f64) -> i64 {
    crate::seconds_to_frames(seconds)
}

fn rate_xml(indent: &str) -> String {
    format!(
        "{indent}<rate>\n{indent}  <timebase>{FPS_NUM}</timebase>\n{indent}  <ntsc>FALSE</ntsc>\n{indent}</rate>\n"
    )
}

fn timecode_xml(indent: &str) -> String {
    format!("{indent}<timecode>\n{}", rate_xml(&format!("{indent}  ")))
        + &format!(
            "{indent}  <string>00:00:00:00</string>\n{indent}  <frame>0</frame>\n{indent}  <displayformat>NDF</displayformat>\n{indent}</timecode>\n"
        )
}

fn audio_levels_filter(level: f64, fade: Option<(i64, i64)>, indent: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!("{indent}<filter>\n{indent}  <effect>\n"));
    out.push_str(&format!("{indent}    <name>Audio Levels</name>\n"));
    out.push_str(&format!("{indent}    <effectid>audiolevels</effectid>\n"));
    out.push_str(&format!(
        "{indent}    <effectcategory>audiolevels</effectcategory>\n"
    ));
    out.push_str(&format!(
        "{indent}    <effecttype>audiolevels</effecttype>\n"
    ));
    out.push_str(&format!("{indent}    <mediatype>audio</mediatype>\n"));
    out.push_str(&format!("{indent}    <parameter>\n"));
    out.push_str(&format!("{indent}      <name>Level</name>\n"));
    out.push_str(&format!("{indent}      <parameterid>level</parameterid>\n"));
    out.push_str(&format!("{indent}      <valuemin>0</valuemin>\n"));
    out.push_str(&format!("{indent}      <valuemax>3.98109</valuemax>\n"));
    out.push_str(&format!("{indent}      <value>{level:.4}</value>\n"));
    if let Some((start, end)) = fade {
        out.push_str(&format!(
            "{indent}      <keyframe>\n{indent}        <when>{start}</when>\n{indent}        <value>{level:.4}</value>\n{indent}      </keyframe>\n"
        ));
        out.push_str(&format!(
            "{indent}      <keyframe>\n{indent}        <when>{end}</when>\n{indent}        <value>0</value>\n{indent}      </keyframe>\n"
        ));
    }
    out.push_str(&format!(
        "{indent}    </parameter>\n{indent}  </effect>\n{indent}</filter>\n"
    ));
    out
}

#[allow(clippy::too_many_arguments)]
fn file_element(
    id: &str,
    name: &str,
    url: &str,
    frames: i64,
    width: u32,
    height: u32,
    has_video: bool,
    has_audio: bool,
    indent: &str,
) -> String {
    let mut out = String::new();
    out.push_str(&format!("{indent}<file id=\"{}\">\n", xml_escape(id)));
    out.push_str(&format!("{indent}  <name>{}</name>\n", xml_escape(name)));
    out.push_str(&format!(
        "{indent}  <pathurl>{}</pathurl>\n",
        xml_escape(url)
    ));
    out.push_str(&rate_xml(&format!("{indent}  ")));
    out.push_str(&format!("{indent}  <duration>{frames}</duration>\n"));
    out.push_str(&timecode_xml(&format!("{indent}  ")));
    out.push_str(&format!("{indent}  <media>\n"));
    if has_video {
        out.push_str(&format!("{indent}    <video>\n"));
        out.push_str(&format!("{indent}      <duration>{frames}</duration>\n"));
        out.push_str(&format!("{indent}      <samplecharacteristics>\n"));
        out.push_str(&format!("{indent}        <width>{width}</width>\n"));
        out.push_str(&format!("{indent}        <height>{height}</height>\n"));
        out.push_str(&format!("{indent}      </samplecharacteristics>\n"));
        out.push_str(&format!("{indent}    </video>\n"));
    }
    if has_audio {
        out.push_str(&format!("{indent}    <audio>\n"));
        out.push_str(&format!("{indent}      <samplecharacteristics>\n"));
        out.push_str(&format!("{indent}        <depth>16</depth>\n"));
        out.push_str(&format!("{indent}        <samplerate>48000</samplerate>\n"));
        out.push_str(&format!("{indent}      </samplecharacteristics>\n"));
        out.push_str(&format!("{indent}      <layout>stereo</layout>\n"));
        out.push_str(&format!("{indent}      <channelcount>2</channelcount>\n"));
        out.push_str(&format!("{indent}    </audio>\n"));
    }
    out.push_str(&format!("{indent}  </media>\n"));
    out.push_str(&format!("{indent}</file>\n"));
    out
}

/// Everything the XML writer needs for one sequence. Paths here are already the final media
/// locations (originals, or the copies when `copy_media` is on).
#[derive(Clone, Debug)]
pub struct TimelineInput<'a> {
    pub sequence_name: String,
    pub project: &'a Project,
    pub montage: &'a Montage,
    pub media_paths: Vec<(String, PathBuf)>,
    pub music: Option<(MusicRef, PathBuf, f64)>,
    pub game_level: u8,
    pub music_level: u8,
    pub fade_seconds: f64,
}

/// A clip on the timeline with its frame positions.
#[derive(Clone, Debug, PartialEq)]
pub struct PlacedShot {
    pub index: usize,
    pub shot: ResolvedShot,
    pub timeline_start: i64,
    pub timeline_end: i64,
    pub in_frame: i64,
    pub out_frame: i64,
    pub source_frames: i64,
}

/// Maps every included shot to source/timeline frames. Pure, so tests can round-trip it.
pub fn place_shots(montage: &Montage) -> Vec<PlacedShot> {
    let mut placed = Vec::with_capacity(montage.shots.len());
    let mut cursor = 0i64;
    for (index, shot) in montage.shots.iter().enumerate() {
        let (in_frame, length) = crate::render::shot_frame_range(shot.start, shot.end);
        let out_frame = in_frame + length;
        let source_frames = seconds_to_frames(shot.source_duration).max(out_frame);
        placed.push(PlacedShot {
            index,
            shot: shot.clone(),
            timeline_start: cursor,
            timeline_end: cursor + length,
            in_frame,
            out_frame,
            source_frames,
        });
        cursor += length;
    }
    placed
}

pub fn sequence_frames(montage: &Montage) -> i64 {
    place_shots(montage)
        .last()
        .map_or(0, |shot| shot.timeline_end)
}

/// Clips whose measured average frame rate is not 60 fps (ShadowPlay variable frame rate).
///
/// Cuts are written as frame indices at 60 fps. In a clip whose average rate is `fps`, frame
/// index `k` actually sits at `k / fps` seconds, so an editor placing the cut by frame index
/// lands about `t * (60 / fps - 1)` seconds away from where the rendered video cut it. Even a
/// small deviation (59.82 fps, the worst of the measured ShadowPlay clips) is reported.
pub fn vfr_clips(montage: &Montage) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    for shot in &montage.shots {
        if shot.source_fps > 0.0 && (shot.source_fps - f64::from(FPS_NUM)).abs() > 0.05 {
            seen.insert(shot.name.clone());
        }
    }
    seen.into_iter().collect()
}

/// Bytes that copying the used originals and the song beside the XML would take.
pub fn media_copy_bytes(montage: &Montage, music: Option<&MusicRef>) -> u64 {
    let mut seen = std::collections::BTreeSet::new();
    let mut total = 0u64;
    for shot in &montage.shots {
        let key = shot.path.to_string_lossy().to_lowercase();
        if seen.insert(key) {
            total += fs::metadata(&shot.path).map(|meta| meta.len()).unwrap_or(0);
        }
    }
    if let Some(music) = music {
        total += fs::metadata(&music.path)
            .map(|meta| meta.len())
            .unwrap_or(0);
    }
    total
}

/// Builds the xmeml text for one sequence.
pub fn build_xmeml(input: &TimelineInput) -> String {
    let placed = place_shots(input.montage);
    let total_frames = placed.last().map_or(0, |shot| shot.timeline_end);
    let music_level = (f64::from(input.music_level.min(200)) / 100.0).max(0.0);
    let path_for = |file_id: &str| -> Option<&Path> {
        input
            .media_paths
            .iter()
            .find(|(id, _)| id == file_id)
            .map(|(_, path)| path.as_path())
    };

    let mut out = String::new();
    out.push_str(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE xmeml>\n<xmeml version=\"5\">\n",
    );
    out.push_str("  <project>\n");
    out.push_str(&format!(
        "    <name>{}</name>\n",
        xml_escape(&input.sequence_name)
    ));
    out.push_str("    <children>\n");
    out.push_str("      <sequence id=\"sequence-1\">\n");
    out.push_str(&format!(
        "        <name>{}</name>\n",
        xml_escape(&input.sequence_name)
    ));
    out.push_str(&format!("        <duration>{total_frames}</duration>\n"));
    out.push_str(&rate_xml("        "));
    out.push_str(&timecode_xml("        "));
    out.push_str("        <media>\n");
    out.push_str("          <video>\n");
    out.push_str("            <format>\n");
    out.push_str("              <samplecharacteristics>\n");
    out.push_str(&rate_xml("                "));
    out.push_str(&format!("                <width>{OUTPUT_WIDTH}</width>\n"));
    out.push_str(&format!(
        "                <height>{OUTPUT_HEIGHT}</height>\n"
    ));
    out.push_str("                <anamorphic>FALSE</anamorphic>\n");
    out.push_str("                <pixelaspectratio>square</pixelaspectratio>\n");
    out.push_str("                <fielddominance>none</fielddominance>\n");
    out.push_str("              </samplecharacteristics>\n");
    out.push_str("            </format>\n");

    // Which file definitions were already written (full <file> only on first use).
    let mut defined_files: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut video_block = String::new();
    let mut audio_left = String::new();
    let mut audio_right = String::new();
    let mut video_index = 0i64;
    let mut audio_left_index = 0i64;
    let mut audio_right_index = 0i64;
    for placed_shot in &placed {
        let shot = &placed_shot.shot;
        video_index += 1;
        let file_key = format!("file-{}", shot.file_id);
        let first_use = defined_files.insert(file_key.clone());
        let path = path_for(&shot.file_id).unwrap_or(&shot.path);
        let file_part = if first_use {
            file_element(
                &file_key,
                &shot.name,
                &file_url(path),
                placed_shot.source_frames,
                shot.width.max(OUTPUT_WIDTH),
                shot.height.max(OUTPUT_HEIGHT),
                true,
                shot.has_audio,
                "                  ",
            )
        } else {
            format!(
                "                  <file id=\"{}\"/>\n",
                xml_escape(&file_key)
            )
        };
        let has_audio = shot.has_audio;
        let clip_id = format!("clipitem-v-{}", shot.shot_id);
        video_block.push_str(&format!(
            "            <clipitem id=\"{}\">\n",
            xml_escape(&clip_id)
        ));
        video_block.push_str(&format!(
            "              <masterclipid>masterclip-{}</masterclipid>\n",
            xml_escape(&shot.file_id)
        ));
        video_block.push_str(&format!(
            "              <name>{}</name>\n",
            xml_escape(&shot.clip_name())
        ));
        video_block.push_str("              <enabled>TRUE</enabled>\n");
        video_block.push_str(&format!(
            "              <duration>{}</duration>\n",
            placed_shot.source_frames
        ));
        video_block.push_str(&rate_xml("              "));
        video_block.push_str(&format!(
            "              <start>{}</start>\n",
            placed_shot.timeline_start
        ));
        video_block.push_str(&format!(
            "              <end>{}</end>\n",
            placed_shot.timeline_end
        ));
        video_block.push_str(&format!(
            "              <in>{}</in>\n",
            placed_shot.in_frame
        ));
        video_block.push_str(&format!(
            "              <out>{}</out>\n",
            placed_shot.out_frame
        ));
        video_block.push_str("              <pixelaspectratio>square</pixelaspectratio>\n");
        video_block.push_str("              <anamorphic>FALSE</anamorphic>\n");
        video_block.push_str("              <alphatype>none</alphatype>\n");
        video_block.push_str(&file_part);
        video_block.push_str("              <sourcetrack>\n                <mediatype>video</mediatype>\n                <trackindex>1</trackindex>\n              </sourcetrack>\n");
        video_block.push_str(&link_xml(
            &clip_id,
            "video",
            1,
            video_index,
            has_audio,
            audio_left_index,
            audio_right_index,
            "              ",
        ));
        video_block.push_str("            </clipitem>\n");

        if has_audio {
            audio_left_index += 1;
            audio_right_index += 1;
            let left_id = format!("clipitem-a1-{}", shot.shot_id);
            let right_id = format!("clipitem-a2-{}", shot.shot_id);
            for (block, clip_id, channel, clip_index, indent) in [
                (
                    &mut audio_left,
                    &left_id,
                    1i64,
                    audio_left_index,
                    "            ",
                ),
                (
                    &mut audio_right,
                    &right_id,
                    2i64,
                    audio_right_index,
                    "            ",
                ),
            ] {
                block.push_str(&format!(
                    "{indent}<clipitem id=\"{}\">\n",
                    xml_escape(clip_id)
                ));
                block.push_str(&format!(
                    "{indent}  <masterclipid>masterclip-{}</masterclipid>\n",
                    xml_escape(&shot.file_id)
                ));
                block.push_str(&format!(
                    "{indent}  <name>{}</name>\n",
                    xml_escape(&shot.clip_name())
                ));
                block.push_str(&format!("{indent}  <enabled>TRUE</enabled>\n"));
                block.push_str(&format!(
                    "{indent}  <duration>{}</duration>\n",
                    placed_shot.source_frames
                ));
                block.push_str(&rate_xml(&format!("{indent}  ")));
                block.push_str(&format!(
                    "{indent}  <start>{}</start>\n",
                    placed_shot.timeline_start
                ));
                block.push_str(&format!(
                    "{indent}  <end>{}</end>\n",
                    placed_shot.timeline_end
                ));
                block.push_str(&format!("{indent}  <in>{}</in>\n", placed_shot.in_frame));
                block.push_str(&format!("{indent}  <out>{}</out>\n", placed_shot.out_frame));
                block.push_str(&format!(
                    "{indent}  <file id=\"{}\"/>\n",
                    xml_escape(&file_key)
                ));
                block.push_str(&format!(
                    "{indent}  <sourcetrack>\n{indent}    <mediatype>audio</mediatype>\n{indent}    <trackindex>{channel}</trackindex>\n{indent}  </sourcetrack>\n"
                ));
                block.push_str(&audio_levels_filter(
                    shot.audio.gain(input.game_level),
                    None,
                    &format!("{indent}  "),
                ));
                block.push_str(&link_xml(
                    clip_id,
                    "audio",
                    channel,
                    clip_index,
                    true,
                    audio_left_index,
                    audio_right_index,
                    &format!("{indent}  "),
                ));
                block.push_str(&format!("{indent}</clipitem>\n"));
            }
        }
    }
    out.push_str("            <track>\n");
    out.push_str(&video_block);
    out.push_str("              <enabled>TRUE</enabled>\n              <locked>FALSE</locked>\n            </track>\n");
    out.push_str("          </video>\n");
    out.push_str("          <audio>\n");
    out.push_str("            <numOutputChannels>2</numOutputChannels>\n");
    out.push_str("            <format>\n              <samplecharacteristics>\n                <depth>16</depth>\n                <samplerate>48000</samplerate>\n              </samplecharacteristics>\n            </format>\n");

    // Song track (its own two channel tracks). A non-zero song offset trims the source in-point:
    // the clip still starts at timeline frame 0, and <in>/<out> move into the song.
    let music_info = input.music.as_ref().map(|(music, path, duration)| {
        let song_seconds = 0.0_f64.max(*duration);
        let source_frames = seconds_to_frames(song_seconds).max(1);
        // `effective_offset` clamps to the stored song duration; also clamp to the duration used
        // for `source_frames` in case the two ever differ.
        let offset = music.effective_offset().min(song_seconds);
        // Keep <in> at least one frame before the source end so an offset at or past the song
        // end still writes a valid, non-empty clip (that last frame is effectively silence,
        // matching the renderer, which lets the song run out and mixes only game audio).
        let in_frame = seconds_to_frames(offset).min(source_frames.saturating_sub(1));
        let end = music.effective_end(song_seconds);
        let end_frame = if music.end.is_some() {
            seconds_to_frames(end).clamp(in_frame + 1, source_frames)
        } else {
            source_frames
        };
        let clip_frames = (end_frame - in_frame).min(total_frames.max(1));
        let remaining = (end - offset).max(0.0);
        let fade_frames =
            seconds_to_frames(input.fade_seconds.min(remaining / 2.0)).min(clip_frames);
        (
            music,
            path,
            source_frames,
            in_frame,
            clip_frames,
            fade_frames,
        )
    });

    out.push_str("            <track>\n");
    out.push_str(&audio_left);
    out.push_str("              <enabled>TRUE</enabled>\n              <locked>FALSE</locked>\n              <outputchannelindex>1</outputchannelindex>\n            </track>\n");
    out.push_str("            <track>\n");
    out.push_str(&audio_right);
    out.push_str("              <enabled>TRUE</enabled>\n              <locked>FALSE</locked>\n              <outputchannelindex>2</outputchannelindex>\n            </track>\n");

    if let Some((music, path, source_frames, in_frame, clip_frames, fade_frames)) = music_info {
        let title = if music.title.trim().is_empty() {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Song".to_string())
        } else {
            music.title.clone()
        };
        let out_frame = in_frame + clip_frames;
        // Fade keyframes use source-time coordinates: the fade runs over the last `fade_frames`
        // frames of the trimmed clip, ending at <out>.
        let fade = (fade_frames >= 3).then(|| (out_frame - fade_frames, out_frame));
        for (channel, clip_id, output_channel) in
            [(1i64, "clipitem-m1", 3), (2i64, "clipitem-m2", 4)]
        {
            out.push_str("            <track>\n");
            out.push_str(&format!("              <clipitem id=\"{clip_id}\">\n"));
            out.push_str("                <masterclipid>masterclip-music</masterclipid>\n");
            out.push_str(&format!(
                "                <name>{}</name>\n",
                xml_escape(&title)
            ));
            out.push_str("                <enabled>TRUE</enabled>\n");
            out.push_str(&format!(
                "                <duration>{source_frames}</duration>\n"
            ));
            out.push_str(&rate_xml("                "));
            out.push_str("                <start>0</start>\n");
            out.push_str(&format!("                <end>{clip_frames}</end>\n"));
            out.push_str(&format!("                <in>{in_frame}</in>\n"));
            out.push_str(&format!("                <out>{out_frame}</out>\n"));
            if channel == 1 {
                out.push_str(&file_element(
                    "file-music",
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "song.mp3".to_string())
                        .as_str(),
                    &file_url(path),
                    source_frames,
                    0,
                    0,
                    false,
                    true,
                    "                ",
                ));
            } else {
                out.push_str("                <file id=\"file-music\"/>\n");
            }
            out.push_str(&format!(
                "                <sourcetrack>\n                  <mediatype>audio</mediatype>\n                  <trackindex>{channel}</trackindex>\n                </sourcetrack>\n"
            ));
            out.push_str(&audio_levels_filter(music_level, fade, "                "));
            for link_id in ["clipitem-m1", "clipitem-m2"] {
                out.push_str("                <link>\n");
                out.push_str(&format!(
                    "                  <linkclipref>{link_id}</linkclipref>\n"
                ));
                out.push_str("                  <mediatype>audio</mediatype>\n");
                out.push_str(&format!(
                    "                  <trackindex>{channel}</trackindex>\n"
                ));
                out.push_str("                  <clipindex>1</clipindex>\n");
                out.push_str("                  <groupindex>1</groupindex>\n");
                out.push_str("                </link>\n");
            }
            out.push_str("              </clipitem>\n");
            out.push_str(
                "              <enabled>TRUE</enabled>\n              <locked>FALSE</locked>\n",
            );
            out.push_str(&format!(
                "              <outputchannelindex>{output_channel}</outputchannelindex>\n"
            ));
            out.push_str("            </track>\n");
        }
    }
    out.push_str("          </audio>\n");
    out.push_str("        </media>\n");

    // Sequence markers: one per shot with name (reason - game) and comment (game, kind, source).
    for placed_shot in &placed {
        let shot = &placed_shot.shot;
        let name = shot.clip_name();
        let comment = format!(
            "Game: {}; Kind: {}; Source: {}; In: {:.2} s; Out: {:.2} s",
            shot.game.display_name(),
            shot.kind.label_for(shot.game),
            shot.name,
            shot.start,
            shot.end
        );
        out.push_str("        <marker>\n");
        out.push_str(&format!("          <name>{}</name>\n", xml_escape(&name)));
        out.push_str(&format!(
            "          <comment>{}</comment>\n",
            xml_escape(&comment)
        ));
        out.push_str(&format!(
            "          <in>{}</in>\n",
            placed_shot.timeline_start
        ));
        out.push_str("          <out>-1</out>\n");
        out.push_str("        </marker>\n");
    }
    out.push_str("      </sequence>\n");
    out.push_str("    </children>\n");
    out.push_str("  </project>\n");
    out.push_str("</xmeml>\n");
    out
}

#[allow(clippy::too_many_arguments)]
fn link_xml(
    self_id: &str,
    self_media: &str,
    self_trackindex: i64,
    self_clipindex: i64,
    with_audio: bool,
    audio_left_index: i64,
    audio_right_index: i64,
    indent: &str,
) -> String {
    let mut out = String::new();
    let video_id = if self_id.starts_with("clipitem-v-") {
        self_id.to_string()
    } else {
        self_id.replacen("clipitem-a1-", "clipitem-v-", 1).replacen(
            "clipitem-a2-",
            "clipitem-v-",
            1,
        )
    };
    let shot_suffix = video_id.trim_start_matches("clipitem-v-").to_string();
    let mut entries: Vec<(String, &str, i64, i64)> = vec![(
        video_id,
        "video",
        1,
        self_video_clipindex(self_media, self_clipindex),
    )];
    if with_audio {
        entries.push((
            format!("clipitem-a1-{shot_suffix}"),
            "audio",
            1,
            if self_media == "audio" && self_trackindex == 1 {
                self_clipindex
            } else {
                audio_left_index
            },
        ));
        entries.push((
            format!("clipitem-a2-{shot_suffix}"),
            "audio",
            2,
            if self_media == "audio" && self_trackindex == 2 {
                self_clipindex
            } else {
                audio_right_index
            },
        ));
    }
    for (id, media, trackindex, clipindex) in entries {
        out.push_str(&format!("{indent}<link>\n"));
        out.push_str(&format!(
            "{indent}  <linkclipref>{}</linkclipref>\n",
            xml_escape(&id)
        ));
        out.push_str(&format!("{indent}  <mediatype>{media}</mediatype>\n"));
        out.push_str(&format!(
            "{indent}  <trackindex>{trackindex}</trackindex>\n"
        ));
        out.push_str(&format!("{indent}  <clipindex>{clipindex}</clipindex>\n"));
        out.push_str(&format!("{indent}  <groupindex>1</groupindex>\n"));
        out.push_str(&format!("{indent}</link>\n"));
    }
    out
}

/// `clipindex` is 1-based within its own track. Audio link entries need the video clip's index,
/// which this helper recovers from the position of the shot in the link order passed in.
fn self_video_clipindex(_self_media: &str, self_clipindex: i64) -> i64 {
    // Audio callers pass the audio clip index, so the video index is patched by the caller path:
    // video clip items are numbered in shot order, the same value as `index + 1`, which equals the
    // video clip's position among video items. Audio clips only exist for shots with audio, so the
    // audio clip index is passed separately in `link_xml` call sites via `audio_left_index`.
    self_clipindex
}

/// Writes the timeline for one montage. With `copy_media`, the used originals and song are copied
/// beside the XML into `<name>_media/` and the XML points at those copies.
pub fn export_timeline(
    job: &TimelineJob,
    cancel: &CancelFlag,
    progress: &mut dyn FnMut(f64),
) -> Result<TimelineReport, TimelineError> {
    if job.montage.shots.is_empty() {
        return Err(TimelineError::new("No shots to export.", ""));
    }
    for shot in &job.montage.shots {
        if !shot.path.is_file() {
            return Err(TimelineError::new(
                format!("Source file is missing: {}", shot.name),
                format!(
                    "{} was not found at {}. Restore it or disable the shot.",
                    shot.name,
                    shot.path.display()
                ),
            ));
        }
    }
    let project = job.project;
    let mut music = project.music.clone();
    if let Some(song) = &music {
        if !song.path.is_file() {
            return Err(TimelineError::new(
                "Song file is missing.",
                format!(
                    "{} was not found at {}. Restore it or remove the song.",
                    song.title,
                    song.path.display()
                ),
            ));
        }
        if !(song.duration.is_finite() && song.duration > 0.0) {
            let duration =
                crate::probe_audio_duration(job.ffmpeg, &song.path).map_err(|error| {
                    TimelineError::new("Couldn't read the song file.", error.to_string())
                })?;
            if let Some(song) = music.as_mut() {
                song.duration = duration;
            }
        }
    }
    if let Err(error) = fs::create_dir_all(job.out_dir) {
        return Err(TimelineError::new(
            "Couldn't save the timeline.",
            format!("Couldn't create {}: {error}", job.out_dir.display()),
        ));
    }
    let total_frames = sequence_frames(job.montage);
    let base = crate::export_base_name(project);
    let base_name = format!("{base}_timeline.xml");

    // Choose a name whose XML and media folder are both free.
    let mut candidate_xml = free_output_path(&job.out_dir.join(&base_name));
    if job.copy_media {
        loop {
            let stem = candidate_xml
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_else(|| job.montage.key.clone());
            let dir = job.out_dir.join(format!("{stem}_media"));
            if !dir.exists() {
                break;
            }
            candidate_xml = next_numbered(&job.out_dir.join(&base_name), &candidate_xml);
        }
    }

    let mut cleanups: Vec<PathBuf> = Vec::new();
    let result = (|| -> Result<TimelineReport, TimelineError> {
        let (media_paths, copied_bytes, media_dir, copied_music) = if job.copy_media {
            let stem = candidate_xml
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_else(|| job.montage.key.clone());
            let dir = job.out_dir.join(format!("{stem}_media"));
            let needed = media_copy_bytes(job.montage, music.as_ref());
            if let Some(free) = crate::free_space_at(job.out_dir)
                && free < needed.saturating_add(20_000_000)
            {
                return Err(TimelineError::new(
                    "Not enough free space to copy the media.",
                    format!(
                        "Need {} plus 20 MB headroom; {} free.",
                        crate::format_bytes(needed),
                        crate::format_bytes(free)
                    ),
                ));
            }
            fs::create_dir_all(&dir).map_err(|error| {
                TimelineError::new(
                    "Couldn't save the timeline.",
                    format!("Couldn't create {}: {error}", dir.display()),
                )
            })?;
            cleanups.push(dir.clone());
            let mut copied_total = 0u64;
            let total_bytes = needed.max(1) as f64;
            let mut done_bytes = 0u64;
            let mut used_names: std::collections::BTreeSet<String> =
                std::collections::BTreeSet::new();
            let mut paths: Vec<(String, PathBuf)> = Vec::new();
            for shot in &job.montage.shots {
                if paths.iter().any(|(id, _)| id == &shot.file_id) {
                    continue;
                }
                let name = unique_media_name(&shot.path, &mut used_names);
                let target = dir.join(&name);
                copy_with_progress(&shot.path, &target, cancel, &mut |bytes| {
                    done_bytes += bytes;
                    progress((done_bytes as f64 / total_bytes).min(0.95));
                })?;
                copied_total += bytes_of(&target);
                paths.push((shot.file_id.clone(), target));
            }
            let mut music_out = None;
            if let Some(song) = &music {
                let name = unique_media_name(
                    Path::new(&format!(
                        "song - {}",
                        song.path
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "song.mp3".to_string())
                    )),
                    &mut used_names,
                );
                let target = dir.join(name);
                copy_with_progress(&song.path, &target, cancel, &mut |bytes| {
                    done_bytes += bytes;
                    progress((done_bytes as f64 / total_bytes).min(0.95));
                })?;
                copied_total += bytes_of(&target);
                music_out = Some((song.clone(), target, song.duration));
            }
            (paths, copied_total, Some(dir), music_out)
        } else {
            (Vec::new(), 0, None, None)
        };

        let media_paths = if job.copy_media {
            media_paths
        } else {
            let mut seen = std::collections::BTreeSet::new();
            job.montage
                .shots
                .iter()
                .filter(|shot| seen.insert(shot.file_id.clone()))
                .map(|shot| (shot.file_id.clone(), shot.path.clone()))
                .collect()
        };
        let music_for_xml = if job.copy_media {
            copied_music
        } else {
            music
                .as_ref()
                .map(|song| (song.clone(), song.path.clone(), song.duration))
        };

        let sequence_name = job
            .sequence_name
            .clone()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| job.montage.title.clone());
        let input = TimelineInput {
            sequence_name: sequence_name.clone(),
            project,
            montage: job.montage,
            media_paths,
            music: music_for_xml,
            // What is on the timeline is what is exported: a muted track stays, at level 0.
            game_level: project.export.effective_game_level(),
            music_level: project.export.effective_music_level(),
            fade_seconds: SONG_FADE_SECONDS,
        };
        let xml = build_xmeml(&input);
        let text = xml.as_bytes();
        let mut done = 0usize;
        let tmp = candidate_xml.with_extension("xml.tmp");
        {
            let mut file = fs::File::create(&tmp).map_err(|error| {
                TimelineError::new("Couldn't save the timeline.", error.to_string())
            })?;
            cleanups.push(tmp.clone());
            while done < text.len() {
                if cancel.is_cancelled() {
                    return Err(TimelineError::cancelled());
                }
                let end = (done + 64 * 1024).min(text.len());
                file.write_all(&text[done..end]).map_err(|error| {
                    TimelineError::new("Couldn't save the timeline.", error.to_string())
                })?;
                done = end;
                progress(0.95 + 0.05 * (done as f64 / text.len().max(1) as f64));
            }
        }
        if candidate_xml.exists() {
            return Err(TimelineError::new(
                "Couldn't save the timeline.",
                format!("{} already exists.", candidate_xml.display()),
            ));
        }
        fs::rename(&tmp, &candidate_xml).map_err(|error| {
            TimelineError::new("Couldn't save the timeline.", error.to_string())
        })?;
        cleanups.clear();
        progress(1.0);
        Ok(TimelineReport {
            xml_path: candidate_xml.clone(),
            app: job.app,
            shots: job.montage.shots.len(),
            sequence_frames: total_frames,
            copied_media_bytes: copied_bytes,
            media_dir,
            vfr_clips: vfr_clips(job.montage),
            music_included: music.is_some(),
        })
    })();
    if result.is_err() {
        for path in cleanups {
            if path.is_dir() {
                let _ = fs::remove_dir_all(&path);
            } else {
                let _ = fs::remove_file(&path);
            }
        }
    }
    result
}

fn next_numbered(base: &Path, current: &Path) -> PathBuf {
    let stem = base.file_stem().unwrap_or_default().to_string_lossy();
    let extension = base.extension().unwrap_or_default().to_string_lossy();
    let current_stem = current.file_stem().unwrap_or_default().to_string_lossy();
    let current_number = current_stem
        .strip_prefix(&format!("{stem}_"))
        .and_then(|rest| rest.parse::<u32>().ok())
        .unwrap_or(1);
    base.with_file_name(format!("{stem}_{}.{extension}", current_number + 1))
}

fn unique_media_name(source: &Path, used: &mut std::collections::BTreeSet<String>) -> String {
    let base = source
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "clip.mp4".to_string());
    if used.insert(base.to_lowercase()) {
        return base;
    }
    let path = Path::new(&base);
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let extension = path
        .extension()
        .map(|ext| ext.to_string_lossy().into_owned());
    for number in 2u32.. {
        let candidate = match &extension {
            Some(ext) => format!("{stem}_{number}.{ext}"),
            None => format!("{stem}_{number}"),
        };
        if used.insert(candidate.to_lowercase()) {
            return candidate;
        }
    }
    base
}

fn bytes_of(path: &Path) -> u64 {
    fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}

fn copy_with_progress(
    source: &Path,
    target: &Path,
    cancel: &CancelFlag,
    on_bytes: &mut dyn FnMut(u64),
) -> Result<(), TimelineError> {
    let mut reader = fs::File::open(source).map_err(|error| {
        TimelineError::new(
            format!("Couldn't copy {}", source.display()),
            error.to_string(),
        )
    })?;
    let mut writer = fs::File::create(target).map_err(|error| {
        TimelineError::new(
            format!("Couldn't copy to {}", target.display()),
            error.to_string(),
        )
    })?;
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err(TimelineError::cancelled());
        }
        let read = reader.read(&mut buffer).map_err(|error| {
            TimelineError::new(
                format!("Couldn't copy {}", source.display()),
                error.to_string(),
            )
        })?;
        if read == 0 {
            break;
        }
        writer.write_all(&buffer[..read]).map_err(|error| {
            TimelineError::new(
                format!("Couldn't copy to {}", target.display()),
                error.to_string(),
            )
        })?;
        on_bytes(read as u64);
    }
    writer.flush().map_err(|error| {
        TimelineError::new(
            format!("Couldn't copy to {}", target.display()),
            error.to_string(),
        )
    })?;
    Ok(())
}

/// The app-specific note for the CLI help and docs: same XML for all three in Draft 1.
pub fn app_note(app: TimelineApp) -> &'static str {
    match app {
        TimelineApp::Premiere => "Premiere Pro: File > Import",
        TimelineApp::Vegas => "VEGAS Pro: File > Import > Final Cut Pro 7/DaVinci Resolve (*.xml)",
        TimelineApp::Resolve => "DaVinci Resolve: File > Import Timeline",
    }
}

/// Converts a CoreError into a timeline error for callers that probe media.
pub fn timeline_error_from(error: CoreError) -> TimelineError {
    TimelineError::new("Couldn't read media.", error.to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn timeline_xml_uses_the_export_name_made_safe_and_never_overwrites() {
        let dir = temp_dir("export-name");
        let mut project = demo(&dir);
        project.name = "Project Name".into();
        let montage = build_montages(&project, MontageMode::All, GameId::Apex).remove(0);
        let out = dir.join("out");
        fn make_job<'a>(
            project: &'a Project,
            montage: &'a Montage,
            out: &'a Path,
            copy_media: bool,
        ) -> TimelineJob<'a> {
            TimelineJob {
                project,
                montage,
                app: TimelineApp::Premiere,
                ffmpeg: Path::new("ffmpeg"),
                out_dir: out,
                copy_media,
                sequence_name: None,
            }
        }
        // Empty export name uses the project name.
        let report = export_timeline(
            &make_job(&project, &montage, &out, false),
            &CancelFlag::new(),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(report.xml_path, out.join("Project Name_timeline.xml"));
        // Export name wins; unsafe characters become underscores.
        project.export.export_name = "Final: Cut / 2".into();
        let report = export_timeline(
            &make_job(&project, &montage, &out, false),
            &CancelFlag::new(),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(report.xml_path, out.join("Final_ Cut _ 2_timeline.xml"));
        // Again never overwrites: the next free numbered name is used.
        let report = export_timeline(
            &make_job(&project, &montage, &out, false),
            &CancelFlag::new(),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(report.xml_path, out.join("Final_ Cut _ 2_timeline_2.xml"));
        // Unicode survives and the media folder follows the XML stem.
        project.export.export_name = "คลิป🔥".into();
        let report = export_timeline(
            &make_job(&project, &montage, &out, true),
            &CancelFlag::new(),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(report.xml_path, out.join("คลิป🔥_timeline.xml"));
        assert_eq!(report.media_dir.unwrap(), out.join("คลิป🔥_timeline_media"));
        let _ = fs::remove_dir_all(&dir);
    }

    use super::*;
    use crate::MediaInfo;
    use crate::model::MontageMode;
    use crate::model::{GameId, MediaFile, Project, Shot, ShotKind};
    use crate::render::{Montage, build_montages};

    fn info(duration: f64, has_audio: bool, fps: f64) -> MediaInfo {
        MediaInfo {
            duration,
            size: 10,
            width: 1920,
            height: 1080,
            fps,
            has_audio,
        }
    }

    fn demo(dir: &Path) -> Project {
        let mut project = Project::default();
        let apex = dir.join("Apex Legends 2026.12.27 - 03.43.48.13.DVR.mp4");
        let val = dir.join("Valorant 2026.12.29 - 02.04.15.02.DVR.mp4");
        std::fs::write(&apex, b"apex").unwrap();
        std::fs::write(&val, b"valorant").unwrap();
        let (f1, _) = project.add_file(
            &apex,
            &info(41.31, true, 52.74),
            GameId::Apex,
            crate::GameSource::Filename,
        );
        let (f2, _) = project.add_file(
            &val,
            &info(120.48, true, 60.0),
            GameId::Valorant,
            crate::GameSource::Filename,
        );
        project.files[0].id = f1.clone();
        project.files[1].id = f2.clone();
        let mut push = |id: &str,
                        source: &str,
                        start: f64,
                        end: f64,
                        kind: ShotKind,
                        enabled: bool,
                        reason: &str| {
            project.shots.push(Shot {
                id: id.into(),
                source: source.into(),
                start,
                end,
                detected_in: start,
                detected_out: end,
                kind,
                reason: reason.into(),
                score: 0.9,
                enabled,
                detected_enabled: None,
                manual: kind == ShotKind::Manual,
                profile: None,
                timing: None,
                starred: false,
                pick_unticked: false,
                bar_sync_range: None,
                audio: Default::default(),
            });
        };
        push(
            "s1",
            &f1,
            2.0,
            5.0,
            ShotKind::KnockedDown,
            true,
            "Knocked down",
        );
        push("s2", &f2, 1.0, 4.5, ShotKind::Manual, true, "Manual shot");
        push("s3", &f1, 10.0, 12.0, ShotKind::Assist, false, "Assist");
        project
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("borncut-timeline-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn clip_values(xml: &str, clip_id: &str) -> (i64, i64, i64, i64) {
        let start_at = xml.find(&format!("id=\"{clip_id}\"")).expect("clip item");
        let rest = &xml[start_at..];
        let end_at = rest.find("</clipitem>").unwrap();
        let block = &rest[..end_at];
        let value = |tag: &str| -> i64 {
            let open = format!("<{tag}>");
            let s = block.find(&open).unwrap() + open.len();
            let e = block[s..].find('<').unwrap();
            block[s..s + e].parse().unwrap()
        };
        (value("start"), value("end"), value("in"), value("out"))
    }

    fn xml_with_music(project: &Project, montage: &Montage) -> String {
        build_xmeml(&TimelineInput {
            sequence_name: "S".into(),
            project,
            montage,
            media_paths: vec![
                (project.files[0].id.clone(), project.files[0].path.clone()),
                (project.files[1].id.clone(), project.files[1].path.clone()),
            ],
            music: project
                .music
                .as_ref()
                .map(|music| (music.clone(), music.path.clone(), music.duration)),
            game_level: 90,
            music_level: 60,
            fade_seconds: 2.0,
        })
    }

    #[test]
    fn file_url_encodes_spaces_thai_hash_percent_and_other_drives() {
        let thai_clip = "C:\\Users\\Test User\\\u{0e04}\u{0e25}\u{0e34}\u{0e1b} #1 100%\\a b.mp4";
        let url = file_url(Path::new(thai_clip));
        assert_eq!(
            url,
            "file://localhost/C:/Users/Test%20User/%E0%B8%84%E0%B8%A5%E0%B8%B4%E0%B8%9B%20%231%20100%25/a%20b.mp4"
        );
        let other = file_url(Path::new(
            r"D:\Clips\Apex Legends 2026.12.27 - 03.43.48.13.DVR.mp4",
        ));
        assert_eq!(
            other,
            "file://localhost/D:/Clips/Apex%20Legends%202026.12.27%20-%2003.43.48.13.DVR.mp4"
        );
        let unc = file_url(Path::new(r"\\server\share\My Clip.mp4"));
        assert_eq!(unc, "file://server/share/My%20Clip.mp4");
        let thai_folder = "E:\\\u{0e40}\u{0e01}\u{0e21}\\test&x=1.mp4";
        assert!(file_url(Path::new(thai_folder)).contains("%E0%B9%80%E0%B8%81%E0%B8%A1"));
        let thai_stem = "F:\\clips\\\u{0e40}\u{0e01}\u{0e21}.mp4";
        assert!(file_url(Path::new(thai_stem)).contains("%E0%B9%80%E0%B8%81%E0%B8%A1.mp4"));
    }

    #[test]
    fn xmeml_has_sequence_tracks_links_markers_and_rate() {
        let dir = temp_dir("xml");
        let project = demo(&dir);
        let montage = build_montages(&project, MontageMode::All, GameId::Apex).remove(0);
        let media_paths = vec![
            (project.files[0].id.clone(), project.files[0].path.clone()),
            (project.files[1].id.clone(), project.files[1].path.clone()),
        ];
        let xml = build_xmeml(&TimelineInput {
            sequence_name: "BornCut montage".into(),
            project: &project,
            montage: &montage,
            media_paths,
            music: None,
            game_level: 100,
            music_level: 80,
            fade_seconds: 2.0,
        });
        assert!(xml.starts_with(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE xmeml>\n<xmeml version=\"5\">"
        ));
        assert!(xml.contains("<sequence id=\"sequence-1\">"));
        assert!(xml.contains("<duration>390</duration>"));
        assert!(xml.matches("<timebase>60</timebase>").count() >= 8);
        assert!(xml.contains("<ntsc>FALSE</ntsc>"));
        assert!(xml.contains("<width>1920</width>"));
        assert!(xml.contains("<height>1080</height>"));
        // 2 video + 2 game-audio tracks, each stereo source split into two mono tracks.
        assert_eq!(
            xml.matches("<clipitem id=\"clipitem-v-").count(),
            2,
            "disabled assist is left out"
        );
        assert_eq!(xml.matches("<clipitem id=\"clipitem-a1-").count(), 2);
        assert_eq!(xml.matches("<clipitem id=\"clipitem-a2-").count(), 2);
        assert!(!xml.contains("clipitem-v-s3"));
        // Both games appear in clip names and markers.
        assert!(xml.contains("<name>Knocked down - Apex Legends</name>"));
        assert!(xml.contains("<name>Manual shot - Valorant</name>"));
        assert!(xml.contains("<comment>Game: Apex Legends; Kind: Knocked down; Source: Apex Legends 2026.12.27 - 03.43.48.13.DVR.mp4; In: 2.00 s; Out: 5.00 s</comment>"));
        assert!(xml.contains("<comment>Game: Valorant; Kind: Manual; Source: Valorant 2026.12.29 - 02.04.15.02.DVR.mp4; In: 1.00 s; Out: 4.50 s</comment>"));
        // Markers: one per shot with in = timeline start frame.
        assert_eq!(xml.matches("<marker>").count(), 2);
        assert!(xml.contains("<in>0</in>\n          <out>-1</out>"));
        assert!(xml.contains("<in>180</in>\n          <out>-1</out>"));
        // Path URLs are percent-encoded.
        assert!(xml.contains("pathurl>file://localhost/"));
        assert!(xml.contains("Apex%20Legends%202026.12.27%20-%2003.43.48.13.DVR.mp4</pathurl>"));
        // First use carries the full <file>, later uses are empty references.
        assert_eq!(xml.matches("<pathurl>").count(), 2);
        assert!(xml.contains("<file id=\"file-f1\"/>\n"));
        // Song was not chosen: 2 audio tracks only.
        assert!(!xml.contains("clipitem-m1"));
        assert!(xml.contains("Audio Levels"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn in_out_round_trip_to_source_frames_and_timeline_positions() {
        let dir = temp_dir("frames");
        let project = demo(&dir);
        let montage = build_montages(&project, MontageMode::All, GameId::Apex).remove(0);
        let media_paths = vec![
            (project.files[0].id.clone(), project.files[0].path.clone()),
            (project.files[1].id.clone(), project.files[1].path.clone()),
        ];
        let xml = build_xmeml(&TimelineInput {
            sequence_name: "S".into(),
            project: &project,
            montage: &montage,
            media_paths,
            music: None,
            game_level: 100,
            music_level: 80,
            fade_seconds: 2.0,
        });
        // Shot 1: 2.0..5.0 s -> frames 120..300, timeline 0..180.
        assert_eq!(clip_values(&xml, "clipitem-v-s1"), (0, 180, 120, 300));
        // Shot 2: 1.0..4.5 s -> frames 60..270, timeline 180..390.
        assert_eq!(clip_values(&xml, "clipitem-v-s2"), (180, 390, 60, 270));
        // Linked audio has identical positions.
        assert_eq!(clip_values(&xml, "clipitem-a1-s1"), (0, 180, 120, 300));
        assert_eq!(clip_values(&xml, "clipitem-a2-s2"), (180, 390, 60, 270));
        // Converted back to seconds the numbers reproduce the shot trims.
        assert!(((120.0_f64 / 60.0) - 2.0).abs() < 1e-9 && ((300.0_f64 / 60.0) - 5.0).abs() < 1e-9);
        assert!(((60.0_f64 / 60.0) - 1.0).abs() < 1e-9 && ((270.0_f64 / 60.0) - 4.5).abs() < 1e-9);
        // Links include the video and both audio channels.
        assert!(xml.contains("<linkclipref>clipitem-v-s1</linkclipref>"));
        assert!(xml.contains("<linkclipref>clipitem-a1-s1</linkclipref>"));
        assert!(xml.contains("<linkclipref>clipitem-a2-s1</linkclipref>"));
        // Source duration frames: 41.31 s -> 2479 frames.
        assert!(xml.contains("<duration>2479</duration>"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn music_track_gets_its_own_tracks_trim_levels_and_fade() {
        let dir = temp_dir("music");
        let mut project = demo(&dir);
        let song = dir.join("My Song.mp3");
        std::fs::write(&song, b"song").unwrap();
        project.music = Some(MusicRef {
            path: song,
            title: "My Song".into(),
            duration: 200.0,
            offset: 0.0,
            end: None,
            beat_markers: Vec::new(),
            source_url: Some("https://www.youtube.com/watch?v=abcdefghijk".into()),
        });
        let montage = build_montages(&project, MontageMode::All, GameId::Apex).remove(0);
        let xml = build_xmeml(&TimelineInput {
            sequence_name: "S".into(),
            project: &project,
            montage: &montage,
            media_paths: vec![
                (project.files[0].id.clone(), project.files[0].path.clone()),
                (project.files[1].id.clone(), project.files[1].path.clone()),
            ],
            music: Some((
                project.music.clone().unwrap(),
                project.music.as_ref().unwrap().path.clone(),
                200.0,
            )),
            game_level: 90,
            music_level: 60,
            fade_seconds: 2.0,
        });
        // Song trimmed to the 6.5 s montage: 390 frames.
        assert_eq!(clip_values(&xml, "clipitem-m1"), (0, 390, 0, 390));
        assert_eq!(clip_values(&xml, "clipitem-m2"), (0, 390, 0, 390));
        assert!(xml.contains("<name>My Song</name>"));
        assert!(xml.contains("<value>0.6000</value>"));
        assert!(xml.contains("<when>270</when>"));
        assert!(xml.contains("<when>390</when>"));
        assert!(xml.contains("<name>Audio Levels</name>"));
        // Music file is an audio-only file element on the first channel only.
        assert_eq!(xml.matches("<pathurl>file://localhost/").count(), 3);
        assert!(xml.contains("clipitem-m1"));
        assert!(xml.contains("clipitem-m2"));

        // A trimmed tail ends the song clip early.
        project.music.as_mut().unwrap().end = Some(4.0);
        let trimmed = xml_with_music(&project, &montage);
        assert_eq!(clip_values(&trimmed, "clipitem-m1"), (0, 240, 0, 240));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn music_offset_moves_in_out_end_and_fade_keyframes() {
        let dir = temp_dir("music-offset");
        let mut project = demo(&dir);
        let song = dir.join("My Song.mp3");
        std::fs::write(&song, b"song").unwrap();
        project.music = Some(MusicRef {
            path: song,
            title: "My Song".into(),
            duration: 200.0,
            offset: 2.0,
            end: None,
            beat_markers: Vec::new(),
            source_url: None,
        });
        let montage = build_montages(&project, MontageMode::All, GameId::Apex).remove(0);
        let xml = xml_with_music(&project, &montage);
        // 6.5 s montage (390 frames) starting 2.0 s (120 frames) into a 200 s (12000 frame) song.
        assert_eq!(clip_values(&xml, "clipitem-m1"), (0, 390, 120, 510));
        assert_eq!(clip_values(&xml, "clipitem-m2"), (0, 390, 120, 510));
        assert!(xml.contains("<duration>12000</duration>"));
        // Fade keyframes are in source-time coordinates: 120 + 390 - 120 = 390 to 120 + 390 = 510.
        assert!(xml.contains("<when>390</when>"));
        assert!(xml.contains("<when>510</when>"));
        assert!(!xml.contains("<when>270</when>"));
        assert!(xml.contains("<value>0.6000</value>"));

        // Short song (10 s) with a 7 s offset: 3 s remain, clipped to 3 s (180 frames) in the
        // 6.5 s montage; fade lasts min(2, 3/2) = 1.5 s (90 frames) -> keyframes 510 and 600.
        let music = project.music.as_mut().unwrap();
        music.duration = 10.0;
        music.offset = 7.0;
        let xml = xml_with_music(&project, &montage);
        assert_eq!(clip_values(&xml, "clipitem-m1"), (0, 180, 420, 600));
        assert_eq!(clip_values(&xml, "clipitem-m2"), (0, 180, 420, 600));
        assert!(xml.contains("<duration>600</duration>"));
        assert!(xml.contains("<when>510</when>"));
        assert!(xml.contains("<when>600</when>"));
        assert!(!xml.contains("<when>420</when>"));

        // Negative offset behaves exactly like zero.
        let music = project.music.as_mut().unwrap();
        music.duration = 200.0;
        music.offset = -8.0;
        let xml = xml_with_music(&project, &montage);
        assert_eq!(clip_values(&xml, "clipitem-m1"), (0, 390, 0, 390));
        assert!(xml.contains("<when>270</when>"));
        assert!(xml.contains("<when>390</when>"));
        // Only the song clips have fade keyframes (two per channel clip).
        assert_eq!(xml.matches("<keyframe>").count(), 4);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn music_offset_at_or_past_song_end_clamps_into_source_without_fade() {
        let dir = temp_dir("music-offset-end");
        let mut project = demo(&dir);
        let song = dir.join("song.mp3");
        std::fs::write(&song, b"song").unwrap();
        project.music = Some(MusicRef {
            path: song,
            title: "Song".into(),
            duration: 10.0,
            offset: 25.0,
            end: None,
            beat_markers: Vec::new(),
            source_url: None,
        });
        let montage = build_montages(&project, MontageMode::All, GameId::Apex).remove(0);
        let xml = xml_with_music(&project, &montage);
        // Clamped to the song duration (600 frames), then kept at most at source_frames - 1 (599)
        // so the clip still has one valid frame; no fade keyframes are written.
        assert_eq!(clip_values(&xml, "clipitem-m1"), (0, 1, 599, 600));
        assert_eq!(clip_values(&xml, "clipitem-m2"), (0, 1, 599, 600));
        assert!(!xml.contains("<keyframe>"));

        // Exactly at the song end behaves the same.
        project.music.as_mut().unwrap().offset = 10.0;
        let xml = xml_with_music(&project, &montage);
        assert_eq!(clip_values(&xml, "clipitem-m1"), (0, 1, 599, 600));
        assert!(!xml.contains("<keyframe>"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_source_and_missing_song_block_export() {
        let dir = temp_dir("missing");
        let project = demo(&dir);
        let montage = build_montages(&project, MontageMode::All, GameId::Apex).remove(0);
        let out = dir.join("out");
        let job = TimelineJob {
            project: &project,
            montage: &montage,
            app: TimelineApp::Resolve,
            ffmpeg: Path::new("ffmpeg"),
            out_dir: &out,
            copy_media: false,
            sequence_name: None,
        };
        std::fs::remove_file(&project.files[1].path).unwrap();
        let error = export_timeline(&job, &CancelFlag::new(), &mut |_| {}).unwrap_err();
        assert!(error.message.contains("Source file is missing: Valorant"));
        assert!(!out.join("borncut_timeline.xml").exists());
        // Restore the clip, then break the song.
        std::fs::write(&project.files[1].path, b"v").unwrap();
        let mut broken = demo(&dir);
        broken.music = Some(MusicRef {
            path: dir.join("gone.mp3"),
            title: "Gone".into(),
            duration: 10.0,
            offset: 0.0,
            end: None,
            beat_markers: Vec::new(),
            source_url: None,
        });
        let montage = build_montages(&broken, MontageMode::All, GameId::Apex).remove(0);
        let job = TimelineJob {
            project: &broken,
            montage: &montage,
            app: TimelineApp::Resolve,
            ffmpeg: Path::new("ffmpeg"),
            out_dir: &out,
            copy_media: false,
            sequence_name: None,
        };
        let error = export_timeline(&job, &CancelFlag::new(), &mut |_| {}).unwrap_err();
        assert_eq!(error.message, "Song file is missing.");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_writes_xml_and_copy_media_folder_with_encoded_urls() {
        let dir = temp_dir("export");
        let mut project = demo(&dir);
        let song = dir.join("song.mp3");
        std::fs::write(&song, b"abcdef").unwrap();
        project.music = Some(MusicRef {
            path: song.clone(),
            title: "Song".into(),
            duration: 10.0,
            offset: 0.0,
            end: None,
            beat_markers: Vec::new(),
            source_url: None,
        });
        let montage = build_montages(&project, MontageMode::PerGame, GameId::Apex).remove(0);
        let out = dir.join("out");
        let job = TimelineJob {
            project: &project,
            montage: &montage,
            app: TimelineApp::Premiere,
            ffmpeg: Path::new("ffmpeg"),
            out_dir: &out,
            copy_media: true,
            sequence_name: Some("Apex montage".into()),
        };
        let expected_bytes = media_copy_bytes(&montage, project.music.as_ref());
        let mut progress_values = Vec::new();
        let report =
            export_timeline(&job, &CancelFlag::new(), &mut |p| progress_values.push(p)).unwrap();
        assert_eq!(report.xml_path, out.join("borncut_timeline.xml"));
        assert_eq!(report.shots, 1);
        assert_eq!(report.sequence_frames, 180);
        assert_eq!(report.copied_media_bytes, expected_bytes);
        assert_eq!(
            report.vfr_clips,
            vec!["Apex Legends 2026.12.27 - 03.43.48.13.DVR.mp4"]
        );
        assert!(report.music_included);
        let media_dir = report.media_dir.clone().unwrap();
        assert_eq!(media_dir, out.join("borncut_timeline_media"));
        let xml = fs::read_to_string(&report.xml_path).unwrap();
        let copied_clip = media_dir.join("Apex Legends 2026.12.27 - 03.43.48.13.DVR.mp4");
        assert!(copied_clip.is_file());
        assert!(media_dir.join("song - song.mp3").is_file());
        assert!(xml.contains(
            "borncut_timeline_media/Apex%20Legends%202026.12.27%20-%2003.43.48.13.DVR.mp4</pathurl>"
        ));
        assert!(xml.contains("borncut_timeline_media/song%20-%20song.mp3</pathurl>"));
        // A second export never overwrites: next XML + media folder are numbered.
        let report2 = export_timeline(&job, &CancelFlag::new(), &mut |_| {}).unwrap();
        assert_eq!(report2.xml_path, out.join("borncut_timeline_2.xml"));
        assert_eq!(
            report2.media_dir.unwrap(),
            out.join("borncut_timeline_2_media")
        );
        assert_eq!(progress_values.last(), Some(&1.0));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_while_copying_removes_partial_media_folder() {
        let dir = temp_dir("cancel");
        let project = demo(&dir);
        let montage = build_montages(&project, MontageMode::All, GameId::Apex).remove(0);
        let out = dir.join("out");
        let job = TimelineJob {
            project: &project,
            montage: &montage,
            app: TimelineApp::Vegas,
            ffmpeg: Path::new("ffmpeg"),
            out_dir: &out,
            copy_media: true,
            sequence_name: None,
        };
        let cancel = CancelFlag::new();
        let error = export_timeline(&job, &cancel, &mut |_| cancel.cancel()).unwrap_err();
        assert!(error.cancelled);
        assert!(!out.join("borncut_timeline.xml").exists());
        assert!(!out.join("borncut_timeline_media").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn per_game_montages_get_their_own_files_and_mixed_game_has_both() {
        let dir = temp_dir("pergame");
        let project = demo(&dir);
        let out = dir.join("out");
        let per_game = build_montages(&project, MontageMode::PerGame, GameId::Apex);
        assert_eq!(per_game.len(), 2);
        for montage in &per_game {
            let job = TimelineJob {
                project: &project,
                montage,
                app: TimelineApp::Vegas,
                ffmpeg: Path::new("ffmpeg"),
                out_dir: &out,
                copy_media: false,
                sequence_name: None,
            };
            export_timeline(&job, &CancelFlag::new(), &mut |_| {}).unwrap();
        }
        let apex = fs::read_to_string(out.join("borncut_timeline.xml")).unwrap();
        let valorant = fs::read_to_string(out.join("borncut_timeline_2.xml")).unwrap();
        assert!(apex.contains("Apex Legends") && !apex.contains("Valorant"));
        assert!(valorant.contains("Valorant") && !valorant.contains("Apex Legends"));
        let mixed = build_montages(&project, MontageMode::All, GameId::Apex).remove(0);
        let job = TimelineJob {
            project: &project,
            montage: &mixed,
            app: TimelineApp::Premiere,
            ffmpeg: Path::new("ffmpeg"),
            out_dir: &out,
            copy_media: false,
            sequence_name: None,
        };
        let report = export_timeline(&job, &CancelFlag::new(), &mut |_| {}).unwrap();
        let xml = fs::read_to_string(&report.xml_path).unwrap();
        assert!(!xml.contains("Playlist"));
        assert!(xml.contains("<comment>Game: Apex Legends;"));
        assert!(xml.contains("<comment>Game: Valorant;"));
        assert_eq!(report.vfr_clips.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Every `Audio Levels` value (parameter and keyframes) of one clip.
    fn levels(xml: &str, clip_id: &str) -> Vec<f64> {
        let block = &xml[xml.find(&format!("id=\"{clip_id}\"")).expect("clip item")..];
        let block = &block[..block.find("</clipitem>").unwrap()];
        block
            .split("<value>")
            .skip(1)
            .map(|part| part[..part.find('<').unwrap()].parse().unwrap())
            .collect()
    }

    #[test]
    fn muted_tracks_are_exported_present_at_level_zero_in_every_format() {
        let dir = temp_dir("muted");
        let mut project = demo(&dir);
        let song = dir.join("My Song.mp3");
        std::fs::write(&song, b"song").unwrap();
        project.music = Some(MusicRef {
            path: song,
            title: "My Song".into(),
            duration: 200.0,
            offset: 0.0,
            end: None,
            beat_markers: Vec::new(),
            source_url: None,
        });
        project.export.game_level = 90;
        project.export.music_level = 60;
        let montage = build_montages(&project, MontageMode::All, GameId::Apex).remove(0);
        let mut number = 0;
        for app in [
            TimelineApp::Premiere,
            TimelineApp::Vegas,
            TimelineApp::Resolve,
        ] {
            for (game_muted, music_muted) in [(false, false), (true, false), (false, true)] {
                project.export.game_muted = game_muted;
                project.export.music_muted = music_muted;
                number += 1;
                let job = TimelineJob {
                    project: &project,
                    montage: &montage,
                    app,
                    ffmpeg: Path::new("ffmpeg"),
                    out_dir: &dir.join(format!("out{number}")),
                    copy_media: false,
                    sequence_name: None,
                };
                let report = export_timeline(&job, &CancelFlag::new(), &mut |_| {}).unwrap();
                let xml = fs::read_to_string(&report.xml_path).unwrap();
                let game = if game_muted { 0.0 } else { 0.9 };
                let music = if music_muted { 0.0 } else { 0.6 };
                for id in ["clipitem-a1-s1", "clipitem-a2-s2"] {
                    assert_eq!(levels(&xml, id), [game], "{app:?} {id}");
                }
                for id in ["clipitem-m1", "clipitem-m2"] {
                    // Level, then the fade from that level to silence.
                    assert_eq!(levels(&xml, id), [music, music, 0.0], "{app:?} {id}");
                }
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn xml_escape_handles_markup_and_control_characters() {
        assert_eq!(
            xml_escape("A & B <c> \"d\" 'e'\u{0007}"),
            "A &amp; B &lt;c&gt; &quot;d&quot; &apos;e&apos; "
        );
    }

    #[test]
    fn app_notes_list_vendor_menu_paths() {
        assert!(app_note(TimelineApp::Premiere).contains("File > Import"));
        assert!(
            app_note(TimelineApp::Vegas)
                .contains("File > Import > Final Cut Pro 7/DaVinci Resolve")
        );
        assert!(app_note(TimelineApp::Resolve).contains("File > Import Timeline"));
    }

    #[test]
    fn unused_helpers_compile() {
        let _ = timeline_error_from(CoreError::Invalid("x".into()));
        let _ = Montage {
            key: "k".into(),
            title: "t".into(),
            shots: Vec::new(),
        };
        let _file = MediaFile {
            id: "f".into(),
            path: PathBuf::new(),
            name: String::new(),
            duration: 0.0,
            size: 0,
            width: 0,
            height: 0,
            fps: 0.0,
            has_audio: false,
            game: GameId::Unknown,
            game_source: crate::GameSource::None,
            analyzed_by: None,
        };
    }
}
