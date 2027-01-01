//! Finds the player's own kills in Valorant's kill feed.
//!
//! The game outlines the feed rows that involve the recording player: a solid yellow end cap on
//! the side the player is on, killer left and victim right. So an own kill is a row with a cap on
//! the left and none on the right; a death has only the right one, and a self-revive has both.
//! No text and no picture is compared, so names, language and skins do not matter. The row must
//! also read as own-team green on the left and enemy red on the right.
//!
//! Everything here works on the top-right crop of the frame scaled to [`FEED_W`] x [`FEED_H`],
//! which is its size at 1080p.

/// The crop at 1080p: this wide from the right edge, this tall from [`FEED_TOP`] pixels down.
pub const FEED_W: usize = 576;
pub const FEED_H: usize = 432;
pub const FEED_TOP: usize = 72;

/// A cap is a block of yellow columns, measured at 12 wide and 34 to 35 tall.
const CAP_WIDTH: std::ops::RangeInclusive<usize> = 9..=15;
const CAP_HEIGHT: std::ops::RangeInclusive<usize> = 30..=38;
/// Caps this far right sit on the victim side.
const VICTIM_CAP_X: usize = 528;
/// Rows compared by their white text and weapon picture.
const SIGNATURE_HEIGHT: usize = 34;

/// One own kill row as it shows in one frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    /// Left edge of the killer cap; tells how wide the row is.
    pub x: usize,
    /// Top of the row.
    pub y: usize,
    /// Which pixels of the row are white, as bits.
    signature: Vec<u64>,
}

impl Row {
    /// Whether both are pictures of the same feed row (it moves up, but keeps its content).
    pub fn same_as(&self, other: &Row) -> bool {
        if self.x.abs_diff(other.x) > 3 {
            return false;
        }
        let (mut both, mut either) = (0u32, 0u32);
        for (a, b) in self.signature.iter().zip(&other.signature) {
            both += (a & b).count_ones();
            either += (a | b).count_ones();
        }
        either > 0 && both * 2 >= either
    }
}

fn pixel(frame: &[u8], x: usize, y: usize) -> (i32, i32, i32) {
    let i = (y * FEED_W + x) * 3;
    (
        i32::from(frame[i]),
        i32::from(frame[i + 1]),
        i32::from(frame[i + 2]),
    )
}

fn is_yellow((r, g, b): (i32, i32, i32)) -> bool {
    r >= 180 && g >= 190 && b <= 175 && g - b >= 50 && r - b >= 40
}

fn is_ally((r, g, b): (i32, i32, i32)) -> bool {
    g >= 80 && g - r >= 25 && b > r
}

fn is_enemy((r, g, b): (i32, i32, i32)) -> bool {
    r >= 140 && r - g >= 50 && r - b >= 40
}

fn is_white((r, g, b): (i32, i32, i32)) -> bool {
    // Text and weapon are pure white; a bright sky behind a row is tinted.
    r.min(g).min(b) >= 225 && r.max(g).max(b) - r.min(g).min(b) <= 25
}

#[derive(Clone, Copy)]
struct Cap {
    x0: usize,
    x1: usize,
    top: usize,
    bottom: usize,
}

/// Solid yellow blocks of the size of a feed row's end cap.
fn caps(frame: &[u8]) -> Vec<Cap> {
    let mut blocks: Vec<Cap> = Vec::new();
    for x in 0..FEED_W {
        let mut run = 0;
        for y in 0..=FEED_H {
            if y < FEED_H && is_yellow(pixel(frame, x, y)) {
                run += 1;
                continue;
            }
            if run >= 20 {
                let (top, bottom) = (y - run, y);
                let joined = blocks.iter_mut().find(|c| {
                    x - c.x1 <= 3 && bottom.min(c.bottom).saturating_sub(top.max(c.top)) >= 16
                });
                match joined {
                    Some(c) => {
                        c.x1 = x;
                        c.top = c.top.min(top);
                        c.bottom = c.bottom.max(bottom);
                    }
                    None => blocks.push(Cap {
                        x0: x,
                        x1: x,
                        top,
                        bottom,
                    }),
                }
            }
            run = 0;
        }
    }
    blocks.retain(|c| {
        CAP_WIDTH.contains(&(c.x1 - c.x0 + 1)) && CAP_HEIGHT.contains(&(c.bottom - c.top))
    });
    blocks
}

fn share(
    frame: &[u8],
    xs: std::ops::Range<usize>,
    top: usize,
    test: fn((i32, i32, i32)) -> bool,
) -> f32 {
    let (mut hits, mut all) = (0, 0);
    for y in top + 3..(top + SIGNATURE_HEIGHT - 3).min(FEED_H) {
        for x in xs.clone() {
            all += 1;
            hits += usize::from(test(pixel(frame, x, y)));
        }
    }
    hits as f32 / all.max(1) as f32
}

/// The own kill rows of one RGB24 crop of [`FEED_W`] x [`FEED_H`].
pub fn own_kill_rows(frame: &[u8]) -> Vec<Row> {
    if frame.len() != FEED_W * FEED_H * 3 {
        return Vec::new();
    }
    let all = caps(frame);
    all.iter()
        .filter(|cap| cap.x1 < VICTIM_CAP_X)
        // The narrowest row still has the weapon and two names.
        .filter(|cap| cap.x0 + 200 <= FEED_W)
        // Both ends marked is the player reviving.
        .filter(|cap| {
            !all.iter()
                .any(|other| other.x1 >= VICTIM_CAP_X && other.top.abs_diff(cap.top) < 17)
        })
        .filter(|cap| {
            let from = cap.x1 + 1;
            share(frame, from + 40..from + 140, cap.top, is_ally) >= 0.35
                && share(frame, FEED_W - 120..FEED_W - 30, cap.top, is_enemy) >= 0.30
        })
        .map(|cap| {
            let mut signature = vec![0u64; (FEED_W * SIGNATURE_HEIGHT).div_ceil(64)];
            for dy in 0..SIGNATURE_HEIGHT.min(FEED_H - cap.top) {
                for x in cap.x1 + 1..FEED_W {
                    if is_white(pixel(frame, x, cap.top + dy)) {
                        let bit = dy * FEED_W + x;
                        signature[bit / 64] |= 1 << (bit % 64);
                    }
                }
            }
            Row {
                x: cap.x0,
                y: cap.top,
                signature,
            }
        })
        .collect()
}

/// One kill row followed over the sampled frames.
#[derive(Clone, Debug)]
pub struct Track {
    /// The row as last seen, so that it is settled and not still sliding in.
    pub row: Row,
    /// Where it was first seen.
    pub first_y: usize,
    pub first: f64,
    pub samples: usize,
    last_seen: f64,
}

/// A row stays in the feed a few seconds; one seen again within this is the same kill.
const LIFETIME: f64 = 6.0;
const GAP: f64 = 3.0;
/// How long a row may be unreadable and still be found by its place.
const PREVIOUS: f64 = 1.0;

/// Joins the rows of successive frames, so that one kill counts once however it scrolls.
#[derive(Default)]
pub struct Tracker {
    pub tracks: Vec<Track>,
}

impl Tracker {
    pub fn push(&mut self, time: f64, rows: Vec<Row>) {
        let mut taken = vec![false; self.tracks.len()];
        let mut left = Vec::new();
        // By picture first, wherever the row has scrolled to.
        for row in rows {
            let found = self.tracks.iter().enumerate().position(|(i, t)| {
                !taken[i]
                    // Rows only ever move up: one lower down is a new kill.
                    && row.y <= t.row.y + 6
                    && (time - t.last_seen <= GAP || time - t.first <= LIFETIME)
                    && t.row.same_as(&row)
            });
            match found {
                Some(i) => {
                    taken[i] = true;
                    self.tracks[i].see(time, row);
                }
                None => left.push(row),
            }
        }
        // Then by place: a row still sliding in or lit up does not look as it will.
        for row in left {
            let found = self.tracks.iter().enumerate().position(|(i, t)| {
                !taken.get(i).copied().unwrap_or(true)
                    && time - t.last_seen <= PREVIOUS
                    && row.x.abs_diff(t.row.x) <= 3
                    && row.y.abs_diff(t.row.y) <= 3
            });
            match found {
                Some(i) => {
                    taken[i] = true;
                    // A settled picture is not given up for a lit one; only a first
                    // sample is replaced.
                    let mut row = row;
                    if self.tracks[i].samples > 1 {
                        row.signature = self.tracks[i].row.signature.clone();
                    }
                    self.tracks[i].see(time, row);
                }
                None => self.tracks.push(Track {
                    first_y: row.y,
                    first: time,
                    samples: 1,
                    last_seen: time,
                    row,
                }),
            }
        }
    }
}

impl Track {
    fn see(&mut self, time: f64, row: Row) {
        self.row = row;
        self.last_seen = time;
        self.samples += 1;
    }
}
