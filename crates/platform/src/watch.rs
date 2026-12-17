//! File-change watcher for detecting external modifications.
//!
//! Wraps `notify::RecommendedWatcher` and translates its events into
//! a small Code++-internal [`FileChange`] enum delivered over a
//! `crossbeam_channel::Sender`. The shell registers a watch when a
//! file is opened in a tab and unregisters when the tab closes; on
//! receiving a `FileChange::Modified` the UI shows the "external
//! change — reload?" prompt described in DESIGN.md §5.3.
//!
//! Cross-platform: Windows uses `ReadDirectoryChangesW`, Linux uses
//! inotify, macOS uses `FSEvents` — all transparently via `notify`.

use std::path::{Path, PathBuf};

use crossbeam_channel::Sender;
use notify::event::ModifyKind;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

/// External change detected by the watcher. Phase 2 only exercises
/// `Modified`; `Removed` is delivered too because users will
/// reasonably expect Code++ to flag a tab whose underlying file was
/// deleted, and inotify/FSEvents both surface that cheaply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileChange {
    /// File contents changed externally — typical case after the
    /// user saves the file in another editor, or after a build step
    /// regenerates it.
    Modified(PathBuf),
    /// File was removed or renamed away from the watched path.
    Removed(PathBuf),
}

/// A file-change watcher. Holds a `notify::RecommendedWatcher` and
/// translates its events to [`FileChange`] over a sender. Drop the
/// watcher to stop all watches; `notify` cleans up its OS-level
/// resources via `Drop`.
pub struct FileWatcher {
    inner: RecommendedWatcher,
}

impl FileWatcher {
    /// Construct a watcher that posts [`FileChange`] events to
    /// `sender`. The `notify` callback runs on a worker thread inside
    /// `notify`; receivers must therefore be on a different thread or
    /// drained from a UI-thread wake handler (DESIGN.md §5.4).
    ///
    /// # Errors
    ///
    /// Propagates `notify::Error` from `recommended_watcher` — the
    /// underlying backend (`inotify` on Linux,
    /// `ReadDirectoryChangesW` on Windows, `FSEvents` on macOS) can
    /// fail to initialise on a sandboxed or resource-exhausted host.
    pub fn new(sender: Sender<FileChange>) -> notify::Result<Self> {
        let inner =
            notify::recommended_watcher(move |result: notify::Result<Event>| match result {
                Ok(event) => {
                    if let Some(change) = translate(&event) {
                        // A closed receiver means the UI has already
                        // shut down. Discard silently — if we can't
                        // deliver, the user can't act on it anyway.
                        let _ = sender.send(change);
                    }
                }
                Err(e) => {
                    tracing::warn!(error = ?e, "file watcher error");
                }
            })?;
        Ok(Self { inner })
    }

    /// Start watching `path` non-recursively. Subsequent modifications
    /// to the file (or removal) will be reported on the sender given
    /// to [`Self::new`].
    ///
    /// # Errors
    ///
    /// Propagates `notify::Error` — the underlying watcher backend
    /// can reject a path (does not exist, permission denied, too
    /// many active watches for the user's inotify limit, etc.).
    pub fn watch(&mut self, path: &Path) -> notify::Result<()> {
        self.inner.watch(path, RecursiveMode::NonRecursive)
    }

    /// Stop watching `path`. Idempotent within `notify`'s contract.
    ///
    /// # Errors
    ///
    /// Propagates `notify::Error` — the underlying backend can
    /// reject an unwatch (path was never watched, watch already
    /// removed by the kernel, …). All variants are safe to log
    /// and ignore.
    pub fn unwatch(&mut self, path: &Path) -> notify::Result<()> {
        self.inner.unwatch(path)
    }
}

/// Translate a `notify::Event` into our domain enum. Returns `None`
/// for events we don't act on (creates, access events, metadata-only
/// changes — anything that doesn't change the bytes a tab would
/// reload).
///
/// Per-backend mapping notes:
///   - **Linux inotify:** content writes arrive as
///     `Modify(Data(Any))`; chmod/touch arrives as
///     `Modify(Metadata(Permissions))` and must be filtered out
///     (otherwise a `chmod 644` produces a spurious "reload?" prompt).
///   - **Windows `ReadDirectoryChangesW`:** content writes arrive as
///     `Modify(Any)` because the API does not distinguish data from
///     metadata at the granularity inotify does.
///   - **macOS `FSEvents`:** content writes arrive as
///     `Modify(Data(Content))` typically, sometimes as `Modify(Any)`.
fn translate(event: &Event) -> Option<FileChange> {
    let path = event.paths.first()?.clone();
    match event.kind {
        // Real content modifications. `Any` is needed for Windows
        // (ReadDirectoryChangesW doesn't split data/metadata) and for
        // some FSEvents flavours; `Data(_)` covers Linux inotify and
        // most macOS cases.
        EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Any) => {
            Some(FileChange::Modified(path))
        }
        // Rename-out (Modify(Name)) and outright deletion
        // (Remove) both look the same to a tab: the file at this
        // path is gone. Same branch body, merged per clippy's
        // match_same_arms.
        EventKind::Modify(ModifyKind::Name(_)) | EventKind::Remove(_) => {
            Some(FileChange::Removed(path))
        }
        // Metadata-only Modify (chmod, touch), Access events, Create
        // events, and Other are intentionally dropped — they don't
        // change the bytes a tab would re-read.
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossbeam_channel::unbounded;
    use std::io::Write;
    use std::time::{Duration, Instant};

    /// Drain the channel for up to `deadline_secs` looking for a
    /// `FileChange` whose path matches `expected`. Useful because
    /// notify backends emit varying numbers of events per logical
    /// change (Linux inotify can fire multiple Modify events for a
    /// single save), and we only need one to confirm the wrapper is
    /// alive.
    fn wait_for_change(
        results: &crossbeam_channel::Receiver<FileChange>,
        expected: &Path,
        deadline_secs: u64,
    ) -> Option<FileChange> {
        let deadline = Instant::now() + Duration::from_secs(deadline_secs);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            match results.recv_timeout(remaining) {
                Ok(change) => {
                    let path = match &change {
                        FileChange::Modified(p) | FileChange::Removed(p) => p,
                    };
                    // notify can resolve the path through symlinks /
                    // canonicalize differently per platform, so match
                    // by file_name rather than full equality.
                    if path.file_name() == expected.file_name() {
                        return Some(change);
                    }
                }
                Err(_) => return None,
            }
        }
    }

    #[test]
    fn detects_external_modification() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("watched.txt");
        std::fs::write(&path, b"v1").unwrap();

        let (tx, rx) = unbounded::<FileChange>();
        let mut watcher = FileWatcher::new(tx).unwrap();
        watcher.watch(&path).unwrap();

        // Some backends need a moment after `watch` returns before
        // events for the path actually flow. Without this small sleep
        // the modify below sometimes fires *before* the watch is fully
        // established, producing flake on slower machines.
        std::thread::sleep(Duration::from_millis(200));

        // Modify externally.
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        f.write_all(b"v2").unwrap();
        f.sync_all().unwrap();
        drop(f);

        let change = wait_for_change(&rx, &path, 5).expect("no change event within 5s");
        // We accept either Modified or Removed — some macOS FSEvents
        // patterns surface a remove+create instead of a modify on
        // certain editor save patterns. The point is: an event arrived
        // for our path, the wrapper translates and delivers it.
        match change {
            FileChange::Modified(_) | FileChange::Removed(_) => {}
        }
    }

    #[test]
    fn unwatch_stops_events() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("once.txt");
        std::fs::write(&path, b"v1").unwrap();

        let (tx, rx) = unbounded::<FileChange>();
        let mut watcher = FileWatcher::new(tx).unwrap();
        watcher.watch(&path).unwrap();
        std::thread::sleep(Duration::from_millis(200));

        watcher.unwatch(&path).unwrap();
        // Drain any in-flight events from before the unwatch.
        while rx.try_recv().is_ok() {}

        // Modify after unwatch — should not deliver any new events.
        std::fs::write(&path, b"v2").unwrap();

        // Brief grace period; if events were going to arrive, they
        // would within a second on every supported backend.
        let result = rx.recv_timeout(Duration::from_secs(1));
        assert!(
            result.is_err(),
            "received unexpected event after unwatch: {result:?}"
        );
    }

    #[test]
    fn watcher_drops_cleanly() {
        let (tx, _rx) = unbounded::<FileChange>();
        let watcher = FileWatcher::new(tx).unwrap();
        // No watches registered — drop should not panic or hang.
        drop(watcher);
    }

    /// Stopping a watch while its folder changes must not stop the
    /// watcher for good, nor any other thread that has a folder open.
    ///
    /// notify 8.2.0 closed the watched folder's handle before the read
    /// pending on it was over. A read that had just finished then started
    /// the next one on a handle value Windows had meanwhile given to
    /// whoever opened a folder last, and both waited for good
    /// (DESIGN.md §7.4; notify-rs/notify#1051, fixed in 8.2.2). Here one
    /// thread keeps the watched folder changing, others open and read a
    /// folder nothing changes, and the watch is made and stopped over and
    /// over. Each `watch` waits for the stop before it, so a hang shows
    /// as rounds that no longer advance: under 8.2.0 nearly every run
    /// has one.
    #[cfg(windows)]
    #[test]
    fn stopping_watches_in_a_changing_folder_hangs_nothing() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::Arc;

        /// Watches made and stopped.
        const ROUNDS: usize = 3000;
        /// How long no round may end before that counts as a hang. A
        /// round takes a few milliseconds; a hang lasts for good.
        const PATIENCE: Duration = Duration::from_secs(30);

        /// Tells the other threads to stop, however its holder ends.
        struct Over(Arc<AtomicBool>);
        impl Drop for Over {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let quiet = tempfile::tempdir().unwrap();
        let file = dir.path().join("watched.txt");
        std::fs::write(&file, b"v").unwrap();

        let over = Arc::new(AtomicBool::new(false));
        let rounds = Arc::new(AtomicUsize::new(0));
        let mut others = Vec::new();
        {
            let (over, path) = (Arc::clone(&over), file.clone());
            others.push(std::thread::spawn(move || {
                while !over.load(Ordering::Relaxed) {
                    let _ = std::fs::write(&path, b"changed");
                }
            }));
        }
        for _ in 0..3 {
            let (over, folder) = (Arc::clone(&over), quiet.path().to_path_buf());
            others.push(std::thread::spawn(move || {
                while !over.load(Ordering::Relaxed) {
                    let _ = std::fs::read_dir(&folder).map(Iterator::count);
                }
            }));
        }
        let watching = {
            let (over, rounds) = (Over(Arc::clone(&over)), Arc::clone(&rounds));
            std::thread::spawn(move || {
                let _over = over;
                // Nobody listens; what the watcher sends is dropped.
                let (tx, _) = unbounded::<FileChange>();
                let mut watcher = FileWatcher::new(tx).unwrap();
                for _ in 0..ROUNDS {
                    watcher.watch(&file).unwrap();
                    watcher.unwatch(&file).unwrap();
                    rounds.fetch_add(1, Ordering::Relaxed);
                }
            })
        };

        let mut seen = 0;
        let mut since = Instant::now();
        while !(watching.is_finished() && others.iter().all(std::thread::JoinHandle::is_finished)) {
            let now = rounds.load(Ordering::Relaxed);
            if now != seen {
                (seen, since) = (now, Instant::now());
            }
            if since.elapsed() >= PATIENCE {
                drop(Over(over));
                // Removing the folders would free the stuck threads, or
                // join them. They stay behind instead.
                let (dir, quiet) = (dir.keep(), quiet.keep());
                panic!(
                    "a thread hung after {seen} of {ROUNDS} watches of {dir:?}, beside {quiet:?}"
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // An error, unlike a hang, ends its thread and is told here.
        watching.join().expect("the watching thread");
        for other in others {
            other.join().expect("a thread beside the watch");
        }
    }
}
