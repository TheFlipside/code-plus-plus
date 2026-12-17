//! A mark for the host's own bookkeeping on the editor.
//!
//! Scintilla notifies its parent of everything that happens to a view,
//! whoever caused it, and the host passes those notifications on to
//! plugins (DESIGN.md §7.4, the entry on relaying `SCN_*`). Some of what
//! the host does to a view is not an edit anybody made: it puts a
//! file's text in after a load, or shows another tab's document for a
//! moment to read or write it. Notepad++ does that work on a view of its
//! own, or with the view's modification events masked off, so its plugins
//! never hear of it. Code++ does it in the views it shows, so it marks that
//! work instead, and nothing Scintilla notifies while the mark is up is
//! passed on.
//!
//! The mark is per thread: Scintilla notifies on the thread that drives
//! it, which is the UI thread.

use core::cell::Cell;
use core::marker::PhantomData;

thread_local! {
    /// How many [`HostPlumbing`] guards are alive on this thread.
    static PLUMBING: Cell<u32> = const { Cell::new(0) };
}

/// Marks the host's own bookkeeping on the editor until dropped.
///
/// Guards nest, and the mark is up while any is alive. It is not `Send`:
/// it counts on the thread it was made on.
#[must_use = "the mark lasts only as long as the guard; bind it to a named variable"]
pub struct HostPlumbing {
    _same_thread: PhantomData<*const ()>,
}

impl HostPlumbing {
    /// Raise the mark.
    pub fn enter() -> Self {
        PLUMBING.with(|c| c.set(c.get().saturating_add(1)));
        Self {
            _same_thread: PhantomData,
        }
    }
}

impl Drop for HostPlumbing {
    fn drop(&mut self) {
        PLUMBING.with(|c| c.set(c.get().saturating_sub(1)));
    }
}

/// Whether the host is doing bookkeeping of its own on the editor on
/// this thread: a [`HostPlumbing`] guard is alive.
#[must_use]
pub fn host_plumbing() -> bool {
    PLUMBING.with(Cell::get) != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mark_is_up_while_any_guard_lives() {
        assert!(!host_plumbing());
        let outer = HostPlumbing::enter();
        assert!(host_plumbing());
        {
            let _inner = HostPlumbing::enter();
            assert!(host_plumbing());
        }
        assert!(host_plumbing(), "an inner guard's end took the mark down");
        drop(outer);
        assert!(!host_plumbing());
    }

    #[test]
    fn an_unwind_takes_the_mark_down() {
        let caught = std::panic::catch_unwind(|| {
            let _guard = HostPlumbing::enter();
            panic!("mid-plumbing");
        });
        assert!(caught.is_err());
        assert!(!host_plumbing());
    }

    #[test]
    fn the_mark_is_per_thread() {
        let _guard = HostPlumbing::enter();
        let other = std::thread::spawn(host_plumbing).join().unwrap();
        assert!(!other);
    }
}
