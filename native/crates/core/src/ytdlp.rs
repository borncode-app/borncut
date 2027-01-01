//! Shared yt-dlp failure classification and sign-in retry for YouTube links and songs.

use std::fmt;
use std::time::{Duration, Instant};

use crate::CancelFlag;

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

/// Sign-in / not-a-bot failures are retried up to four more times (five attempts total).
pub const MAX_ATTEMPTS: u32 = 5;
/// Pauses before attempts 2 to 5, in seconds.
pub const RETRY_PAUSE_SECONDS: [u64; 4] = [3, 6, 10, 15];
/// yt-dlp options added on retries only: slow requests down a little.
pub const SLEEP_REQUESTS: [&str; 2] = ["--sleep-requests", "1"];
/// Shown after every attempt was refused by YouTube's sign-in check.
pub const BLOCKED_MESSAGE: &str =
    "YouTube is blocking downloads on this network. Try another network or add a file.";

/// Retry count and pauses. Production uses five attempts with 3, 6, 10 and 15 s pauses;
/// tests inject shorter pauses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetrySchedule {
    pub attempts: u32,
    pub pauses: Vec<Duration>,
}

impl RetrySchedule {
    pub fn new(attempts: u32, pauses: impl IntoIterator<Item = Duration>) -> Self {
        Self {
            attempts: attempts.max(1),
            pauses: pauses.into_iter().collect(),
        }
    }

    pub fn standard() -> Self {
        Self::new(MAX_ATTEMPTS, RETRY_PAUSE_SECONDS.map(Duration::from_secs))
    }
}

impl Default for RetrySchedule {
    fn default() -> Self {
        Self::standard()
    }
}

/// The retry that is about to start (or is running): `Trying again (2 of 5)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryStatus {
    pub attempt: u32,
    pub total: u32,
}

impl fmt::Display for RetryStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Trying again ({} of {})",
            self.attempt, self.total
        )
    }
}

impl RetryStatus {
    pub fn text(self) -> String {
        self.to_string()
    }
}

/// Result of one yt-dlp attempt passed to [`with_sign_in_retry`].
pub enum AttemptError<E> {
    Cancelled,
    /// The output classified as the sign-in / not-a-bot failure.
    SignIn(E),
    /// Any other failure; never retried.
    Other(E),
}

/// Result after the retry loop. `SignIn` carries the last attempt's error once every attempt
/// was refused.
pub enum RetryError<E> {
    Cancelled,
    SignIn(E),
    Other(E),
}

fn wait_pause(pause: Duration, cancel: &CancelFlag) -> bool {
    let deadline = Instant::now() + pause;
    loop {
        if cancel.is_cancelled() {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        std::thread::sleep((deadline - now).min(Duration::from_millis(25)));
    }
}

/// Runs `attempt` (numbered from 1) until it succeeds, fails with anything other than the
/// sign-in / not-a-bot failure, is cancelled, or all attempts are used. Only a classified
/// sign-in failure is retried; each retry waits its scheduled pause first and the wait stops
/// as soon as `cancel` is set. `on_wait` is called with the status of the coming retry before
/// the pause.
pub fn with_sign_in_retry<T, E>(
    cancel: &CancelFlag,
    schedule: &RetrySchedule,
    mut on_wait: impl FnMut(RetryStatus),
    mut attempt: impl FnMut(u32, u32) -> Result<T, AttemptError<E>>,
) -> Result<T, RetryError<E>> {
    let total = schedule.attempts.max(1);
    for attempt_number in 1..=total {
        if cancel.is_cancelled() {
            return Err(RetryError::Cancelled);
        }
        match attempt(attempt_number, total) {
            Ok(value) => return Ok(value),
            Err(AttemptError::Cancelled) => return Err(RetryError::Cancelled),
            Err(AttemptError::Other(error)) => return Err(RetryError::Other(error)),
            Err(AttemptError::SignIn(error)) => {
                if attempt_number == total {
                    return Err(RetryError::SignIn(error));
                }
                on_wait(RetryStatus {
                    attempt: attempt_number + 1,
                    total,
                });
                let pause = schedule
                    .pauses
                    .get((attempt_number - 1) as usize)
                    .copied()
                    .unwrap_or(Duration::ZERO);
                if !wait_pause(pause, cancel) {
                    return Err(RetryError::Cancelled);
                }
            }
        }
    }
    unreachable!("at least one attempt runs")
}
