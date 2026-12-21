//! Embedded Ghostty VT with a real local PTY, or with a shell that runs in a pod and talks
//! over the Kubernetes API ([`RemoteShell`]). No Ghostty application is launched.
use eframe::egui::{
    self, text::LayoutJob, Color32, EventFilter, FontId, Key, Pos2, Rect, Sense, Stroke,
    TextFormat, Vec2,
};
use libghostty_vt::{
    key::{Action as KeyAction, Encoder as KeyEncoder, Event as KeyEvent, Key as GKey, Mods},
    mouse::{
        Action as MouseAction, Button as MouseButton, Encoder as MouseEncoder, EncoderSize,
        Event as MouseEvent, Position,
    },
    render::{CellIterator, Dirty, RowIterator},
    style::Underline,
    terminal::ScrollViewport,
    RenderState, Terminal,
};
use std::{
    cell::RefCell,
    fs::File,
    io::{Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::process::CommandExt,
    },
    process::{Child, Command, Stdio},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
        Arc, Mutex,
    },
};
use unicode_width::UnicodeWidthStr;

// Basil & Ink: the terminal sits on the canvas, prints in ink and shows a basil cursor.
const DEFAULT_BG: Color32 = crate::theme::CANVAS;
const DEFAULT_FG: Color32 = crate::theme::INK;
const CURSOR: Color32 = crate::theme::BASIL;
/// Basil at low alpha over the canvas, so selected text stays readable.
const SELECTION: Color32 = Color32::from_rgb(30, 70, 48);
const LETTERS: [GKey; 26] = [
    GKey::A,
    GKey::B,
    GKey::C,
    GKey::D,
    GKey::E,
    GKey::F,
    GKey::G,
    GKey::H,
    GKey::I,
    GKey::J,
    GKey::K,
    GKey::L,
    GKey::M,
    GKey::N,
    GKey::O,
    GKey::P,
    GKey::Q,
    GKey::R,
    GKey::S,
    GKey::T,
    GKey::U,
    GKey::V,
    GKey::W,
    GKey::X,
    GKey::Y,
    GKey::Z,
];
const FUNCTION_KEYS: [(Key, GKey); 12] = [
    (Key::F1, GKey::F1),
    (Key::F2, GKey::F2),
    (Key::F3, GKey::F3),
    (Key::F4, GKey::F4),
    (Key::F5, GKey::F5),
    (Key::F6, GKey::F6),
    (Key::F7, GKey::F7),
    (Key::F8, GKey::F8),
    (Key::F9, GKey::F9),
    (Key::F10, GKey::F10),
    (Key::F11, GKey::F11),
    (Key::F12, GKey::F12),
];

/// What Option (Alt) plus a key sends, the way Terminal.app's "Use Option as Meta key" does:
/// an ESC prefix so shells move and delete by word. Option+Left/Right jump a word, Option+
/// Backspace/Delete remove one, and Option+letter is Meta+letter.
fn option_as_meta(key: Key, modifiers: egui::Modifiers) -> Option<Vec<u8>> {
    if !modifiers.alt || modifiers.ctrl || modifiers.command {
        return None;
    }
    let tail: &[u8] = match key {
        Key::ArrowLeft => b"b",
        Key::ArrowRight => b"f",
        Key::Backspace => b"\x7f",
        Key::Delete => b"d",
        k if (Key::A..=Key::Z).contains(&k) => {
            let name = k.name();
            let mut bytes = vec![0x1b];
            bytes.extend(
                if modifiers.shift {
                    name.to_uppercase()
                } else {
                    name.to_lowercase()
                }
                .bytes(),
            );
            return Some(bytes);
        }
        _ => return None,
    };
    let mut bytes = vec![0x1b];
    bytes.extend_from_slice(tail);
    Some(bytes)
}

fn native_key(key: Key, modifiers: egui::Modifiers) -> Option<GKey> {
    let fixed = match key {
        Key::Enter => GKey::Enter,
        Key::Backspace => GKey::Backspace,
        Key::Tab => GKey::Tab,
        Key::Escape => GKey::Escape,
        Key::ArrowUp => GKey::ArrowUp,
        Key::ArrowDown => GKey::ArrowDown,
        Key::ArrowLeft => GKey::ArrowLeft,
        Key::ArrowRight => GKey::ArrowRight,
        Key::Home => GKey::Home,
        Key::End => GKey::End,
        Key::Insert => GKey::Insert,
        Key::Delete => GKey::Delete,
        Key::PageUp => GKey::PageUp,
        Key::PageDown => GKey::PageDown,
        _ => {
            if let Some((_, g)) = FUNCTION_KEYS.iter().find(|(k, _)| *k == key) {
                return Some(*g);
            }
            if modifiers.ctrl {
                return match key {
                    Key::Space => Some(GKey::Space),
                    Key::OpenBracket => Some(GKey::BracketLeft),
                    Key::CloseBracket => Some(GKey::BracketRight),
                    Key::Backslash => Some(GKey::Backslash),
                    k if (Key::A..=Key::Z).contains(&k) => {
                        Some(LETTERS[k as usize - Key::A as usize])
                    }
                    _ => None,
                };
            }
            return None;
        }
    };
    Some(fixed)
}

fn mods(m: egui::Modifiers) -> Mods {
    let mut mods = Mods::empty();
    mods.set(Mods::CTRL, m.ctrl);
    mods.set(Mods::SHIFT, m.shift);
    mods.set(Mods::ALT, m.alt);
    mods
}

/// Consecutive cells that share one set of text attributes, painted as one galley.
struct Run {
    column: usize,
    text: String,
    fg: Color32,
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
}

/// Inputs that invalidate the cached painted shapes. Terminal dirtiness is checked
/// separately; this covers the things that change the same cells (selection, size, DPI).
#[derive(Clone, PartialEq)]
struct PaintKey {
    selection: Option<((u16, u16), (u16, u16))>,
    cols: u16,
    rows: u16,
    pixels_per_point: u32,
    origin: (u32, u32),
}

/// A shell whose bytes travel over channels instead of a local PTY: `kubectl exec` done over
/// the Kubernetes API. The remote side owns the terminal (its line discipline turns Ctrl-C
/// into SIGINT), so the session only moves bytes and sizes.
pub struct RemoteShell {
    /// Keystrokes and terminal replies, in order.
    pub input: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    /// Terminal size changes as (columns, rows).
    pub resize: tokio::sync::mpsc::UnboundedSender<(u16, u16)>,
    /// What the remote process prints; whoever sends also wakes the UI.
    pub output: Receiver<Vec<u8>>,
    /// One message when the process ends: `Ok` for exit status 0, otherwise the reason.
    pub exit: Receiver<Result<(), String>>,
    /// Set when the session goes away; the connection closes.
    pub stop: Arc<AtomicBool>,
}

/// Where a session's bytes go.
enum Link {
    /// A local child on a PTY; the master is non-blocking.
    Pty { master: File, child: Child },
    Remote {
        input: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
        resize: tokio::sync::mpsc::UnboundedSender<(u16, u16)>,
        exit: Receiver<Result<(), String>>,
        /// How the process ended, once known.
        ended: Option<Result<(), String>>,
        stop: Arc<AtomicBool>,
    },
}

pub struct Session {
    terminal: Terminal<'static, 'static>,
    render: RenderState<'static>,
    link: Link,
    /// Input the PTY has not accepted yet. The master is non-blocking, so a child that stops
    /// reading fills the kernel buffer and the rest waits here instead of freezing the UI.
    /// Shared with the terminal's reply callback, which queues its answers here too.
    outbox: Rc<RefCell<Vec<u8>>>,
    output: Receiver<Vec<u8>>,
    size: (u16, u16),
    error: String,
    /// A paste the terminal refused because its line breaks would run as commands, waiting
    /// for the user to confirm it.
    pending_paste: Option<String>,
    /// Visible text per row, rebuilt when the terminal is dirty; the source for copy.
    grid: Vec<Vec<String>>,
    /// Whether row N soft-wraps into row N+1, parallel to `grid`.
    wrapped: Vec<bool>,
    /// Selection as (column, row) viewport cells: anchor and current end.
    selection: Option<((u16, u16), (u16, u16))>,
    /// Shapes from the last build, reused while the render state is clean.
    painted: Vec<egui::Shape>,
    paint_key: Option<PaintKey>,
    /// The child has been waited on (its pid may be reused, so never signal it again), or the
    /// remote process has ended.
    reaped: bool,
    /// Pod name `kubectl debug` announced at the start of its output, filled by the reader.
    debug_pod: Arc<Mutex<Option<String>>>,
    /// Command-history entry; ended with the exit status here, or Cancelled when dropped.
    record: Option<crate::jobs::LiveRecord>,
    /// Number of times the cell grid was rebuilt; test-only instrumentation.
    #[cfg(test)]
    builds: u64,
}
/// How much of the start of a session's output is searched for kubectl's debug pod notice.
/// kubectl prints it before attaching, so it is always near the start; output after that
/// comes from the remote shell and must not be able to name a pod.
const DEBUG_NOTICE_WINDOW: usize = 4096;
/// The pod name in kubectl's "Creating debugging pod <name> with container ..." notice, once
/// the whole name has arrived.
fn announced_debug_pod(output: &[u8]) -> Option<String> {
    const MARKER: &[u8] = b"Creating debugging pod ";
    let start = output.windows(MARKER.len()).position(|w| w == MARKER)? + MARKER.len();
    let rest = &output[start..];
    let end = rest.iter().position(|b| b.is_ascii_whitespace())?;
    let name = std::str::from_utf8(&rest[..end]).ok()?;
    (!name.is_empty()).then(|| name.to_owned())
}
/// Joins a selection range. A row whose `wrapped` flag is set continues into the next row,
/// so no newline is inserted there.
fn join_selected(
    grid: &[Vec<String>],
    wrapped: &[bool],
    start: (u16, u16),
    end: (u16, u16),
) -> Option<String> {
    let mut text = String::new();
    for row in start.1..=end.1 {
        let cells = grid.get(row as usize)?;
        let from = if row == start.1 { start.0 as usize } else { 0 };
        let to = if row == end.1 {
            (end.0 as usize + 1).min(cells.len())
        } else {
            cells.len()
        };
        let line: String = cells.get(from..to).unwrap_or_default().concat();
        text.push_str(line.trim_end());
        if !wrapped.get(row as usize).copied().unwrap_or(false) {
            text.push('\n');
        }
    }
    let text = text.trim_end_matches('\n').to_owned();
    (!text.is_empty()).then_some(text)
}
impl Session {
    pub fn start(
        ctx: &egui::Context,
        program: &str,
        args: &[String],
        aws: &crate::backend::AwsEnv,
    ) -> Result<Self, String> {
        let (mut master_fd, mut slave_fd) = (-1, -1);
        let mut size = libc::winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // openpty initializes both owned descriptors; each is wrapped exactly once.
        if unsafe {
            libc::openpty(
                &mut master_fd,
                &mut slave_fd,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut size,
            )
        } != 0
        {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let master = unsafe { File::from_raw_fd(master_fd) };
        let slave = unsafe { File::from_raw_fd(slave_fd) };
        // Prevent the shell from inheriting the parent's PTY master, and never block the UI
        // thread on a write the child is not reading (the flag is shared by every clone).
        unsafe {
            libc::fcntl(master_fd, libc::F_SETFD, libc::FD_CLOEXEC);
            let flags = libc::fcntl(master_fd, libc::F_GETFL);
            libc::fcntl(master_fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
        let mut command = Command::new(program);
        aws.apply(&mut command);
        command
            .args(args)
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            .stdin(Stdio::from(slave.try_clone().map_err(|e| e.to_string())?))
            .stdout(Stdio::from(slave.try_clone().map_err(|e| e.to_string())?))
            .stderr(Stdio::from(slave));
        // Only async-signal-safe libc operations execute between fork and exec.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as libc::c_ulong, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().map_err(|e| e.to_string())?;
        let mut reader = master.try_clone().map_err(|e| e.to_string())?;
        let (tx, output) = mpsc::sync_channel(64);
        let repaint = ctx.clone();
        let debug_pod = Arc::new(Mutex::new(None));
        let announced = Arc::clone(&debug_pod);
        std::thread::spawn(move || {
            let mut bytes = [0u8; 8192];
            // Start of the output, kept until the debug pod notice is found or the window ends.
            let mut head: Option<Vec<u8>> = Some(Vec::new());
            loop {
                let n = match reader.read(&mut bytes) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        // The descriptor is non-blocking; wait here for output instead.
                        let mut fd = libc::pollfd {
                            fd: reader.as_raw_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        };
                        unsafe { libc::poll(&mut fd, 1, -1) };
                        continue;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                };
                if let Some(buf) = head.as_mut() {
                    let room = DEBUG_NOTICE_WINDOW - buf.len();
                    buf.extend_from_slice(&bytes[..n.min(room)]);
                    if let Some(name) = announced_debug_pod(buf) {
                        *announced.lock().unwrap_or_else(|e| e.into_inner()) = Some(name);
                        head = None;
                    } else if buf.len() >= DEBUG_NOTICE_WINDOW {
                        head = None;
                    }
                }
                if tx.send(bytes[..n].to_vec()).is_err() {
                    break;
                }
                repaint.request_repaint();
            }
            repaint.request_repaint();
        });
        Self::with_link(Link::Pty { master, child }, output, debug_pod)
    }
    /// A session for a shell running in a pod over the Kubernetes API.
    pub fn start_remote(remote: RemoteShell) -> Result<Self, String> {
        let RemoteShell {
            input,
            resize,
            output,
            exit,
            stop,
        } = remote;
        // The remote terminal starts at the size this one starts at.
        let _ = resize.send((80, 24));
        let link = Link::Remote {
            input,
            resize,
            exit,
            ended: None,
            stop,
        };
        Self::with_link(link, output, Arc::new(Mutex::new(None)))
    }
    fn with_link(
        link: Link,
        output: Receiver<Vec<u8>>,
        debug_pod: Arc<Mutex<Option<String>>>,
    ) -> Result<Self, String> {
        let mut terminal = Terminal::new(80, 24).map_err(|e| e.to_string())?;
        let render = RenderState::new().map_err(|e| e.to_string())?;
        let outbox = Rc::new(RefCell::new(Vec::new()));
        let replies = Rc::clone(&outbox);
        terminal
            .on_pty_write(move |_, bytes| replies.borrow_mut().extend_from_slice(bytes))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            terminal,
            render,
            link,
            outbox,
            output,
            size: (80, 24),
            error: String::new(),
            pending_paste: None,
            grid: Vec::new(),
            wrapped: Vec::new(),
            selection: None,
            painted: Vec::new(),
            paint_key: None,
            reaped: false,
            debug_pod,
            record: None,
            #[cfg(test)]
            builds: 0,
        })
    }
    /// The pod kubectl said it created for this session (`kubectl debug`), if it said so.
    pub fn debug_pod(&self) -> Option<String> {
        self.debug_pod
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    /// True once the child process (or the remote shell) has exited.
    pub fn finished(&mut self) -> bool {
        if self.reaped {
            return true;
        }
        let ok = match &mut self.link {
            Link::Pty { child, .. } => match child.try_wait() {
                Ok(Some(status)) => status.success(),
                _ => return false,
            },
            Link::Remote { exit, ended, .. } => {
                let end = match exit.try_recv() {
                    Ok(end) => end,
                    Err(mpsc::TryRecvError::Empty) => return false,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        Err("the connection to the pod closed".into())
                    }
                };
                let ok = end.is_ok();
                *ended = Some(end);
                ok
            }
        };
        self.reaped = true;
        if let Some(record) = &self.record {
            record.end(ok);
        }
        true
    }
    /// How the session ended, for the line above the terminal; `None` while it runs.
    fn ended_text(&mut self) -> Option<String> {
        if !self.finished() {
            return None;
        }
        match &mut self.link {
            Link::Pty { child, .. } => child.try_wait().ok().flatten().map(|s| s.to_string()),
            Link::Remote { ended, .. } => Some(match ended {
                Some(Ok(())) => "exit status: 0".into(),
                Some(Err(reason)) => reason.clone(),
                None => "ended".into(),
            }),
        }
    }
    /// Ties a command-history entry to this session's lifetime.
    pub fn track(&mut self, record: crate::jobs::LiveRecord) {
        self.record = Some(record);
    }
    fn send(&mut self, bytes: &[u8]) {
        if let Some(signal) = self.signal_key(bytes) {
            // An interrupt or quit must not wait behind input the child never read.
            self.outbox.borrow_mut().clear();
            self.flush();
            if self.flush_bytes(bytes) {
                return;
            }
            let Link::Pty { master, .. } = &self.link else {
                return;
            };
            // The kernel's input queue is full and refuses even this byte: do what the line
            // discipline would have done with it.
            let fd = master.as_raw_fd();
            unsafe {
                let group = libc::tcgetpgrp(fd);
                if group > 0 {
                    libc::killpg(group, signal);
                }
            }
            return;
        }
        self.outbox.borrow_mut().extend_from_slice(bytes);
        self.flush();
    }
    /// The signal `bytes` stands for when it is the terminal's interrupt or quit character and
    /// the terminal turns those into signals (ISIG).
    fn signal_key(&self, bytes: &[u8]) -> Option<libc::c_int> {
        let [byte] = bytes else {
            return None;
        };
        // A remote terminal's own line discipline handles these bytes.
        let Link::Pty { master, .. } = &self.link else {
            return None;
        };
        let mut mode: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(master.as_raw_fd(), &mut mode) } != 0
            || mode.c_lflag & libc::ISIG == 0
        {
            return None;
        }
        if *byte == mode.c_cc[libc::VINTR] {
            Some(libc::SIGINT)
        } else if *byte == mode.c_cc[libc::VQUIT] {
            Some(libc::SIGQUIT)
        } else {
            None
        }
    }
    /// Writes `bytes` now, all or nothing as far as the PTY allows; false if it accepted none.
    fn flush_bytes(&mut self, bytes: &[u8]) -> bool {
        let master = match &mut self.link {
            Link::Pty { master, .. } => master,
            Link::Remote { input, .. } => return input.send(bytes.to_vec()).is_ok(),
        };
        match master.write(bytes) {
            Ok(n) if n == bytes.len() => true,
            Ok(0) | Err(_) => false,
            Ok(n) => {
                self.outbox.borrow_mut().extend_from_slice(&bytes[n..]);
                true
            }
        }
    }
    /// Writes as much queued input as the PTY accepts now; the rest stays for a later frame.
    fn flush(&mut self) {
        let mut outbox = self.outbox.borrow_mut();
        let master = match &mut self.link {
            Link::Pty { master, .. } => master,
            Link::Remote { input, .. } => {
                // The channel takes everything at once; it only fails once the shell is gone.
                if !outbox.is_empty() && input.send(std::mem::take(&mut *outbox)).is_err() {
                    self.error = "The shell has ended.".into();
                }
                return;
            }
        };
        while !outbox.is_empty() {
            match master.write(&outbox) {
                Ok(0) => break,
                Ok(n) => {
                    outbox.drain(..n);
                    self.error.clear();
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => {
                    self.error = e.to_string();
                    outbox.clear();
                }
            }
        }
    }
    /// Pastes `text` the way the running program expects it. Without bracketed paste a line
    /// break would run what precedes it, so the terminal refuses that until the user agrees.
    fn paste(&mut self, text: String, confirmed: bool) {
        self.terminal.scroll_viewport(ScrollViewport::Bottom);
        let mimes = [libghostty_vt::terminal::ClipboardMime::new("text/plain")];
        let options = libghostty_vt::paste::Options::new().with_allow_unsafe(confirmed);
        match self
            .terminal
            .paste(options, &mimes, |_: &str, out: &mut dyn Write| {
                out.write_all(text.as_bytes())
            }) {
            Ok(_) => {
                self.pending_paste = None;
                self.error.clear();
            }
            Err(libghostty_vt::Error::Rejected) if !confirmed => self.pending_paste = Some(text),
            Err(e) => self.error = format!("Paste: {e}"),
        }
        self.flush();
    }
    fn selected_text(&self) -> Option<String> {
        let (a, b) = self.selection?;
        let (start, end) = if (a.1, a.0) <= (b.1, b.0) {
            (a, b)
        } else {
            (b, a)
        };
        join_selected(&self.grid, &self.wrapped, start, end)
    }
    /// The (column, row) cell under `pos`, limited to the grid: the strip below the last full
    /// row and right of the last full column belongs to the last row and column.
    fn cell_at(&self, rect: Rect, cell: Vec2, pos: Pos2) -> (u16, u16) {
        let (cols, rows) = self.size;
        let column = ((pos.x - rect.min.x) / cell.x).floor().max(0.) as u16;
        let row = ((pos.y - rect.min.y) / cell.y).floor().max(0.) as u16;
        (
            column.min(cols.saturating_sub(1)),
            row.min(rows.saturating_sub(1)),
        )
    }
    fn encode_mouse(
        &self,
        rect: Rect,
        cell: Vec2,
        action: MouseAction,
        button: Option<MouseButton>,
        modifiers: egui::Modifiers,
        pos: Pos2,
    ) -> Option<Vec<u8>> {
        let mut encoder = MouseEncoder::new().ok()?;
        let mut event = MouseEvent::new().ok()?;
        // The encoder only knows whole-pixel cells, while cells are drawn at a fractional
        // width; give it the centre of the cell under the pointer in whole-pixel geometry so
        // the reported column matches the one drawn there.
        let (column, row) = self.cell_at(rect, cell, pos);
        let (width, height) = (cell.x.round().max(1.) as u32, cell.y.round().max(1.) as u32);
        encoder
            .set_options_from_terminal(&self.terminal)
            .set_size(EncoderSize {
                screen_width: u32::from(self.size.0) * width,
                screen_height: u32::from(self.size.1) * height,
                cell_width: width,
                cell_height: height,
                padding_top: 0,
                padding_bottom: 0,
                padding_right: 0,
                padding_left: 0,
            });
        event
            .set_action(action)
            .set_button(button)
            .set_mods(mods(modifiers))
            .set_position(Position {
                x: (f32::from(column) + 0.5) * width as f32,
                y: (f32::from(row) + 0.5) * height as f32,
            });
        let mut bytes = Vec::new();
        encoder.encode_to_vec(&event, &mut bytes).ok()?;
        (!bytes.is_empty()).then_some(bytes)
    }
    fn handle_keys(&mut self, ui: &egui::Ui) {
        if !ui.is_enabled() {
            return;
        }
        // Option acts as Meta: a handled Option key must not also type the character macOS
        // composes for it (Option+B would otherwise send ESC b followed by "∫").
        let mut dropped_text = false;
        for event in ui.input(|i| i.events.clone()) {
            match event {
                egui::Event::Text(_) if std::mem::take(&mut dropped_text) => {}
                egui::Event::Text(text) => {
                    self.terminal.scroll_viewport(ScrollViewport::Bottom);
                    self.send(text.as_bytes());
                }
                egui::Event::Copy => {
                    if let Some(text) = self.selected_text() {
                        ui.ctx().copy_text(text);
                    }
                }
                egui::Event::Paste(text) => self.paste(text, false),
                egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => {
                    if let Some(bytes) = option_as_meta(key, modifiers) {
                        self.terminal.scroll_viewport(ScrollViewport::Bottom);
                        self.send(&bytes);
                        dropped_text = (Key::A..=Key::Z).contains(&key);
                        continue;
                    }
                    let Some(native) = native_key(key, modifiers) else {
                        continue;
                    };
                    let (Ok(mut encoder), Ok(mut event)) = (KeyEncoder::new(), KeyEvent::new())
                    else {
                        continue;
                    };
                    event
                        .set_action(KeyAction::Press)
                        .set_key(native)
                        .set_mods(mods(modifiers));
                    encoder.set_options_from_terminal(&self.terminal);
                    let mut bytes = Vec::new();
                    if encoder.encode_to_vec(&event, &mut bytes).is_ok() {
                        self.terminal.scroll_viewport(ScrollViewport::Bottom);
                        self.send(&bytes);
                    }
                }
                _ => {}
            }
        }
    }
    fn handle_pointer(&mut self, ui: &egui::Ui, rect: Rect, cell: Vec2, response: &egui::Response) {
        let (pos, modifiers, scroll) =
            ui.input(|i| (i.pointer.latest_pos(), i.modifiers, i.raw_scroll_delta.y));
        let Some(pos) = pos.filter(|p| rect.contains(*p)) else {
            return;
        };
        let tracking = self.terminal.is_mouse_tracking().unwrap_or(false) && !modifiers.shift;
        if scroll != 0.0 && response.hovered() {
            let lines = (scroll / cell.y).round() as isize;
            let lines = if lines == 0 {
                scroll.signum() as isize
            } else {
                lines
            };
            if tracking {
                let button = if lines > 0 {
                    MouseButton::Four
                } else {
                    MouseButton::Five
                };
                for _ in 0..lines.unsigned_abs().min(5) {
                    if let Some(b) = self.encode_mouse(
                        rect,
                        cell,
                        MouseAction::Press,
                        Some(button),
                        modifiers,
                        pos,
                    ) {
                        self.send(&b);
                    }
                }
            } else {
                self.terminal.scroll_viewport(ScrollViewport::Delta(-lines));
            }
        }
        let (column, row) = self.cell_at(rect, cell, pos);
        if tracking {
            for (pointer, button) in [
                (egui::PointerButton::Primary, MouseButton::Left),
                (egui::PointerButton::Middle, MouseButton::Middle),
                (egui::PointerButton::Secondary, MouseButton::Right),
            ] {
                let (pressed, released) = ui.input(|i| {
                    (
                        i.pointer.button_pressed(pointer),
                        i.pointer.button_released(pointer),
                    )
                });
                let action = if pressed {
                    MouseAction::Press
                } else if released {
                    MouseAction::Release
                } else if ui.input(|i| i.pointer.button_down(pointer) && i.pointer.is_moving()) {
                    MouseAction::Motion
                } else {
                    continue;
                };
                if let Some(b) = self.encode_mouse(rect, cell, action, Some(button), modifiers, pos)
                {
                    self.send(&b);
                }
            }
            return;
        }
        let primary = egui::PointerButton::Primary;
        if ui.input(|i| i.pointer.button_pressed(primary)) {
            self.selection = Some(((column, row), (column, row)));
        } else if ui.input(|i| i.pointer.button_down(primary)) {
            if let Some((_, end)) = self.selection.as_mut() {
                *end = (column, row);
            }
        }
    }
    fn paint_run(
        ui: &egui::Ui,
        origin: Pos2,
        cell: Vec2,
        row: usize,
        run: &Run,
        font: &FontId,
        shapes: &mut Vec<egui::Shape>,
    ) {
        if run.text.is_empty() {
            return;
        }
        let stroke = |on: bool| {
            if on {
                Stroke::new(1.0_f32, run.fg)
            } else {
                Stroke::NONE
            }
        };
        let mut job = LayoutJob::default();
        job.append(
            &run.text,
            0.,
            TextFormat {
                font_id: font.clone(),
                color: run.fg,
                italics: run.italic,
                underline: stroke(run.underline),
                strikethrough: stroke(run.strike),
                ..Default::default()
            },
        );
        let galley = ui.fonts(|f| f.layout_job(job));
        let pos = origin + Vec2::new(run.column as f32 * cell.x, row as f32 * cell.y);
        shapes.push(egui::Shape::galley(pos, galley.clone(), run.fg));
        if run.bold {
            shapes.push(egui::Shape::galley(
                pos + Vec2::new(0.6, 0.),
                galley,
                run.fg,
            ));
        }
    }
    pub fn ui(&mut self, ui: &mut egui::Ui) {
        for bytes in self.output.try_iter().take(64) {
            self.terminal.vt_write(&bytes);
        }
        // Replies queued by the terminal, and input the child was not ready for earlier.
        self.flush();
        if !self.outbox.borrow().is_empty() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(50));
        }
        if let Some(status) = self.ended_text() {
            ui.label(format!("Session ended: {status}"));
        }
        if !self.error.is_empty() {
            ui.colored_label(crate::theme::DANGER, &self.error);
        }
        if let Some(text) = &self.pending_paste {
            let lines = text.lines().count().max(1);
            let mut decision = None;
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(
                    crate::theme::WARN,
                    format!(
                        "The shell will run each line as you paste it. Paste {lines} line{}?",
                        if lines == 1 { "" } else { "s" }
                    ),
                );
                if ui.button("Paste").clicked() {
                    decision = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    decision = Some(false);
                }
            });
            match decision {
                Some(true) => {
                    if let Some(text) = self.pending_paste.take() {
                        self.paste(text, true);
                    }
                }
                Some(false) => self.pending_paste = None,
                None => {}
            }
        }
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("Click to type · Tab and arrows go to the shell · wheel scrolls history · drag selects, Cmd+C copies")
                    .size(11.5)
                    .color(crate::theme::INK_FAINT),
            );
            if ui
                .add_enabled(
                    self.selection.is_some(),
                    egui::Button::new("Copy selection").fill(Color32::TRANSPARENT).stroke(Stroke::NONE),
                )
                .clicked()
            {
                if let Some(text) = self.selected_text() {
                    ui.ctx().copy_text(text);
                }
            }
        });
        let font = FontId::monospace(13.);
        let cell = Vec2::new(ui.fonts(|f| f.glyph_width(&font, 'M')), 18.);
        let width = ui.available_width().max(160.);
        let height = ui.available_height().clamp(90., 1200.);
        let (rect, response) =
            ui.allocate_exact_size(Vec2::new(width, height), Sense::click_and_drag());
        if response.clicked() || response.drag_started() {
            response.request_focus();
        }
        let cols = (rect.width() / cell.x).floor().clamp(10., 500.) as u16;
        let rows = (rect.height() / cell.y).floor().clamp(2., 200.) as u16;
        if self.size != (cols, rows) {
            self.size = (cols, rows);
            let _ = self
                .terminal
                .resize(cols, rows, cell.x as u32, cell.y as u32);
            let size = libc::winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            match &self.link {
                Link::Pty { master, .. } => unsafe {
                    libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &size);
                },
                Link::Remote { resize, .. } => {
                    let _ = resize.send((cols, rows));
                }
            }
        }
        if response.has_focus() {
            // Without this egui consumes Tab and arrows for focus navigation.
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    response.id,
                    EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: true,
                    },
                )
            });
            self.handle_keys(ui);
        }
        self.handle_pointer(ui, rect, cell, &response);

        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, crate::theme::RADIUS_SM, DEFAULT_BG);
        let selection = self.selection.map(|(a, b)| {
            if (a.1, a.0) <= (b.1, b.0) {
                (a, b)
            } else {
                (b, a)
            }
        });
        let key = PaintKey {
            selection,
            cols,
            rows,
            pixels_per_point: ui.ctx().pixels_per_point().to_bits(),
            origin: (rect.min.x.to_bits(), rect.min.y.to_bits()),
        };
        let mut cursor = None;
        if let Ok(snapshot) = self.render.update(&self.terminal) {
            let clean = matches!(snapshot.dirty(), Ok(Dirty::Clean));
            if clean && self.paint_key.as_ref() == Some(&key) {
                // Nothing on screen changed; reuse the laid-out galleys and backgrounds.
                painter.extend(self.painted.iter().cloned());
            } else {
                let mut shapes: Vec<egui::Shape> = Vec::new();
                let mut grid: Vec<Vec<String>> = Vec::new();
                let mut wrapped: Vec<bool> = Vec::new();
                if let (Ok(mut rows), Ok(mut cells)) = (RowIterator::new(), CellIterator::new()) {
                    if let Ok(mut row_iter) = rows.update(&snapshot) {
                        let mut y = 0usize;
                        while let Some(row) = row_iter.next() {
                            let row_wrapped = row
                                .raw_row()
                                .ok()
                                .and_then(|raw| raw.is_wrapped().ok())
                                .unwrap_or(false);
                            let mut line: Vec<String> = Vec::new();
                            if let Ok(mut cell_iter) = cells.update(row) {
                                let mut run: Option<Run> = None;
                                let mut skip_spacer = false;
                                let mut x = 0usize;
                                while let Some(c) = cell_iter.next() {
                                    let text: String =
                                        c.graphemes().unwrap_or_default().into_iter().collect();
                                    if skip_spacer {
                                        // Second half of a wide glyph: the glyph already covers it.
                                        skip_spacer = false;
                                        line.push(String::new());
                                        x += 1;
                                        continue;
                                    }
                                    let style = c.style().ok();
                                    let flag = |f: fn(&libghostty_vt::style::Style) -> bool| {
                                        style.as_ref().map(f).unwrap_or(false)
                                    };
                                    let mut fg = c
                                        .fg_color()
                                        .ok()
                                        .flatten()
                                        .map(|c| Color32::from_rgb(c.r, c.g, c.b))
                                        .unwrap_or(DEFAULT_FG);
                                    let mut bg = c
                                        .bg_color()
                                        .ok()
                                        .flatten()
                                        .map(|c| Color32::from_rgb(c.r, c.g, c.b));
                                    if flag(|s| s.inverse) {
                                        let old_bg = bg.unwrap_or(DEFAULT_BG);
                                        bg = Some(fg);
                                        fg = old_bg;
                                    }
                                    if flag(|s| s.faint) {
                                        fg = fg.gamma_multiply(0.6);
                                    }
                                    let selected = selection.is_some_and(|(a, b)| {
                                        let at = (y as u16, x as u16);
                                        (a.1, a.0) <= at && at <= (b.1, b.0)
                                    });
                                    if selected {
                                        bg = Some(SELECTION);
                                    }
                                    let pos =
                                        rect.min + Vec2::new(x as f32 * cell.x, y as f32 * cell.y);
                                    let wide = text.width() == 2;
                                    if let Some(bg) = bg {
                                        let w = if wide { 2. } else { 1. };
                                        shapes.push(egui::Shape::rect_filled(
                                            Rect::from_min_size(pos, Vec2::new(cell.x * w, cell.y)),
                                            0.,
                                            bg,
                                        ));
                                    }
                                    line.push(text.clone());
                                    let shown = if flag(|s| s.invisible) || text.is_empty() {
                                        " ".to_owned()
                                    } else {
                                        text
                                    };
                                    let attrs = (
                                        fg,
                                        flag(|s| s.bold),
                                        flag(|s| s.italic),
                                        style
                                            .as_ref()
                                            .map(|s| s.underline != Underline::None)
                                            .unwrap_or(false),
                                        flag(|s| s.strikethrough),
                                    );
                                    let same = run.as_ref().is_some_and(|r| {
                                        (r.fg, r.bold, r.italic, r.underline, r.strike) == attrs
                                    });
                                    if wide || !same {
                                        if let Some(r) = run.take() {
                                            Self::paint_run(
                                                ui,
                                                rect.min,
                                                cell,
                                                y,
                                                &r,
                                                &font,
                                                &mut shapes,
                                            );
                                        }
                                    }
                                    if wide {
                                        let single = Run {
                                            column: x,
                                            text: shown,
                                            fg: attrs.0,
                                            bold: attrs.1,
                                            italic: attrs.2,
                                            underline: attrs.3,
                                            strike: attrs.4,
                                        };
                                        Self::paint_run(
                                            ui,
                                            rect.min,
                                            cell,
                                            y,
                                            &single,
                                            &font,
                                            &mut shapes,
                                        );
                                        skip_spacer = true;
                                    } else if let Some(r) = run.as_mut() {
                                        r.text.push_str(&shown);
                                    } else {
                                        run = Some(Run {
                                            column: x,
                                            text: shown,
                                            fg: attrs.0,
                                            bold: attrs.1,
                                            italic: attrs.2,
                                            underline: attrs.3,
                                            strike: attrs.4,
                                        });
                                    }
                                    x += 1;
                                }
                                if let Some(r) = run.take() {
                                    Self::paint_run(ui, rect.min, cell, y, &r, &font, &mut shapes);
                                }
                            }
                            grid.push(line);
                            wrapped.push(row_wrapped);
                            y += 1;
                        }
                    }
                }
                self.grid = grid;
                self.wrapped = wrapped;
                self.painted = shapes;
                self.paint_key = Some(key);
                #[cfg(test)]
                {
                    self.builds += 1;
                }
                painter.extend(self.painted.iter().cloned());
            }
            if response.has_focus() && snapshot.cursor_visible().unwrap_or(false) {
                if let Ok(Some(c)) = snapshot.cursor_viewport() {
                    cursor = Some(
                        rect.min + Vec2::new(c.x as f32 * cell.x, (c.y as f32 + 1.) * cell.y - 2.),
                    );
                }
            }
            // The update only accumulates dirty state; the renderer must clear it after
            // drawing, otherwise every frame looks dirty and the cache is never reused.
            let _ = snapshot.clean();
        } else {
            self.painted.clear();
            self.paint_key = None;
        }
        if let Some(pos) = cursor {
            painter.line_segment(
                [pos, Pos2::new(pos.x + cell.x, pos.y)],
                Stroke::new(2.0_f32, CURSOR),
            );
        }
        // Output wakes the UI from the reader thread; this only notices child exit.
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(500));
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        match &mut self.link {
            // The child owns its session/process group; closing the dialog also stops
            // descendants. Only signal an unreaped child: after `finished` reaped it, the pid
            // may be reused.
            Link::Pty { child, .. } => {
                if crate::backend::signal_group(child, libc::SIGHUP) {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
            Link::Remote { stop, .. } => stop.store(true, Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn screen_text(session: &mut Session) -> String {
        for bytes in session.output.try_iter() {
            session.terminal.vt_write(&bytes);
        }
        let snapshot = session.render.update(&session.terminal).unwrap();
        let mut rows = RowIterator::new().unwrap();
        let mut cells = CellIterator::new().unwrap();
        let mut text = String::new();
        let mut iter = rows.update(&snapshot).unwrap();
        while let Some(row) = iter.next() {
            let mut iter = cells.update(row).unwrap();
            while let Some(cell) = iter.next() {
                text.extend(cell.graphemes().unwrap());
            }
        }
        text
    }
    /// A [`RemoteShell`] over plain channels, with the ends a test drives.
    #[allow(clippy::type_complexity)]
    fn remote() -> (
        RemoteShell,
        tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
        tokio::sync::mpsc::UnboundedReceiver<(u16, u16)>,
        mpsc::Sender<Vec<u8>>,
        mpsc::SyncSender<Result<(), String>>,
    ) {
        let (input, input_rx) = tokio::sync::mpsc::unbounded_channel();
        let (resize, resize_rx) = tokio::sync::mpsc::unbounded_channel();
        let (out_tx, output) = mpsc::channel();
        let (exit_tx, exit) = mpsc::sync_channel(1);
        let shell = RemoteShell {
            input,
            resize,
            output,
            exit,
            stop: Arc::new(AtomicBool::new(false)),
        };
        (shell, input_rx, resize_rx, out_tx, exit_tx)
    }
    #[test]
    fn remote_shell_feeds_the_same_terminal_and_passes_keys_through() {
        let (shell, mut input, mut resize, output, exit) = remote();
        let stop = shell.stop.clone();
        let mut session = Session::start_remote(shell).unwrap();
        assert_eq!(resize.try_recv(), Ok((80, 24)));
        output.send(b"\x1b[2J\x1b[Hpod$ ".to_vec()).unwrap();
        assert!(screen_text(&mut session).contains("pod$"));
        session.send(b"ls\n");
        // Ctrl-C is a byte for the remote terminal, not a local signal.
        session.send(&[0x03]);
        assert_eq!(input.try_recv(), Ok(b"ls\n".to_vec()));
        assert_eq!(input.try_recv(), Ok(vec![0x03]));
        assert!(!session.finished());
        exit.send(Err("command terminated with exit code 2".into()))
            .unwrap();
        assert!(session.finished());
        assert_eq!(
            session.ended_text().as_deref(),
            Some("command terminated with exit code 2")
        );
        drop(session);
        assert!(stop.load(Ordering::Relaxed));
    }
    #[test]
    fn remote_shell_that_vanishes_counts_as_failed() {
        let (shell, _input, _resize, _output, exit) = remote();
        let mut session = Session::start_remote(shell).unwrap();
        drop(exit);
        assert!(session.finished());
        assert_eq!(
            session.ended_text().as_deref(),
            Some("the connection to the pod closed")
        );
    }
    #[test]
    fn embedded_engine_and_pty_process_interactive_input() {
        let mut session = Session::start(
            &egui::Context::default(),
            "/bin/sh",
            &[
                "-c".into(),
                "read reply; printf '\\033[2J\\033[Hanswer:%s' \"$reply\"".into(),
            ],
            &Default::default(),
        )
        .unwrap();
        session.send(b"hello\n");
        for _ in 0..50 {
            if session.finished() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        let text = screen_text(&mut session);
        assert!(text.contains("answer:hello"), "{text}");
    }
    #[test]
    fn input_the_child_does_not_read_never_blocks_and_ctrl_c_still_interrupts() {
        let mut session = Session::start(
            &egui::Context::default(),
            "/bin/sh",
            &["-c".into(), "sleep 30".into()],
            &crate::backend::AwsEnv::default(),
        )
        .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let started = std::time::Instant::now();
        session.send(b"\n");
        session.send(&[b'x'; 64 * 1024]);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "a full PTY input buffer must not block the caller"
        );
        assert!(
            !session.outbox.borrow().is_empty(),
            "the rest waits in the outbox"
        );
        session.send(&[0x03]);
        for _ in 0..100 {
            if session.finished() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(session.finished(), "Ctrl+C must reach the child");
    }
    #[test]
    fn option_keys_send_meta_sequences() {
        let alt = egui::Modifiers::ALT;
        assert_eq!(
            option_as_meta(Key::ArrowLeft, alt).as_deref(),
            Some(&b"\x1bb"[..])
        );
        assert_eq!(
            option_as_meta(Key::ArrowRight, alt).as_deref(),
            Some(&b"\x1bf"[..])
        );
        assert_eq!(
            option_as_meta(Key::Backspace, alt).as_deref(),
            Some(&b"\x1b\x7f"[..])
        );
        assert_eq!(option_as_meta(Key::B, alt).as_deref(), Some(&b"\x1bb"[..]));
        let shifted = egui::Modifiers { shift: true, ..alt };
        assert_eq!(
            option_as_meta(Key::B, shifted).as_deref(),
            Some(&b"\x1bB"[..])
        );
        // Without Option, or with Ctrl, the normal key encoder handles the key.
        assert!(option_as_meta(Key::ArrowLeft, egui::Modifiers::NONE).is_none());
        let ctrl_alt = egui::Modifiers { ctrl: true, ..alt };
        assert!(option_as_meta(Key::B, ctrl_alt).is_none());
    }
    fn idle_session() -> Session {
        Session::start(
            &egui::Context::default(),
            "/bin/sh",
            &["-c".into(), "sleep 30".into()],
            &crate::backend::AwsEnv::default(),
        )
        .unwrap()
    }
    #[test]
    fn a_multi_line_paste_without_bracketed_paste_waits_for_confirmation() {
        let mut session = idle_session();
        session.paste("echo one\necho two\n".into(), false);
        assert_eq!(
            session.pending_paste.as_deref(),
            Some("echo one\necho two\n")
        );
        assert!(
            session.error.is_empty(),
            "a refusal is a question, not an error"
        );
        session.paste(session.pending_paste.clone().unwrap(), true);
        assert!(session.pending_paste.is_none() && session.error.is_empty());
        session.paste("single line".into(), false);
        assert!(session.pending_paste.is_none());
    }
    #[test]
    fn the_strip_below_the_last_row_belongs_to_the_last_row() {
        let session = idle_session();
        // 80x24 cells of 7.8x18 px with 10 px to spare at the bottom and right.
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(80. * 7.8 + 10., 24. * 18. + 10.));
        let cell = Vec2::new(7.8, 18.);
        assert_eq!(
            session.cell_at(rect, cell, rect.max - Vec2::splat(1.)),
            (79, 23)
        );
        let grid = vec![vec!["a".to_owned(); 80]; 24];
        let wrapped = vec![false; 24];
        let end = session.cell_at(rect, cell, rect.max - Vec2::splat(1.));
        assert!(join_selected(&grid, &wrapped, (0, 22), end).is_some());
    }
    #[test]
    fn mouse_reports_use_the_column_drawn_under_the_pointer() {
        let mut session = idle_session();
        // Turn on button tracking with SGR coordinates, as vim's mouse=a does.
        session.terminal.vt_write(b"\x1b[?1000h\x1b[?1006h");
        let cell = Vec2::new(7.8, 18.);
        let rect = Rect::from_min_size(Pos2::new(5., 5.), Vec2::new(80. * 7.8, 24. * 18.));
        let pos = rect.min + Vec2::new(70. * 7.8 + 3., 2. * 18. + 3.);
        let bytes = session
            .encode_mouse(
                rect,
                cell,
                MouseAction::Press,
                Some(MouseButton::Left),
                egui::Modifiers::NONE,
                pos,
            )
            .unwrap();
        assert_eq!(String::from_utf8(bytes).unwrap(), "\x1b[<0;71;3M");
    }
    #[test]
    fn debug_pod_notice_names_the_created_pod() {
        let notice = b"Creating debugging pod node-debugger-minikube-x7k2q with container debugger on node minikube.\r\n";
        assert_eq!(
            announced_debug_pod(notice).as_deref(),
            Some("node-debugger-minikube-x7k2q")
        );
        // Split across reads: no name until it is complete.
        assert_eq!(
            announced_debug_pod(b"Creating debugging pod node-debu"),
            None
        );
        assert_eq!(
            announced_debug_pod(b"If you don't see a command prompt"),
            None
        );
    }
    #[test]
    fn session_records_the_announced_debug_pod() {
        let mut session = Session::start(
            &egui::Context::default(),
            "/bin/sh",
            &[
                "-c".into(),
                "printf 'Creating debugging pod node-debugger-n1-abcde with container debugger on node n1.\\n'".into(),
            ],
            &crate::backend::AwsEnv::default(),
        )
        .unwrap();
        for _ in 0..100 {
            if session.finished() && session.debug_pod().is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(
            session.debug_pod().as_deref(),
            Some("node-debugger-n1-abcde")
        );
    }
    #[test]
    fn soft_wrapped_rows_are_joined_without_a_newline() {
        let grid = vec![
            vec!["a".to_owned(), "b".to_owned(), "c".to_owned()],
            vec!["d".to_owned(), "e".to_owned(), "f".to_owned()],
            vec!["g".to_owned()],
        ];
        let wrapped = vec![true, false, false];
        assert_eq!(
            join_selected(&grid, &wrapped, (0, 0), (2, 1)).as_deref(),
            Some("abcdef")
        );
        let wrapped = vec![false, false, false];
        assert_eq!(
            join_selected(&grid, &wrapped, (0, 0), (1, 1)).as_deref(),
            Some("abc\nde")
        );
    }
    #[test]
    fn clean_frames_reuse_the_painted_shapes() {
        let ctx = egui::Context::default();
        let mut session = Session::start(
            &ctx,
            "/bin/sh",
            &["-c".into(), "printf 'cache-me'; sleep 30".into()],
            &Default::default(),
        )
        .unwrap();
        let render = |ctx: &egui::Context, session: &mut Session| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800., 600.))),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| session.ui(ui));
                },
            )
            .shapes
        };
        let mut shapes = Vec::new();
        for _ in 0..100 {
            shapes = render(&ctx, &mut session);
            if shapes.iter().any(|shape| match &shape.shape {
                egui::epaint::Shape::Text(text) => text.galley.text().contains("cache-me"),
                _ => false,
            }) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            shapes.iter().any(|shape| match &shape.shape {
                egui::epaint::Shape::Text(text) => text.galley.text().contains("cache-me"),
                _ => false,
            }),
            "the terminal text must be painted"
        );
        let builds = session.builds;
        let shapes = render(&ctx, &mut session);
        assert_eq!(session.builds, builds, "a clean frame must reuse the cache");
        assert!(
            shapes.iter().any(|shape| match &shape.shape {
                egui::epaint::Shape::Text(text) => text.galley.text().contains("cache-me"),
                _ => false,
            }),
            "cached shapes must still be painted"
        );
    }
    #[test]
    fn engine_reports_soft_wrap_on_the_wrapping_row() {
        let mut terminal = Terminal::new(5, 5).unwrap();
        terminal.vt_write(b"abcdefgh");
        let mut state = RenderState::new().unwrap();
        let snapshot = state.update(&terminal).unwrap();
        let mut rows = RowIterator::new().unwrap();
        let mut iter = rows.update(&snapshot).unwrap();
        let first = iter.next().unwrap().raw_row().unwrap();
        assert!(first.is_wrapped().unwrap());
        let second = iter.next().unwrap().raw_row().unwrap();
        assert!(second.is_wrap_continuation().unwrap());
    }
    #[test]
    fn keys_cover_tab_arrows_and_control_symbols() {
        let ctrl = egui::Modifiers::CTRL;
        let none = egui::Modifiers::NONE;
        assert!(native_key(Key::Tab, none).is_some());
        assert!(native_key(Key::ArrowUp, none).is_some());
        assert!(native_key(Key::Space, ctrl).is_some());
        assert!(native_key(Key::OpenBracket, ctrl).is_some());
        assert!(native_key(Key::C, ctrl).is_some());
        assert!(native_key(Key::C, none).is_none());
    }
}
