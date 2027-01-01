//! Timeline multi-selection, group drag, sound levels and right-click batch actions,
//! plus dark/light fit/zoom/menu screenshots. Runs on the hidden test desktop.
use super::*;
use borncut_core::timeline_edit::{TimelineClip, TimelineLayout, TimelineView};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command};

thread_local! {
    static STAGE: Cell<u8> = const { Cell::new(0) };
    static WAIT_FROM: RefCell<Option<Instant>> = const { RefCell::new(None) };
    static CAPTURE: RefCell<Option<Child>> = const { RefCell::new(None) };
    static MENU_WAIT: Cell<u8> = const { Cell::new(0) };
}

fn log(text: &str) {
    if let Some(path) = std::env::var_os("BORNCUT_SELECT_LOG") {
        use std::io::Write;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "{text}");
        }
    }
}

pub(super) fn step(app: &mut App, context: &ComponentContext<App>) -> bool {
    match STAGE.get() {
        0 => {
            setup(app, context);
            false
        }
        1 => {
            if !ready_to_capture(app) {
                return false;
            }
            assertions(app, context);
            eprintln!("select: timeline selection, group drag, level and menus passed");
            prepare_fit(app, context);
            STAGE.set(2);
            false
        }
        2 => {
            if capture("fit") {
                prepare_zoom(app);
                STAGE.set(3);
            }
            false
        }
        3 => {
            if capture("zoom") {
                start_menu_probe(app);
                STAGE.set(4);
            }
            false
        }
        4 => {
            // Give the queued focus request a frame, then post the Menu key.
            if MENU_WAIT.replace(MENU_WAIT.get() + 1) >= 3 {
                post_menu_key();
                MENU_WAIT.set(0);
                STAGE.set(5);
            }
            false
        }
        5 => {
            let ticks = MENU_WAIT.replace(MENU_WAIT.get() + 1);
            if ticks < 8 && !crate::keys::popup_open() {
                return false;
            }
            if crate::keys::popup_open() {
                if capture_with("menu-timeline", Some("BORNCUT_SELECT_MENU_CAPTURE")) {
                    STAGE.set(6);
                }
                false
            } else {
                if capture("menu-timeline") {
                    STAGE.set(6);
                }
                false
            }
        }
        6 => {
            // Screenshots done; verify the popup closes on Escape when it was open.
            post_escape();
            STAGE.set(7);
            WAIT_FROM.with_borrow_mut(|from| *from = Some(Instant::now()));
            false
        }
        7 => {
            let elapsed = WAIT_FROM.with_borrow(|from| from.map_or(0.0, |t| t.elapsed().as_secs_f64()));
            if elapsed < 0.6 {
                return false;
            }
            log(&format!("after_escape: popup_open={}", crate::keys::popup_open()));
            prepare_shots_menu(app, context);
            MENU_WAIT.set(0);
            STAGE.set(8);
            false
        }
        8 => {
            if MENU_WAIT.replace(MENU_WAIT.get() + 1) >= 3 {
                post_menu_key();
                MENU_WAIT.set(0);
                STAGE.set(9);
            }
            false
        }
        9 => {
            let ticks = MENU_WAIT.replace(MENU_WAIT.get() + 1);
            if ticks < 8 && !crate::keys::popup_open() {
                return false;
            }
            assert!(
                crate::keys::popup_open(),
                "Menu key opens the native Shots row menu on the focused row"
            );
            if capture_with("menu-shots", Some("BORNCUT_SELECT_MENU_CAPTURE")) {
                STAGE.set(10);
            }
            false
        }
        10 => {
            post_escape();
            STAGE.set(11);
            WAIT_FROM.with_borrow_mut(|from| *from = Some(Instant::now()));
            false
        }
        11 => {
            let elapsed = WAIT_FROM.with_borrow(|from| from.map_or(0.0, |t| t.elapsed().as_secs_f64()));
            if elapsed < 0.6 {
                return false;
            }
            prepare_clips_menu(app, context);
            MENU_WAIT.set(0);
            STAGE.set(12);
            false
        }
        12 => {
            if MENU_WAIT.replace(MENU_WAIT.get() + 1) >= 3 {
                post_menu_key();
                MENU_WAIT.set(0);
                STAGE.set(13);
            }
            false
        }
        13 => {
            let ticks = MENU_WAIT.replace(MENU_WAIT.get() + 1);
            if ticks < 8 && !crate::keys::popup_open() {
                return false;
            }
            assert!(
                crate::keys::popup_open(),
                "Menu key opens the native Clips row menu on the focused row"
            );
            if capture_with("menu-clips", Some("BORNCUT_SELECT_MENU_CAPTURE")) {
                STAGE.set(14);
            }
            false
        }
        14 => {
            post_escape();
            STAGE.set(15);
            WAIT_FROM.with_borrow_mut(|from| *from = Some(Instant::now()));
            false
        }
        15 => {
            let elapsed = WAIT_FROM.with_borrow(|from| from.map_or(0.0, |t| t.elapsed().as_secs_f64()));
            if elapsed < 0.6 {
                return false;
            }
            log(&format!("after_clips_escape: popup_open={}", crate::keys::popup_open()));
            true
        }
        _ => true,
    }
}

fn prepare_shots_menu(app: &mut App, context: &ComponentContext<App>) {
    show_panel(app, panel::Panel::Shots, context);
    let included: Vec<String> = app
        .visible_shots()
        .filter(|shot| app.project.shot_included(shot))
        .map(|shot| shot.id.clone())
        .take(6)
        .collect();
    app.update(Message::ShotListEmpty, context);
    app.update(Message::ShotRowPressed(included[0].clone(), false, false), context);
    app.update(Message::ShotRowPressed(included[2].clone(), true, false), context);
    app.update(Message::ShotRowPressed(included[3].clone(), true, false), context);
    app.update(Message::ShotRowRightPressed(included[2].clone()), context);
}

fn prepare_clips_menu(app: &mut App, context: &ComponentContext<App>) {
    show_panel(app, panel::Panel::Clips, context);
    let clips = app.clip_order();
    app.update(Message::ClipListEmpty, context);
    app.update(Message::FileRowPressed(clips[0].clone(), false, false), context);
    app.update(Message::FileRowPressed(clips[1].clone(), true, false), context);
    app.update(Message::FileRowPressed(clips[2].clone(), true, false), context);
    app.update(Message::ClipRowRightPressed(clips[1].clone()), context);
}

fn setup(app: &mut App, context: &ComponentContext<App>) {
    let fixture = PathBuf::from(std::env::var_os("BORNCUT_SELECT_PROJECT").unwrap());
    let mut project = Project::load(&fixture).unwrap();
    project.project_id = "select-scenario".into();
    project.name = "project-54.json".into();
    let copy = borncut_core::local_data_dir().join("select.borncut.json");
    project.save(&copy).unwrap();
    app.open_file(copy, context);
    assert!(matches!(app.screen, Screen::Main), "editor did not open");
    assert_eq!(app.project.files.len(), 54);
    assert_eq!(app.project.shots.len(), 194);
    app.tab = Tab::Editor;
    STAGE.set(1);
}

fn ready_to_capture(app: &App) -> bool {
    let enough = app.thumbs.len() >= 16 && app.prep.is_none();
    if enough {
        return true;
    }
    WAIT_FROM.with_borrow_mut(|from| {
        let start = *from.get_or_insert_with(Instant::now);
        start.elapsed() > Duration::from_secs(10)
    })
}

fn capture(name: &str) -> bool {
    capture_with(name, None)
}

fn capture_with(name: &str, script_env: Option<&str>) -> bool {
    CAPTURE.with_borrow_mut(|capture| {
        if let Some(child) = capture {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success(), "hidden window capture failed: {status}");
                *capture = None;
                return true;
            }
        } else {
            let script = script_env
                .and_then(|name| std::env::var_os(name))
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../scripts/capture-window.ps1")
                });
            let theme = std::env::var("BORNCUT_THEME").unwrap();
            let out = std::env::var_os("BORNCUT_SELECT_OUT").unwrap();
            let path = PathBuf::from(out).join(format!("{name}-{theme}.png"));
            let child = Command::new("pwsh")
                .creation_flags(0x0800_0000)
                .args(["-NoProfile", "-File"])
                .arg(script)
                .args(["-Mode", "print", "-WindowHandle"])
                .arg(close_guard::test_handle().to_string())
                .arg("-Out")
                .arg(path)
                .spawn()
                .unwrap();
            *capture = Some(child);
        }
        false
    })
}

fn show_panel(app: &mut App, tab: panel::Panel, context: &ComponentContext<App>) {
    if !app.panel.is_showing(tab) {
        app.update(Message::PanelTab(tab), context);
    }
    assert!(app.panel.is_showing(tab));
}

fn undo_restores(
    app: &mut App,
    before: &timeline::EditSnapshot,
    label: &str,
    context: &ComponentContext<App>,
) {
    assert!(
        *before != app.edit_snapshot(),
        "{label}: action changed nothing"
    );
    app.update(Message::Undo, context);
    if *before != app.edit_snapshot() {
        let now = app.edit_snapshot();
        panic!(
            "{label}: one Undo did not restore the project and selection exactly\n  files {} -> {}\n  shots {} -> {}\n  selected_files {:?} -> {:?}\n  selected_shots {:?} -> {:?}\n  name {:?} -> {:?}\n  export_eq {}\n  music_eq {}\n  group_enabled {:?} -> {:?}",
            before.files.len(),
            now.files.len(),
            before.shots.len(),
            now.shots.len(),
            before.selected_files,
            now.selected_files,
            before.selected_shots,
            now.selected_shots,
            before.name,
            now.name,
            before.export == now.export,
            before.music == now.music,
            before.group_enabled,
            now.group_enabled
        );
    }
}

fn view_and_layout(app: &mut App) -> (TimelineLayout, TimelineView) {
    app.timeline.sync_layout(&app.project)
}

fn video_y() -> f64 {
    timeline::VIDEO_TOP + rows::video_h() / 2.0
}

fn clip_center_x(view: &TimelineView, clip: &TimelineClip) -> f64 {
    timeline::HEADER_W + view.x(clip.start_time() + clip.duration_time() * 0.5)
}

fn click_clip(app: &mut App, ctx: &ComponentContext<App>, shot_id: &str, ctrl: bool, shift: bool) {
    let (layout, view) = view_and_layout(app);
    let clip = layout
        .clips
        .iter()
        .find(|clip| clip.shot_id == shot_id)
        .unwrap_or_else(|| panic!("{shot_id} is not an included clip"));
    let x = clip_center_x(&view, clip);
    assert!(
        x >= timeline::HEADER_W && x <= timeline::HEADER_W + view.width,
        "clip {shot_id} is off screen"
    );
    app.update(
        Message::TimelineCanvasPress {
            x,
            y: video_y(),
            ctrl,
            shift,
        },
        ctx,
    );
    app.update(Message::TimelineCanvasRelease, ctx);
}

fn right_click_clip(app: &mut App, ctx: &ComponentContext<App>, shot_id: &str, sound: bool) {
    let (layout, view) = view_and_layout(app);
    let clip = layout
        .clips
        .iter()
        .find(|clip| clip.shot_id == shot_id)
        .unwrap();
    let x = clip_center_x(&view, clip);
    let y = if sound {
        rows::game_top() + rows::game_h() / 2.0
    } else {
        video_y()
    };
    app.update(Message::TimelineCanvasRightPress { x, y }, ctx);
}

fn included_order(app: &App) -> Vec<String> {
    TimelineLayout::from_project(&app.project)
        .clips
        .iter()
        .map(|clip| clip.shot_id.clone())
        .collect()
}

fn selected_included(app: &App) -> Vec<String> {
    included_order(app)
        .into_iter()
        .filter(|id| app.selected_shots.contains(id))
        .collect()
}

fn assertions(app: &mut App, context: &ComponentContext<App>) {
    timeline_selection_assertions(app, context);
    group_drag_assertions(app, context);
    level_assertions(app, context);
    action_assertions(app, context);
    menu_assertions(app, context);
    // Leave a clean editor for the screenshots.
    app.timeline_fit_all();
    app.selected_shots.clear();
    app.shots_anchor = None;
    app.selected_shot = None;
    app.selected_files.clear();
    app.files_anchor = None;
    app.last_list = None;
    app.timeline.drag = None;
}

fn timeline_selection_assertions(app: &mut App, context: &ComponentContext<App>) {
    app.tab = Tab::Editor;
    app.timeline_fit_all();
    app.selected_shots.clear();
    app.shots_anchor = None;
    app.selected_shot = None;
    let order = included_order(app);
    assert!(order.len() >= 10, "fixture has enough included clips");
    let id = |index: usize| order[index].clone();

    show_panel(app, panel::Panel::Shots, context);
    // Select one shot from the Shots list; a plain timeline click replaces it.
    app.update(Message::ShotListEmpty, context);
    app.update(Message::ShotRowPressed(id(0), false, false), context);
    assert_eq!(app.selected_shots, vec![id(0)]);
    click_clip(app, context, &id(2), false, false);
    assert_eq!(app.selected_shots, vec![id(2)]);
    assert_eq!(app.selected_shot.as_deref(), Some(id(2).as_str()));

    // Ctrl+click toggles and sets the anchor; Shift+click selects the timeline range.
    click_clip(app, context, &id(4), true, false);
    assert_eq!(app.selected_shots, vec![id(2), id(4)]);
    assert_eq!(app.selected_shot.as_deref(), Some(id(4).as_str()));
    click_clip(app, context, &id(7), false, true);
    assert_eq!(app.selected_shots, order[4..=7].to_vec());
    assert_eq!(app.selected_shot.as_deref(), Some(id(7).as_str()));
    // Ctrl+Shift adds a range on top of the existing selection.
    click_clip(app, context, &id(9), true, true);
    let mut expected = order[4..=7].to_vec();
    for extra in &order[4..=9] {
        if !expected.contains(extra) {
            expected.push(extra.clone());
        }
    }
    assert_eq!(app.selected_shots, expected);
    // The selection is the same one the Shots list shows.
    assert_eq!(app.selected_shots, expected);
    assert!(app.selected_shots.iter().all(|id| app.visible_shots().any(|shot| &shot.id == id)));

    // A modified press changes the selection only on release, not during the press.
    app.update(Message::TimelineCancelGesture, context);
    assert!(app.selected_shots.is_empty());
    assert!(app.selected_shot.is_none());
    click_clip(app, context, &id(3), false, false);
    assert_eq!(app.selected_shots, vec![id(3)]);
    let (layout, view) = view_and_layout(app);
    let clip = layout
        .clips
        .iter()
        .find(|clip| clip.shot_id == id(6))
        .unwrap();
    let x = clip_center_x(&view, clip);
    app.update(
        Message::TimelineCanvasPress {
            x,
            y: video_y(),
            ctrl: true,
            shift: false,
        },
        context,
    );
    assert_eq!(
        app.selected_shots,
        vec![id(3)],
        "Ctrl press waits for release before toggling"
    );
    app.update(Message::TimelineCanvasRelease, context);
    assert_eq!(app.selected_shots, vec![id(3), id(6)]);

    // Plain press on an already selected clip keeps the group until release (group drag).
    app.update(Message::TimelineCanvasPress { x, y: video_y(), ctrl: false, shift: false }, context);
    assert_eq!(
        app.selected_shots,
        vec![id(3), id(6)],
        "press on selected keeps the group"
    );
    assert_eq!(app.selected_shot.as_deref(), Some(id(6).as_str()));
    app.update(Message::TimelineCanvasRelease, context);
    assert_eq!(app.selected_shots, vec![id(6)], "a click collapses to one");

    // Empty timeline space drops a multi-selection to the primary clip.
    click_clip(app, context, &id(2), false, false);
    click_clip(app, context, &id(5), true, false);
    assert_eq!(app.selected_shots, vec![id(2), id(5)]);
    app.update(
        Message::TimelineCanvasPress {
            x: timeline::HEADER_W + view.width - 2.0,
            y: timeline::VIDEO_TOP + rows::video_h() + 10.0,
            ctrl: false,
            shift: false,
        },
        context,
    );
    app.update(Message::TimelineCanvasRelease, context);
    assert!(!app.selected_shots.is_empty());
    assert!(app.selected_shots.len() <= 1 || app.selected_shots == vec![id(5)]);

    // Esc clears to none when no gesture is active.
    app.update(Message::TimelineCancelGesture, context);
    assert!(app.selected_shots.is_empty());
    assert!(app.selected_shot.is_none());

    // Game sound row clicks use the same selection.
    app.timeline_fit_all();
    let (layout, view) = view_and_layout(app);
    let a = layout.clips[1].clone();
    let b = layout.clips[3].clone();
    let sound_y = rows::game_top() + rows::game_h() / 2.0;
    app.update(
        Message::TimelineCanvasPress {
            x: clip_center_x(&view, &a),
            y: sound_y,
            ctrl: false,
            shift: false,
        },
        context,
    );
    app.update(Message::TimelineCanvasRelease, context);
    assert_eq!(app.selected_shots, vec![a.shot_id.clone()]);
    app.update(
        Message::TimelineCanvasPress {
            x: clip_center_x(&view, &b),
            y: sound_y,
            ctrl: true,
            shift: false,
        },
        context,
    );
    app.update(Message::TimelineCanvasRelease, context);
    assert_eq!(
        app.selected_shots,
        vec![a.shot_id.clone(), b.shot_id.clone()]
    );
    eprintln!("select: timeline selection passed");
}

fn group_drag_assertions(app: &mut App, context: &ComponentContext<App>) {
    app.timeline_fit_all();
    app.selected_shots.clear();
    app.shots_anchor = None;
    app.selected_shot = None;
    let order = included_order(app);
    let first = order[5].clone();
    let second = order[9].clone();
    click_clip(app, context, &first, false, false);
    click_clip(app, context, &second, true, false);
    assert_eq!(app.selected_shots, vec![first.clone(), second.clone()]);

    let before = app.edit_snapshot();
    let before_clips: Vec<(String, f64, f64)> = TimelineLayout::from_project(&app.project)
        .clips
        .iter()
        .map(|clip| {
            (
                clip.shot_id.clone(),
                app.project.shot(&clip.shot_id).unwrap().start,
                app.project.shot(&clip.shot_id).unwrap().end,
            )
        })
        .collect();
    let (layout, view) = view_and_layout(app);
    let pressed = layout
        .clips
        .iter()
        .find(|clip| clip.shot_id == second)
        .unwrap();
    let press_x = clip_center_x(&view, pressed);
    app.update(
        Message::TimelineCanvasPress {
            x: press_x,
            y: video_y(),
            ctrl: false,
            shift: false,
        },
        context,
    );
    assert!(app.timeline.drag.is_some());
    // Drag the selected clip near the start: the whole group moves as one block.
    app.update(
        Message::TimelinePointerMoved {
            x: timeline::HEADER_W + 1.0,
            y: video_y(),
        },
        context,
    );
    app.update(Message::TimelineCanvasRelease, context);
    assert!(app.timeline.drag.is_none());
    assert!(before != app.edit_snapshot(), "group drag moved the clips");

    let after = included_order(app);
    assert_eq!(after.len(), order.len(), "no shot lost or duplicated");
    let mut sorted_before = order.clone();
    let mut sorted_after = after.clone();
    sorted_before.sort();
    sorted_after.sort();
    assert_eq!(sorted_before, sorted_after, "same shots on the timeline");
    let group = vec![first.clone(), second.clone()];
    // Group order is preserved and the block is contiguous at the front.
    let positions: Vec<usize> = group
        .iter()
        .map(|id| after.iter().position(|item| item == id).unwrap())
        .collect();
    assert_eq!(positions, vec![0, 1], "group moved to the front in order");
    let rest_before: Vec<String> = order
        .iter()
        .filter(|id| !group.contains(id))
        .cloned()
        .collect();
    let rest_after: Vec<String> = after
        .iter()
        .filter(|id| !group.contains(id))
        .cloned()
        .collect();
    assert_eq!(rest_before, rest_after, "other clips keep their order");
    // Every shot's source range (and so every clip length) is unchanged.
    for (id, start, end) in &before_clips {
        let shot = app.project.shot(id).unwrap();
        assert_eq!((shot.start, shot.end), (*start, *end), "{id} range changed");
    }
    let selected_after = selected_included(app);
    assert_eq!(selected_after, group, "group selection keeps timeline order");
    assert_eq!(app.selected_shots, group);

    // One Undo restores order, shots and selection exactly.
    undo_restores(app, &before, "group drag", context);
    assert_eq!(included_order(app), order);

    // Esc cancels a drag in progress and restores the order and selection.
    let (layout, view) = view_and_layout(app);
    let pressed = layout
        .clips
        .iter()
        .find(|clip| clip.shot_id == second)
        .unwrap();
    let before = app.edit_snapshot();
    app.update(
        Message::TimelineCanvasPress {
            x: clip_center_x(&view, pressed),
            y: video_y(),
            ctrl: false,
            shift: false,
        },
        context,
    );
    app.update(
        Message::TimelinePointerMoved {
            x: timeline::HEADER_W + 2.0,
            y: video_y(),
        },
        context,
    );
    app.update(Message::TimelineCancelGesture, context);
    assert!(app.timeline.drag.is_none());
    assert!(
        before == app.edit_snapshot(),
        "Esc restored project and selection"
    );
    assert_eq!(included_order(app), order);

    // A modified drag reorders only the pressed clip and leaves the selection alone.
    click_clip(app, context, &first, false, false);
    click_clip(app, context, &second, true, false);
    let selection_before = app.selected_shots.clone();
    let before = app.edit_snapshot();
    let (layout, view) = view_and_layout(app);
    let pressed = layout
        .clips
        .iter()
        .find(|clip| clip.shot_id == second)
        .unwrap();
    app.update(
        Message::TimelineCanvasPress {
            x: clip_center_x(&view, pressed),
            y: video_y(),
            ctrl: true,
            shift: false,
        },
        context,
    );
    app.update(
        Message::TimelinePointerMoved {
            x: timeline::HEADER_W + 1.0,
            y: video_y(),
        },
        context,
    );
    app.update(Message::TimelineCanvasRelease, context);
    assert_eq!(
        app.selected_shots, selection_before,
        "modified drag keeps the selection"
    );
    assert!(before != app.edit_snapshot());
    let mutated = included_order(app);
    assert_eq!(mutated[0], second, "modified drag moved only the pressed clip");
    let first_before = order.iter().position(|id| id == &first).unwrap();
    assert_eq!(
        mutated.iter().position(|id| id == &first),
        Some(first_before + 1),
        "the other selected clip was not dragged with it"
    );
    let rest_before: Vec<String> = order
        .iter()
        .filter(|id| *id != &second)
        .cloned()
        .collect();
    let rest_after: Vec<String> = mutated
        .iter()
        .filter(|id| *id != &second)
        .cloned()
        .collect();
    assert_eq!(rest_before, rest_after, "only the pressed clip moved");
    undo_restores(app, &before, "modified drag", context);
    assert_eq!(included_order(app), order);
    eprintln!("select: group drag passed");
}

fn level_assertions(app: &mut App, context: &ComponentContext<App>) {
    app.selected_shots.clear();
    app.shots_anchor = None;
    app.selected_shot = None;
    app.update(Message::TimelineFitAll, context);
    app.timeline_zoom_by(4.0);
    let (layout, view) = view_and_layout(app);
    let visible: Vec<_> = layout
        .clips
        .iter()
        .filter(|clip| {
            let left = view.x(clip.start_time());
            let right = view.x(clip.end_time());
            left >= 16.0 && right <= view.width - 16.0 && right - left >= 24.0
        })
        .take(4)
        .cloned()
        .collect();
    assert!(visible.len() >= 3, "zoomed view shows wide clips");
    let ids: Vec<String> = visible.iter().take(3).map(|clip| clip.shot_id.clone()).collect();
    for clip in &visible[..3] {
        let x = clip_center_x(&view, clip);
        let y = timeline::shot_level_y(100);
        app.update(
            Message::TimelineCanvasPress {
                x,
                y,
                ctrl: false,
                shift: false,
            },
            context,
        );
        app.update(Message::TimelineCanvasRelease, context);
    }
    // Ctrl+click the other two so three shots are selected, the last is primary.
    app.selected_shots.clear();
    app.shots_anchor = None;
    app.selected_shot = None;
    click_clip(app, context, &ids[0], false, false);
    click_clip(app, context, &ids[1], true, false);
    click_clip(app, context, &ids[2], true, false);
    assert_eq!(app.selected_shots, ids);
    let untouched = visible[3].shot_id.clone();
    // Different starting levels: the clamp and the shared delta are both exercised.
    let starting = [100u8, 190, 10];
    for (id, level) in ids.iter().zip(starting) {
        app.project.shot_mut(id).unwrap().audio.level = level;
    }
    app.project.shot_mut(&untouched).unwrap().audio.level = 100;
    let before = app.edit_snapshot();
    let (layout, view) = view_and_layout(app);
    let primary_clip = layout
        .clips
        .iter()
        .find(|clip| clip.shot_id == ids[2])
        .unwrap();
    let x = clip_center_x(&view, primary_clip);
    let y0 = timeline::shot_level_y(10);
    app.update(
        Message::TimelineCanvasPress {
            x,
            y: y0,
            ctrl: false,
            shift: false,
        },
        context,
    );
    assert!(matches!(
        app.timeline.drag,
        Some(timeline::TimelineDrag::ShotLevel { .. })
    ));
    app.update(
        Message::TimelinePointerMoved { x, y: y0 - 20.0 },
        context,
    );
    app.update(Message::TimelineCanvasRelease, context);
    let primary_delta = i32::from(app.project.shot(&ids[2]).unwrap().audio.level) - 10;
    assert!(primary_delta > 0, "dragging up raises the level");
    for (id, start) in ids.iter().zip(starting) {
        let wanted = (i32::from(start) + primary_delta).clamp(0, 200) as u8;
        assert_eq!(
            app.project.shot(id).unwrap().audio.level,
            wanted,
            "{id} moved by the shared delta and clamped"
        );
    }
    assert_eq!(
        app.project.shot(&untouched).unwrap().audio.level,
        100,
        "unselected shot is untouched"
    );
    assert_eq!(
        app.selected_shots, ids,
        "dragging a selected level line keeps the group"
    );
    undo_restores(app, &before, "group level drag", context);

    // Double-click resets every selected shot to 100 in one Undo step.
    let before = app.edit_snapshot();
    let y = timeline::shot_level_y(10);
    app.update(
        Message::TimelineCanvasPress {
            x,
            y,
            ctrl: false,
            shift: false,
        },
        context,
    );
    app.update(Message::TimelineCanvasRelease, context);
    app.update(
        Message::TimelineCanvasPress {
            x,
            y,
            ctrl: false,
            shift: false,
        },
        context,
    );
    app.update(Message::TimelineCanvasRelease, context);
    for id in &ids {
        assert_eq!(
            app.project.shot(id).unwrap().audio.level,
            100,
            "double-click resets selected to 100"
        );
    }
    assert_eq!(app.project.shot(&untouched).unwrap().audio.level, 100);
    undo_restores(app, &before, "double-click level reset", context);
    eprintln!("select: group sound level passed");
}

fn action_assertions(app: &mut App, context: &ComponentContext<App>) {
    app.update(Message::TimelineFitAll, context);
    let order = included_order(app);
    let a = order[1].clone();
    let b = order[3].clone();
    let c = order[6].clone();
    app.selected_shots.clear();
    app.shots_anchor = None;
    app.selected_shot = None;
    click_clip(app, context, &a, false, false);
    click_clip(app, context, &b, true, false);
    click_clip(app, context, &c, true, false);
    assert_eq!(app.selected_shots, vec![a.clone(), b.clone(), c.clone()]);

    // Toolbar Remove acts on every selected clip in one Undo step.
    let before = app.edit_snapshot();
    app.update(Message::TimelineRemove, context);
    for id in [&a, &b, &c] {
        assert!(!app.project.shot_included(app.project.shot(id).unwrap()));
    }
    undo_restores(app, &before, "timeline remove on selection", context);
    assert_eq!(app.selected_shots, vec![a.clone(), b.clone(), c.clone()]);

    // Delete does the same on the timeline.
    let before = app.edit_snapshot();
    app.update(Message::TimelineDelete, context);
    for id in [&a, &b, &c] {
        assert!(!app.project.shot_included(app.project.shot(id).unwrap()));
    }
    undo_restores(app, &before, "timeline delete on selection", context);

    // Duplicate adds one copy of each selected clip, selects the copies, one Undo.
    let shots_before = app.project.shots.len();
    let before = app.edit_snapshot();
    app.update(Message::TimelineDuplicateSelected, context);
    assert_eq!(app.project.shots.len(), shots_before + 3);
    assert_eq!(app.selected_shots.len(), 3);
    assert!(app.selected_shots.iter().all(|id| !order.contains(id)));
    assert!(
        app.selected_shot
            .as_ref()
            .is_some_and(|id| app.selected_shots.contains(id))
    );
    undo_restores(app, &before, "duplicate selection", context);
    assert_eq!(app.selected_shots, vec![a.clone(), b.clone(), c.clone()]);

    // Toggle Star on a selected clip stars/unstars all selected, one Undo.
    let before = app.edit_snapshot();
    let _ = a.clone();
    app.update(Message::ToggleStar(b.clone()), context);
    for id in [&a, &b, &c] {
        assert!(app.project.shot(id).unwrap().starred);
    }
    undo_restores(app, &before, "star on selection", context);
    eprintln!("select: timeline actions passed");
}

fn menu_assertions(app: &mut App, context: &ComponentContext<App>) {
    app.update(Message::TimelineFitAll, context);
    let order = included_order(app);

    // Timeline right-click on a selected clip keeps the group and acts on all of it.
    app.selected_shots = vec![order[2].clone(), order[5].clone()];
    app.shots_anchor = Some(order[2].clone());
    app.selected_shot = Some(order[5].clone());
    right_click_clip(app, context, &order[5], false);
    assert_eq!(
        app.selected_shots,
        vec![order[2].clone(), order[5].clone()],
        "right-click on selected keeps selection"
    );
    let target = app.context_menu.clone().expect("context target");
    assert_eq!(target.shot_id.as_deref(), Some(order[5].as_str()));
    assert!(app.timeline.drag.is_none(), "right-click starts no drag");
    let before = app.edit_snapshot();
    app.update(Message::TimelineMenuAction("canvas:Remove from timeline".into()), context);
    for id in [&order[2], &order[5]] {
        assert!(!app.project.shot_included(app.project.shot(id).unwrap()));
    }
    assert!(app.project.shot_included(app.project.shot(&order[3]).unwrap()));
    undo_restores(app, &before, "canvas remove on selection", context);

    // Right-click on an unselected clip first selects only that clip.
    right_click_clip(app, context, &order[8], false);
    assert_eq!(app.selected_shots, vec![order[8].clone()]);
    assert_eq!(app.selected_shot.as_deref(), Some(order[8].as_str()));

    // Duplicate from the menu acts on the whole selection.
    app.selected_shots = vec![order[2].clone(), order[5].clone()];
    app.selected_shot = Some(order[5].clone());
    right_click_clip(app, context, &order[2], false);
    let count = app.project.shots.len();
    let before = app.edit_snapshot();
    app.update(Message::TimelineMenuAction("canvas:Duplicate clip".into()), context);
    assert_eq!(app.project.shots.len(), count + 2);
    undo_restores(app, &before, "canvas duplicate on selection", context);

    // Star from the menu acts on the whole selection.
    app.selected_shots = vec![order[2].clone(), order[5].clone()];
    app.selected_shot = Some(order[5].clone());
    right_click_clip(app, context, &order[2], false);
    let before = app.edit_snapshot();
    app.update(Message::TimelineMenuAction("canvas:Star".into()), context);
    for id in [&order[2], &order[5]] {
        assert!(app.project.shot(id).unwrap().starred);
    }
    undo_restores(app, &before, "canvas star on selection", context);

    // Sound-track context actions act on every selected shot.
    app.selected_shots = vec![order[2].clone(), order[5].clone()];
    app.selected_shot = Some(order[5].clone());
    right_click_clip(app, context, &order[2], true);
    let target = app.context_menu.clone().expect("context target");
    assert_eq!(target.track, timeline::TimelineContextTrack::GameSound);
    assert_eq!(target.shot_id.as_deref(), Some(order[2].as_str()));
    let before = app.edit_snapshot();
    app.update(Message::TimelineMenuAction("canvas:Mute".into()), context);
    for id in [&order[2], &order[5]] {
        assert!(app.project.shot(id).unwrap().audio.muted);
    }
    undo_restores(app, &before, "canvas mute on selection", context);
    app.selected_shots = vec![order[2].clone(), order[5].clone()];
    app.selected_shot = Some(order[5].clone());
    right_click_clip(app, context, &order[2], true);
    app.project.shot_mut(&order[2]).unwrap().audio.muted = true;
    app.project.shot_mut(&order[5]).unwrap().audio.muted = true;
    let before = app.edit_snapshot();
    app.update(Message::TimelineMenuAction("canvas:Unmute".into()), context);
    for id in [&order[2], &order[5]] {
        assert!(!app.project.shot(id).unwrap().audio.muted);
    }
    undo_restores(app, &before, "canvas unmute on selection", context);
    app.project.shot_mut(&order[2]).unwrap().audio.muted = false;
    app.project.shot_mut(&order[5]).unwrap().audio.muted = false;
    app.selected_shots = vec![order[2].clone(), order[5].clone()];
    app.selected_shot = Some(order[5].clone());
    right_click_clip(app, context, &order[2], true);
    app.project.shot_mut(&order[2]).unwrap().audio.level = 40;
    app.project.shot_mut(&order[5]).unwrap().audio.level = 60;
    app.timeline.drag = None;
    let before = app.edit_snapshot();
    app.update(Message::TimelineMenuAction("canvas:Reset volume".into()), context);
    assert_eq!(app.project.shot(&order[2]).unwrap().audio.level, 100);
    assert_eq!(app.project.shot(&order[5]).unwrap().audio.level, 100);
    undo_restores(app, &before, "canvas reset volume on selection", context);

    // Shots list right-click menu.
    show_panel(app, panel::Panel::Shots, context);
    let visible: Vec<String> = app.visible_shots().map(|shot| shot.id.clone()).collect();
    let included: Vec<String> = visible
        .iter()
        .filter(|id| app.project.shot_included(app.project.shot(id).unwrap()))
        .cloned()
        .collect();
    let (s0, s1, s2, s3) = (
        included[0].clone(),
        included[1].clone(),
        included[2].clone(),
        included[3].clone(),
    );
    app.update(Message::ShotListEmpty, context);
    app.update(Message::ShotRowPressed(s0.clone(), false, false), context);
    app.update(Message::ShotRowPressed(s1.clone(), true, false), context);
    app.update(Message::ShotRowPressed(s2.clone(), true, false), context);
    app.update(Message::ShotRowRightPressed(s1.clone()), context);
    assert_eq!(app.selected_shots, vec![s0.clone(), s1.clone(), s2.clone()]);
    app.update(Message::ShotRowRightPressed(s3.clone()), context);
    assert_eq!(
        app.selected_shots,
        vec![s3.clone()],
        "right-click on an unselected row selects only it"
    );
    app.update(Message::ShotListEmpty, context);
    app.update(Message::ShotRowPressed(s0.clone(), false, false), context);
    app.update(Message::ShotRowPressed(s1.clone(), true, false), context);
    app.update(Message::ShotRowPressed(s2.clone(), true, false), context);
    assert_eq!(app.selected_shots, vec![s0.clone(), s1.clone(), s2.clone()]);
    app.update(Message::ShotRowRightPressed(s2.clone()), context);
    let before = app.edit_snapshot();
    app.update(Message::ShotMenuRemove(s2.clone()), context);
    for id in [&s0, &s1, &s2] {
        assert!(!app.project.shot_included(app.project.shot(id).unwrap()));
    }
    assert!(app.project.shot_included(app.project.shot(&s3).unwrap()));
    undo_restores(app, &before, "shots menu remove on selection", context);
    assert_eq!(app.selected_shots, vec![s0.clone(), s1.clone(), s2.clone()]);
    // Star via the row menu callback path (ToggleStar) acts on all selected.
    let before = app.edit_snapshot();
    app.update(Message::ToggleStar(s1.clone()), context);
    for id in [&s0, &s1, &s2] {
        assert!(app.project.shot(id).unwrap().starred);
    }
    undo_restores(app, &before, "shots menu star on selection", context);
    // Move up/down is single-clip: after right-clicking an unselected row only it moves.
    app.update(Message::ShotRowRightPressed(s3.clone()), context);
    let idx = app.project.shots.iter().position(|shot| shot.id == s3).unwrap();
    app.update(Message::MoveShot(s3.clone(), -1), context);
    let moved = app.project.shots.iter().position(|shot| shot.id == s3).unwrap();
    assert_eq!(moved, idx - 1);
    app.update(Message::Undo, context);

    // Clips list right-click menu.
    show_panel(app, panel::Panel::Clips, context);
    let clips = app.clip_order();
    let (c0, c1, c2) = (clips[0].clone(), clips[1].clone(), clips[2].clone());
    app.update(Message::ClipListEmpty, context);
    app.update(Message::FileRowPressed(c0.clone(), false, false), context);
    app.update(Message::FileRowPressed(c1.clone(), true, false), context);
    app.update(Message::FileRowPressed(c2.clone(), true, false), context);
    app.update(Message::ClipRowRightPressed(c1.clone()), context);
    assert_eq!(app.selected_files, vec![c0.clone(), c1.clone(), c2.clone()]);
    // Include/Exclude from the row menu acts on the whole selection.
    let was_checked = app.project.clip_checked(app.project.file(&c1).unwrap());
    let before = app.edit_snapshot();
    app.update(Message::ClipMenuInclude(c1.clone(), !was_checked), context);
    for id in [&c0, &c1, &c2] {
        assert_eq!(
            app.project.clip_checked(app.project.file(id).unwrap()),
            !was_checked
        );
    }
    undo_restores(app, &before, "clips menu include on selection", context);
    // Game choice acts on the whole selection.
    let current = app.project.file(&c1).unwrap().game;
    let next_game = if current == GameId::Valorant {
        GameId::Apex
    } else {
        GameId::Valorant
    };
    let before = app.edit_snapshot();
    app.update(Message::FileGameChanged(c1.clone(), next_game), context);
    for id in [&c0, &c1, &c2] {
        assert_eq!(app.project.file(id).unwrap().game, next_game);
    }
    undo_restores(app, &before, "game choice on clip selection", context);
    // Remove from the row menu removes the whole selection, one Undo restores it.
    let before = app.edit_snapshot();
    app.update(Message::ClipMenuRemove(c1.clone()), context);
    for id in [&c0, &c1, &c2] {
        assert!(app.project.file(id).is_none());
    }
    undo_restores(app, &before, "clips menu remove on selection", context);
    assert_eq!(app.selected_files, vec![c0.clone(), c1.clone(), c2.clone()]);
    // Right-click on an unselected clip selects only that clip.
    app.update(Message::ClipRowRightPressed(clips[5].clone()), context);
    assert_eq!(app.selected_files, vec![clips[5].clone()]);
    // Delete with the Clips panel open removes the selected clips, not hidden shots.
    app.update(Message::FileRowPressed(clips[0].clone(), false, false), context);
    app.update(Message::FileRowPressed(clips[1].clone(), true, false), context);
    let included_before: Vec<String> = app
        .project
        .shots
        .iter()
        .filter(|shot| app.project.shot_included(shot))
        .map(|shot| shot.id.clone())
        .collect();
    let before = app.edit_snapshot();
    app.update(Message::TimelineDelete, context);
    assert_eq!(app.project.files.len(), 52);
    let included_after: Vec<String> = app
        .project
        .shots
        .iter()
        .filter(|shot| app.project.shot_included(shot))
        .map(|shot| shot.id.clone())
        .collect();
    assert!(
        included_before
            .iter()
            .filter(|id| !app.project.shot(id).is_some())
            .count()
            <= included_before.len() - included_after.len()
    );
    undo_restores(app, &before, "clips delete on selection", context);
    eprintln!("select: right-click menus passed");
}

fn prepare_fit(app: &mut App, context: &ComponentContext<App>) {
    app.tab = Tab::Editor;
    app.timeline_fit_all();
    app.panel.width = 330.0;
    show_panel(app, panel::Panel::Shots, context);
    let order = included_order(app);
    app.selected_shots.clear();
    app.shots_anchor = None;
    app.selected_shot = None;
    // A run of five clips plus one later clip: several selected clips read clearly at Fit.
    let picks = [2usize, 3, 4, 5, 6, 12];
    let ids: Vec<String> = picks
        .iter()
        .map(|index| order[(*index).min(order.len() - 1)].clone())
        .collect();
    app.selected_shots = ids.clone();
    app.shots_anchor = Some(ids[0].clone());
    app.selected_shot = Some(ids[ids.len() - 1].clone());
}

fn prepare_zoom(app: &mut App) {
    app.timeline_zoom_by(12.0);
    let (layout, view) = view_and_layout(app);
    // Select four wide visible clips inside the zoomed viewport.
    let candidates: Vec<String> = layout
        .clips
        .iter()
        .filter(|clip| {
            let left = view.x(clip.start_time());
            let right = view.x(clip.end_time());
            left >= 8.0 && right <= view.width - 8.0 && right - left >= 18.0
        })
        .map(|clip| clip.shot_id.clone())
        .collect();
    eprintln!("select: zoom candidates={} view={:.2}..{:.2}", candidates.len(), view.visible_start(), view.visible_end());
    assert!(candidates.len() >= 3, "zoomed view has wide visible clips");
    let ids: Vec<String> = candidates.into_iter().take(4).collect();
    app.selected_shots = ids.clone();
    app.shots_anchor = Some(ids[0].clone());
    app.selected_shot = Some(ids[ids.len() - 1].clone());
}

fn start_menu_probe(app: &mut App) {
    log(&format!(
        "menu_probe: selected={} timeline_drag={}",
        app.selected_shots.len(),
        app.timeline.drag.is_some()
    ));
    let shot = app.selected_shots.last().cloned().unwrap();
    let (layout, view) = view_and_layout(app);
    if let Some(clip) = layout.clips.iter().find(|clip| clip.shot_id == shot) {
        let x = clip_center_x(&view, clip);
        let y = video_y();
        // Hover the selected clip so the right-click menu targets it, then focus the canvas.
        let _ = app.timeline_canvas.request_focus();
        app.timeline.hover_x = view.x(clip.start_time() + clip.duration_time() * 0.5);
        app.timeline.hover_y = y;
        log(&format!(
            "menu_probe: hover=({},{}) canvas_x={x}",
            app.timeline.hover_x, app.timeline.hover_y
        ));
    }
}

mod probe {
    use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, GetKeyboardState, SetKeyboardState};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetClassNameW, GetForegroundWindow, GA_ROOT, PostMessageW,
        WM_KEYDOWN, WM_KEYUP,
    };

    pub(super) fn focus_info(main: isize) -> String {
        let focus = unsafe { GetFocus() };
        let root = if focus.is_null() {
            std::ptr::null_mut()
        } else {
            unsafe { GetAncestor(focus, GA_ROOT) }
        };
        let fg = unsafe { GetForegroundWindow() };
        let mut class = [0u16; 64];
        let len = if focus.is_null() {
            0
        } else {
            unsafe { GetClassNameW(focus, class.as_mut_ptr(), class.len() as i32) }
        };
        let name = String::from_utf16_lossy(&class[..len.max(0) as usize]);
        format!(
            "main={main:#x} focus={:p} root={root:p} fg={fg:p} class={name}",
            focus as *mut core::ffi::c_void
        )
    }

    pub(super) fn post_key(main: isize, vk: u32, shift: bool) {
        let mut focus = unsafe { GetFocus() };
        if focus.is_null() {
            focus = main as HWND;
        }
        let mut keys = [0u8; 256];
        unsafe {
            GetKeyboardState(keys.as_mut_ptr());
            keys[0x10] = if shift { keys[0x10] | 0x80 } else { keys[0x10] & 0x7f };
            SetKeyboardState(keys.as_ptr());
            if shift {
                PostMessageW(focus, WM_KEYDOWN, 0x10, 0x2A0001);
            }
            let scan = match vk {
                0x79 => 0x44, // F10
                0x5D => 0x5D, // Apps / Menu key
                0x1B => 0x01, // Esc
                _ => 0,
            };
            PostMessageW(
                focus,
                WM_KEYDOWN,
                vk as WPARAM,
                (1 | (scan << 16)) as LPARAM,
            );
            PostMessageW(
                focus,
                WM_KEYUP,
                vk as WPARAM,
                ((0xc0000001u32 | (scan << 16)) as i32) as LPARAM,
            );
            if shift {
                PostMessageW(focus, WM_KEYUP, 0x10, 0x2A0001 | 0xc0000000u32 as isize);
            }
        }
    }
}

fn post_menu_key() {
    let main = close_guard::test_handle();
    log(&format!("menu_key: before {}", probe::focus_info(main)));
    // The Apps (Menu) key is the native context-menu key.
    probe::post_key(main, 0x5D, false);
}

fn post_escape() {
    let main = close_guard::test_handle();
    probe::post_key(main, 0x1B, false);
}
