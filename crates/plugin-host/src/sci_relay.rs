//! Scintilla's own notifications, passed on to plugins.
//!
//! Notepad++ hands every `SCN_*` notification of its editors to every
//! plugin's `beNotified`, before it acts on the notification itself, and
//! plugins are written against that: auto-completion listens for
//! `SCN_CHARADDED`, brace highlighting for `SCN_UPDATEUI`, anything that
//! follows the text for `SCN_MODIFIED`. Measured against Notepad++
//! 8.9.9.1 with a probe plugin (DESIGN.md §7.4, the entry on relaying
//! `SCN_*`):
//!
//! * every notification arrives inside the call that raised it, whoever
//!   raised it: the user's typing, a plugin's own `SCI_*` message, or the
//!   host's own commands (Undo, an EOL conversion, a save);
//! * a file being loaded, and a switch to another buffer, raise no
//!   `SCN_MODIFIED`;
//! * of `SCN_MODIFIED`, only those with one of five modification flags
//!   are passed on ([`DEFAULT_MODIFIED_MASK`]), until a plugin asks for
//!   more with `NPPM_ADDSCNMODIFIEDFLAGS`.
//!
//! # What this module does, and what a backend does
//!
//! This is the engine every backend shares: who is told
//! ([`add_target`]), which notifications are passed on, the copy each
//! plugin is handed, and a queue. A backend calls [`relay`] from the
//! place Scintilla notifies it, and says whether the host is *free*: no
//! borrow of its state is live on the stack, so a plugin's `NPPM_*` sent
//! from its handler will be answered. A notification raised while the
//! host is free is delivered at once, as in Notepad++. One raised while
//! the host is in the middle of work of its own, with its state borrowed
//! — an Undo from the menu, a Replace All, a save's save point — is
//! copied, text and all, and queued; the backend calls [`flush`] once the
//! host is free again, and the queue is delivered in order. So no
//! notification is lost, and none reaches a plugin at a moment when the
//! host would have to decline what the plugin asks next.
//!
//! What the host does to the view as bookkeeping of its own is not
//! passed on at all ([`codepp_editor::HostPlumbing`]).
//!
//! All of it is per thread, the UI thread's: Scintilla notifies on the
//! thread that drives it.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use crate::caller::CallingPlugin;
use crate::ffi::{BeNotifiedFn, Hwnd, SCNotification};

/// The first notification code that is Scintilla's (`SCN_STYLENEEDED`).
pub const SCN_FIRST: u32 = 2000;
/// The last code of the block Scintilla numbers its notifications in.
/// `NPPN_*` start at 1000 and the `DMN_*` at 1050, and the common
/// controls' codes are negative, so nothing else is in it.
pub const SCN_LAST: u32 = 2999;
/// `SCN_CHARADDED`.
pub const SCN_CHARADDED: u32 = 2001;
/// `SCN_SAVEPOINTREACHED`.
pub const SCN_SAVEPOINTREACHED: u32 = 2002;
/// `SCN_SAVEPOINTLEFT`.
pub const SCN_SAVEPOINTLEFT: u32 = 2003;
/// `SCN_MODIFYATTEMPTRO`.
pub const SCN_MODIFYATTEMPTRO: u32 = 2004;
/// `SCN_UPDATEUI`.
pub const SCN_UPDATEUI: u32 = 2007;
/// `SCN_MODIFIED`.
pub const SCN_MODIFIED: u32 = 2008;
/// `SCN_MACRORECORD`: `lParam` is the recorded message's, which for
/// `SCI_REPLACESEL` and its like points at text.
pub const SCN_MACRORECORD: u32 = 2009;
/// `SCN_NEEDSHOWN`.
pub const SCN_NEEDSHOWN: u32 = 2011;
/// `SCN_USERLISTSELECTION`: `text` is a NUL-terminated string.
pub const SCN_USERLISTSELECTION: u32 = 2014;
/// `SCN_URIDROPPED`: `text` is a NUL-terminated string.
pub const SCN_URIDROPPED: u32 = 2015;
/// `SCN_AUTOCSELECTION`: `text` is a NUL-terminated string.
pub const SCN_AUTOCSELECTION: u32 = 2022;
/// `SCN_AUTOCCOMPLETED`: `text` is a NUL-terminated string.
pub const SCN_AUTOCCOMPLETED: u32 = 2030;
/// `SCN_AUTOCSELECTIONCHANGE`: `text` is a NUL-terminated string.
pub const SCN_AUTOCSELECTIONCHANGE: u32 = 2032;

/// `SC_MOD_INSERTTEXT`.
pub const SC_MOD_INSERTTEXT: i32 = 0x1;
/// `SC_MOD_DELETETEXT`.
pub const SC_MOD_DELETETEXT: i32 = 0x2;
/// `SC_PERFORMED_UNDO`.
pub const SC_PERFORMED_UNDO: i32 = 0x20;
/// `SC_PERFORMED_REDO`.
pub const SC_PERFORMED_REDO: i32 = 0x40;
/// `SC_MOD_CHANGEINDICATOR`.
pub const SC_MOD_CHANGEINDICATOR: i32 = 0x4000;

/// The modification flags an `SCN_MODIFIED` must carry one of to be
/// passed on, until a plugin adds to them with
/// `NPPM_ADDSCNMODIFIEDFLAGS`. Notepad++'s default, as read from its
/// source and as measured: a typed character arrives as `0x2011`, and
/// no `SC_MOD_BEFOREINSERT` precedes it until a plugin asks for one.
///
/// Notepad++ sets this as Scintilla's own modification event mask.
/// Code++ leaves Scintilla's mask alone and applies the same test here,
/// which is the test Scintilla applies (`Editor::NotifyModified`:
/// `mh.modificationType & modEventMask`), so the host's own handling of
/// `SCN_MODIFIED` does not change with what plugins ask for.
pub const DEFAULT_MODIFIED_MASK: i32 = SC_MOD_INSERTTEXT
    | SC_MOD_DELETETEXT
    | SC_PERFORMED_UNDO
    | SC_PERFORMED_REDO
    | SC_MOD_CHANGEINDICATOR;

/// How many notifications wait at most for the host to be free. A
/// Replace All queues two for each replacement. Past it, a notification
/// is dropped and counted, and [`flush`] says so in the log: a plugin
/// that follows the text edit by edit has then lost its place, which no
/// bound short of the machine's memory avoids.
pub const MAX_QUEUED: usize = 65_536;

/// How many bytes of text the queued notifications hold at most, between
/// them. An `SCN_MODIFIED` whose text would take the queue past it is
/// dropped like one past [`MAX_QUEUED`].
pub const MAX_QUEUED_TEXT: usize = 64 * 1024 * 1024;

/// How deep deliveries nest at most. A plugin's handler may send the
/// editor a message that raises another notification, which is delivered
/// inside the first, as in Notepad++; a handler that does so every time
/// would nest until the stack ran out. Past this depth a notification
/// is queued instead, and delivered when the nest has unwound.
pub const MAX_NESTED: u32 = 16;

/// The longest NUL-terminated `text` copied for the queue, the NUL not
/// counted. A notification with a longer one is dropped: a plugin that
/// handles such a notification reads its text.
const MAX_TEXT_CSTR: usize = 64 * 1024;

/// What [`relay`] did with a notification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Relayed {
    /// Nothing: no plugin is loaded, the code is not Scintilla's, the
    /// host was doing bookkeeping of its own, the modification is one no
    /// plugin asked for, or it could not be told at once and could not
    /// wait either (the queue was full, or its text cannot be kept).
    No,
    /// Every loaded plugin was told, before `relay` returned.
    Delivered,
    /// A copy waits in the queue. The backend calls [`flush`] once the
    /// host is free.
    Queued,
}

/// One queued notification: a copy, and its text, which the original
/// only pointed at.
struct Queued {
    notification: SCNotification,
    text: Option<Box<[u8]>>,
}

type Target = (usize, BeNotifiedFn);

thread_local! {
    /// Whether [`relay`] has anything to do: a plugin is loaded and the
    /// shutdown has not been announced. One read on the path of every
    /// notification, which is all a session without plugins pays.
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    /// Set by [`close`], for good.
    static CLOSED: Cell<bool> = const { Cell::new(false) };
    /// The loaded plugins, by registry index, in registry order.
    static TARGETS: RefCell<Rc<[Target]>> = RefCell::new(Rc::from(Vec::new()));
    /// See [`DEFAULT_MODIFIED_MASK`].
    static MODIFIED_MASK: Cell<i32> = const { Cell::new(DEFAULT_MODIFIED_MASK) };
    static QUEUE: RefCell<VecDeque<Queued>> = const { RefCell::new(VecDeque::new()) };
    /// The bytes of text the queue holds.
    static QUEUED_TEXT: Cell<usize> = const { Cell::new(0) };
    /// Notifications dropped because the queue was full, since the last
    /// [`flush`] reported them.
    static DROPPED: Cell<u64> = const { Cell::new(0) };
    /// How many deliveries are under way, one inside the other.
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    /// How many of the deliveries under way run inside a notification the
    /// document raised: see [`document_is_notifying`].
    static DOCUMENT_NOTIFYING: Cell<u32> = const { Cell::new(0) };
    /// How many [`ModificationsWithheld`] are alive.
    static WITHHELD: Cell<u32> = const { Cell::new(0) };
    /// Set while [`flush`] is delivering the queue.
    static FLUSHING: Cell<bool> = const { Cell::new(false) };
}

/// While one is alive on this thread, no `SCN_MODIFIED` is passed on. For
/// a Replace All, for which Notepad++ has sent its plugins none since
/// 8.6.4 and one `NPPN_GLOBALMODIFIED` at the end instead (its header);
/// `Shell` queues that one. The other notifications go on, the save
/// point's among them, which is what sets this apart from
/// [`codepp_editor::HostPlumbing`].
#[must_use = "modifications are withheld only while it is alive"]
pub struct ModificationsWithheld(core::marker::PhantomData<*const ()>);

impl ModificationsWithheld {
    /// Withhold them from here until it is dropped.
    pub fn enter() -> Self {
        WITHHELD.with(|n| n.set(n.get() + 1));
        Self(core::marker::PhantomData)
    }
}

impl Drop for ModificationsWithheld {
    fn drop(&mut self) {
        WITHHELD.with(|n| n.set(n.get().saturating_sub(1)));
    }
}

/// Whether a [`ModificationsWithheld`] is alive on this thread.
#[must_use]
pub fn modifications_are_withheld() -> bool {
    WITHHELD.with(Cell::get) > 0
}

/// Have the plugin at registry index `idx` told of Scintilla's
/// notifications from now on. Called as a plugin's load is committed;
/// plugins are never unloaded, so nothing takes one out again.
pub(crate) fn add_target(idx: usize, be_notified: BeNotifiedFn) {
    TARGETS.with(|targets| {
        let mut targets = targets.borrow_mut();
        if targets.iter().any(|(i, _)| *i == idx) {
            return;
        }
        let mut next: Vec<Target> = targets.to_vec();
        next.push((idx, be_notified));
        next.sort_by_key(|(i, _)| *i);
        *targets = Rc::from(next);
    });
    ACTIVE.with(|a| a.set(!CLOSED.with(Cell::get)));
}

/// Targets that are `handlers` and no plugin's, numbered as registry
/// indices from 0, so that a test can run code of its own where a
/// plugin's `beNotified` runs.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn add_test_targets(handlers: &[BeNotifiedFn]) {
    for (idx, &handler) in handlers.iter().enumerate() {
        add_target(idx, handler);
    }
}

/// How many plugins a notification is passed on to.
#[must_use]
pub fn target_count() -> usize {
    TARGETS.with(|t| t.borrow().len())
}

/// Stop passing notifications on, for good, and forget the queued ones.
/// Called as `NPPN_SHUTDOWN` is delivered: Notepad++ tells its plugins
/// nothing after it (`PluginsManager::notify`, read from its source).
pub fn close() {
    CLOSED.with(|c| c.set(true));
    ACTIVE.with(|a| a.set(false));
    QUEUE.with(|q| q.borrow_mut().clear());
    QUEUED_TEXT.with(|t| t.set(0));
}

/// `NPPM_ADDSCNMODIFIEDFLAGS`: pass on `SCN_MODIFIED` notifications that
/// carry any of `flags` too, for every plugin and for the rest of the
/// session, as in Notepad++.
pub fn add_modified_flags(flags: i32) {
    MODIFIED_MASK.with(|m| m.set(m.get() | flags));
}

/// The modification flags an `SCN_MODIFIED` must carry one of to be
/// passed on.
#[must_use]
pub fn modified_mask() -> i32 {
    MODIFIED_MASK.with(Cell::get)
}

/// Whether notifications wait for [`flush`].
#[must_use]
pub fn has_queued() -> bool {
    QUEUE.with(|q| !q.borrow().is_empty())
}

/// Whether a delivery of the queue is under way on this thread, so that
/// the caller is running inside a plugin's handler for a notification
/// that waited. What such a handler raises joins the queue, and that
/// delivery gets to it: a backend that schedules a delivery of its own
/// for it need not hurry.
#[must_use]
pub fn is_flushing() -> bool {
    FLUSHING.with(Cell::get)
}

/// Whether a plugin is being told of something from inside a notification
/// Scintilla's document raised, so that the caller runs with that document
/// still on the stack.
///
/// The document walks its list of views as it raises one, and goes on with
/// itself afterwards. A view taken off it meanwhile, as bringing another
/// tab to the front does, changes the list under the walk, and the last
/// reference dropped, as closing the tab does, frees the document that is
/// running (read in Scintilla's `Document.cxx`). So a backend keeps a menu
/// command a plugin asks for from there until the notification is over.
///
/// A plugin may also run a message loop of its own in there, and whatever
/// that loop hands the host has the same reach. Each backend holds back
/// what can bring another document to the view: the user's input to the
/// host's own windows, a dropped file, what the workers bring, and the
/// autosave, which shows each modified tab's document for a moment.
#[must_use]
pub fn document_is_notifying() -> bool {
    DOCUMENT_NOTIFYING.with(Cell::get) > 0
}

/// Whether `code` is a notification raised while the document is at work,
/// as against one of the view's: `Document`'s own `Notify*` walks, the
/// styling it asks for, and `SCN_NEEDSHOWN`, which a view raises from its
/// part of the walk for a modification of folded lines.
#[must_use]
pub fn is_documents(code: u32) -> bool {
    matches!(
        code,
        SCN_FIRST
            | SCN_MODIFIED
            | SCN_SAVEPOINTREACHED
            | SCN_SAVEPOINTLEFT
            | SCN_MODIFYATTEMPTRO
            | SCN_NEEDSHOWN
    )
}

/// Whether [`relay`] would do anything at all: a plugin is loaded and
/// the shutdown has not been announced. For a backend that has work of
/// its own to do before it can call [`relay`].
#[must_use]
pub fn is_active() -> bool {
    ACTIVE.with(Cell::get)
}

/// Pass a notification of Scintilla's on to the loaded plugins.
///
/// `free` says whether the host holds no borrow of its state on this
/// thread's stack, so that a plugin's `NPPM_*` from its handler is
/// answered: then every plugin is told before this returns, after
/// anything still queued. Otherwise a copy is queued for [`flush`], and
/// so is one that finds the queue not empty after delivering from it,
/// so that nothing overtakes what was raised before it.
///
/// One raised while the queue is being delivered is queued whatever
/// `free` says, behind what is still waiting: a plugin is handed the
/// queue in the order it was raised, one notification at a time, and
/// never the next one from inside its handler for the one before.
///
/// `hwnd_from`, when given, replaces `nmhdr.hwndFrom` in what plugins
/// are handed: for a backend whose Scintilla puts something there that
/// is not the handle plugins know the view by.
///
/// # Safety
///
/// `notification` is null, or points at an `SCNotification` that is
/// valid for the call, as Scintilla hands one to its parent: for an
/// `SCN_MODIFIED`, `text` is null or points at `length` bytes; for the
/// notifications that carry a string, `text` is null or NUL-terminated.
pub unsafe fn relay(
    notification: *const SCNotification,
    hwnd_from: Option<Hwnd>,
    free: bool,
) -> Relayed {
    if notification.is_null() || !ACTIVE.with(Cell::get) {
        return Relayed::No;
    }
    // SAFETY: not null, and an `SCNotification` by the caller's
    // contract; the header is its first field.
    let code = unsafe { (*notification).nmhdr.code };
    if !(SCN_FIRST..=SCN_LAST).contains(&code) || codepp_editor::host_plumbing() {
        return Relayed::No;
    }
    // SAFETY: as above; `SCNotification` is `Copy`.
    let mut copy = unsafe { *notification };
    if code == SCN_MODIFIED
        && (copy.modification_type & modified_mask() == 0 || modifications_are_withheld())
    {
        return Relayed::No;
    }
    if let Some(hwnd) = hwnd_from {
        copy.nmhdr.hwnd_from = hwnd;
    }
    if free && !FLUSHING.with(Cell::get) && DEPTH.with(Cell::get) < MAX_NESTED {
        // Over the flush too: its handlers run inside this notification.
        let _document = is_documents(code).then(DocumentNotifying::enter);
        // What waited was raised earlier. A flush stops at its budget, so
        // it can leave some waiting, and this one then waits behind them.
        flush();
        if !has_queued() {
            deliver(&copy);
            return Relayed::Delivered;
        }
    }
    // SAFETY: `copy.text` is the caller's pointer, valid as the contract
    // says.
    unsafe { enqueue(copy) }
}

/// Deliver the queued notifications, oldest first. For a backend to
/// call when the host is free: no borrow of its state is live.
///
/// A handler may raise more while the queue is delivered. Those join the
/// queue ([`relay`]) and are delivered by this same call, up to
/// [`MAX_QUEUED`] in all; the rest waits for the next call. A call made
/// from inside a handler of this delivery does nothing: the delivery
/// under way gets to everything, in order.
pub fn flush() {
    if FLUSHING.with(|f| f.replace(true)) {
        return;
    }
    let _flushing = Flushing;
    let mut budget = MAX_QUEUED;
    while budget > 0 {
        let Some(mut queued) = QUEUE.with(|q| q.borrow_mut().pop_front()) else {
            break;
        };
        if let Some(text) = &queued.text {
            QUEUED_TEXT.with(|t| t.set(t.get().saturating_sub(text.len())));
            queued.notification.text = text.as_ptr();
        }
        // No check for the close here: closing empties the queue, so a
        // handler that closed leaves nothing for the next pass to take.
        deliver(&queued.notification);
        budget -= 1;
    }
    let dropped = DROPPED.with(|d| d.replace(0));
    if dropped != 0 {
        tracing::warn!(
            dropped,
            "Scintilla notifications raised during the host's own work were dropped: more \
             waited than the queue holds, or they pointed at text that cannot be kept"
        );
    }
}

/// Tell every loaded plugin of `notification`, each with a copy of its
/// own, as Notepad++ hands each plugin a copy so that none can change
/// what the next one reads. A plugin may write to its copy: the C
/// signature it is declared with takes a plain `SCNotification*`.
fn deliver(notification: &SCNotification) {
    let targets = TARGETS.with(|t| Rc::clone(&t.borrow()));
    let _nest = Nest::enter();
    for &(idx, be_notified) in targets.iter() {
        if CLOSED.with(Cell::get) {
            break;
        }
        let mut copy = *notification;
        let _calling = CallingPlugin::enter(idx);
        // SAFETY: `be_notified` has the C ABI declared in
        // PluginInterface.h and its library is never unmapped; `copy`
        // is a valid `SCNotification` that outlives the call, and is
        // the plugin's to write. A crash in it is caught and reported
        // where Notepad++ catches one (`crate::guard`).
        unsafe { crate::guard::notify(idx, be_notified, &raw mut copy) };
    }
}

/// Takes [`FLUSHING`] down when dropped.
struct Flushing;

impl Drop for Flushing {
    fn drop(&mut self) {
        FLUSHING.with(|f| f.set(false));
    }
}

/// Counts a delivery from inside a document's notification until dropped
/// ([`document_is_notifying`]).
struct DocumentNotifying;

impl DocumentNotifying {
    fn enter() -> Self {
        DOCUMENT_NOTIFYING.with(|n| n.set(n.get() + 1));
        Self
    }
}

impl Drop for DocumentNotifying {
    fn drop(&mut self) {
        DOCUMENT_NOTIFYING.with(|n| n.set(n.get().saturating_sub(1)));
    }
}

/// Counts a delivery under way until dropped.
struct Nest;

impl Nest {
    fn enter() -> Self {
        DEPTH.with(|d| d.set(d.get() + 1));
        Self
    }
}

impl Drop for Nest {
    fn drop(&mut self) {
        DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

/// Queue a copy of `notification`, with a copy of the text it points at.
///
/// Dropped and counted instead: one the queue has no room for, by count
/// or by text, which is checked before any text is copied; one whose
/// string is longer than [`MAX_TEXT_CSTR`]; and an [`SCN_MACRORECORD`],
/// whose `lParam` may point at text this module does not know the
/// extent of. The last two are dropped even when the host is free, in
/// the one case where they cannot be told at once: a delivery of the
/// queue that stopped at its budget left others waiting, which they
/// would overtake. The count is reported by the next [`flush`], which
/// every free [`relay`] makes.
///
/// # Safety
///
/// `notification.text` is as [`relay`]'s contract says.
unsafe fn enqueue(mut notification: SCNotification) -> Relayed {
    // SAFETY: the caller's contract.
    let extent = unsafe { text_extent(&notification) };
    let room = MAX_QUEUED_TEXT.saturating_sub(QUEUED_TEXT.with(Cell::get));
    let fits = match extent {
        TextExtent::None => true,
        TextExtent::Bytes(len) => len <= room,
        TextExtent::Unkept => false,
    };
    if !fits || QUEUE.with(|q| q.borrow().len() >= MAX_QUEUED) {
        DROPPED.with(|d| d.set(d.get().saturating_add(1)));
        return Relayed::No;
    }
    let text: Option<Box<[u8]>> = match extent {
        // SAFETY: `text_extent` found `len` readable bytes at `text`.
        TextExtent::Bytes(len) => {
            Some(unsafe { core::slice::from_raw_parts(notification.text, len) }.into())
        }
        TextExtent::None | TextExtent::Unkept => None,
    };
    notification.text = core::ptr::null();
    let text_len = text.as_ref().map_or(0, |t| t.len());
    QUEUED_TEXT.with(|t| t.set(t.get() + text_len));
    QUEUE.with(|q| q.borrow_mut().push_back(Queued { notification, text }));
    Relayed::Queued
}

/// What a notification points at that a queued copy has to keep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextExtent {
    /// Nothing: no pointer, or one this code never reads.
    None,
    /// This many bytes at `text`, a string's NUL among them.
    Bytes(usize),
    /// Something that cannot be kept, so the notification cannot wait.
    Unkept,
}

/// The extent of what `notification` points at, for the codes whose
/// pointers this module knows the meaning of.
///
/// # Safety
///
/// As [`relay`]'s contract says of `text`.
unsafe fn text_extent(notification: &SCNotification) -> TextExtent {
    let code = notification.nmhdr.code;
    if code == SCN_MACRORECORD {
        return TextExtent::Unkept;
    }
    if notification.text.is_null() {
        return TextExtent::None;
    }
    match code {
        SCN_MODIFIED => usize::try_from(notification.length)
            .ok()
            .filter(|&l| l > 0)
            .map_or(TextExtent::None, TextExtent::Bytes),
        SCN_USERLISTSELECTION
        | SCN_URIDROPPED
        | SCN_AUTOCSELECTION
        | SCN_AUTOCCOMPLETED
        | SCN_AUTOCSELECTIONCHANGE => {
            let mut len = 0;
            // SAFETY: `text` is NUL-terminated, so every byte up to and
            // including the NUL is readable; the scan stops there.
            while unsafe { *notification.text.add(len) } != 0 {
                len += 1;
                if len > MAX_TEXT_CSTR {
                    return TextExtent::Unkept;
                }
            }
            TextExtent::Bytes(len + 1)
        }
        _ => TextExtent::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ffi::SciNotifyHeader;

    const SC_MOD_BEFOREINSERT: i32 = 0x400;
    const SC_MOD_CHANGESTYLE: i32 = 0x4;

    /// What a test handler saw: who it ran as, and the notification with
    /// its text copied out.
    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Seen {
        handler: usize,
        calling: Option<usize>,
        code: u32,
        hwnd_from: usize,
        position: isize,
        text: Option<Vec<u8>>,
    }

    thread_local! {
        static SEEN: RefCell<Vec<Seen>> = const { RefCell::new(Vec::new()) };
        /// Run from inside handler 0, once.
        static FROM_HANDLER: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
        /// Raise another notification, free, from every handler 0 call.
        static RENOTIFY: Cell<bool> = const { Cell::new(false) };
    }

    unsafe fn record(handler: usize, n: *const SCNotification) {
        let n = unsafe { &*n };
        let text = (!n.text.is_null()).then(|| {
            let len = if n.nmhdr.code == SCN_MODIFIED {
                n.length as usize
            } else {
                let mut len = 0;
                while unsafe { *n.text.add(len) } != 0 {
                    len += 1;
                }
                len
            };
            unsafe { core::slice::from_raw_parts(n.text, len) }.to_vec()
        });
        SEEN.with(|s| {
            s.borrow_mut().push(Seen {
                handler,
                calling: crate::calling_plugin(),
                code: n.nmhdr.code,
                hwnd_from: n.nmhdr.hwnd_from as usize,
                position: n.position,
                text,
            });
        });
    }

    unsafe extern "C" fn handler_0(n: *const SCNotification) {
        unsafe { record(0, n) };
        // A plugin may write to its copy; the next plugin must not see it.
        unsafe { (*n.cast_mut()).position = -77 };
        if let Some(f) = FROM_HANDLER.with(|f| f.borrow_mut().take()) {
            f();
        }
        if RENOTIFY.with(Cell::get) {
            let again = note(SCN_UPDATEUI, 0);
            unsafe { relay(&raw const again, None, true) };
        }
    }

    unsafe extern "C" fn handler_1(n: *const SCNotification) {
        unsafe { record(1, n) };
    }

    fn note(code: u32, position: isize) -> SCNotification {
        SCNotification {
            nmhdr: SciNotifyHeader {
                hwnd_from: 0x1000 as Hwnd,
                id_from: 0,
                code,
            },
            position,
            ..SCNotification::default()
        }
    }

    fn modified(flags: i32, position: isize, text: &[u8]) -> SCNotification {
        SCNotification {
            modification_type: flags,
            text: text.as_ptr(),
            length: text.len() as isize,
            ..note(SCN_MODIFIED, position)
        }
    }

    fn seen() -> Vec<Seen> {
        SEEN.with(|s| s.borrow().clone())
    }

    fn positions() -> Vec<isize> {
        seen()
            .iter()
            .filter(|s| s.handler == 1)
            .map(|s| s.position)
            .collect()
    }

    #[test]
    fn nothing_is_passed_on_with_no_plugin_loaded() {
        let n = note(SCN_CHARADDED, 1);
        assert_eq!(unsafe { relay(&raw const n, None, true) }, Relayed::No);
        assert_eq!(unsafe { relay(&raw const n, None, false) }, Relayed::No);
        assert!(!has_queued());
        assert!(!is_active());
    }

    #[test]
    fn a_free_host_tells_every_plugin_at_once_each_as_itself_with_its_own_copy() {
        add_test_targets(&[handler_0, handler_1]);
        assert_eq!(target_count(), 2);
        let n = note(SCN_CHARADDED, 5);
        assert_eq!(
            unsafe { relay(&raw const n, None, true) },
            Relayed::Delivered
        );
        let seen = seen();
        assert_eq!(seen.len(), 2);
        assert_eq!((seen[0].handler, seen[0].calling), (0, Some(0)));
        assert_eq!((seen[1].handler, seen[1].calling), (1, Some(1)));
        // Handler 0 wrote to its copy.
        assert_eq!(seen[1].position, 5);
        assert_eq!(n.position, 5, "the original was written to");
        assert_eq!(crate::calling_plugin(), None);
    }

    /// A handler can ask whether it runs inside a notification of the
    /// document's own, the queue's delivered from there included, and the
    /// answer is gone with the notification.
    #[test]
    fn a_documents_own_notification_is_known_for_as_long_as_it_lasts() {
        thread_local! {
            static INSIDE: RefCell<Vec<(u32, bool)>> = const { RefCell::new(Vec::new()) };
        }
        unsafe extern "C" fn ask(n: *const SCNotification) {
            let code = unsafe { (*n).nmhdr.code };
            INSIDE.with(|i| i.borrow_mut().push((code, document_is_notifying())));
            if code == SCN_SAVEPOINTLEFT {
                // One of the view's, raised from inside the document's.
                let nested = note(SCN_UPDATEUI, 0);
                unsafe { relay(&raw const nested, None, true) };
            }
        }
        add_test_targets(&[ask]);
        let raise = |n: SCNotification, free: bool| {
            unsafe { relay(&raw const n, None, free) };
            assert!(!document_is_notifying());
            INSIDE.with(|i| std::mem::take(&mut *i.borrow_mut()))
        };
        for code in [
            SCN_FIRST,
            SCN_SAVEPOINTREACHED,
            SCN_MODIFYATTEMPTRO,
            SCN_NEEDSHOWN,
        ] {
            assert_eq!(raise(note(code, 0), true), [(code, true)]);
        }
        assert_eq!(
            raise(modified(SC_MOD_INSERTTEXT, 0, b"a"), true),
            [(SCN_MODIFIED, true)]
        );
        for code in [SCN_CHARADDED, SCN_UPDATEUI] {
            assert_eq!(raise(note(code, 0), true), [(code, false)]);
        }
        assert_eq!(
            raise(note(SCN_SAVEPOINTLEFT, 0), true),
            [(SCN_SAVEPOINTLEFT, true), (SCN_UPDATEUI, true)]
        );
        // One that waited is told of outside Scintilla, whatever it is;
        // unless the delivery it goes out with is made inside another.
        assert_eq!(raise(note(SCN_SAVEPOINTREACHED, 0), false), []);
        flush();
        assert_eq!(
            INSIDE.with(|i| std::mem::take(&mut *i.borrow_mut())),
            [(SCN_SAVEPOINTREACHED, false)]
        );
        assert_eq!(raise(note(SCN_CHARADDED, 0), false), []);
        assert_eq!(
            raise(note(SCN_SAVEPOINTREACHED, 0), true),
            [(SCN_CHARADDED, true), (SCN_SAVEPOINTREACHED, true)]
        );
    }

    #[test]
    fn only_scintillas_own_codes_are_passed_on() {
        add_test_targets(&[handler_1]);
        for code in [0, 1002, 1050, 1999, 3000, u32::MAX - 549] {
            let n = note(code, 0);
            assert_eq!(unsafe { relay(&raw const n, None, true) }, Relayed::No);
        }
        for code in [SCN_FIRST, SCN_UPDATEUI, SCN_LAST] {
            let n = note(code, 0);
            assert_eq!(
                unsafe { relay(&raw const n, None, true) },
                Relayed::Delivered
            );
        }
        assert_eq!(unsafe { relay(core::ptr::null(), None, true) }, Relayed::No);
    }

    #[test]
    fn a_modification_is_passed_on_only_with_a_flag_some_plugin_asked_for() {
        add_test_targets(&[handler_1]);
        assert_eq!(modified_mask(), 0x4063);
        let styled = modified(SC_MOD_CHANGESTYLE, 1, b"");
        assert_eq!(unsafe { relay(&raw const styled, None, true) }, Relayed::No);
        let before = modified(SC_MOD_BEFOREINSERT | 0x10, 2, b"Q");
        assert_eq!(unsafe { relay(&raw const before, None, true) }, Relayed::No);
        assert_eq!(
            unsafe { relay(&raw const before, None, false) },
            Relayed::No
        );
        let typed = modified(0x2011, 3, b"a");
        assert_eq!(
            unsafe { relay(&raw const typed, None, true) },
            Relayed::Delivered
        );
        add_modified_flags(SC_MOD_BEFOREINSERT);
        assert_eq!(
            unsafe { relay(&raw const before, None, true) },
            Relayed::Delivered
        );
        assert_eq!(positions(), [3, 2]);
        assert_eq!(seen()[0].text.as_deref(), Some(&b"a"[..]));
    }

    #[test]
    fn a_busy_host_queues_a_copy_with_its_text_and_flush_delivers_in_order() {
        add_test_targets(&[handler_0, handler_1]);
        let mut text = *b"cmd ";
        let first = modified(SC_MOD_DELETETEXT | SC_PERFORMED_UNDO, 1, &text);
        assert_eq!(
            unsafe { relay(&raw const first, None, false) },
            Relayed::Queued
        );
        // Scintilla's text is gone once the notification returns.
        text.copy_from_slice(b"XXXX");
        let second = note(SCN_UPDATEUI, 2);
        assert_eq!(
            unsafe { relay(&raw const second, None, false) },
            Relayed::Queued
        );
        assert!(has_queued());
        assert!(seen().is_empty(), "a queued notification was delivered");
        flush();
        assert!(!has_queued());
        assert_eq!(positions(), [1, 2]);
        let seen = seen();
        assert_eq!(seen.len(), 4);
        assert_eq!(seen[0].text.as_deref(), Some(&b"cmd "[..]));
        assert_eq!(seen[1].text.as_deref(), Some(&b"cmd "[..]));
        assert_eq!(seen[2].text, None);
        assert_eq!(QUEUED_TEXT.with(Cell::get), 0);
        // Nothing left to deliver a second time.
        flush();
        assert_eq!(self::seen().len(), 4);
    }

    #[test]
    fn a_string_a_notification_carries_is_copied_whole() {
        add_test_targets(&[handler_1]);
        let mut word = *b"completion\0";
        let n = SCNotification {
            text: word.as_ptr(),
            ..note(SCN_AUTOCSELECTION, 1)
        };
        assert_eq!(unsafe { relay(&raw const n, None, false) }, Relayed::Queued);
        word[0] = b'X';
        // A code whose text this module does not know the extent of is
        // queued without it.
        let other = SCNotification {
            text: word.as_ptr(),
            ..note(SCN_CHARADDED, 2)
        };
        assert_eq!(
            unsafe { relay(&raw const other, None, false) },
            Relayed::Queued
        );
        flush();
        let seen = seen();
        assert_eq!(seen[0].text.as_deref(), Some(&b"completion"[..]));
        assert_eq!(seen[1].text, None);
    }

    #[test]
    fn what_waited_is_delivered_before_what_is_raised_next() {
        add_test_targets(&[handler_1]);
        for position in [1, 2] {
            let n = note(SCN_UPDATEUI, position);
            assert_eq!(unsafe { relay(&raw const n, None, false) }, Relayed::Queued);
        }
        let n = note(SCN_CHARADDED, 3);
        assert_eq!(
            unsafe { relay(&raw const n, None, true) },
            Relayed::Delivered
        );
        assert_eq!(positions(), [1, 2, 3]);
    }

    #[test]
    fn a_notification_raised_from_a_handler_keeps_its_place() {
        add_test_targets(&[handler_0, handler_1]);
        for position in [1, 2] {
            let n = note(SCN_UPDATEUI, position);
            unsafe { relay(&raw const n, None, false) };
        }
        // From inside the delivery of the first queued notification, the
        // plugin raises one with the host free and one with it busy.
        FROM_HANDLER.with(|f| {
            *f.borrow_mut() = Some(Box::new(|| {
                let busy = note(SCN_UPDATEUI, 4);
                assert_eq!(
                    unsafe { relay(&raw const busy, None, false) },
                    Relayed::Queued
                );
                let free = note(SCN_CHARADDED, 5);
                assert_eq!(
                    unsafe { relay(&raw const free, None, true) },
                    Relayed::Queued
                );
                // A flush asked for from inside the handler, as a
                // backend asks when a message of the plugin's returns,
                // leaves the delivery under way to it.
                assert!(is_flushing());
                flush();
                assert_eq!(positions(), [] as [isize; 0]);
            }));
        });
        flush();
        // 1 reaches handler 0, which raises 4 and 5. Both wait behind 2,
        // and nothing is handed to a plugin from inside its handler.
        assert_eq!(positions(), [1, 2, 4, 5]);
        assert!(!has_queued());
        assert!(!is_flushing());
    }

    /// The last notification of the queue is no exception: what its
    /// handler raises with the host free waits until every plugin has
    /// heard it, though nothing else waits by then.
    #[test]
    fn a_notification_raised_from_the_last_queued_ones_handler_waits_too() {
        add_test_targets(&[handler_0, handler_1]);
        let n = note(SCN_UPDATEUI, 1);
        unsafe { relay(&raw const n, None, false) };
        FROM_HANDLER.with(|f| {
            *f.borrow_mut() = Some(Box::new(|| {
                let free = note(SCN_CHARADDED, 9);
                assert_eq!(
                    unsafe { relay(&raw const free, None, true) },
                    Relayed::Queued
                );
            }));
        });
        flush();
        let order: Vec<(usize, isize)> = seen().iter().map(|s| (s.handler, s.position)).collect();
        assert_eq!(order, [(0, 1), (1, 1), (0, 9), (1, 9)]);
        assert!(!has_queued());
    }

    /// A Replace All's modifications are nobody's to hear, whether the
    /// host is free or not, and nothing else it raises is held back.
    #[test]
    fn modifications_are_withheld_and_nothing_else_is() {
        add_test_targets(&[handler_1]);
        let edit = modified(0x2011, 1, b"x");
        let left = note(SCN_SAVEPOINTLEFT, 2);
        {
            let _outer = ModificationsWithheld::enter();
            drop(ModificationsWithheld::enter());
            assert_eq!(unsafe { relay(&raw const edit, None, true) }, Relayed::No);
            assert_eq!(unsafe { relay(&raw const edit, None, false) }, Relayed::No);
            assert_eq!(
                unsafe { relay(&raw const left, None, true) },
                Relayed::Delivered
            );
        }
        assert_eq!(
            unsafe { relay(&raw const edit, None, true) },
            Relayed::Delivered
        );
        assert_eq!(positions(), [2, 1]);
    }

    #[test]
    fn the_hosts_own_bookkeeping_is_not_passed_on() {
        add_test_targets(&[handler_1]);
        let n = modified(0x2011, 1, b"whole file");
        {
            let _plumbing = codepp_editor::HostPlumbing::enter();
            assert_eq!(unsafe { relay(&raw const n, None, true) }, Relayed::No);
            assert_eq!(unsafe { relay(&raw const n, None, false) }, Relayed::No);
        }
        assert!(seen().is_empty());
        assert!(!has_queued());
        assert_eq!(
            unsafe { relay(&raw const n, None, true) },
            Relayed::Delivered
        );
    }

    #[test]
    fn hwnd_from_is_replaced_in_what_plugins_are_handed() {
        add_test_targets(&[handler_1]);
        let n = note(SCN_UPDATEUI, 1);
        unsafe { relay(&raw const n, Some(0x2222 as Hwnd), true) };
        unsafe { relay(&raw const n, Some(0x3333 as Hwnd), false) };
        unsafe { relay(&raw const n, None, true) };
        let from: Vec<usize> = seen().iter().map(|s| s.hwnd_from).collect();
        assert_eq!(from, [0x2222, 0x3333, 0x1000]);
    }

    #[test]
    fn nothing_is_passed_on_once_the_shutdown_is_announced() {
        add_test_targets(&[handler_1]);
        let n = note(SCN_UPDATEUI, 1);
        assert_eq!(unsafe { relay(&raw const n, None, false) }, Relayed::Queued);
        crate::NotifyTargets::default().deliver(&crate::Notification::Shutdown, 0x1 as Hwnd);
        assert!(!is_active());
        assert!(!has_queued(), "the queue outlived the shutdown");
        assert_eq!(unsafe { relay(&raw const n, None, true) }, Relayed::No);
        flush();
        assert!(seen().is_empty());
        // A plugin committed after it is told nothing either.
        add_test_targets(&[handler_0]);
        assert_eq!(unsafe { relay(&raw const n, None, true) }, Relayed::No);
    }

    /// The close can come from inside a delivery: a handler that asks
    /// the host to quit. The plugins after it are told nothing, and
    /// nothing that still waited is delivered.
    #[test]
    fn a_close_from_inside_a_handler_stops_the_delivery_there() {
        add_test_targets(&[handler_0, handler_1]);
        let n = note(SCN_UPDATEUI, 1);
        FROM_HANDLER.with(|f| *f.borrow_mut() = Some(Box::new(close)));
        assert_eq!(
            unsafe { relay(&raw const n, None, true) },
            Relayed::Delivered
        );
        let told: Vec<usize> = seen().iter().map(|s| s.handler).collect();
        assert_eq!(told, [0], "a plugin was told after the close");
    }

    #[test]
    fn a_close_from_inside_a_flush_ends_it() {
        add_test_targets(&[handler_0, handler_1]);
        let n = note(SCN_UPDATEUI, 1);
        for _ in 0..3 {
            assert_eq!(unsafe { relay(&raw const n, None, false) }, Relayed::Queued);
        }
        FROM_HANDLER.with(|f| *f.borrow_mut() = Some(Box::new(close)));
        flush();
        let told: Vec<usize> = seen().iter().map(|s| s.handler).collect();
        assert_eq!(told, [0], "the flush went on after the close");
        assert!(!has_queued());
    }

    #[test]
    fn a_handler_that_raises_one_every_time_is_stopped_at_the_depth() {
        add_test_targets(&[handler_0]);
        RENOTIFY.with(|r| r.set(true));
        let n = note(SCN_CHARADDED, 1);
        assert_eq!(
            unsafe { relay(&raw const n, None, true) },
            Relayed::Delivered
        );
        RENOTIFY.with(|r| r.set(false));
        // One for the first, and one for each level it nested.
        assert_eq!(seen().len(), MAX_NESTED as usize);
        // The one past the depth waited, and is delivered once unwound.
        assert!(has_queued());
        assert_eq!(DEPTH.with(Cell::get), 0);
        flush();
        assert_eq!(seen().len(), MAX_NESTED as usize + 1);
    }

    #[test]
    fn the_queue_is_bounded_by_count_and_by_text() {
        add_test_targets(&[handler_1]);
        let n = note(SCN_UPDATEUI, 0);
        for _ in 0..MAX_QUEUED {
            assert_eq!(unsafe { relay(&raw const n, None, false) }, Relayed::Queued);
        }
        assert_eq!(unsafe { relay(&raw const n, None, false) }, Relayed::No);
        assert_eq!(DROPPED.with(Cell::get), 1);
        flush();
        assert_eq!(DROPPED.with(Cell::get), 0);
        assert_eq!(seen().len(), MAX_QUEUED);
        SEEN.with(|s| s.borrow_mut().clear());

        let big = vec![b'x'; MAX_QUEUED_TEXT / 2 + 1];
        let n = modified(SC_MOD_INSERTTEXT, 0, &big);
        assert_eq!(unsafe { relay(&raw const n, None, false) }, Relayed::Queued);
        assert_eq!(unsafe { relay(&raw const n, None, false) }, Relayed::No);
        // One without text still fits.
        let small = note(SCN_UPDATEUI, 9);
        assert_eq!(
            unsafe { relay(&raw const small, None, false) },
            Relayed::Queued
        );
        flush();
        assert_eq!(seen().len(), 2);
        assert_eq!(QUEUED_TEXT.with(Cell::get), 0);
    }

    #[test]
    fn a_flush_delivers_no_more_than_the_queue_holds() {
        // Every delivery queues another.
        fn requeue() {
            let n = note(SCN_UPDATEUI, 0);
            unsafe { relay(&raw const n, None, false) };
            FROM_HANDLER.with(|f| *f.borrow_mut() = Some(Box::new(requeue)));
        }
        add_test_targets(&[handler_0]);
        requeue();
        flush();
        assert_eq!(seen().len(), MAX_QUEUED);
        assert!(has_queued(), "the rest waits for the next flush");
        // A notification the host is free to pass on does not overtake
        // what the flush it makes first leaves waiting.
        SEEN.with(|s| s.borrow_mut().clear());
        let late = note(SCN_CHARADDED, 77);
        assert_eq!(
            unsafe { relay(&raw const late, None, true) },
            Relayed::Queued
        );
        assert_eq!(seen().len(), MAX_QUEUED, "the flush ran to its budget");
        assert!(seen().iter().all(|s| s.code == SCN_UPDATEUI));
        FROM_HANDLER.with(|f| *f.borrow_mut() = None);
        SEEN.with(|s| s.borrow_mut().clear());
        flush();
        assert!(!has_queued());
        let codes: Vec<u32> = seen().iter().map(|s| s.code).collect();
        assert_eq!(codes.last(), Some(&SCN_CHARADDED));
        assert_eq!(
            codes.iter().filter(|&&c| c == SCN_CHARADDED).count(),
            1,
            "told once, after what was raised before it"
        );
    }

    /// What cannot be kept cannot wait: a string too long to copy, and a
    /// macro step, whose `lParam` may point at text. Both are told at
    /// once when the host is free.
    #[test]
    fn a_notification_whose_text_cannot_be_kept_does_not_wait() {
        add_test_targets(&[handler_1]);
        let mut long = vec![b'u'; MAX_TEXT_CSTR + 1];
        long.push(0);
        let mut n = note(SCN_URIDROPPED, 0);
        n.text = long.as_ptr();
        assert_eq!(unsafe { relay(&raw const n, None, false) }, Relayed::No);
        assert_eq!(DROPPED.with(Cell::get), 1);
        let mut fits = vec![b'u'; MAX_TEXT_CSTR];
        fits.push(0);
        n.text = fits.as_ptr();
        assert_eq!(unsafe { relay(&raw const n, None, false) }, Relayed::Queued);

        let step = note(SCN_MACRORECORD, 0);
        assert_eq!(unsafe { relay(&raw const step, None, false) }, Relayed::No);
        assert_eq!(DROPPED.with(Cell::get), 2);
        assert!(seen().is_empty());

        flush();
        assert_eq!(seen().len(), 1);
        assert_eq!(seen()[0].text.as_ref().map(Vec::len), Some(MAX_TEXT_CSTR));
        assert_eq!(
            unsafe { relay(&raw const step, None, true) },
            Relayed::Delivered
        );
        n.text = long.as_ptr();
        assert_eq!(
            unsafe { relay(&raw const n, None, true) },
            Relayed::Delivered
        );
    }

    /// The constants are Scintilla's, pinned against the vendored header.
    #[test]
    fn the_constants_are_scintillas() {
        let header = include_str!("../../scintilla-sys/vendor/scintilla/include/Scintilla.h");
        let value = |name: &str| -> i64 {
            let line = header
                .lines()
                .find(|l| {
                    let mut words = l.split_whitespace();
                    words.next() == Some("#define") && words.next() == Some(name)
                })
                .unwrap_or_else(|| panic!("{name} is not defined in Scintilla.h"));
            let text = line.split_whitespace().nth(2).unwrap();
            text.strip_prefix("0x").map_or_else(
                || text.parse().unwrap(),
                |hex| i64::from_str_radix(hex, 16).unwrap(),
            )
        };
        assert_eq!(value("SCN_STYLENEEDED"), i64::from(SCN_FIRST));
        assert_eq!(value("SCN_CHARADDED"), i64::from(SCN_CHARADDED));
        assert_eq!(
            value("SCN_SAVEPOINTREACHED"),
            i64::from(SCN_SAVEPOINTREACHED)
        );
        assert_eq!(value("SCN_SAVEPOINTLEFT"), i64::from(SCN_SAVEPOINTLEFT));
        assert_eq!(value("SCN_MODIFYATTEMPTRO"), i64::from(SCN_MODIFYATTEMPTRO));
        assert_eq!(value("SCN_UPDATEUI"), i64::from(SCN_UPDATEUI));
        assert_eq!(value("SCN_MODIFIED"), i64::from(SCN_MODIFIED));
        assert_eq!(value("SCN_NEEDSHOWN"), i64::from(SCN_NEEDSHOWN));
        assert_eq!(value("SCN_MACRORECORD"), i64::from(SCN_MACRORECORD));
        assert_eq!(
            value("SCN_USERLISTSELECTION"),
            i64::from(SCN_USERLISTSELECTION)
        );
        assert_eq!(value("SCN_URIDROPPED"), i64::from(SCN_URIDROPPED));
        assert_eq!(value("SCN_AUTOCSELECTION"), i64::from(SCN_AUTOCSELECTION));
        assert_eq!(value("SCN_AUTOCCOMPLETED"), i64::from(SCN_AUTOCCOMPLETED));
        assert_eq!(
            value("SCN_AUTOCSELECTIONCHANGE"),
            i64::from(SCN_AUTOCSELECTIONCHANGE)
        );
        assert_eq!(value("SC_MOD_INSERTTEXT"), i64::from(SC_MOD_INSERTTEXT));
        assert_eq!(value("SC_MOD_DELETETEXT"), i64::from(SC_MOD_DELETETEXT));
        assert_eq!(value("SC_PERFORMED_UNDO"), i64::from(SC_PERFORMED_UNDO));
        assert_eq!(value("SC_PERFORMED_REDO"), i64::from(SC_PERFORMED_REDO));
        assert_eq!(
            value("SC_MOD_CHANGEINDICATOR"),
            i64::from(SC_MOD_CHANGEINDICATOR)
        );
        // Every notification Scintilla defines is in the block.
        for line in header.lines() {
            let mut words = line.split_whitespace();
            if words.next() != Some("#define") {
                continue;
            }
            let Some(name) = words.next().filter(|n| n.starts_with("SCN_")) else {
                continue;
            };
            let code: u32 = words.next().unwrap().parse().unwrap();
            assert!(
                (SCN_FIRST..=SCN_LAST).contains(&code),
                "{name} is outside the block"
            );
        }
    }
}
