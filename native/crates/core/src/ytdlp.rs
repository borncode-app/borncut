//! Shared yt-dlp failure classification for YouTube links and songs.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    DiskFull,
    Private,
    MembersOnly,
    AgeRestricted,
    NotStarted,
    Live,
    TooLong,
    TooLarge,
    Unavailable,
    SignIn,
    Network,
    NeedsUpdate,
    Other,
}

/// Lower-case only the `ERROR:` lines when present; otherwise use the whole output.
fn classification_text(output: &str) -> String {
    let errors: Vec<&str> = output
        .lines()
        .filter(|line| line.trim_start().to_ascii_lowercase().starts_with("error:"))
        .collect();
    if errors.is_empty() {
        output.to_ascii_lowercase()
    } else {
        errors.join("\n").to_ascii_lowercase()
    }
}

pub(crate) fn classify(output: &str) -> Failure {
    let lower = classification_text(output);
    let has = |needles: &[&str]| needles.iter().any(|needle| lower.contains(needle));
    if has(&[
        "no space left",
        "not enough space",
        "disk full",
        "disk is full",
    ]) {
        Failure::DiskFull
    } else if has(&["private video", "video is private"]) {
        Failure::Private
    } else if has(&["members-only", "members only", "join this channel"]) {
        Failure::MembersOnly
    } else if has(&["confirm your age", "age-restricted", "age restricted"]) {
        Failure::AgeRestricted
    } else if has(&["will begin", "premieres in", "not yet started"]) {
        Failure::NotStarted
    } else if has(&["is live", "live stream", "premieres"]) {
        Failure::Live
    } else if has(&[
        "didn't pass filter",
        "does not pass filter",
        "match-filter",
        "match filter",
    ]) {
        Failure::TooLong
    } else if has(&["max-filesize", "larger than max", "file is larger"]) {
        Failure::TooLarge
    } else if has(&[
        "has been removed",
        "video unavailable",
        "no longer available",
    ]) {
        Failure::Unavailable
    } else if has(&["sign in", "not a bot", "cookies"]) {
        Failure::SignIn
    } else if has(&[
        "getaddrinfo",
        "timed out",
        "connection",
        "unable to download",
        "http error 5",
        "incompleteread",
    ]) && !has(&["http error 403"])
    {
        Failure::Network
    } else if has(&[
        "nsig",
        "unable to extract",
        "javascript runtime",
        "js runtime",
        "player response",
        "n challenge",
        "signature extraction",
        "requested format is not available",
        "failed to decrypt",
        "update to the latest version",
        "po_token",
        "challenge",
        "http error 403",
    ]) {
        Failure::NeedsUpdate
    } else {
        Failure::Other
    }
}
