//! Keeps builds from the cargo tree (`...\target\...`) away from the user's real BornCut profile.
//!
//! An exe that runs from a build folder must name an isolated data folder in `BORNCUT_DATA_DIR`:
//! an absolute path outside `%APPDATA%\BornCut` and `%LOCALAPPDATA%\BornCut`. Without it the exe
//! refuses to start. Exes in dist folders are not affected.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

pub const DATA_DIR_ENV: &str = "BORNCUT_DATA_DIR";

/// Whether an exe runs from a cargo build tree.
pub fn is_build_tree(exe: &Path) -> bool {
    normalize(exe).contains("\\target\\")
}

/// Checks an exe's location against its data folder. `Err` carries the refusal text.
pub fn check(exe: &Path, data_dir: Option<&OsStr>, real_profiles: &[PathBuf]) -> Result<(), String> {
    if !is_build_tree(exe) {
        return Ok(());
    }
    let refuse = |why: &str| {
        format!(
            "BornCut refused to start: {why}.\n  exe: {}\n  An exe in native\\target must name an \
             isolated data folder: set {DATA_DIR_ENV} to an absolute folder outside \
             %APPDATA%\\BornCut and %LOCALAPPDATA%\\BornCut (scripts\\run_isolated.ps1 does this).",
            exe.display()
        )
    };
    let value = match data_dir {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => return Err(refuse(&format!("{DATA_DIR_ENV} is not set"))),
    };
    if !value.is_absolute() {
        return Err(refuse(&format!("{DATA_DIR_ENV} is not an absolute path")));
    }
    let dir = normalize(&value);
    let dir = dir.trim_end_matches('\\');
    for real in real_profiles {
        let real = normalize(real);
        let real = real.trim_end_matches('\\');
        if dir == real || dir.starts_with(&format!("{real}\\")) {
            return Err(refuse(&format!(
                "{DATA_DIR_ENV} points into the real BornCut profile"
            )));
        }
    }
    Ok(())
}

/// The user's real `%APPDATA%\BornCut` and `%LOCALAPPDATA%\BornCut`.
pub fn real_profiles() -> Vec<PathBuf> {
    ["APPDATA", "LOCALAPPDATA"]
        .iter()
        .filter_map(|var| std::env::var_os(var).filter(|value| !value.is_empty()))
        .map(|value| PathBuf::from(value).join("BornCut"))
        .collect()
}

/// Checks the running exe against the environment. Called first thing by the GUI, the CLI and
/// test binaries.
pub fn check_current() -> Result<(), String> {
    let exe = std::env::current_exe().unwrap_or_default();
    let env = std::env::var_os(DATA_DIR_ENV);
    check(&exe, env.as_deref(), &real_profiles())
}

fn normalize(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\").to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUILD_EXE: &str = r"C:\work\borncut\native\target\release\BornCut.exe";
    const DIST_EXE: &str = r"C:\work\borncut\dist-timeline-next9\BornCut.exe";
    const REAL: &str = r"C:\Users\someone\AppData\Roaming\BornCut";
    const REAL_LOCAL: &str = r"C:\Users\someone\AppData\Local\BornCut";

    fn real() -> Vec<PathBuf> {
        vec![PathBuf::from(REAL), PathBuf::from(REAL_LOCAL)]
    }

    #[test]
    fn dist_exe_starts_without_any_environment() {
        assert!(check(Path::new(DIST_EXE), None, &real()).is_ok());
    }

    #[test]
    fn build_exe_without_data_dir_refuses() {
        let err = check(Path::new(BUILD_EXE), None, &real()).unwrap_err();
        assert!(err.contains("BORNCUT_DATA_DIR is not set"), "{err}");
        let empty = check(Path::new(BUILD_EXE), Some(OsStr::new("")), &real()).unwrap_err();
        assert!(empty.contains("is not set"), "{empty}");
    }

    #[test]
    fn build_exe_with_relative_data_dir_refuses() {
        let err = check(Path::new(BUILD_EXE), Some(OsStr::new("test-output\\data")), &real())
            .unwrap_err();
        assert!(err.contains("not an absolute path"), "{err}");
    }

    #[test]
    fn build_exe_pointing_at_the_real_profile_refuses() {
        for dir in [REAL, REAL_LOCAL, r"C:\Users\someone\AppData\Roaming\BornCut\projects"] {
            let err = check(Path::new(BUILD_EXE), Some(OsStr::new(dir)), &real()).unwrap_err();
            assert!(err.contains("real BornCut profile"), "{dir}: {err}");
        }
    }

    #[test]
    fn real_profile_match_ignores_case_and_trailing_slashes() {
        let dir = r"c:\users\SOMEONE\appdata\roaming\borncut\";
        assert!(check(Path::new(BUILD_EXE), Some(OsStr::new(dir)), &real()).is_err());
    }

    #[test]
    fn isolated_folder_is_accepted() {
        let dir = r"C:\work\borncut\test-output\run-1\data";
        assert!(check(Path::new(BUILD_EXE), Some(OsStr::new(dir)), &real()).is_ok());
    }

    #[test]
    fn a_folder_that_only_shares_the_prefix_is_accepted() {
        let dir = r"C:\Users\someone\AppData\Roaming\BornCut-old";
        assert!(check(Path::new(BUILD_EXE), Some(OsStr::new(dir)), &real()).is_ok());
    }

    #[test]
    fn test_binaries_under_target_follow_the_same_rule() {
        let deps = r"C:\work\borncut\native\target\debug\deps\borncut_core-1234.exe";
        assert!(check(Path::new(deps), None, &real()).is_err());
        assert!(check(Path::new(deps), Some(OsStr::new(REAL)), &real()).is_err());
        let ok = r"C:\work\borncut\test-output\unit\data";
        assert!(check(Path::new(deps), Some(OsStr::new(ok)), &real()).is_ok());
    }
}
