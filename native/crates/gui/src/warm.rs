//! Looks up the exact frame of every knock in the background, so that Sync to beat does not wait.
//! It only fills the media cache: the project is not touched.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use borncut_core::apex::refine::warm_knock_times;
use borncut_core::model::{EventKind, Project};
use borncut_core::{CancelFlag, MediaCache};

use crate::{App, Screen, Worker, spawn_worker};

#[derive(Default)]
pub(crate) struct Warm {
    /// The knocks the last run was started for.
    wanted: u64,
    cancel: Option<CancelFlag>,
    paused: Arc<AtomicBool>,
    worker: Option<Worker>,
}

impl Warm {
    /// Stops the run and hands over its thread.
    pub(crate) fn stop(&mut self) -> Option<Worker> {
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
        self.wanted = 0;
        self.worker.take()
    }
}

/// Changes when a knock appears or goes, or its clip gets its first shot around it.
fn signature(project: &Project) -> u64 {
    let mut hash = DefaultHasher::new();
    project.project_id.hash(&mut hash);
    for event in &project.events {
        if event.kind == EventKind::KnockedDown {
            event.source.hash(&mut hash);
            event.start.to_bits().hash(&mut hash);
        }
    }
    project.shots.len().hash(&mut hash);
    hash.finish()
}

impl App {
    /// Called on every heartbeat and as playback starts.
    pub(crate) fn warm_knocks(&mut self) {
        let busy = self.playback.playing
            || self.beat_sync.running()
            || self.export.running()
            || self.scan.is_some()
            || self.analyze.is_some()
            || self.prep.is_some();
        self.warm.paused.store(busy, Ordering::Relaxed);
        if busy || !matches!(self.screen, Screen::Main) {
            return;
        }
        let Some(ffmpeg) = self.ffmpeg.clone() else {
            return;
        };
        let wanted = signature(&self.project);
        if wanted == self.warm.wanted {
            return;
        }
        drop(self.warm.stop());
        self.warm.wanted = wanted;
        let cancel = CancelFlag::new();
        self.warm.cancel = Some(cancel.clone());
        let paused = Arc::clone(&self.warm.paused);
        let project = self.project.clone();
        self.warm.worker = Some(spawn_worker(move || {
            warm_knock_times(&ffmpeg, &MediaCache::from_env(), &project, &cancel, &paused);
        }));
    }
}
