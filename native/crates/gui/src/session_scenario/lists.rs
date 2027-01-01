use super::*;

thread_local! {
    static STAGE: Cell<u8> = const { Cell::new(0) };
    static WAIT_FROM: std::cell::RefCell<Option<Instant>> = const { std::cell::RefCell::new(None) };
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
            show_clips_demo(app, context);
            STAGE.set(2);
            false
        }
        2 => {
            if loading::capture("clips") {
                show_shots_demo(app, context);
                STAGE.set(3);
            }
            false
        }
        3 => {
            if loading::capture("shots") {
                app.panel.width = 280.0;
                STAGE.set(4);
            }
            false
        }
        4 => loading::capture("shots-280"),
        _ => true,
    }
}

fn setup(app: &mut App, context: &ComponentContext<App>) {
    if std::env::var_os("BORNCUT_BANNER_NARROW").is_some() {
        loading::narrow_window();
    }
    let fixture = PathBuf::from(std::env::var_os("BORNCUT_LISTS_PROJECT").unwrap());
    let mut project = Project::load(&fixture).unwrap();
    project.project_id = "lists-scenario".into();
    project.name = "project-54.json".into();
    let copy = borncut_core::local_data_dir().join("lists.borncut.json");
    project.save(&copy).unwrap();
    app.open_file(copy, context);
    assert!(matches!(app.screen, Screen::Main), "editor did not open");
    assert_eq!(app.project.files.len(), 54);
    assert_eq!(app.project.shots.len(), 194);
    STAGE.set(1);
}

/// The first rows' thumbnails and the preparation are done, or ten seconds passed.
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
    assert!(
        *before == app.edit_snapshot(),
        "{label}: one Undo did not restore the project and selection exactly"
    );
}

fn assertions(app: &mut App, context: &ComponentContext<App>) {
    clips_assertions(app, context);
    shots_assertions(app, context);
    typing_name_assertions(app, context);
    eprintln!("lists: clips and shots selection, actions and Undo passed");
}

fn typing_name_assertions(app: &mut App, context: &ComponentContext<App>) {
    use std::sync::atomic::Ordering;
    assert!(!app.typing_flag.load(Ordering::SeqCst));
    app.update(
        Message::TextInputFocus {
            field: "discord_mb",
            focused: true,
        },
        context,
    );
    app.update(
        Message::TextInputFocus {
            field: "export_name",
            focused: true,
        },
        context,
    );
    assert!(app.typing_flag.load(Ordering::SeqCst));
    app.update(
        Message::TextInputFocus {
            field: "export_name",
            focused: false,
        },
        context,
    );
    assert!(
        app.typing_flag.load(Ordering::SeqCst),
        "another focused text field still blocks shortcuts"
    );
    app.update(
        Message::TextInputFocus {
            field: "discord_mb",
            focused: false,
        },
        context,
    );
    assert!(!app.typing_flag.load(Ordering::SeqCst));
}

fn clips_assertions(app: &mut App, context: &ComponentContext<App>) {
    show_panel(app, panel::Panel::Clips, context);
    let order = app.clip_order();
    assert!(order.len() >= 8);
    let id = |index: usize| order[index].clone();
    app.update(Message::ClipListEmpty, context);
    assert!(app.selected_files.is_empty());

    // Plain, Ctrl, Shift and Ctrl+Shift clicks.
    app.update(Message::FileRowPressed(id(0), false, false), context);
    assert_eq!(app.selected_files, vec![id(0)]);
    app.update(Message::FileRowPressed(id(2), true, false), context);
    assert_eq!(app.selected_files, vec![id(0), id(2)]);
    app.update(Message::FileRowPressed(id(4), false, true), context);
    assert_eq!(app.selected_files, vec![id(2), id(3), id(4)]);
    app.update(Message::FileRowPressed(id(6), true, true), context);
    assert_eq!(app.selected_files, vec![id(2), id(3), id(4), id(5), id(6)]);
    // Ctrl+A selects all of the list used last; empty space clears.
    app.update(Message::SelectAllList, context);
    assert_eq!(app.selected_files, order);
    app.update(Message::ClipListEmpty, context);
    assert!(app.selected_files.is_empty());
    // Esc clears the list selection too.
    app.update(Message::FileRowPressed(id(0), false, false), context);
    app.update(Message::TimelineCancelGesture, context);
    assert!(app.selected_files.is_empty());

    // Checkbox on a selected row ticks/unticks every selected clip in one Undo step.
    app.update(Message::FileRowPressed(id(0), false, false), context);
    app.update(Message::FileRowPressed(id(1), true, false), context);
    app.update(Message::FileRowPressed(id(2), true, false), context);
    let before = app.edit_snapshot();
    app.update(Message::ClipIncludeClicked(id(1), false), context);
    for index in 0..3 {
        assert!(
            !app.project
                .clip_checked(app.project.file(&id(index)).unwrap())
        );
    }
    assert!(app.project.clip_checked(app.project.file(&id(3)).unwrap()));
    undo_restores(app, &before, "clip checkbox on selection", context);
    // Checkbox on an unselected row affects only that row.
    let before = app.edit_snapshot();
    app.update(Message::ClipIncludeClicked(id(5), false), context);
    assert!(app.project.clip_checked(app.project.file(&id(0)).unwrap()));
    assert!(!app.project.clip_checked(app.project.file(&id(5)).unwrap()));
    undo_restores(app, &before, "clip checkbox on unselected row", context);

    // Game choice applies to all selected, or only an unselected row.
    let before = app.edit_snapshot();
    app.update(Message::FileGameChanged(id(1), GameId::Valorant), context);
    for index in 0..3 {
        assert_eq!(app.project.file(&id(index)).unwrap().game, GameId::Valorant);
    }
    assert_eq!(app.project.file(&id(3)).unwrap().game, GameId::Apex);
    undo_restores(app, &before, "clip game on selection", context);
    let before = app.edit_snapshot();
    app.update(Message::FileGameChanged(id(5), GameId::Valorant), context);
    assert_eq!(app.project.file(&id(0)).unwrap().game, GameId::Apex);
    assert_eq!(app.project.file(&id(5)).unwrap().game, GameId::Valorant);
    undo_restores(app, &before, "clip game on unselected row", context);

    // "..." Remove on a selected row removes all selected, one Undo restores them and the selection.
    let before = app.edit_snapshot();
    app.update(Message::ClipMenuRemove(id(1)), context);
    assert_eq!(app.project.files.len(), 51);
    for index in 0..3 {
        assert!(app.project.file(&id(index)).is_none());
    }
    undo_restores(app, &before, "clip menu remove on selection", context);
    assert_eq!(app.project.files.len(), 54);
    assert_eq!(app.selected_files, vec![id(0), id(1), id(2)]);
    // Remove on an unselected row removes only that row.
    app.update(Message::FileRowPressed(id(0), false, false), context);
    let before = app.edit_snapshot();
    app.update(Message::ClipMenuRemove(id(4)), context);
    assert_eq!(app.project.files.len(), 53);
    assert!(app.project.file(&id(0)).is_some());
    assert!(app.project.file(&id(4)).is_none());
    undo_restores(app, &before, "clip menu remove on unselected row", context);
    assert_eq!(app.selected_files, vec![id(0)]);

    // Delete removes the selected clips; hidden selections are cleared by leaving the panel.
    app.update(Message::FileRowPressed(id(0), false, false), context);
    app.update(Message::FileRowPressed(id(1), true, false), context);
    let before = app.edit_snapshot();
    app.update(Message::TimelineDelete, context);
    assert_eq!(app.project.files.len(), 52);
    undo_restores(app, &before, "clip delete on selection", context);

    // Clips selection is gone after switching to Shots; Delete and Ctrl+A do nothing on Export.
    show_panel(app, panel::Panel::Shots, context);
    assert!(app.selected_files.is_empty());
    app.go_to(Tab::Export, context);
    app.selected_files = vec![id(0)];
    app.selected_shots = vec![app.project.shots[0].id.clone()];
    let files = app.project.files.len();
    let enabled = app.project.shots[0].enabled;
    app.update(Message::TimelineDelete, context);
    assert_eq!(app.project.files.len(), files);
    assert_eq!(app.project.shots[0].enabled, enabled);
    for list in [
        crate::selection::ListKind::Clips,
        crate::selection::ListKind::Shots,
    ] {
        app.last_list = Some(list);
        app.update(Message::SelectAllList, context);
        assert_eq!(app.selected_files, vec![id(0)], "Ctrl+A changed clips on Export");
        assert_eq!(
            app.selected_shots,
            vec![app.project.shots[0].id.clone()],
            "Ctrl+A changed shots on Export"
        );
    }
    app.selected_files.clear();
    app.selected_shots.clear();
    app.last_list = None;
    app.go_to(Tab::Editor, context);
    show_panel(app, panel::Panel::Clips, context);

    // Undo snapshots hold both the new export fields and the clip selection.
    app.update(Message::FileRowPressed(id(0), false, false), context);
    app.update(Message::FileRowPressed(id(1), true, false), context);
    let before = app.edit_snapshot();
    assert_eq!(before.selected_files, vec![id(0), id(1)]);
    app.update(Message::ExportNameChanged("Named export".into()), context);
    let named = app.edit_snapshot();
    assert!(before != named);
    assert_eq!(named.export.export_name, "Named export");
    assert_eq!(named.selected_files, before.selected_files);
    app.update(Message::Undo, context);
    assert!(
        app.edit_snapshot() == before,
        "undo name kept clip selection"
    );
    app.update(Message::Redo, context);
    assert!(
        app.edit_snapshot() == named,
        "redo name kept clip selection"
    );
    app.update(Message::Undo, context);

    let before = app.edit_snapshot();
    app.update(Message::PlatformToggled(Platform::Instagram, true), context);
    let toggled = app.edit_snapshot();
    assert!(toggled.export.instagram);
    assert_eq!(toggled.selected_files, before.selected_files);
    app.update(Message::Undo, context);
    assert!(
        app.edit_snapshot() == before,
        "undo platform kept clip selection"
    );
    app.update(Message::PlatformToggled(Platform::Instagram, true), context);
    let before = app.edit_snapshot();
    app.update(
        Message::PlatformQualityChanged(Platform::Instagram, Some(2)),
        context,
    );
    assert_eq!(
        app.project.export.platform_quality(Platform::Instagram),
        QualityLevel::Highest
    );
    app.update(Message::Undo, context);
    assert!(
        app.edit_snapshot() == before,
        "undo quality kept clip selection"
    );
    assert_eq!(
        app.project.export.platform_quality(Platform::Instagram),
        QualityLevel::Standard
    );
    app.update(Message::Undo, context);
}

fn shots_assertions(app: &mut App, context: &ComponentContext<App>) {
    show_panel(app, panel::Panel::Shots, context);
    let ids: Vec<String> = app.visible_shots().map(|shot| shot.id.clone()).collect();
    assert!(ids.len() >= 8);
    let id = |index: usize| ids[index].clone();
    app.update(Message::ShotListEmpty, context);
    assert!(app.selected_shots.is_empty());
    assert!(app.selected_shot.is_none());

    app.update(Message::ShotRowPressed(id(0), false, false), context);
    assert_eq!(app.selected_shots, vec![id(0)]);
    assert_eq!(app.selected_shot.as_deref(), Some(id(0).as_str()));
    app.update(Message::ShotRowPressed(id(2), true, false), context);
    assert_eq!(app.selected_shots, vec![id(0), id(2)]);
    assert_eq!(app.selected_shot.as_deref(), Some(id(2).as_str()));
    app.update(Message::ShotRowPressed(id(4), false, true), context);
    assert_eq!(app.selected_shots, vec![id(2), id(3), id(4)]);
    assert_eq!(app.selected_shot.as_deref(), Some(id(4).as_str()));
    app.update(Message::ShotRowPressed(id(5), true, true), context);
    assert_eq!(app.selected_shots, vec![id(2), id(3), id(4), id(5)]);
    assert_eq!(app.selected_shot.as_deref(), Some(id(5).as_str()));
    // Undo snapshots hold both the new export fields and the shots selection.
    let before = app.edit_snapshot();
    assert_eq!(before.selected_shots, vec![id(2), id(3), id(4), id(5)]);
    app.update(Message::PlatformToggled(Platform::Facebook, true), context);
    let toggled = app.edit_snapshot();
    assert!(toggled.export.facebook);
    assert_eq!(toggled.selected_shots, before.selected_shots);
    app.update(Message::Undo, context);
    assert!(
        app.edit_snapshot() == before,
        "undo platform kept shots selection"
    );
    let before = app.edit_snapshot();
    app.update(Message::ExportNameChanged("Shots export".into()), context);
    let named = app.edit_snapshot();
    assert_eq!(named.export.export_name, "Shots export");
    assert_eq!(named.selected_shots, before.selected_shots);
    app.update(Message::Undo, context);
    assert!(
        app.edit_snapshot() == before,
        "undo name kept shots selection"
    );
    // Esc clears the shots selection and its preview.
    app.update(Message::TimelineCancelGesture, context);
    assert!(app.selected_shots.is_empty());
    assert!(app.selected_shot.is_none());

    // Ctrl+A selects every visible shot.
    app.update(Message::ShotRowPressed(id(0), false, false), context);
    app.update(Message::SelectAllList, context);
    assert_eq!(app.selected_shots, ids);
    assert_eq!(app.selected_shot.as_deref(), Some(id(0).as_str()));
    app.update(Message::ShotListEmpty, context);
    assert!(app.selected_shots.is_empty());

    // Pick three enabled shots for the actions.
    let mut picked = Vec::new();
    for index in 0..ids.len() {
        if app
            .project
            .shot(&ids[index])
            .is_some_and(|shot| shot.enabled && app.project.shot_included(shot))
        {
            picked.push(index);
            if picked.len() == 3 {
                break;
            }
        }
    }
    while picked.len() < 3 {
        picked.push(picked.len());
    }
    let (a, b, c) = (id(picked[0]), id(picked[1]), id(picked[2]));
    let select_abc = |app: &mut App, context: &ComponentContext<App>| {
        app.update(Message::ShotListEmpty, context);
        app.update(Message::ShotRowPressed(a.clone(), false, false), context);
        app.update(Message::ShotRowPressed(b.clone(), true, false), context);
        app.update(Message::ShotRowPressed(c.clone(), true, false), context);
        assert_eq!(app.selected_shots, vec![a.clone(), b.clone(), c.clone()]);
    };

    // Checkbox on a selected row unticks all selected in one Undo step.
    select_abc(app, context);
    let other_id = id(0);
    let other_enabled = app.project.shot(&other_id).unwrap().enabled;
    let before = app.edit_snapshot();
    app.update(Message::ShotIncludeClicked(b.clone(), false), context);
    for shot_id in [&a, &b, &c] {
        assert!(!app.project.shot(shot_id).unwrap().enabled);
    }
    if ![&a, &b, &c].contains(&&other_id) {
        assert_eq!(app.project.shot(&other_id).unwrap().enabled, other_enabled);
    }
    undo_restores(app, &before, "shot checkbox on selection", context);
    // Checkbox on an unselected row affects only that row.
    let unselected = (0..ids.len())
        .map(id)
        .find(|shot_id| !app.selected_shots.contains(shot_id))
        .unwrap();
    let was = app.project.shot(&unselected).unwrap().enabled;
    let before = app.edit_snapshot();
    app.update(
        Message::ShotIncludeClicked(unselected.clone(), !was),
        context,
    );
    assert_eq!(app.project.shot(&unselected).unwrap().enabled, !was);
    assert_eq!(app.project.shot(&a).unwrap().enabled, true);
    undo_restores(app, &before, "shot checkbox on unselected row", context);

    // Star on a selected row stars/unstars all selected in one Undo step.
    select_abc(app, context);
    let before = app.edit_snapshot();
    let target = app.project.shot(&b).unwrap().starred;
    app.update(Message::ToggleStar(b.clone()), context);
    for shot_id in [&a, &b, &c] {
        assert_eq!(app.project.shot(shot_id).unwrap().starred, !target);
    }
    undo_restores(app, &before, "shot star on selection", context);
    // Star on an unselected row affects only that row.
    let before = app.edit_snapshot();
    let target = app.project.shot(&unselected).unwrap().starred;
    app.update(Message::ToggleStar(unselected.clone()), context);
    assert_eq!(app.project.shot(&unselected).unwrap().starred, !target);
    assert_eq!(app.project.shot(&a).unwrap().starred, false);
    undo_restores(app, &before, "shot star on unselected row", context);

    // Delete unties only the selected shots from the timeline, in one Undo step.
    select_abc(app, context);
    let other_id = id(0);
    let other_enabled = app.project.shot(&other_id).unwrap().enabled;
    let before = app.edit_snapshot();
    app.update(Message::TimelineDelete, context);
    for shot_id in [&a, &b, &c] {
        assert!(!app.project.shot(shot_id).unwrap().enabled);
    }
    if ![&a, &b, &c].contains(&&other_id) {
        assert_eq!(app.project.shot(&other_id).unwrap().enabled, other_enabled);
    }
    undo_restores(app, &before, "shot delete on selection", context);

    // A hidden shots selection (Clips panel open) is not touched by Delete.
    show_panel(app, panel::Panel::Clips, context);
    assert!(app.selected_shots.is_empty());
    let before = app.edit_snapshot();
    // Put a selection back behind the Clips panel as a stale state guard.
    app.selected_shots = vec![a.clone()];
    app.update(Message::TimelineDelete, context);
    assert!(app.project.shot(&a).unwrap().enabled);
    let mut after = app.edit_snapshot();
    after.selected_shots = before.selected_shots.clone();
    assert!(after == before, "Delete changed a hidden shots selection");
    app.selected_shots.clear();
    show_panel(app, panel::Panel::Shots, context);
}

fn show_clips_demo(app: &mut App, context: &ComponentContext<App>) {
    show_panel(app, panel::Panel::Clips, context);
    app.panel.width = 340.0;
    app.update(Message::ClipListEmpty, context);
    let order = app.clip_order();
    app.update(
        Message::FileRowPressed(order[0].clone(), false, false),
        context,
    );
    app.update(
        Message::FileRowPressed(order[1].clone(), true, false),
        context,
    );
    app.update(
        Message::FileRowPressed(order[2].clone(), true, false),
        context,
    );
    app.update(
        Message::FileRowPressed(order[5].clone(), true, false),
        context,
    );
}

fn show_shots_demo(app: &mut App, context: &ComponentContext<App>) {
    show_panel(app, panel::Panel::Shots, context);
    let ids: Vec<String> = app.visible_shots().map(|shot| shot.id.clone()).collect();
    app.update(Message::ShotListEmpty, context);
    app.update(
        Message::ShotRowPressed(ids[1].clone(), false, false),
        context,
    );
    app.update(
        Message::ShotRowPressed(ids[0].clone(), true, false),
        context,
    );
    app.update(
        Message::ShotRowPressed(ids[3].clone(), true, false),
        context,
    );
    // The third selected shot is the primary one for preview and timeline.
    assert_eq!(app.selected_shot.as_deref(), Some(ids[3].as_str()));
}
