//! Terminal ownership: the alternate screen, raw mode and the event loop.

use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

use crossterm::event::{self, Event, KeyEventKind};

use crate::app::{App, Exit};
use crate::config;
use crate::fzf;
use crate::install::find_in_path;
use crate::program::{HandOver, edit, launch};
use crate::ui;

/// Runs the interface until the user leaves it, restoring the terminal first.
///
/// The browser draws on the controlling terminal (`/dev/tty`), never on stdout:
/// stdout is reserved for the hand-over path, so `cd "$(jk)"` captures the path
/// and nothing else.
pub(crate) fn run_tui(app: &mut App) -> io::Result<Exit> {
    let screen = open_screen();
    crossterm::terminal::enable_raw_mode()?;
    let mut backend = ratatui::backend::CrosstermBackend::new(screen);
    crossterm::execute!(backend, crossterm::terminal::EnterAlternateScreen)?;
    let mut terminal = ratatui::Terminal::new(backend)?;
    let result = event_loop(&mut terminal, app);
    restore_terminal(&mut terminal);
    result
}

/// Writer for the interface: the terminal itself, or stdout as a last resort.
fn open_screen() -> Box<dyn Write> {
    match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
    {
        Ok(tty) => Box::new(tty),
        Err(_) => Box::new(io::stdout()),
    }
}

pub(crate) type Screen = ratatui::Terminal<ratatui::backend::CrosstermBackend<Box<dyn Write>>>;

/// Leaves raw mode and the alternate screen, and brings the cursor back:
/// drawing a frame hides it, and leaving the alternate screen does not undo that.
fn restore_terminal(terminal: &mut Screen) {
    let _ = crossterm::terminal::disable_raw_mode();
    let _ = crossterm::execute!(
        terminal.backend_mut(),
        crossterm::terminal::LeaveAlternateScreen,
        crossterm::cursor::Show
    );
}

/// Restores the terminal if the program panics, so a crash cannot leave the
/// shell in raw mode on a hidden screen.
pub(crate) fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = crossterm::terminal::disable_raw_mode();
        if let Ok(mut tty) = std::fs::OpenOptions::new().write(true).open("/dev/tty") {
            let _ = crossterm::execute!(
                tty,
                crossterm::terminal::LeaveAlternateScreen,
                crossterm::cursor::Show
            );
        }
        previous(info);
    }));
}

/// How long the loop waits for a key before checking the quit prompt.
const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Draws the browser; also picks up a terminal that changed size.
fn draw(terminal: &mut Screen, app: &mut App) -> io::Result<()> {
    terminal.draw(|frame| {
        let area = frame.area();
        ui::draw(frame.buffer_mut(), area, app);
    })?;
    Ok(())
}

fn event_loop(terminal: &mut Screen, app: &mut App) -> io::Result<Exit> {
    draw(terminal, app)?;
    loop {
        // Polling instead of blocking lets the "press q again" prompt expire on
        // its own even when no further key arrives.  Nothing is redrawn unless
        // something actually happened: an idle browser costs no CPU at all.
        if event::poll(POLL_INTERVAL)? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    // fzf is drawn into the frame: the browser stays alive, and
                    // whatever it picks is an ordinary exit request below.
                    let requested = match app.on_key(key) {
                        Some(Exit::Fzf) => fuzzy_pick(terminal, app)?,
                        other => other,
                    };
                    if let Some(exit) = requested
                        && let Some(exit) = handle_exit(terminal, app, exit)?
                    {
                        return Ok(exit);
                    }
                    persist_bookmarks(app);
                    draw(terminal, app)?;
                }
                // Only a resize needs a repaint without a key press.
                Event::Resize(_, _) => draw(terminal, app)?,
                _ => {}
            }
        } else {
            let quit_expired = app.expire_pending_quit();
            let confirm_expired = app.expire_selection_confirm();
            if quit_expired || confirm_expired {
                draw(terminal, app)?;
            }
        }
    }
}

/// Handles one exit request, returning it when the loop should end.
///
/// With `return_after_edit` the editor and openers run as children on the
/// terminal and the browser comes back afterwards; every other request leaves
/// the loop. A finder pick goes through here too, so `f` followed by a text file
/// returns to jk exactly like Enter on that file does.
fn handle_exit(terminal: &mut Screen, app: &mut App, exit: Exit) -> io::Result<Option<Exit>> {
    match exit {
        Exit::Edit(path) if app.return_after_edit => {
            run_in_place(terminal, app, &path, None)?;
            Ok(None)
        }
        Exit::Launch { path, program } if app.return_after_edit => {
            run_in_place(terminal, app, &path, Some(&program))?;
            Ok(None)
        }
        exit => Ok(Some(exit)),
    }
}

/// Runs the editor (or an opener) on the terminal and takes jk back afterwards.
///
/// Used when `return_after_edit` is on: the program becomes a child instead of
/// replacing jk, so the browser is still there when it exits. The directory is
/// reloaded, since the file it just edited may have changed.
fn run_in_place(
    terminal: &mut Screen,
    app: &mut App,
    path: &Path,
    program: Option<&str>,
) -> io::Result<()> {
    suspend_tui(terminal);
    let result = match program {
        Some(program) => launch(program, path, HandOver::Wait),
        None => edit(path, app.editor.as_deref(), HandOver::Wait),
    };
    resume_tui(terminal)?;
    app.refresh();
    if let Err(message) = result {
        app.status = Some(message);
    }
    Ok(())
}

/// Gives the terminal back to the shell while another program runs on it.
fn suspend_tui(terminal: &mut Screen) {
    let _ = crossterm::terminal::disable_raw_mode();
    let _ = crossterm::execute!(
        terminal.backend_mut(),
        crossterm::terminal::LeaveAlternateScreen,
        crossterm::cursor::Show
    );
}

/// Takes the terminal back and makes the next draw repaint everything.
fn resume_tui(terminal: &mut Screen) -> io::Result<()> {
    crossterm::terminal::enable_raw_mode()?;
    crossterm::execute!(
        terminal.backend_mut(),
        crossterm::terminal::EnterAlternateScreen
    )?;
    force_full_redraw(terminal)
}

/// Repaints every cell after another program wrote to the screen.
///
/// `Terminal::clear` cannot be used for this: it asks the terminal for the cursor
/// position, and that query goes to stdout, which jk keeps clean for the
/// hand-over path. Erasing the screen and flipping the buffers makes the next
/// draw write every non-default cell again.
fn force_full_redraw(terminal: &mut Screen) -> io::Result<()> {
    {
        let backend = terminal.backend_mut();
        backend.write_all(b"\x1b[2J\x1b[1;1H")?;
        backend.flush()?;
    }
    terminal.swap_buffers();
    Ok(())
}

/// How many rows the finder may occupy: `percent` of the screen, but always a
/// usable window (its prompt, its info line and at least one row).
fn fzf_max_rows(screen_rows: u16, percent: u16) -> u16 {
    let rows = screen_rows.max(1);
    let share = ((u32::from(rows) * u32::from(percent)) / 100).clamp(1, u32::from(rows)) as u16;
    share.max(fzf::MIN_ROWS.min(rows))
}

/// Runs the embedded fuzzy finder over the current tree and applies the pick.
///
/// The finder is drawn into the browser's own frame by `fzf::run`, so the
/// columns above it stay visible and a shrinking window gives rows back to the
/// browser. Candidates are streamed in while the tree is walked. A chosen
/// directory is entered in place, a chosen file is opened like Enter would.
fn fuzzy_pick(terminal: &mut Screen, app: &mut App) -> io::Result<Option<Exit>> {
    if find_in_path("fzf").is_none() {
        app.status = Some("fzf not found: install fzf, or set fuzzy_search = false".to_string());
        return Ok(None);
    }

    let (_, screen_rows) = crossterm::terminal::size()?;
    let rows = fzf_max_rows(screen_rows, app.fzf_height);
    let cwd = app.cwd.clone();
    match fzf::run(terminal, app, &cwd, app.show_hidden, rows) {
        Ok(outcome) => {
            if outcome.candidates == 0 {
                app.status = Some("nothing here to search".to_string());
                return Ok(None);
            }
            let Some(selection) = outcome.selection else {
                return Ok(None);
            };
            let picked = selection
                .strip_suffix('/')
                .unwrap_or(&selection)
                .to_string();
            Ok(app.pick_from_fzf(&picked))
        }
        Err(err) => {
            app.status = Some(format!("fzf: {err}"));
            Ok(None)
        }
    }
}

/// Writes the bookmark list back to `~/.config/jk.toml` when it changed.
fn persist_bookmarks(app: &mut App) {
    if !app.bookmarks_dirty {
        return;
    }
    app.bookmarks_dirty = false;
    if let Err(message) = config::save_bookmarks(&app.bookmarks) {
        app.status = Some(format!("bookmarks not saved: {message}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_finder_may_take_forty_percent_of_the_screen() {
        assert_eq!(fzf_max_rows(30, 40), 12);
        assert_eq!(fzf_max_rows(25, 40), 10);
        assert_eq!(fzf_max_rows(24, 40), 9);
        assert_eq!(fzf_max_rows(30, 60), 18);
        assert_eq!(fzf_max_rows(30, 100), 30);
        // Always a usable window, never taller than the screen.
        assert_eq!(fzf_max_rows(10, 40), 4);
        assert_eq!(fzf_max_rows(4, 40), 3);
        assert_eq!(fzf_max_rows(2, 40), 2);
        assert_eq!(fzf_max_rows(30, 1), 3, "a 1% window is still three rows");
    }
}
