//! What happens when the editor is left with changes: the save prompt's outcomes, the dirty
//! rule, and the labels Home shows. Pure functions, so every outcome can be tested without a
//! window.

use std::hash::{Hash, Hasher};

/// Where the user is going when the editor has unsaved changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leave {
    Home,
    NewProject,
    OpenFile,
    Close,
}

/// The save prompt's buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Save,
    DontSave,
    Cancel,
}

/// What the app does with the project before it moves on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Stay in the editor. Nothing is lost.
    Stay,
    /// Keep the project as the saved version in the library, then leave.
    Save,
    /// Put the saved version back over the draft, then leave.
    Revert,
    /// The project was never saved: its draft is removed, then leave.
    Discard,
}

/// The plan for a prompt answer. `saved` is whether the project was ever saved.
pub fn plan(choice: Choice, saved: bool) -> Plan {
    match (choice, saved) {
        (Choice::Cancel, _) => Plan::Stay,
        (Choice::Save, _) => Plan::Save,
        (Choice::DontSave, true) => Plan::Revert,
        (Choice::DontSave, false) => Plan::Discard,
    }
}

/// Open project is the one way out that can still be called off (the picker), so "Don't Save"
/// waits for a file before anything is reverted or removed.
pub fn waits_for_file(choice: Choice, leave: Leave) -> bool {
    choice == Choice::DontSave && leave == Leave::OpenFile
}

/// Where the app goes once the plan has run. `None` means it stays in the editor.
pub fn after(plan: Plan, leave: Leave, succeeded: bool) -> Option<Leave> {
    match plan {
        Plan::Stay => None,
        Plan::Save => succeeded.then_some(leave),
        Plan::Revert | Plan::Discard => Some(leave),
    }
}

/// Whether the editor has changes that a prompt must cover.
///
/// `saved` is the hash of the project as the saved file holds it, or `None` when there is no
/// readable saved file. With a file, any difference counts. Without one, the project counts
/// only when it holds something the user made (clips, shots, a song or a name).
pub fn is_dirty(saved: Option<u64>, current: u64, has_content: bool) -> bool {
    match saved {
        Some(saved) => saved != current,
        None => has_content,
    }
}

/// Stable hash of a project's JSON, for the dirty check.
pub fn hash_text(text: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// The name a new project gets: what it is and the day, "Montage 31 Dec", then
/// "Montage 31 Dec 2" and so on past names that are taken.
pub fn auto_name(what: &str, day: &str, taken: &[String]) -> String {
    let base = format!("{what} {day}");
    let free = |name: &str| !taken.iter().any(|other| other == name);
    if free(&base) {
        return base;
    }
    (2..)
        .map(|index| format!("{base} {index}"))
        .find(|name| free(name))
        .unwrap_or(base)
}

/// Whether `name` is still the one given at creation on `day`, before any game was known.
pub fn is_generic_name(name: &str, day: &str) -> bool {
    name.strip_prefix(&format!("Montage {day}"))
        .is_some_and(|rest| {
            rest.is_empty()
                || rest
                    .strip_prefix(' ')
                    .is_some_and(|number| number.parse::<u32>().is_ok())
        })
}

/// Length as Home shows it: `m:ss`, or `h:mm:ss` from an hour.
pub fn length_label(seconds: f64) -> String {
    let total = seconds.max(0.0).round() as u64;
    let (hours, minutes, secs) = (total / 3600, (total / 60) % 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's algorithm).
pub fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_prompt_answer_for_every_destination() {
        let destinations = [Leave::Home, Leave::NewProject, Leave::OpenFile, Leave::Close];
        for leave in destinations {
            // Cancel keeps the editor and the work, wherever the user was going.
            assert_eq!(after(plan(Choice::Cancel, true), leave, true), None);
            assert_eq!(after(plan(Choice::Cancel, false), leave, true), None);

            // Save writes into the library at once, saved before or not.
            for saved in [true, false] {
                assert_eq!(plan(Choice::Save, saved), Plan::Save);
            }
            assert_eq!(after(Plan::Save, leave, true), Some(leave));
            // A failed write keeps the editor: nothing is lost.
            assert_eq!(after(Plan::Save, leave, false), None);

            // Don't Save on a saved project drops only the changes since that save.
            assert_eq!(plan(Choice::DontSave, true), Plan::Revert);
            assert_eq!(after(Plan::Revert, leave, true), Some(leave));

            // Don't Save on a never-saved project discards its draft.
            assert_eq!(plan(Choice::DontSave, false), Plan::Discard);
            assert_eq!(after(Plan::Discard, leave, true), Some(leave));
        }
    }

    #[test]
    fn only_dont_save_before_the_open_picker_waits_for_a_file() {
        assert!(waits_for_file(Choice::DontSave, Leave::OpenFile));
        assert!(!waits_for_file(Choice::Save, Leave::OpenFile));
        assert!(!waits_for_file(Choice::Cancel, Leave::OpenFile));
        for leave in [Leave::Home, Leave::NewProject, Leave::Close] {
            assert!(!waits_for_file(Choice::DontSave, leave));
        }
    }

    #[test]
    fn no_prompt_without_changes() {
        let clean = hash_text("{\"a\":1}");
        assert!(!is_dirty(Some(clean), clean, true));
        assert!(is_dirty(Some(clean), hash_text("{\"a\":2}"), true));
        // Never saved: only real content counts.
        assert!(!is_dirty(None, clean, false));
        assert!(is_dirty(None, clean, true));
        // Saved file missing or unreadable: content counts.
        assert!(!is_dirty(None, clean, false));
    }

    #[test]
    fn automatic_names_stay_unique() {
        assert_eq!(auto_name("Montage", "31 Dec", &[]), "Montage 31 Dec");
        let taken = vec!["Montage 31 Dec".to_string(), "Montage 31 Dec 2".to_string()];
        assert_eq!(auto_name("Montage", "31 Dec", &taken), "Montage 31 Dec 3");
        assert!(is_generic_name("Montage 31 Dec", "31 Dec"));
        assert!(is_generic_name("Montage 31 Dec 3", "31 Dec"));
        assert!(!is_generic_name("Montage 31 Dec final", "31 Dec"));
        assert!(!is_generic_name("Apex Legends 31 Dec", "31 Dec"));
    }

    #[test]
    fn labels_for_length_and_date() {
        assert_eq!(length_label(0.0), "0:00");
        assert_eq!(length_label(243.4), "4:03");
        assert_eq!(length_label(3723.0), "1:02:03");
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2026, 12, 31) - days_from_civil(2026, 12, 30), 1);
        assert_eq!(days_from_civil(2024, 3, 1) - days_from_civil(2024, 2, 28), 2, "leap year");
    }
}
