//! Lightweight desktop icons for GNOME. The companion Shell extension starts
//! this program and pins its window to the desktop.
//!
//! This part stays running, so it is kept as small as possible: it speaks the
//! Wayland protocol directly and never loads a toolkit, fonts or images.
//! `deskicons-paint` draws, `deskicons-ui` opens files and shows dialogs; both
//! exit when done. The window itself is one transparent pixel stretched over
//! the desktop, and each icon is a small surface on top of it.

mod desktop;
mod grid;
mod keymap;
mod wayland;
mod wire;

use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub struct Options {
    /// The work area: x, y, width and height, in screen coordinates.
    pub area: [i32; 4],
    pub dir: PathBuf,
}

fn parse_options() -> Result<Options, String> {
    let mut options = Options { area: [0, 0, 1280, 720], dir: PathBuf::new() };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let value = args.next().ok_or(format!("{arg} needs a value"))?;
        match arg.as_str() {
            "--area" => {
                let numbers: Vec<i32> = value.split(',').map_while(|n| n.parse().ok()).collect();
                options.area = <[i32; 4]>::try_from(numbers)
                    .ok()
                    .filter(|[_, _, width, height]| *width > 0 && *height > 0)
                    .ok_or("--area takes X,Y,WIDTH,HEIGHT")?;
            }
            "--dir" => options.dir = value.into(),
            _ => return Err(format!("unknown option {arg}")),
        }
    }
    if options.dir.as_os_str().is_empty() {
        options.dir = PathBuf::from(std::env::var_os("HOME").ok_or("--dir is required")?).join("Desktop");
    }
    Ok(options)
}

fn main() {
    let options = parse_options().unwrap_or_else(|message| {
        eprintln!("deskicons: {message}\nusage: deskicons [--dir PATH] [--area X,Y,WIDTH,HEIGHT]");
        std::process::exit(2);
    });
    if let Err(error) = wayland::run(options) {
        eprintln!("deskicons: {error}");
        std::process::exit(1);
    }
}

// ---- Helpers ----

/// What to do with a helper's result.
pub enum Task {
    /// New icons, drawn into this memory.
    Icons(OwnedFd),
    /// A menu, drawn into this memory.
    Menu(OwnedFd),
    /// Pasting: the clipboard is cleared if the files were cut.
    Paste,
    /// Files dropped here; the app they came from is told when it's done.
    Drop(wayland_client::protocol::wl_data_offer::WlDataOffer),
    /// Nothing more than cleaning up.
    Other,
}

/// A running helper.
pub struct Job {
    pub task: Task,
    child: Child,
    /// Becomes readable when the helper ends.
    fd: OwnedFd,
}

impl Job {
    /// Waits for the helper to end; returns its exit status and what it printed.
    pub fn finish(mut self) -> (Task, i32, String) {
        let mut text = String::new();
        if let Some(mut output) = self.child.stdout.take() {
            output.read_to_string(&mut text).ok();
        }
        let status = self.child.wait().ok().and_then(|status| status.code()).unwrap_or(-1);
        (self.task, status, text)
    }

    pub fn fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }
}

/// Memory that can be shared with helpers and the compositor.
pub fn shared_memory() -> std::io::Result<OwnedFd> {
    // SAFETY: a plain system call with a constant name; the result is checked.
    unsafe {
        let fd = libc::memfd_create(c"deskicons".as_ptr(), libc::MFD_CLOEXEC);
        if fd < 0 { Err(std::io::Error::last_os_error()) } else { Ok(OwnedFd::from_raw_fd(fd)) }
    }
}

pub fn start(program: &str, args: &[String], input: Option<OwnedFd>, token: Option<&str>, task: Task) -> std::io::Result<Job> {
    let reads = matches!(task, Task::Icons(_) | Task::Menu(_));
    let mut command = Command::new(std::env::current_exe()?.with_file_name(program));
    command.args(args);
    command.stdin(input.map_or_else(Stdio::null, Stdio::from));
    if reads {
        command.stdout(Stdio::piped());
    }
    if let Some(token) = token {
        command.env("XDG_ACTIVATION_TOKEN", token).env("DESKTOP_STARTUP_ID", token);
    }
    let mut child = command.spawn()?;
    let fd = match &child.stdout {
        // The painter's description fits in the pipe or the end of it is awaited
        // in `finish`; either way it is there as soon as this is readable.
        Some(output) => {
            use std::os::fd::AsFd;
            output.as_fd().try_clone_to_owned()
        }
        None => {
            // SAFETY: the child hasn't been waited for, so its PID is still its own.
            let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, child.id(), 0) } as RawFd;
            if fd < 0 { Err(std::io::Error::last_os_error()) } else { Ok(unsafe { OwnedFd::from_raw_fd(fd) }) }
        }
    };
    match fd {
        Ok(fd) => Ok(Job { task, child, fd }),
        Err(error) => {
            child.wait().ok();
            Err(error)
        }
    }
}

// ---- Watching folders ----

pub struct Watcher {
    fd: OwnedFd,
    dir: i32,
    trash: Option<PathBuf>,
    trash_watch: std::cell::Cell<i32>,
}

/// A change in one of the watched folders.
#[derive(Default)]
pub struct Changes {
    pub any: bool,
    /// Old and new names of files renamed on the desktop.
    pub renamed: Vec<(Vec<u8>, Vec<u8>)>,
}

impl Watcher {
    pub fn new(dir: &std::path::Path) -> std::io::Result<Self> {
        // SAFETY: plain system calls with valid, NUL-terminated paths.
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut this = Self { fd: unsafe { OwnedFd::from_raw_fd(fd) }, dir: -1, trash: None, trash_watch: (-1).into() };
        this.dir = this.watch(dir)?;
        let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|path| path.is_absolute());
        let data = data.or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share")));
        // For the full or empty Trash icon. Its folder doesn't exist until first used.
        if let Some(data) = data {
            this.watch(&data).ok();
            this.trash = Some(data.join("Trash/files"));
            this.watch_trash();
        }
        Ok(this)
    }

    fn watch_trash(&self) {
        if let Some(watch) = self.trash.as_ref().and_then(|trash| self.watch(trash).ok()) {
            self.trash_watch.set(watch);
        }
    }

    fn watch(&self, path: &std::path::Path) -> std::io::Result<i32> {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
        let events = libc::IN_CREATE | libc::IN_DELETE | libc::IN_MOVE | libc::IN_CLOSE_WRITE | libc::IN_ATTRIB;
        // SAFETY: `path` is a valid C string.
        let watch = unsafe { libc::inotify_add_watch(self.fd.as_raw_fd(), path.as_ptr(), events) };
        if watch < 0 { Err(std::io::Error::last_os_error()) } else { Ok(watch) }
    }

    pub fn fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    pub fn read(&self) -> Changes {
        #[repr(align(8))]
        struct Buffer([u8; 4096]);
        const HEADER: usize = size_of::<libc::inotify_event>();
        let mut buffer = Buffer([0; 4096]);
        let mut changes = Changes::default();
        let mut moved: Option<(u32, Vec<u8>)> = None;
        loop {
            // SAFETY: the buffer is valid for its whole length.
            let length = unsafe { libc::read(self.fd(), buffer.0.as_mut_ptr().cast(), buffer.0.len()) };
            if length <= 0 {
                return changes;
            }
            let mut rest = &buffer.0[..length as usize];
            while rest.len() >= HEADER {
                // SAFETY: the kernel writes whole events; there are enough bytes for one.
                let event: libc::inotify_event = unsafe { std::ptr::read_unaligned(rest.as_ptr().cast()) };
                let end = (HEADER + event.len as usize).min(rest.len());
                let name: Vec<u8> = rest[HEADER..end].iter().copied().take_while(|byte| *byte != 0).collect();
                rest = &rest[end..];
                if event.wd != self.dir {
                    if name == b"Trash" {
                        self.watch_trash();
                    }
                    changes.any |= event.wd == self.trash_watch.get() || name == b"Trash";
                    continue;
                }
                changes.any = true;
                if event.mask & libc::IN_MOVED_FROM != 0 {
                    moved = Some((event.cookie, name));
                } else if event.mask & libc::IN_MOVED_TO != 0
                    && let Some((_, old)) = moved.take_if(|(cookie, _)| *cookie == event.cookie) {
                        changes.renamed.push((old, name));
                    }
            }
        }
    }
}

// ---- Waiting ----

/// Waits until one of the files is readable, or a time has come.
pub fn wait(fds: &[RawFd], until: Option<Instant>) -> Vec<bool> {
    let mut polled: Vec<libc::pollfd> =
        fds.iter().map(|fd| libc::pollfd { fd: *fd, events: libc::POLLIN, revents: 0 }).collect();
    let timeout = until.map_or(-1, |until| {
        let left = until.saturating_duration_since(Instant::now()) + Duration::from_millis(1);
        left.as_millis().min(i32::MAX as u128) as i32
    });
    // SAFETY: the pointer and length describe `polled`.
    unsafe { libc::poll(polled.as_mut_ptr(), polled.len() as libc::nfds_t, timeout) };
    polled.iter().map(|fd| fd.revents != 0).collect()
}

/// Gives memory that is no longer used back to the system.
pub fn trim_heap() {
    // SAFETY: malloc_trim only releases unused memory.
    unsafe { libc::malloc_trim(0) };
}
