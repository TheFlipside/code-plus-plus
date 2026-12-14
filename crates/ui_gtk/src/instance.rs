//! One running Code++ per configuration folder and display.
//!
//! A second start hands its file to the Code++ that is already running
//! and exits, so "Open With" in a file manager and `codepp file.txt` in
//! a terminal open a tab in the window the user already has, and two
//! Code++ never take turns at one `session.xml`. `ui_win32::instance`
//! does the same on Windows; DESIGN.md §7.4 has the reasoning.
//!
//! # How a start decides
//!
//! [`start`] runs before GTK is initialised. Both files live in
//! `$XDG_RUNTIME_DIR`, which belongs to the user and nobody else
//! (checked: owned by this account, no group or other bits), named by a
//! hash of the configuration folder and the display ([`key`]):
//!
//! 1. `codepp-<key>.lock` is `flock`ed. The process that holds it is the
//!    instance; the kernel lets it go when that process dies, so no
//!    stale lock is ever left behind.
//! 2. The instance listens on `codepp-<key>.sock`. A start that finds
//!    the lock taken connects, writes its activation token and the
//!    file's absolute path, and waits for one byte back.
//! 3. Until it gets that byte, the start tries both steps again every
//!    [`POLL`], for at most [`WAIT`]: the instance may still be binding
//!    its socket, or on its way out, in which case the waiting start
//!    becomes the instance itself.
//!
//! # What the instance does with it
//!
//! A thread of its own accepts, reads, queues the path and answers. The
//! main thread opens what is queued from a source only Code++'s own
//! main loop dispatches (`attach_at_top_level`), so never inside a
//! dialog's or a plugin's nested loop, and not once a quit is asked
//! for. A start queued and never opened, because the quit came first,
//! is started again once the lock is let go ([`release_and_restart`]).

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use gtk::glib;
use gtk::prelude::*;

/// How long a start keeps trying to hand its file over.
const WAIT: Duration = Duration::from_secs(30);
/// How long a start sleeps between tries.
const POLL: Duration = Duration::from_millis(50);
/// How long either side waits for the other on an open connection.
const IO_TIMEOUT: Duration = Duration::from_secs(2);
/// The most bytes one handed-over start may hold: a token and a path.
const MAX_MESSAGE: u64 = 64 * 1024;
/// The longest activation token taken.
const MAX_TOKEN: usize = 1024;
/// The most starts queued and not yet opened.
const MAX_QUEUED: usize = 256;
/// The most processes started again at a quit for unopened starts.
const MAX_RESTARTS: usize = 16;
/// The byte that tells a start it was taken.
const ACK: u8 = b'1';

/// What [`start`] decided.
pub(crate) enum Start {
    /// This process is the instance, or runs without one: carry on.
    First,
    /// The running instance took the start: exit.
    Forwarded,
    /// An instance holds the lock and did not take the start.
    Refused(String),
}

/// One handed-over start: the file, if any, and the launcher's
/// activation token, which lets the instance's window come to the front.
struct Handed {
    path: Option<PathBuf>,
    token: Option<String>,
}

/// What the instance holds: its lock, and what its listener queued.
struct Held {
    _lock: File,
    socket: PathBuf,
    queue: Vec<Handed>,
}

/// `None` when this process is not the instance.
static HELD: Mutex<Option<Held>> = Mutex::new(None);

/// The hash that names this folder's lock and socket: FNV-1a over the
/// configuration folder and the display, so a test run with its own
/// `XDG_CONFIG_HOME`, or a second display, is an instance of its own.
/// Spelt out rather than `DefaultHasher`, whose output may differ
/// between the builds of two Code++ on one folder.
fn key(config_dir: &Path, display: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in config_dir
        .as_os_str()
        .as_bytes()
        .iter()
        .chain([0].iter())
        .chain(display.as_bytes())
    {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// `$XDG_RUNTIME_DIR`, if it is an absolute folder of this account's
/// that no other can enter (no group or other mode bits), as the base
/// directory spec requires. A shared one would let another account
/// answer for the instance.
fn runtime_dir() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    let meta = std::fs::metadata(&dir).ok()?;
    // SAFETY: `getuid` has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    (dir.is_absolute() && meta.is_dir() && meta.uid() == uid && meta.mode().trailing_zeros() >= 6)
        .then_some(dir)
}

/// What `run` holds while it runs as the instance (or without one):
/// dropping it lets the lock go and restarts what was taken and not
/// opened ([`release_and_restart`]), so an error return before the main
/// loop loses nothing either.
pub(crate) struct Claim;

impl Drop for Claim {
    fn drop(&mut self) {
        release_and_restart();
    }
}

/// [`start`] for `run`: `None` when the start was handed over and this
/// process should exit. Makes `path` absolute first, since a running
/// instance would read a relative one from its own working folder. A
/// refusal is shown, since a start from a file manager has no terminal
/// to say it in, and returned as an error.
pub(crate) fn handed_over(path: &mut Option<PathBuf>) -> Result<Option<Claim>, crate::GtkUiError> {
    if let Some(relative) = path.take() {
        *path = Some(std::path::absolute(&relative).unwrap_or(relative));
    }
    match start(path.as_deref()) {
        Start::First => Ok(Some(Claim)),
        Start::Forwarded => Ok(None),
        Start::Refused(why) => {
            if gtk::init().is_ok() {
                let dialog = gtk::MessageDialog::new(
                    None::<&gtk::Window>,
                    gtk::DialogFlags::MODAL,
                    gtk::MessageType::Warning,
                    gtk::ButtonsType::Ok,
                    &why,
                );
                dialog.run();
                dialog.close();
            }
            Err(crate::GtkUiError::AlreadyRunning(why))
        }
    }
}

/// Decide whether this process is the instance; see the module docs.
/// `path` must be absolute. Hands the start over and returns
/// [`Start::Forwarded`] when another Code++ is the instance.
pub(crate) fn start(path: Option<&Path>) -> Start {
    // A guest (`--new-instance`) runs beside the instance by design.
    if codepp_shell::is_guest_instance() {
        return Start::First;
    }
    let (Some(config), Some(runtime)) = (codepp_platform::config_dir(), runtime_dir()) else {
        tracing::warn!("no private runtime folder for the instance lock; starting regardless");
        return Start::First;
    };
    let display = std::env::var("WAYLAND_DISPLAY")
        .or_else(|_| std::env::var("DISPLAY"))
        .unwrap_or_default();
    let name = format!("codepp-{:016x}", key(&config, &display));
    start_with(
        &runtime.join(format!("{name}.lock")),
        &runtime.join(format!("{name}.sock")),
        path,
        WAIT,
    )
}

/// [`start`] with its files and patience given, so a test can run it.
fn start_with(lock: &Path, socket: &Path, path: Option<&Path>, wait: Duration) -> Start {
    // The instance refuses a path that is not absolute, so handing one
    // over would only retry until `wait` ran out. `absolute` fails only
    // for an empty path; this start opens what it can itself.
    if path.is_some_and(|path| !path.is_absolute()) {
        return Start::First;
    }
    // GTK reads these from the environment for this process's own first
    // window; this process will have none, so they go to the instance.
    let token = std::env::var("XDG_ACTIVATION_TOKEN")
        .or_else(|_| std::env::var("DESKTOP_STARTUP_ID"))
        .ok();
    let message = encode(token.as_deref(), path);
    let deadline = Instant::now() + wait;
    loop {
        let file = match OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(lock)
        {
            Ok(file) => file,
            Err(err) => {
                tracing::warn!(?err, "cannot open the instance lock; starting regardless");
                return Start::First;
            }
        };
        match file.try_lock() {
            Ok(()) => return become_instance(file, socket),
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(err)) => {
                tracing::warn!(?err, "cannot lock the instance lock; starting regardless");
                return Start::First;
            }
        }
        drop(file);
        if hand_over(socket, &message) {
            tracing::info!("handed the start to the Code++ that is already running");
            return Start::Forwarded;
        }
        if Instant::now() >= deadline {
            return Start::Refused(
                "Code++ is already running but is not responding, so the file was not opened. \
                 Try again once it responds, or once it has closed."
                    .to_string(),
            );
        }
        std::thread::sleep(POLL);
    }
}

/// Send one start to the instance; whether it answered that it took it.
fn hand_over(socket: &Path, message: &[u8]) -> bool {
    let attempt = || -> std::io::Result<bool> {
        let mut stream = UnixStream::connect(socket)?;
        stream.set_read_timeout(Some(IO_TIMEOUT))?;
        stream.set_write_timeout(Some(IO_TIMEOUT))?;
        stream.write_all(message)?;
        stream.shutdown(std::net::Shutdown::Write)?;
        let mut reply = [0u8; 1];
        let read = stream.read(&mut reply)?;
        Ok(read == 1 && reply[0] == ACK)
    };
    attempt().unwrap_or(false)
}

/// The bytes of one start: the token's length (u32 LE), the token, then
/// the path's bytes to the end. No path is nothing after the token.
fn encode(token: Option<&str>, path: Option<&Path>) -> Vec<u8> {
    let token = token.filter(|t| t.len() <= MAX_TOKEN).unwrap_or_default();
    let mut bytes = u32::try_from(token.len())
        .expect("bounded above")
        .to_le_bytes()
        .to_vec();
    bytes.extend_from_slice(token.as_bytes());
    if let Some(path) = path {
        bytes.extend_from_slice(path.as_os_str().as_bytes());
    }
    bytes
}

/// [`encode`]'s inverse, refusing what it never writes: a token past
/// [`MAX_TOKEN`] or not UTF-8, a path that is not absolute or holds a
/// NUL. The sender may be any program of this account's.
fn decode(bytes: &[u8]) -> Option<Handed> {
    let len = usize::try_from(u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?)).ok()?;
    if len > MAX_TOKEN {
        return None;
    }
    let token = std::str::from_utf8(bytes.get(4..4 + len)?).ok()?;
    let path = &bytes[4 + len..];
    let path = if path.is_empty() {
        None
    } else {
        let path = PathBuf::from(std::ffi::OsString::from_vec(path.to_vec()));
        if !path.is_absolute() || path.as_os_str().as_bytes().contains(&0) {
            return None;
        }
        Some(path)
    };
    Some(Handed {
        path,
        token: (!token.is_empty()).then(|| token.to_string()),
    })
}

/// This process holds the lock: replace whatever socket an instance that
/// died left behind, listen, and keep the lock until the quit.
fn become_instance(lock: File, socket: &Path) -> Start {
    let _ = std::fs::remove_file(socket);
    let listener = match UnixListener::bind(socket) {
        Ok(listener) => listener,
        Err(err) => {
            tracing::warn!(
                ?err,
                "cannot listen for later starts; they open windows of their own"
            );
            return Start::First;
        }
    };
    *HELD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Held {
        _lock: lock,
        socket: socket.to_path_buf(),
        queue: Vec::new(),
    });
    let spawned = std::thread::Builder::new()
        .name("codepp-instance".into())
        .spawn(move || {
            for stream in listener.incoming() {
                match stream {
                    Ok(stream) => receive(&stream),
                    // A lasting error (out of descriptors, say) would
                    // otherwise spin this thread.
                    Err(_) => std::thread::sleep(POLL),
                }
            }
        });
    if let Err(err) = spawned {
        tracing::warn!(?err, "cannot listen for later starts");
    }
    Start::First
}

/// One connection, on the listener's thread: read, queue, answer, and
/// ask the main thread to open what is queued.
fn receive(mut stream: &UnixStream) {
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let Some(bytes) = read_message(stream) else {
        tracing::warn!("a handed-over start was too slow or too long; ignored");
        return;
    };
    let Some(handed) = decode(&bytes) else {
        tracing::warn!("a handed-over start was not one; ignored");
        return;
    };
    {
        let mut held = HELD
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Released (the quit is under way) or full: no answer, so the
        // start tries again, and becomes the next instance once this one
        // has let the lock go.
        let Some(held) = held.as_mut() else { return };
        if held.queue.len() >= MAX_QUEUED {
            return;
        }
        held.queue.push(handed);
    }
    let _ = stream.write_all(&[ACK]);
    // GLib may run this closure right here on the listener's thread, when
    // the main thread is between iterations, so it must stay thread-safe:
    // `g_source_attach` is, and nothing else belongs in it.
    glib::MainContext::default().invoke(|| {
        crate::at_callback_boundary("instance:invoke", (), || {
            crate::attach_at_top_level(None, open_handed);
        });
    });
}

/// Read one start to its end, within [`IO_TIMEOUT`] in all, so a client
/// that trickles bytes cannot hold the listener, and refuse one longer
/// than [`MAX_MESSAGE`] rather than read a cut path as a whole one.
fn read_message(mut stream: &UnixStream) -> Option<Vec<u8>> {
    let deadline = Instant::now() + IO_TIMEOUT;
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let left = deadline.checked_duration_since(Instant::now())?;
        stream
            .set_read_timeout(Some(left.max(Duration::from_millis(1))))
            .ok()?;
        match stream.read(&mut chunk) {
            Ok(0) => return Some(bytes),
            Ok(read) => {
                bytes.extend_from_slice(&chunk[..read]);
                if bytes.len() as u64 > MAX_MESSAGE {
                    return None;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
}

/// Open what was handed over, from Code++'s own main loop. Once a quit is
/// asked for nothing opens: [`release_and_restart`] deals with the rest.
fn open_handed() {
    if crate::quit_requested() {
        return;
    }
    let handed = HELD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_mut()
        .map(|held| std::mem::take(&mut held.queue))
        .unwrap_or_default();
    if handed.is_empty() {
        return;
    }
    let token = handed.iter().rev().find_map(|h| h.token.clone());
    let paths: Vec<PathBuf> = handed.into_iter().filter_map(|h| h.path).collect();
    crate::menu::open_paths(paths);
    // Bring the window forward. The launcher's token is what lets it past
    // the window manager's focus-stealing prevention.
    let window = crate::with_state(|st| st.window.clone());
    if let Some(window) = window {
        if let Some(token) = token {
            window.set_startup_id(&token);
        }
        window.present();
    }
}

/// Let the lock go and start Code++ again for every start that was taken
/// and never opened, because the quit came first: their senders were
/// told it was taken and have exited. Called once the session is saved,
/// so the first restarted Code++ becomes the instance and restores it.
pub(crate) fn release_and_restart() {
    let unopened = {
        let mut held = HELD
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(held) = held.take() else { return };
        let _ = std::fs::remove_file(&held.socket);
        held.queue
        // The lock drops with `held` here.
    };
    let mut paths: Vec<Option<PathBuf>> = Vec::new();
    for handed in unopened {
        if !paths.contains(&handed.path) {
            paths.push(handed.path);
        }
    }
    // A start without a file only brings Code++ forward: one is enough,
    // and none when a file restarts it anyway.
    if paths.iter().any(Option::is_some) {
        paths.retain(Option::is_some);
    }
    if paths.len() > MAX_RESTARTS {
        tracing::warn!(
            dropped = paths.len() - MAX_RESTARTS,
            "more handed-over files were left than Code++ is started again for"
        );
        paths.truncate(MAX_RESTARTS);
    }
    if paths.is_empty() {
        return;
    }
    // After an upgrade the running binary reads as deleted and the
    // spawns fail: the files are then only logged as not opened.
    let Ok(exe) = std::env::current_exe() else {
        tracing::warn!(count = paths.len(), "handed-over files were not opened");
        return;
    };
    for path in paths {
        let mut command = std::process::Command::new(&exe);
        if let Some(path) = &path {
            command.arg("--").arg(path);
        }
        if let Err(err) = command.spawn() {
            tracing::warn!(?err, ?path, "a handed-over file was not opened");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_and_decode_round_trip() {
        let path = Path::new("/home/u/a b.txt");
        let handed = decode(&encode(Some("tok"), Some(path))).expect("decodes");
        assert_eq!(handed.path.as_deref(), Some(path));
        assert_eq!(handed.token.as_deref(), Some("tok"));
        let handed = decode(&encode(None, None)).expect("decodes");
        assert!(handed.path.is_none() && handed.token.is_none());
    }

    #[test]
    fn decode_refuses_what_encode_never_writes() {
        assert!(decode(b"").is_none());
        assert!(decode(&encode(None, Some(Path::new("relative.txt")))).is_none());
        assert!(decode(b"\0\0\0\0/a\0b").is_none());
        let mut long = 2000u32.to_le_bytes().to_vec();
        long.extend(std::iter::repeat_n(b'x', 2000));
        assert!(decode(&long).is_none());
        assert!(decode(&[9, 0, 0, 0, b'x']).is_none());
    }

    #[test]
    fn the_key_depends_on_folder_and_display() {
        let a = key(Path::new("/c/one"), ":0");
        assert_eq!(a, key(Path::new("/c/one"), ":0"));
        assert_ne!(a, key(Path::new("/c/two"), ":0"));
        assert_ne!(a, key(Path::new("/c/one"), ":1"));
    }

    /// The hand-over against a real lock, socket and listener: the second
    /// start is taken and its path queued, without any GTK.
    #[test]
    fn a_second_start_is_handed_to_the_first() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let lock = dir.path().join("t.lock");
        let socket = dir.path().join("t.sock");
        // The first start holds the lock and listens; here by hand, so
        // the process-wide `HELD` is left to the run.
        let file = File::create(&lock).expect("lock");
        file.try_lock().expect("first claim");
        let listener = UnixListener::bind(&socket).expect("bind");
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut bytes = Vec::new();
            (&stream).read_to_end(&mut bytes).expect("read");
            (&stream).write_all(&[ACK]).expect("answer");
            bytes
        });
        let path = Path::new("/tmp/handed.txt");
        assert!(matches!(
            start_with(&lock, &socket, Some(path), Duration::from_secs(5)),
            Start::Forwarded
        ));
        let handed = decode(&server.join().expect("server")).expect("decodes");
        assert_eq!(handed.path.as_deref(), Some(path));
    }

    /// A start that trickles its bytes, or sends too many, is dropped
    /// within the deadline rather than holding the listener or being
    /// read cut short.
    #[test]
    fn a_slow_or_long_start_is_refused() {
        let (mut client, server) = UnixStream::pair().expect("pair");
        let started = Instant::now();
        let writer = std::thread::spawn(move || {
            for _ in 0..10 {
                if client.write_all(b"x").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        });
        assert!(read_message(&server).is_none());
        assert!(started.elapsed() < IO_TIMEOUT + Duration::from_millis(500));
        drop(server);
        writer.join().expect("writer");

        let (mut client, server) = UnixStream::pair().expect("pair");
        let long = vec![b'x'; usize::try_from(MAX_MESSAGE).expect("fits") + 1];
        let writer = std::thread::spawn(move || {
            let _ = client.write_all(&long);
        });
        assert!(read_message(&server).is_none());
        drop(server);
        writer.join().expect("writer");
    }

    /// A relative path is not handed over: the start opens it itself.
    #[test]
    fn a_relative_path_starts_normally() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let lock = dir.path().join("t.lock");
        let file = File::create(&lock).expect("lock");
        file.try_lock().expect("claim");
        assert!(matches!(
            start_with(
                &lock,
                &dir.path().join("none.sock"),
                Some(Path::new("")),
                WAIT
            ),
            Start::First
        ));
    }

    /// Nobody answers: the start gives up when its time is up.
    #[test]
    fn a_start_nobody_answers_is_refused() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let lock = dir.path().join("t.lock");
        let file = File::create(&lock).expect("lock");
        file.try_lock().expect("claim");
        assert!(matches!(
            start_with(&lock, &dir.path().join("none.sock"), None, Duration::ZERO),
            Start::Refused(_)
        ));
    }
}
