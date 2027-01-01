//! Home: the projects BornCut has drafts for, newest first. The list is read on a worker thread
//! (drafts, missing files, covers); the view only draws what the worker sent.

use std::path::{Path, PathBuf};

use borncut_core::library::{CoverSource, Entry, draft_held_by_other};
use borncut_core::model::Project;
use windows_reactor::*;
use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

use crate::session::{days_from_civil, length_label};
use crate::{App, Message};

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Local wall-clock time of a unix time, or `None` when Windows cannot convert it.
fn local_time(secs: u64) -> Option<SYSTEMTIME> {
    // FILETIME counts 100 ns ticks from 1601-01-01.
    let ticks = (secs + 11_644_473_600) * 10_000_000;
    let file_time = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    // SAFETY: plain C structs, zero-initialised, then filled by the Win32 calls below.
    let mut utc: SYSTEMTIME = unsafe { std::mem::zeroed() };
    let mut local: SYSTEMTIME = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        FileTimeToSystemTime(&file_time, &mut utc) != 0
            && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) != 0
    };
    ok.then_some(local)
}

/// Today as project names carry it, for example "31 Dec".
pub fn today_label() -> String {
    local_time(borncut_core::library::now_secs())
        .map(|at| format!("{} {}", at.wDay, MONTHS[usize::from(at.wMonth) - 1]))
        .unwrap_or_default()
}

/// A friendly local time: "Today 18:06", "Yesterday 18:06", or "30 Dec 2026, 18:06".
pub fn friendly_time(now: u64, secs: u64) -> String {
    let Some(at) = local_time(secs) else {
        return String::new();
    };
    let clock = format!("{:02}:{:02}", at.wHour, at.wMinute);
    let Some(today) = local_time(now) else {
        return format!("{} {}, {clock}", at.wDay, MONTHS[usize::from(at.wMonth) - 1]);
    };
    let days = |t: &SYSTEMTIME| {
        days_from_civil(i64::from(t.wYear), i64::from(t.wMonth), i64::from(t.wDay))
    };
    match days(&today) - days(&at) {
        0 => format!("Today {clock}"),
        1 => format!("Yesterday {clock}"),
        _ => format!(
            "{} {} {}, {clock}",
            at.wDay,
            MONTHS[usize::from(at.wMonth) - 1],
            at.wYear
        ),
    }
}

/// Where a project stands on Home.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Ready,
    /// This many clips point at files that are gone.
    VideosMissing(usize),
    /// Another BornCut window has this project open.
    OpenElsewhere,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HomeItem {
    pub id: String,
    pub name: String,
    pub duration: f64,
    pub modified: u64,
    pub cover: Option<PathBuf>,
    pub status: Status,
}

/// Reads the drafts behind `entries`. Runs on a worker thread; never touches the index.
pub fn load_items(
    dir: &Path,
    entries: &[Entry],
    ffmpeg: Option<&Path>,
    token: &str,
    now: u64,
) -> Vec<HomeItem> {
    let covers = dir.join("covers");
    let _ = std::fs::create_dir_all(&covers);
    entries
        .iter()
        .map(|entry| {
            let project = Project::load(&dir.join(format!("{}.borncut.json", entry.id))).ok();
            let missing_videos = project
                .as_ref()
                .map_or(0, |project| project.files.iter().filter(|file| !file.exists()).count());
            let status = if draft_held_by_other(dir, &entry.id, token, now) {
                Status::OpenElsewhere
            } else if missing_videos > 0 {
                Status::VideosMissing(missing_videos)
            } else {
                Status::Ready
            };
            HomeItem {
                id: entry.id.clone(),
                name: entry.name.clone(),
                duration: entry.duration,
                modified: entry.modified,
                cover: cover_for(&covers, entry, ffmpeg),
                status,
            }
        })
        .collect()
}

/// The cover image for an entry: an existing one, or one frame made now with FFmpeg.
fn cover_for(covers: &Path, entry: &Entry, ffmpeg: Option<&Path>) -> Option<PathBuf> {
    let target = covers.join(format!("{}.jpg", entry.id));
    if target.is_file() {
        return Some(target);
    }
    let CoverSource { path, time } = entry.cover.clone()?;
    let ffmpeg = ffmpeg?;
    if !path.is_file() {
        return None;
    }
    borncut_core::extract_frame(ffmpeg, &path, time, &target, "scale=480:-2")
        .ok()
        .filter(|_| target.is_file())
        .map(|()| target)
}

fn status_label(status: &Status) -> Option<String> {
    match status {
        Status::Ready => None,
        Status::VideosMissing(1) => Some("1 video missing".into()),
        Status::VideosMissing(count) => Some(format!("{count} videos missing")),
        Status::OpenElsewhere => Some("Open in another window".into()),
    }
}

const CARD_W: f64 = 240.0;
const CARD_GAP: f64 = 16.0;
/// Left and right padding of the Home page.
const PAGE_PADDING: f64 = 48.0;

/// Cards that fit side by side in a window `width` wide; at least one.
fn columns(width: f64) -> usize {
    (((width - PAGE_PADDING + CARD_GAP) / (CARD_W + CARD_GAP)).floor() as usize).max(1)
}

/// The Home page: the two buttons, then the project cards. With no projects, only the buttons.
pub fn view(
    items: &[HomeItem],
    loaded: bool,
    open_menu: Option<&str>,
    width: f64,
    context: &mut ViewContext<App>,
) -> View {
    let buttons = StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(8.0)
        .children((
            Button::new()
                .style(ButtonStyle::Accent)
                .content("Create project")
                .automation_name("Create project")
                .on_click(context.callback(|()| Message::CreateProject)),
            Button::new()
                .content("Open project")
                .automation_name("Open project")
                .on_click(context.callback(|()| Message::OpenProject)),
        ));
    if !loaded || items.is_empty() {
        let row: View = buttons.into();
        return StackPanel::new().spacing(16.0).children(vec![row]).into();
    }
    let rows: Vec<View> = items
        .chunks(columns(width))
        .map(|row| {
            let cards: Vec<View> = row
                .iter()
                .map(|item| card(item, open_menu == Some(item.id.as_str()), context))
                .collect();
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(16.0)
                .children(cards)
                .into()
        })
        .collect();
    let grid = StackPanel::new().spacing(20.0).children(rows);
    // A star row bounds the ScrollViewer; in a StackPanel it grows and never scrolls.
    Grid::new()
        .rows([GridLength::Auto, GridLength::STAR])
        .row_spacing(16.0)
        .children((
            buttons,
            ScrollViewer::new()
                .grid_row(1)
                .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
                .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
                .content(grid),
        ))
        .into()
}

/// A small text button on a card. `make` builds the message for this project's id.
fn action(
    label: &str,
    id: &str,
    make: fn(String) -> Message,
    context: &mut ViewContext<App>,
) -> View {
    let id = id.to_string();
    Button::new()
        .style(ButtonStyle::Subtle)
        .content(label.to_string())
        .on_click(context.callback(move |()| make(id.clone())))
        .into()
}

fn card(item: &HomeItem, menu_open: bool, context: &mut ViewContext<App>) -> View {
    let id = item.id.clone();
    let cover: View = match item
        .cover
        .as_ref()
        .and_then(|path| Image::new().source_file(path).ok())
    {
        Some(image) => image.width(240.0).height(135.0).into(),
        None => Border::new()
            .width(240.0)
            .height(135.0)
            .background(ThemeBrush::CardBackground)
            .into(),
    };
    let name = TextBlock::new()
        .text(item.name.clone())
        .font_size(14.0)
        .font_weight(FontWeight::SEMI_BOLD)
        .text_trimming(TextTrimming::CharacterEllipsis)
        .max_width(196.0)
        .horizontal_alignment(HorizontalAlignment::Left);
    let meta = TextBlock::new()
        .text(format!(
            "{} · {}",
            length_label(item.duration),
            friendly_time(borncut_core::library::now_secs(), item.modified)
        ))
        .font_size(12.0)
        .opacity(0.7);
    let body = StackPanel::new()
        .spacing(6.0)
        .children((cover, name, meta));
    let open = Button::new()
        .style(ButtonStyle::Subtle)
        .content(body)
        .automation_name(format!("Open {}", item.name))
        .is_enabled(item.status != Status::OpenElsewhere)
        .on_click(context.callback({
            let id = id.clone();
            move |()| Message::HomeOpen(id.clone())
        }));
    // The card is mostly picture; the actions sit behind the ••• button.
    let more = Button::new()
        .style(ButtonStyle::Subtle)
        .content("•••")
        .automation_name(format!("More for {}", item.name))
        .on_click(context.callback({
            let id = id.clone();
            move |()| Message::HomeMenu(id.clone())
        }));
    let status = TextBlock::new()
        .text(status_label(&item.status).unwrap_or_default())
        .font_size(12.0)
        .opacity(0.8);
    // The menu button sits beside the name, under the cover.
    let top = Grid::new().children((
        open,
        more.horizontal_alignment(HorizontalAlignment::Right)
            .vertical_alignment(VerticalAlignment::Top)
            .margin(Thickness::new(0.0, 140.0, 0.0, 0.0)),
    ));
    let mut column: Vec<View> = vec![top.into()];
    if status_label(&item.status).is_some() {
        column.push(status.into());
    }
    if menu_open {
        let actions: Vec<View> = vec![
            action("Rename", &id, Message::HomeRename, context),
            action("Duplicate", &id, Message::HomeDuplicate, context),
            action("Delete", &id, Message::HomeDelete, context),
        ];
        column.push(StackPanel::new().spacing(2.0).children(actions).into());
    }
    Border::new()
        .width(240.0)
        .padding(Thickness::new(8.0, 8.0, 8.0, 8.0))
        .corner_radius(8.0)
        .background(ThemeBrush::CardBackground)
        .content(StackPanel::new().spacing(6.0).children(column))
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use borncut_core::library::Library;
    use borncut_core::model::MediaFile;

    fn temp_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        std::env::temp_dir().join(format!("borncut-home-{name}-{}-{nanos}", std::process::id()))
    }

    fn project_with_video(name: &str, video: PathBuf) -> Project {
        let mut project = Project {
            name: name.to_string(),
            ..Project::default()
        };
        project.files.push(MediaFile {
            id: "f1".into(),
            path: video,
            name: "clip.mp4".into(),
            duration: 10.0,
            size: 0,
            width: 1920,
            height: 1080,
            fps: 60.0,
            has_audio: false,
            game: Default::default(),
            game_source: Default::default(),
            analyzed_by: None,
        });
        project
    }

    #[test]
    fn home_status_covers_ready_missing_files_and_other_windows() {
        let root = temp_dir("status");
        let dir = root.join("projects");
        let video = root.join("clip.mp4");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(&video, b"not really a video").unwrap();

        let mut library = Library::open(&dir);
        let mut ready = project_with_video("Ready", video.clone());
        library.write_draft(&mut ready, None, "clips").unwrap();
        let mut gone_video = project_with_video("Video gone", root.join("missing.mp4"));
        library.write_draft(&mut gone_video, None, "clips").unwrap();
        let mut busy = project_with_video("Busy", video.clone());
        library.write_draft(&mut busy, None, "clips").unwrap();
        let busy_lock = library.lock(&busy.project_id, "window-a").expect("held here");

        let now = borncut_core::library::now_secs();
        let items = load_items(&dir, library.entries(), None, "window-b", now);
        let status = |name: &str| {
            items
                .iter()
                .find(|item| item.name == name)
                .map(|item| item.status.clone())
                .unwrap()
        };
        assert_eq!(status("Ready"), Status::Ready);
        assert_eq!(status("Video gone"), Status::VideosMissing(1));
        assert_eq!(status("Busy"), Status::OpenElsewhere);
        drop(busy_lock);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cards_per_row_follow_the_window_width() {
        assert_eq!(columns(920.0), 3);
        assert_eq!(columns(1072.0), 4);
        assert_eq!(columns(1920.0), 7);
        assert_eq!(columns(100.0), 1);
        for width in [920.0, 1280.0, 2560.0] {
            let n = columns(width) as f64;
            assert!(n * CARD_W + (n - 1.0) * CARD_GAP <= width - PAGE_PADDING);
        }
    }

    #[test]
    fn home_lists_fifty_projects_quickly() {
        let root = temp_dir("fifty");
        let dir = root.join("projects");
        let mut library = Library::open(&dir);
        for index in 0..50 {
            let mut project = project_with_video(&format!("Project {index}"), root.join("x.mp4"));
            library.write_draft(&mut project, None, "clips").unwrap();
        }
        let started = std::time::Instant::now();
        let items = load_items(&dir, library.entries(), None, "window-a", borncut_core::library::now_secs());
        let elapsed = started.elapsed();
        assert_eq!(items.len(), 50);
        assert!(elapsed.as_secs_f64() < 2.0, "50 projects loaded in {elapsed:?}");
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod friendly_time_tests {
    use super::friendly_time;

    #[test]
    fn friendly_time_names_today_yesterday_and_older_days() {
        let now = borncut_core::library::now_secs();
        assert!(friendly_time(now, now).starts_with("Today "));
        assert!(friendly_time(now, now - 86_400 * 3).contains(", "));
        assert!(!friendly_time(now, now - 86_400 * 3).starts_with("Today"));
        assert!(!friendly_time(now, 0).is_empty());
    }
}
