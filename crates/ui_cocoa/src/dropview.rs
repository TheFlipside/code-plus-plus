//! The window's content view, which also accepts dropped files.
//!
//! Win32 gets this from `DragAcceptFiles` + `WM_DROPFILES` and GTK from
//! `gtk_drag_dest_set` + `drag-data-received`. Cocoa's equivalent is the
//! `NSDraggingDestination` protocol, which is implemented by a *view*
//! rather than configured on a window — hence a custom `NSView` subclass
//! rather than the plain one m2 used.
//!
//! It is the content view specifically, so the whole window area is a
//! drop target: dropping onto the editor, the tab strip or the status
//! bar all work, which is what a user expects and what the other two
//! backends do.
//!
//! An editor is the exception: AppKit hands a drag to the deepest view
//! registered for it, and Scintilla's own view registers for files. It
//! takes the drop and tells the host in `SCN_URIDROPPED`, once for each
//! URL, which [`dropped_on_editor`] answers. GTK's Scintilla does the same.

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, ProtocolObject};
use objc2::{define_class, msg_send, ClassType, MainThreadOnly};
use objc2_app_kit::{
    NSDraggingDestination, NSDraggingInfo, NSPasteboard, NSPasteboardNameDrag,
    NSPasteboardTypeFileURL, NSView,
};
use objc2_foundation::{MainThreadMarker, NSArray, NSCopying, NSObjectProtocol, NSRect, NSURL};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;

define_class!(
    // SAFETY: an `NSView` subclass that adds the dragging-destination
    // protocol methods and overrides one `NSView` method, which it chains
    // to `super`. Main-thread-only because every callback arrives there.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "CodeppContentView"]
    pub struct ContentView;

    unsafe impl NSObjectProtocol for ContentView {}

    impl ContentView {
        /// The effective appearance changed, for a change in System
        /// Settings or of `NSApp.appearance`: have the colour scheme read
        /// again (`crate::scheme`), from the default run-loop mode, since
        /// this can arrive under a borrow of the window's state.
        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn view_did_change_effective_appearance(&self) {
            // SAFETY: `NSView` implements the method; chaining keeps
            // whatever it does.
            let () = unsafe { msg_send![super(self), viewDidChangeEffectiveAppearance] };
            crate::at_callback_boundary(
                "viewDidChangeEffectiveAppearance",
                (),
                crate::scheme::queue_check,
            );
        }
    }

    unsafe impl NSDraggingDestination for ContentView {
        #[unsafe(method(draggingEntered:))]
        fn dragging_entered(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> usize {
            // `NSDragOperationCopy` is 1. Advertised only when the drag
            // actually carries filenames, so dragging arbitrary content
            // (a colour swatch, a text selection) shows the "no" cursor
            // rather than promising something we would then ignore.
            //
            // `NSDragOperationNone` (0) is the right thing to fall back
            // to if the guard fires: refusing the drop is the safe answer.
            crate::at_callback_boundary("draggingEntered:", 0, || {
                usize::from(!dragged_paths(sender).is_empty())
            })
        }

        #[unsafe(method(performDragOperation:))]
        fn perform_drag_operation(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> Bool {
            // Falls back to `NO` — "the drop was not handled" — which
            // is what AppKit should be told if we could not complete it.
            crate::at_callback_boundary("performDragOperation:", Bool::NO, || {
                let paths = dragged_paths(sender);
                // Refused inside a notification of Scintilla's document
                // too, where an open could take that document off the view.
                if paths.is_empty() || codepp_plugin_host::sci_relay::document_is_notifying() {
                    return Bool::NO;
                }
                for path in paths {
                    crate::open_dropped_path(path);
                }
                Bool::YES
            })
        }
    }
);

impl ContentView {
    /// Build the content view and register it for filename drags.
    pub fn new(frame: NSRect, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm);
        // SAFETY: `initWithFrame:` is `NSView`'s designated initialiser
        // and this subclass adds no ivars needing other initialisation.
        let view: Retained<Self> = unsafe { msg_send![this, initWithFrame: frame] };
        // Without this the protocol methods above are never called: a
        // view receives drags only for the types it has registered.
        // `NSPasteboardTypeFileURL` rather than the older
        // `NSFilenamesPboardType`, which AppKit deprecates: the modern
        // type carries one file URL per pasteboard *item*, which is also
        // why the read below asks for objects rather than a property
        // list.
        unsafe {
            let types = NSArray::from_retained_slice(&[NSPasteboardTypeFileURL.copy()]);
            view.registerForDraggedTypes(&types);
        }
        view
    }
}

thread_local! {
    /// Files dropped on an editor, until [`open_dropped_on_editor`] opens
    /// them.
    static DROPPED_ON_EDITOR: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
    /// The drag pasteboard's change count at the last drop taken, which
    /// every drag moves on. No count is negative.
    static LAST_DROP: Cell<isize> = const { Cell::new(-1) };
}

/// How long [`open_dropped_on_editor`] waits before it looks again whether
/// the host may open a file.
const RETRY_SECS: f64 = 0.2;

/// Something with a URL was dropped on one of the host's editors
/// (`SCN_URIDROPPED`): open the files of the drag, once it is over.
///
/// Not from here. This runs inside Scintilla's own handling of the drop,
/// and an open that finds its file already in a tab changes the document
/// under it.
///
/// Scintilla notifies once for each URL, with the path of *any* URL, file
/// or not. So the files are read off the drag itself, where [`file_paths`]
/// tells them apart, and once for each drop.
pub fn dropped_on_editor() {
    // SAFETY: an extern static AppKit initialises before any code of ours
    // runs, read on the main thread.
    let drag = NSPasteboard::pasteboardWithName(unsafe { NSPasteboardNameDrag });
    let count = drag.changeCount();
    if LAST_DROP.with(|last| last.replace(count)) == count {
        return;
    }
    let files = file_paths(&drag);
    if files.is_empty() {
        return;
    }
    let waiting = DROPPED_ON_EDITOR.with(|dropped| {
        let mut dropped = dropped.borrow_mut();
        let waiting = !dropped.is_empty();
        dropped.extend(files);
        waiting
    });
    if !waiting {
        crate::command::later(0.0, open_dropped_on_editor);
    }
}

/// Open what [`dropped_on_editor`] noted, from the run loop's default mode.
fn open_dropped_on_editor() {
    if crate::quitting() {
        DROPPED_ON_EDITOR.with(|dropped| dropped.borrow_mut().clear());
        return;
    }
    // A plugin can run a loop of its own inside a notification of
    // Scintilla's document, where an open could take that document off the
    // view, or below a borrow of the state, where the open would be lost.
    if codepp_plugin_host::sci_relay::document_is_notifying() || !crate::state::state_is_free() {
        crate::command::later(RETRY_SECS, open_dropped_on_editor);
        return;
    }
    let dropped = DROPPED_ON_EDITOR.with(|dropped| std::mem::take(&mut *dropped.borrow_mut()));
    for path in dropped {
        crate::open_dropped_path(path);
    }
}

/// Extract filesystem paths from a drag, or an empty vector if it
/// carries none.
fn dragged_paths(sender: &ProtocolObject<dyn NSDraggingInfo>) -> Vec<PathBuf> {
    file_paths(&sender.draggingPasteboard())
}

/// The paths of the files on `pasteboard`.
///
/// Reads `NSURL` objects rather than a filename property list: that is
/// the non-deprecated path, and it also means AppKit does the URL
/// decoding, so a filename containing spaces or percent-encodable
/// characters arrives intact.
fn file_paths(pasteboard: &NSPasteboard) -> Vec<PathBuf> {
    let classes = NSArray::from_slice(&[NSURL::class() as &AnyClass]);
    // SAFETY: `readObjectsForClasses:options:` with a class array and no
    // options is the documented read path; it returns null when nothing
    // on the pasteboard matches, which `Option` models.
    let Some(objects) = (unsafe { pasteboard.readObjectsForClasses_options(&classes, None) })
    else {
        return Vec::new();
    };
    objects
        .iter()
        .filter_map(|item: Retained<AnyObject>| {
            let url = item.downcast::<NSURL>().ok()?;
            // **Scheme check, not an optimisation.** `-[NSURL path]`
            // returns the path *component* of any hierarchical URL, so
            // `http://evil/etc/passwd` yields `/etc/passwd` — it does
            // not return nil for non-file URLs. And
            // `readObjectsForClasses:options:` without
            // `NSPasteboardURLReadingFileURLsOnly` returns every URL on
            // the pasteboard, not only file ones. Without this gate a
            // drag carrying a spoofed payload could hand an arbitrary
            // absolute path to `Shell::open_file` as though the user had
            // picked a local file. `ui_gtk` rejects non-`file:` schemes
            // at the same boundary (its `uri_to_local_path`); this is
            // the Cocoa equivalent.
            if !url.isFileURL() {
                return None;
            }
            url.path().map(|p| PathBuf::from(p.to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::file_paths;
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::NSPasteboard;
    use objc2_foundation::{NSArray, NSString, NSURL};
    use std::path::PathBuf;

    /// A URL that is no file gives no path, though it has one: what keeps
    /// a drop of `http://host/etc/passwd` from opening `/etc/passwd`.
    #[test]
    fn only_files_on_a_pasteboard_give_paths() {
        let pasteboard = NSPasteboard::pasteboardWithUniqueName();
        let file = NSURL::fileURLWithPath(&NSString::from_str("/tmp/a b.txt"));
        let web = NSURL::URLWithString(&NSString::from_str("http://host/etc/passwd"))
            .expect("a well-formed URL");
        pasteboard.clearContents();
        assert!(pasteboard.writeObjects(&NSArray::from_retained_slice(&[
            ProtocolObject::from_retained(web),
            ProtocolObject::from_retained(file),
        ])));
        let paths = file_paths(&pasteboard);
        pasteboard.clearContents();
        assert_eq!(paths, [PathBuf::from("/tmp/a b.txt")]);
    }
}
