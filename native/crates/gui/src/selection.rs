//! Multi-selection for the Clips and Shots lists: pure press rules, key-state
//! modifiers for real pointer events, selected-row colours and the short source name.

use windows_reactor::{Color, InputModifiers};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_SHIFT};

/// Which list was used last (Ctrl+A selects all of that list).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ListKind {
    Clips,
    Shots,
}

/// Applies one plain, Ctrl, Shift or Ctrl+Shift press to a list selection.
///
/// `order` is the list as shown (visible order). A plain press selects only `id`.
/// Ctrl toggles `id` and makes it the anchor. Shift selects the run from the anchor
/// to `id` in `order` and keeps the anchor. Ctrl+Shift adds that run to the present
/// selection. A Shift press with no usable anchor (never set, or removed by a
/// filter or a delete) acts like a plain press; Ctrl+Shift then acts like Ctrl.
pub(crate) fn apply_press(
    selected: &mut Vec<String>,
    anchor: &mut Option<String>,
    order: &[String],
    id: &str,
    ctrl: bool,
    shift: bool,
) {
    let position = |item: &str| order.iter().position(|candidate| candidate == item);
    let anchor_pos = anchor.as_deref().and_then(position);
    let target_pos = position(id);
    if ctrl && shift {
        match (anchor_pos, target_pos) {
            (Some(from), Some(to)) => {
                let (low, high) = if from <= to { (from, to) } else { (to, from) };
                for item in &order[low..=high] {
                    if !selected.contains(item) {
                        selected.push(item.clone());
                    }
                }
            }
            _ => {
                if target_pos.is_some() && !selected.contains(&id.to_string()) {
                    selected.push(id.to_string());
                }
                *anchor = Some(id.to_string());
            }
        }
        return;
    }
    if ctrl {
        match selected.iter().position(|picked| picked == id) {
            Some(index) => {
                selected.remove(index);
            }
            None => selected.push(id.to_string()),
        }
        *anchor = Some(id.to_string());
        return;
    }
    if shift && let (Some(from), Some(to)) = (anchor_pos, target_pos) {
        let (low, high) = if from <= to { (from, to) } else { (to, from) };
        *selected = order[low..=high].to_vec();
        return;
    }
    *selected = vec![id.to_string()];
    *anchor = Some(id.to_string());
}

/// Whether a row action (checkbox, star, menu) targets the whole selection: only
/// when the acted row is selected, otherwise just that row.
pub(crate) fn row_targets(selected: &[String], row: &str) -> Vec<String> {
    if selected.iter().any(|id| id == row) {
        selected.to_vec()
    } else {
        vec![row.to_string()]
    }
}

/// The primary shot after a press: the pressed shot when it is still selected,
/// else the previous primary if it remains, else the last selected shot.
pub(crate) fn primary_after(
    selected: &[String],
    current: Option<&str>,
    pressed: &str,
) -> Option<String> {
    if selected.iter().any(|id| id == pressed) {
        return Some(pressed.to_string());
    }
    if let Some(current) = current
        && selected.iter().any(|id| id == current)
    {
        return Some(current.to_string());
    }
    selected.last().cloned()
}

/// Reads the modifier keys straight from Windows. WinUI's pointer event modifiers
/// come from the WinRT keyboard source, which can report none while the key is
/// held; the physical state is what the user is pressing.
pub(crate) fn key_modifiers() -> (bool, bool) {
    let down = |key: u16| unsafe { (GetAsyncKeyState(i32::from(key)) as u16 & 0x8000) != 0 };
    (down(VK_CONTROL), down(VK_SHIFT))
}

/// Keeps a press working with either source: the event's modifiers or the key state.
pub(crate) fn press_modifiers(modifiers: InputModifiers, key_state: (bool, bool)) -> (bool, bool) {
    (
        modifiers.contains(InputModifiers::CONTROL) || key_state.0,
        modifiers.contains(InputModifiers::SHIFT) || key_state.1,
    )
}

/// The light fill behind a selected row, dark and light themes.
pub(crate) fn selected_fill(dark: bool) -> Color {
    let (r, g, b) = crate::pointer::accent(dark);
    if dark {
        Color::argb(40, r, g, b)
    } else {
        Color::argb(30, r, g, b)
    }
}

/// The short source shown in a shot row, beside its duration.
///
/// ShadowPlay names (a date, a dash and a clock) become `MM.DD HH:MM`; any other
/// name keeps its file stem. The full file name stays available as the tooltip.
pub(crate) fn source_label(file_name: &str) -> String {
    if let Some(label) = shadowplay_label(file_name) {
        return label;
    }
    let stem = file_name
        .rsplit_once('.')
        .map_or(file_name, |(stem, extension)| {
            if extension.chars().all(|c| c.is_ascii_alphanumeric()) {
                stem
            } else {
                file_name
            }
        });
    stem.to_string()
}

/// `... YYYY.MM.DD - HH.MM.SS.xx....` -> `MM.DD HH:MM`.
fn shadowplay_label(name: &str) -> Option<String> {
    let bytes = name.as_bytes();
    let digits = |at: usize, count: usize| {
        at + count <= bytes.len() && bytes[at..at + count].iter().all(u8::is_ascii_digit)
    };
    for start in 0..bytes.len() {
        // YYYY.MM.DD - HH.MM.SS.xx
        if !digits(start, 4)
            || !digits(start + 5, 2)
            || !digits(start + 8, 2)
            || !digits(start + 13, 2)
            || !digits(start + 16, 2)
            || !digits(start + 19, 2)
            || !digits(start + 22, 2)
        {
            continue;
        }
        let sep = |at: usize, c: u8| bytes.get(at) == Some(&c);
        if !(sep(start + 4, b'.')
            && sep(start + 7, b'.')
            && sep(start + 10, b' ')
            && sep(start + 11, b'-')
            && sep(start + 12, b' ')
            && sep(start + 15, b'.')
            && sep(start + 18, b'.')
            && sep(start + 21, b'.'))
        {
            continue;
        }
        let text = |from: usize, count: usize| &name[from..from + count];
        return Some(format!(
            "{}.{} {}:{}",
            text(start + 5, 2),
            text(start + 8, 2),
            text(start + 13, 2),
            text(start + 16, 2)
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(items: &[&str]) -> Vec<String> {
        items.iter().map(|id| id.to_string()).collect()
    }

    #[test]
    fn plain_ctrl_shift_and_ctrl_shift_presses() {
        let order = ids(&["a", "b", "c", "d", "e"]);
        let mut selected = Vec::new();
        let mut anchor = None;
        apply_press(&mut selected, &mut anchor, &order, "b", false, false);
        assert_eq!(selected, ids(&["b"]));
        apply_press(&mut selected, &mut anchor, &order, "d", true, false);
        assert_eq!(selected, ids(&["b", "d"]));
        apply_press(&mut selected, &mut anchor, &order, "d", true, false);
        assert_eq!(selected, ids(&["b"]));
        apply_press(&mut selected, &mut anchor, &order, "e", false, true);
        assert_eq!(selected, ids(&["d", "e"]));
        apply_press(&mut selected, &mut anchor, &order, "a", false, true);
        assert_eq!(selected, ids(&["a", "b", "c", "d"]));
        assert_eq!(anchor.as_deref(), Some("d"));
        // Ctrl+Shift adds the run without dropping the rest.
        apply_press(&mut selected, &mut anchor, &order, "e", true, true);
        assert_eq!(selected, ids(&["a", "b", "c", "d", "e"]));
        // Plain press collapses to one.
        apply_press(&mut selected, &mut anchor, &order, "c", false, false);
        assert_eq!(selected, ids(&["c"]));
        assert_eq!(anchor.as_deref(), Some("c"));
    }

    #[test]
    fn random_press_sequences_keep_the_selection_valid() {
        // Deterministic property loop over plain, Ctrl, Shift and Ctrl+Shift presses.
        let order = ids(&["a", "b", "c", "d", "e", "f", "g", "h"]);
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut selected: Vec<String> = Vec::new();
        let mut anchor: Option<String> = None;
        for step in 0..2000 {
            let id = order[(next() as usize) % order.len()].clone();
            let ctrl = next() % 2 == 0;
            let shift = next() % 2 == 0;
            let before_anchor = anchor.clone();
            let before_selection = selected.clone();
            apply_press(&mut selected, &mut anchor, &order, &id, ctrl, shift);
            let mut unique = selected.clone();
            unique.sort();
            unique.dedup();
            assert_eq!(unique.len(), selected.len(), "step {step}: no duplicate ids");
            assert!(
                selected.iter().all(|item| order.contains(item)),
                "step {step}: only ids from the list"
            );
            assert!(
                anchor.as_ref().is_some_and(|item| order.contains(item)),
                "step {step}: anchor stays in the list"
            );
            if !ctrl && !shift {
                assert_eq!(selected, vec![id.clone()], "step {step}: plain selects one");
                assert_eq!(anchor, Some(id.clone()));
            } else if ctrl && !shift {
                let mut expected = before_selection.clone();
                if let Some(index) = expected.iter().position(|item| *item == id) {
                    expected.remove(index);
                } else {
                    expected.push(id.clone());
                }
                assert_eq!(selected, expected, "step {step}: Ctrl toggles once");
                assert_eq!(anchor, Some(id.clone()));
            } else if shift && !ctrl && before_anchor.is_some() {
                let from = order.iter().position(|x| Some(x) == before_anchor.as_ref()).unwrap();
                let to = order.iter().position(|x| *x == id).unwrap();
                let (low, high) = if from <= to { (from, to) } else { (to, from) };
                assert_eq!(selected, order[low..=high].to_vec(), "step {step}: Shift is a range");
                assert_eq!(anchor, before_anchor);
            }
        }
    }

    #[test]
    fn range_follows_the_visible_order_across_filters_and_reorder() {
        // Filter hides b and d: the range is in the visible order, not the project order.
        let visible = ids(&["a", "c", "e", "f"]);
        let mut selected = Vec::new();
        let mut anchor = None;
        apply_press(&mut selected, &mut anchor, &visible, "a", false, false);
        apply_press(&mut selected, &mut anchor, &visible, "e", false, true);
        assert_eq!(selected, ids(&["a", "c", "e"]));
        // After a reorder the same anchor and target cover the new visible run.
        let reordered = ids(&["f", "e", "a", "c"]);
        apply_press(&mut selected, &mut anchor, &reordered, "e", false, true);
        assert_eq!(selected, ids(&["e", "a"]));
    }

    #[test]
    fn anchor_removed_or_missing_falls_back_to_a_plain_press() {
        let order = ids(&["a", "b", "c"]);
        let mut selected = ids(&["a"]);
        let mut anchor = Some("gone".to_string());
        apply_press(&mut selected, &mut anchor, &order, "c", false, true);
        assert_eq!(selected, ids(&["c"]));
        assert_eq!(anchor.as_deref(), Some("c"));
        // Ctrl+Shift with no anchor adds only the pressed item.
        let mut selected = ids(&["a"]);
        let mut anchor = None;
        apply_press(&mut selected, &mut anchor, &order, "b", true, true);
        assert_eq!(selected, ids(&["a", "b"]));
        assert_eq!(anchor.as_deref(), Some("b"));
    }

    #[test]
    fn row_actions_target_the_selection_only_when_the_row_is_in_it() {
        let selected = ids(&["a", "c"]);
        assert_eq!(row_targets(&selected, "c"), ids(&["a", "c"]));
        assert_eq!(row_targets(&selected, "b"), ids(&["b"]));
    }

    #[test]
    fn primary_follows_the_remaining_selection() {
        let selected = ids(&["a", "b"]);
        assert_eq!(
            primary_after(&selected, Some("a"), "b").as_deref(),
            Some("b")
        );
        assert_eq!(
            primary_after(&ids(&["b"]), Some("a"), "a").as_deref(),
            Some("b")
        );
        assert_eq!(primary_after(&[], Some("a"), "a"), None);
    }

    #[test]
    fn pointer_modifiers_combine_event_and_key_state() {
        assert_eq!(
            press_modifiers(InputModifiers::NONE, (true, false)),
            (true, false)
        );
        assert_eq!(
            press_modifiers(InputModifiers::SHIFT, (false, false)),
            (false, true)
        );
        assert_eq!(
            press_modifiers(
                {
                    let mut combined = InputModifiers::CONTROL;
                    combined |= InputModifiers::SHIFT;
                    combined
                },
                (false, false)
            ),
            (true, true)
        );
    }

    #[test]
    fn shadowplay_names_shorten_and_other_names_keep_the_stem() {
        assert_eq!(
            source_label("Apex Legends 2026.12.22 - 01.19.35.02.DVR.mp4"),
            "12.22 01:19"
        );
        assert_eq!(
            source_label("VALORANT 2025.01.03 - 23.05.59.11.DVR.mp4"),
            "01.03 23:05"
        );
        assert_eq!(source_label("My clip.final.mp4"), "My clip.final");
        assert_eq!(source_label("plain"), "plain");
        // Not a date and clock pattern: keep the stem.
        assert_eq!(
            source_label("Apex Legends 2026.12.22 - 01.19.35.mp4"),
            "Apex Legends 2026.12.22 - 01.19.35"
        );
    }
}
