//! The embedded fuzzy finder.
//!
//! fzf is a full-screen program: it draws wherever its terminal is and clears
//! whatever it stops using. Keeping the browser visible around it therefore
//! needs a terminal of fzf's own. fzf gets a pseudo terminal, its screen is
//! parsed into a grid of cells, and the browser paints the bottom rows of that
//! grid over its normal frame.
//!
//! Because the browser repaints itself every pass, a finder window that shrinks
//! while the filter narrows simply covers fewer rows: the rows it gives up are
//! painted by the browser again, instead of being left cleared.

use std::ffi::CStr;
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::os::raw::{c_char, c_int, c_ulong};
use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use ratatui::style::{Color, Modifier, Style};
use unicode_width::UnicodeWidthChar;

use crate::app::App;
use crate::fs;
use crate::tui::Screen;
use crate::ui;

/// How long one pass of the interactive loop waits before looking again.
const TICK: Duration = Duration::from_millis(10);

/// Rows fzf needs besides the matches: the prompt and the info line.
pub const CHROME_ROWS: u16 = 2;

/// Smallest finder window that still shows the prompt, the info line and a row.
pub const MIN_ROWS: u16 = 3;

const O_RDWR: c_int = 2;
const O_NOCTTY: c_int = 0o400;
const O_NONBLOCK: c_int = 0o4000;
const F_GETFL: c_int = 3;
const F_SETFL: c_int = 4;
const TIOCSWINSZ: c_ulong = 0x5414;
const TIOCSCTTY: c_ulong = 0x540e;

unsafe extern "C" {
    fn posix_openpt(flags: c_int) -> c_int;
    fn grantpt(fd: c_int) -> c_int;
    fn unlockpt(fd: c_int) -> c_int;
    fn ptsname(fd: c_int) -> *mut c_char;
    fn setsid() -> c_int;
    fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
    fn fcntl(fd: c_int, command: c_int, ...) -> c_int;
}

/// The terminal size passed to the pseudo terminal and to fzf.
#[repr(C)]
struct WinSize {
    rows: u16,
    cols: u16,
    x_pixels: u16,
    y_pixels: u16,
}

/// The pseudo terminal fzf draws on.
struct Pty {
    master: File,
    slave: File,
}

impl Pty {
    /// Opens a pseudo terminal of the given size.
    fn open(rows: u16, cols: u16) -> io::Result<Self> {
        // SAFETY: every call only touches the descriptor opened right above.
        unsafe {
            let fd = posix_openpt(O_RDWR | O_NOCTTY);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let master = File::from_raw_fd(fd);
            if grantpt(fd) != 0 || unlockpt(fd) != 0 {
                return Err(io::Error::last_os_error());
            }
            let name = ptsname(fd);
            if name.is_null() {
                return Err(io::Error::last_os_error());
            }
            let path = CStr::from_ptr(name).to_string_lossy().into_owned();
            let slave = OpenOptions::new().read(true).write(true).open(path)?;
            let size = WinSize {
                rows,
                cols,
                x_pixels: 0,
                y_pixels: 0,
            };
            if ioctl(fd, TIOCSWINSZ, &size as *const WinSize) != 0 {
                return Err(io::Error::last_os_error());
            }
            set_nonblocking(fd)?;
            Ok(Self { master, slave })
        }
    }
}

/// Reads what is available, or `None` when the descriptor has nothing right now.
fn read_available(file: &mut File, buffer: &mut [u8]) -> Option<usize> {
    match file.read(buffer) {
        Ok(0) => None,
        Ok(read) => Some(read),
        Err(_) => None,
    }
}

/// Makes a descriptor non-blocking, so the loop can watch two of them at once.
fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    // SAFETY: plain fcntl calls on a descriptor owned by the caller.
    unsafe {
        let flags = fcntl(fd, F_GETFL, 0);
        if flags < 0 || fcntl(fd, F_SETFL, flags | O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// One cell of the finder's screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Glyph {
    /// A printable character.
    Char(char),
    /// The second half of a wide character.
    WideTail,
}

/// A glyph plus the colours that were active when it was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    /// What to draw.
    pub glyph: Glyph,
    /// Colours and attributes to draw it with.
    pub style: Style,
}

impl Cell {
    const BLANK: Self = Self {
        glyph: Glyph::Char(' '),
        style: Style::new(),
    };
}

/// A snapshot of the finder's screen.
#[derive(Debug, Clone)]
pub struct Grid {
    cols: u16,
    rows: u16,
    cells: Vec<Cell>,
}

impl Grid {
    fn new(cols: u16, rows: u16) -> Self {
        Self {
            cols,
            rows,
            cells: vec![Cell::BLANK; usize::from(cols) * usize::from(rows)],
        }
    }

    /// Number of columns.
    pub fn cols(&self) -> u16 {
        self.cols
    }

    /// Number of rows.
    pub fn rows(&self) -> u16 {
        self.rows
    }

    /// The cell at a position; out-of-range positions are blank.
    pub fn cell(&self, col: u16, row: u16) -> Cell {
        if col >= self.cols || row >= self.rows {
            return Cell::BLANK;
        }
        self.cells[usize::from(row) * usize::from(self.cols) + usize::from(col)]
    }

    fn set(&mut self, col: u16, row: u16, cell: Cell) {
        if col < self.cols && row < self.rows {
            let index = usize::from(row) * usize::from(self.cols) + usize::from(col);
            self.cells[index] = cell;
        }
    }

    fn clear_from(&mut self, col: u16, row: u16) {
        for column in col..self.cols {
            self.set(column, row, Cell::BLANK);
        }
    }

    fn clear_rows_from(&mut self, col: u16, row: u16) {
        self.clear_from(col, row);
        for below in (row + 1)..self.rows {
            for column in 0..self.cols {
                self.set(column, below, Cell::BLANK);
            }
        }
    }

    /// Scrolls the whole screen up by one row, like a terminal at the bottom.
    fn scroll_up(&mut self) {
        let width = usize::from(self.cols);
        if width == 0 || self.rows == 0 {
            return;
        }
        self.cells.drain(0..width);
        self.cells.extend(std::iter::repeat_n(Cell::BLANK, width));
    }

    /// Text of a single row, used to read the match counter.
    fn row_text(&self, row: u16) -> String {
        (0..self.cols)
            .map(|col| match self.cell(col, row).glyph {
                Glyph::Char(ch) => ch,
                Glyph::WideTail => ' ',
            })
            .collect()
    }
}

/// What the browser needs in order to paint the finder's window.
#[derive(Debug, Clone, Copy)]
pub struct View<'a> {
    /// The finder's screen.
    pub grid: &'a Grid,
    /// How many of its bottom rows to show.
    pub visible_rows: u16,
    /// Cursor the finder asked for, if any.
    pub cursor: Option<(u16, u16)>,
}

/// Longest parameter list understood in one escape sequence.
const MAX_CSI_PARAMS: usize = 16;

/// Parses the escape sequences fzf writes into a [`Grid`].
#[derive(Debug)]
pub struct Parser {
    grid: Grid,
    row: u16,
    col: u16,
    style: Style,
    cursor_visible: bool,
    pending_utf8: Vec<u8>,
    state: State,
    /// Parameters of the sequence being read; reused to avoid allocations.
    csi_params: Vec<u8>,
    /// True when a synchronised-update block just closed, i.e. a frame is done.
    frame_complete: bool,
    /// Whether fzf uses synchronised updates at all (recent versions do).
    uses_sync_updates: bool,
}

#[derive(Debug)]
enum State {
    Ground,
    Escape,
    Csi,
}

impl Parser {
    /// Starts with a blank screen of the finder's size.
    pub fn new(cols: u16, rows: u16) -> Self {
        Self {
            grid: Grid::new(cols, rows),
            row: 0,
            col: 0,
            style: Style::new(),
            cursor_visible: false,
            pending_utf8: Vec::new(),
            state: State::Ground,
            csi_params: Vec::with_capacity(MAX_CSI_PARAMS),
            frame_complete: false,
            uses_sync_updates: false,
        }
    }

    /// Feeds the bytes fzf wrote.
    pub fn feed(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.byte(byte);
        }
    }

    /// The screen as it looks now.
    pub fn grid(&self) -> &Grid {
        &self.grid
    }

    /// The cursor fzf wants, when it made it visible.
    pub fn cursor(&self) -> Option<(u16, u16)> {
        if self.cursor_visible {
            Some((self.col, self.row))
        } else {
            None
        }
    }

    /// Whether the last chunk completed a frame, and whether fzf reports frames
    /// at all; a finder without synchronised updates is drawn per chunk.
    pub fn finished_frame(&self) -> bool {
        self.frame_complete || !self.uses_sync_updates
    }

    /// Forgets the frame marker, after the caller acted on it.
    pub fn take_frame(&mut self) {
        self.frame_complete = false;
    }

    fn byte(&mut self, byte: u8) {
        match self.state {
            State::Ground => self.ground(byte),
            State::Escape => self.escape(byte),
            State::Csi => {
                if (0x40..=0x7e).contains(&byte) {
                    self.state = State::Ground;
                    self.csi(byte);
                } else if self.csi_params.len() < 64 {
                    // The buffer is reused, so parsing a frame allocates nothing.
                    self.csi_params.push(byte);
                }
            }
        }
    }

    fn ground(&mut self, byte: u8) {
        match byte {
            0x1b => self.state = State::Escape,
            b'\r' => self.col = 0,
            b'\n' => self.line_feed(),
            b'\t' => {
                let next = (self.col / 8 + 1) * 8;
                self.col = next.min(self.grid.cols.saturating_sub(1));
            }
            0x08 => self.col = self.col.saturating_sub(1),
            byte if byte < 0x20 => {}
            byte if byte < 0x80 => self.put(char::from(byte)),
            byte => self.push_utf8(byte),
        }
    }

    fn line_feed(&mut self) {
        if self.row + 1 >= self.grid.rows {
            self.grid.scroll_up();
        } else {
            self.row += 1;
        }
    }

    fn push_utf8(&mut self, byte: u8) {
        self.pending_utf8.push(byte);
        match std::str::from_utf8(&self.pending_utf8) {
            Ok(text) => {
                let chars: Vec<char> = text.chars().collect();
                self.pending_utf8.clear();
                for ch in chars {
                    self.put(ch);
                }
            }
            // Incomplete sequence: wait for the next byte.
            Err(err) if err.error_len().is_none() => {}
            Err(_) => {
                self.pending_utf8.clear();
                self.put('\u{fffd}');
            }
        }
    }

    fn put(&mut self, ch: char) {
        let cols = self.grid.cols;
        if cols == 0 || self.grid.rows == 0 {
            return;
        }
        let width = UnicodeWidthChar::width(ch).unwrap_or(1).clamp(1, 2) as u16;
        if self.col + width > cols {
            self.col = 0;
            self.line_feed();
        }
        self.grid.set(
            self.col,
            self.row,
            Cell {
                glyph: Glyph::Char(ch),
                style: self.style,
            },
        );
        if width == 2 && self.col + 1 < cols {
            self.grid.set(
                self.col + 1,
                self.row,
                Cell {
                    glyph: Glyph::WideTail,
                    style: self.style,
                },
            );
        }
        self.col = (self.col + width).min(cols);
    }

    fn escape(&mut self, byte: u8) {
        // Only `[` starts anything interesting; two-byte escapes (keypad mode
        // and friends) can be ignored.
        if byte == b'[' {
            self.csi_params.clear();
            self.state = State::Csi;
        }
    }

    fn csi(&mut self, final_byte: u8) {
        let params = std::mem::take(&mut self.csi_params);
        let private = params.first() == Some(&b'?');
        let body: &[u8] = if private { &params[1..] } else { &params };
        let mut numbers = [0u16; MAX_CSI_PARAMS];
        let mut length = 0;
        for part in body.split(|byte| *byte == b';') {
            if length == numbers.len() {
                break;
            }
            numbers[length] = std::str::from_utf8(part)
                .ok()
                .and_then(|text| text.parse().ok())
                .unwrap_or(0);
            length += 1;
        }
        let numbers = &numbers[..length];
        self.csi_params = params;
        self.csi_params.clear();

        if private {
            if final_byte == b'h' || final_byte == b'l' {
                let set = final_byte == b'h';
                for mode in numbers {
                    match mode {
                        25 => self.cursor_visible = set,
                        // `?2026h`/`?2026l` wrap every frame fzf renders.
                        2026 => {
                            self.uses_sync_updates = true;
                            self.frame_complete = !set;
                        }
                        _ => {}
                    }
                }
            }
            return;
        }

        let count = |index: usize, default: u16| {
            numbers
                .get(index)
                .copied()
                .filter(|value| *value > 0)
                .unwrap_or(default)
        };

        match final_byte {
            b'A' => self.row = self.row.saturating_sub(count(0, 1)),
            b'B' => self.row = (self.row + count(0, 1)).min(self.grid.rows.saturating_sub(1)),
            b'C' => self.col = (self.col + count(0, 1)).min(self.grid.cols.saturating_sub(1)),
            b'D' => self.col = self.col.saturating_sub(count(0, 1)),
            b'E' => {
                self.row = (self.row + count(0, 1)).min(self.grid.rows.saturating_sub(1));
                self.col = 0;
            }
            b'F' => {
                self.row = self.row.saturating_sub(count(0, 1));
                self.col = 0;
            }
            b'G' => self.col = (count(0, 1) - 1).min(self.grid.cols.saturating_sub(1)),
            b'd' => self.row = (count(0, 1) - 1).min(self.grid.rows.saturating_sub(1)),
            b'H' | b'f' => {
                self.row = (count(0, 1) - 1).min(self.grid.rows.saturating_sub(1));
                self.col = (count(1, 1) - 1).min(self.grid.cols.saturating_sub(1));
            }
            b'J' => match numbers.first().copied().unwrap_or(0) {
                1 => {
                    for above in 0..self.row {
                        for column in 0..self.grid.cols {
                            self.grid.set(column, above, Cell::BLANK);
                        }
                    }
                    self.grid.clear_from(0, self.row);
                }
                2 | 3 => {
                    for column in 0..self.grid.cols {
                        for row in 0..self.grid.rows {
                            self.grid.set(column, row, Cell::BLANK);
                        }
                    }
                }
                _ => self.grid.clear_rows_from(self.col, self.row),
            },
            b'K' => match numbers.first().copied().unwrap_or(0) {
                2 => self.grid.clear_from(0, self.row),
                _ => self.grid.clear_from(self.col, self.row),
            },
            b'm' => self.sgr(numbers),
            _ => {}
        }
    }

    fn sgr(&mut self, numbers: &[u16]) {
        let mut index = 0;
        while index < numbers.len() {
            match numbers[index] {
                0 => self.style = Style::new(),
                1 => self.style = self.style.add_modifier(Modifier::BOLD),
                2 => self.style = self.style.add_modifier(Modifier::DIM),
                3 => self.style = self.style.add_modifier(Modifier::ITALIC),
                4 => self.style = self.style.add_modifier(Modifier::UNDERLINED),
                7 => self.style = self.style.add_modifier(Modifier::REVERSED),
                22 => {
                    self.style = self.style.remove_modifier(Modifier::BOLD | Modifier::DIM);
                }
                23 => self.style = self.style.remove_modifier(Modifier::ITALIC),
                24 => self.style = self.style.remove_modifier(Modifier::UNDERLINED),
                27 => self.style = self.style.remove_modifier(Modifier::REVERSED),
                30..=37 => self.style = self.style.fg(basic_color(numbers[index] - 30, false)),
                39 => self.style = self.style.fg(Color::Reset),
                40..=47 => self.style = self.style.bg(basic_color(numbers[index] - 40, false)),
                49 => self.style = self.style.bg(Color::Reset),
                90..=97 => self.style = self.style.fg(basic_color(numbers[index] - 90, true)),
                100..=107 => self.style = self.style.bg(basic_color(numbers[index] - 100, true)),
                38 | 48 => {
                    let foreground = numbers[index] == 38;
                    let colour = match numbers.get(index + 1) {
                        Some(5) => numbers.get(index + 2).map(|value| {
                            index += 2;
                            Color::Indexed((*value).min(255) as u8)
                        }),
                        Some(2) => {
                            let red = numbers.get(index + 2).copied().unwrap_or(0);
                            let green = numbers.get(index + 3).copied().unwrap_or(0);
                            let blue = numbers.get(index + 4).copied().unwrap_or(0);
                            index += 4;
                            Some(Color::Rgb(
                                red.min(255) as u8,
                                green.min(255) as u8,
                                blue.min(255) as u8,
                            ))
                        }
                        _ => None,
                    };
                    if let Some(colour) = colour {
                        self.style = if foreground {
                            self.style.fg(colour)
                        } else {
                            self.style.bg(colour)
                        };
                    }
                }
                _ => {}
            }
            index += 1;
        }
    }
}

/// ANSI colour number to a terminal colour.
fn basic_color(index: u16, bright: bool) -> Color {
    match (bright, index) {
        (false, 0) => Color::Black,
        (false, 1) => Color::Red,
        (false, 2) => Color::Green,
        (false, 3) => Color::Yellow,
        (false, 4) => Color::Blue,
        (false, 5) => Color::Magenta,
        (false, 6) => Color::Cyan,
        (false, 7) => Color::Gray,
        (true, 0) => Color::DarkGray,
        (true, 1) => Color::LightRed,
        (true, 2) => Color::LightGreen,
        (true, 3) => Color::LightYellow,
        (true, 4) => Color::LightBlue,
        (true, 5) => Color::LightMagenta,
        (true, 6) => Color::LightCyan,
        _ => Color::White,
    }
}

/// Reads the `matched/total` counter fzf prints above its prompt.
fn match_count(grid: &Grid) -> Option<u16> {
    for row in (0..grid.rows()).rev().take(2) {
        if let Some(count) = parse_counter(&grid.row_text(row)) {
            return Some(count);
        }
    }
    None
}

/// Parses the leading `matched/total` of a line.
fn parse_counter(text: &str) -> Option<u16> {
    let trimmed = text.trim_start();
    let (matched, rest) = trimmed.split_once('/')?;
    if matched.is_empty() || !matched.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    let total: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if total.is_empty() {
        return None;
    }
    matched.parse().ok()
}

/// Arguments that make fzf draw a bottom window whose bottom rows are the
/// prompt and the info line, so the browser can crop it reliably.
fn fzf_args(rows: u16) -> Vec<String> {
    vec![
        "--height".to_string(),
        rows.to_string(),
        "--layout".to_string(),
        "default".to_string(),
        "--border".to_string(),
        "none".to_string(),
        "--info".to_string(),
        "default".to_string(),
        "--prompt".to_string(),
        "f: ".to_string(),
        "--bind".to_string(),
        "ctrl-n:down,ctrl-p:up".to_string(),
    ]
}

/// Starts fzf on the pseudo terminal.
fn spawn_fzf(pty: &Pty, rows: u16) -> io::Result<Child> {
    let mut command = Command::new("fzf");
    command
        .args(fzf_args(rows))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let slave = pty.slave.as_raw_fd();
    // SAFETY: the child only makes the pseudo terminal its controlling
    // terminal, so the `/dev/tty` fzf opens is the one we parse.
    unsafe {
        command.pre_exec(move || {
            if setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            if ioctl(slave, TIOCSCTTY, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.spawn()
}

/// Opens the browser's own terminal for reading, non-blocking.
fn open_tty() -> io::Result<File> {
    let file = OpenOptions::new().read(true).open("/dev/tty")?;
    set_nonblocking(file.as_raw_fd())?;
    Ok(file)
}

/// What a finished finder session produced.
pub struct Outcome {
    /// The picked line, if the user chose one.
    pub selection: Option<String>,
    /// How many candidates the walk handed over.
    pub candidates: usize,
}

/// Runs fzf over everything below `root` and returns what was picked.
///
/// `rows` is the window height, so the browser decides how much of itself the
/// finder may ever cover; the visible height follows the number of matches.
/// Candidates are streamed in while the tree is walked, so a huge tree neither
/// has to be buffered nor delays the finder's first frame.
pub fn run(
    terminal: &mut Screen,
    app: &mut App,
    root: &Path,
    show_hidden: bool,
    rows: u16,
) -> io::Result<Outcome> {
    let (cols, _) = crossterm::terminal::size()?;
    let pty = Pty::open(rows, cols)?;
    let mut child = spawn_fzf(&pty, rows)?;

    let stdin = child.stdin.take().expect("fzf is spawned with pipes");
    let count = Arc::new(AtomicUsize::new(0));
    let walked = Arc::new(AtomicBool::new(false));
    let writer_count = Arc::clone(&count);
    let writer_walked = Arc::clone(&walked);
    let root = root.to_path_buf();
    let writer = std::thread::spawn(move || {
        let mut out = BufWriter::new(stdin);
        let mut broken = false;
        fs::walk_each(&root, show_hidden, |relative| {
            if broken {
                return false;
            }
            // The pipe closing means fzf is gone; stop walking right away.
            if writeln!(out, "{relative}").is_err() {
                broken = true;
                return false;
            }
            writer_count.fetch_add(1, Ordering::Relaxed);
            true
        });
        let _ = out.flush();
        writer_walked.store(true, Ordering::Relaxed);
    });

    let mut master = pty.master;
    let mut tty = open_tty()?;
    let mut parser = Parser::new(cols, rows);
    let mut visible = rows;
    let mut buffer = [0u8; 8192];

    loop {
        // Keys belong to fzf while it runs: they are forwarded untouched.
        while let Some(read) = read_available(&mut tty, &mut buffer) {
            if master.write_all(&buffer[..read]).is_err() {
                break;
            }
        }
        let mut drawn = false;
        while let Some(read) = read_available(&mut master, &mut buffer) {
            parser.feed(&buffer[..read]);
            drawn = true;
        }
        if drawn && parser.finished_frame() {
            parser.take_frame();
            if let Some(count) = match_count(parser.grid()) {
                visible = count
                    .saturating_add(CHROME_ROWS)
                    .clamp(MIN_ROWS.min(rows), rows);
            }
            let view = View {
                grid: parser.grid(),
                visible_rows: visible,
                cursor: parser.cursor(),
            };
            terminal.draw(|frame| {
                let area = frame.area();
                if let Some(position) = ui::draw_with(frame.buffer_mut(), area, app, Some(&view)) {
                    frame.set_cursor_position(position);
                }
            })?;
        }
        // An empty tree would leave fzf waiting forever on an empty list.
        if walked.load(Ordering::Relaxed)
            && count.load(Ordering::Relaxed) == 0
            && child.try_wait()?.is_none()
        {
            let _ = child.kill();
        }
        if child.try_wait()?.is_some() {
            break;
        }
        std::thread::sleep(TICK);
    }

    // Collect whatever fzf wrote last, then its answer.
    while let Some(read) = read_available(&mut master, &mut buffer) {
        parser.feed(&buffer[..read]);
    }
    drop(master);
    let _ = writer.join();
    let output = child.wait_with_output()?;

    let selection = String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .map(str::to_string)
        .filter(|line| !line.is_empty());
    if selection.is_none() {
        let message = String::from_utf8_lossy(&output.stderr);
        if let Some(line) = message.lines().find(|line| !line.trim().is_empty()) {
            return Err(io::Error::other(line.trim().to_string()));
        }
    }
    Ok(Outcome {
        selection,
        candidates: count.load(Ordering::Relaxed),
    })
}

/// A small grid built from text, for tests.
#[cfg(test)]
pub fn test_grid(lines: &[&str]) -> Grid {
    let cols = lines
        .iter()
        .map(|line| line.chars().count())
        .max()
        .unwrap_or(1)
        .max(1) as u16;
    let rows = lines.len().max(1) as u16;
    let mut grid = Grid::new(cols, rows);
    for (row, line) in lines.iter().enumerate() {
        for (col, ch) in line.chars().enumerate() {
            grid.set(
                col as u16,
                row as u16,
                Cell {
                    glyph: Glyph::Char(ch),
                    style: Style::new(),
                },
            );
        }
    }
    grid
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(parser: &Parser) -> Vec<String> {
        (0..parser.grid().rows())
            .map(|row| parser.grid().row_text(row).trim_end().to_string())
            .collect()
    }

    #[test]
    fn text_is_placed_at_the_cursor() {
        let mut parser = Parser::new(20, 3);
        parser.feed(b"hello\r\nworld");
        assert_eq!(render(&parser), ["hello", "world", ""]);
    }

    #[test]
    fn relative_moves_and_erases_are_understood() {
        let mut parser = Parser::new(10, 3);
        parser.feed(b"abcdef\x1b[3D\x1b[K");
        assert_eq!(render(&parser), ["abc", "", ""]);

        parser.feed(b"\x1b[1A\x1b[2Gxy");
        assert_eq!(render(&parser), ["axy", "", ""]);
    }

    #[test]
    fn the_bottom_row_scrolls_like_a_terminal() {
        let mut parser = Parser::new(10, 2);
        parser.feed(b"one\r\ntwo\r\nthree");
        assert_eq!(render(&parser), ["two", "three"]);
    }

    #[test]
    fn colours_are_tracked_per_cell() {
        let mut parser = Parser::new(10, 1);
        parser.feed(b"\x1b[31mred\x1b[0m plain");
        let grid = parser.grid();
        assert_eq!(grid.cell(0, 0).style.fg, Some(Color::Red));
        assert_eq!(
            grid.cell(4, 0).style.fg,
            None,
            "reset clears the colour: {:?}",
            grid.cell(3, 0).style.fg
        );
        assert_eq!(grid.cell(4, 0).glyph, Glyph::Char('p'));
        assert_eq!(grid.cell(3, 0).glyph, Glyph::Char(' '));
    }

    #[test]
    fn truecolor_and_256_colour_are_understood() {
        let mut parser = Parser::new(10, 1);
        parser.feed(b"\x1b[38;5;196mx\x1b[48;2;1;2;3my");
        assert_eq!(parser.grid().cell(0, 0).style.fg, Some(Color::Indexed(196)));
        assert_eq!(parser.grid().cell(1, 0).style.bg, Some(Color::Rgb(1, 2, 3)));
    }

    #[test]
    fn wide_characters_take_two_cells() {
        let mut parser = Parser::new(10, 1);
        parser.feed("中a".as_bytes());
        let grid = parser.grid();
        assert_eq!(grid.cell(0, 0).glyph, Glyph::Char('中'));
        assert_eq!(grid.cell(1, 0).glyph, Glyph::WideTail);
        assert_eq!(grid.cell(2, 0).glyph, Glyph::Char('a'));
    }

    #[test]
    fn the_cursor_is_only_reported_when_visible() {
        let mut parser = Parser::new(10, 2);
        parser.feed(b"\x1b[?25l\x1b[2;3H");
        assert_eq!(parser.cursor(), None);
        parser.feed(b"\x1b[?25h");
        assert_eq!(parser.cursor(), Some((2, 1)));
    }

    #[test]
    fn the_match_counter_is_read_from_the_info_line() {
        let grid = test_grid(&["some items", "  12/40 ─────", "f: qu"]);
        assert_eq!(match_count(&grid), Some(12));

        let grid = test_grid(&["", "1/1 ─", "f: item"]);
        assert_eq!(match_count(&grid), Some(1));

        let grid = test_grid(&["just a list", "f: 12/3"]);
        assert_eq!(match_count(&grid), None, "the query is not a counter");
    }

    #[test]
    fn fzf_is_asked_for_a_bottom_window_with_a_stable_layout() {
        let args = fzf_args(12);
        let pair = |first: &str, second: &str| {
            args.windows(2)
                .any(|window| window[0] == first && window[1] == second)
        };
        assert!(pair("--height", "12"), "{args:?}");
        assert!(pair("--layout", "default"), "{args:?}");
        assert!(pair("--border", "none"), "{args:?}");
        assert!(pair("--prompt", "f: "), "{args:?}");
        assert!(pair("--bind", "ctrl-n:down,ctrl-p:up"), "{args:?}");
    }
}
