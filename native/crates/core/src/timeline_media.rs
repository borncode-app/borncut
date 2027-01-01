//! Process helpers shared by the FFmpeg-driven media jobs: kill the child on cancel or timeout,
//! and collect its stderr for error messages.

use std::io::Read;
use std::process::{Child, ChildStderr};
use std::sync::{Arc, Mutex};
use std::thread;

use crate::proc::JobGuard;

pub(crate) fn stop_child(child: &Arc<Mutex<Child>>, job: &Option<Arc<JobGuard>>) {
    if let Some(job) = job {
        job.terminate();
    }
    let _ = child
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .kill();
}

pub(crate) fn drain_stderr(mut pipe: ChildStderr) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        bytes
    })
}

pub(crate) fn join_stderr(handle: Option<thread::JoinHandle<Vec<u8>>>) -> Vec<u8> {
    handle
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default()
}

pub(crate) fn stderr_details(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    crate::tail_of(text.trim(), 600)
}

