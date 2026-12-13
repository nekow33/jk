//! Rendering: three columns plus a status bar, drawn straight into the frame buffer.

use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Widget};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{App, Help, Operation, Prompt, Search, SelectStyle, Selection};
use crate::fs::{self, Entry, Preview};
use crate::fzf::View;
use crate::help::{self, Line as HelpLine};

/// Width of the line-number gutter used for text previews.
const GUTTER: usize = 5;

/// Width of a prompt marker such as `:` or `/`.
const MARKER_WIDTH: usize = 1;

/// Spaces between the typed text and an inline notice such as `no match`.
const NOTICE_GAP: usize = 2;

/// Draws the whole interface into `buf`.
pub fn draw(buf: &mut Buffer, area: Rect, app: &mut App) {
    let _ = draw_with(buf, area, app, None);
}

/// [`draw`] plus an optional fuzzy-finder region over the bottom rows.
///
/// Returns the cursor position the finder asked for, if it wants one: the
/// finder is just another thing drawn into the frame, so the browser above it
/// stays on screen and comes back as soon as the region shrinks.
pub fn draw_with(
    buf: &mut Buffer,
    area: Rect,
    app: &mut App,
    fzf: Option<&View>,
) -> Option<Position> {
    if area.width == 0 || area.height == 0 {
        return None;
    }
    let [main, status] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
    let [left_share, middle_share, right_share] = app.columns;

    if app.cwd.parent().is_some() {
        let [left, middle, right] = Layout::horizontal([
            Constraint::Percentage(left_share),
            Constraint::Percentage(middle_share),
            Constraint::Percentage(right_share),
        ])
        .areas(main);
        draw_parent(buf, left, app);
        draw_current(buf, middle, app);
        draw_preview(buf, right, app);
    } else {
        // The filesystem root has no parent to show, so the left column is gone
        // and its share of the width goes to the middle column.
        let [middle, right] = Layout::horizontal([
            Constraint::Percentage(left_share.saturating_add(middle_share)),
            Constraint::Percentage(right_share),
        ])
        .areas(main);
        draw_current(buf, middle, app);
        draw_preview(buf, right, app);
    }

    draw_status(buf, status, app);
    if app.picker.is_some() {
        draw_picker(buf, main, app);
    }
    draw_help(buf, main, app);
    fzf.and_then(|view| draw_fzf(buf, area, view))
}

/// Paints the bottom rows of the fuzzy finder's own screen over the frame.
///
/// Only the rows the finder currently needs are taken, so everything above is
/// whatever the browser drew there.
fn draw_fzf(buf: &mut Buffer, area: Rect, view: &View) -> Option<Position> {
    let grid = view.grid;
    let visible = view.visible_rows.min(grid.rows()).min(area.height);
    if visible == 0 {
        return None;
    }
    let top = area.y + area.height - visible;
    let first = grid.rows() - visible;
    let width = area.width.min(grid.cols());
    for row in 0..visible {
        let y = top + row;
        for col in 0..width {
            let cell = grid.cell(col, first + row);
            let target = &mut buf[(area.x + col, y)];
            match cell.glyph {
                crate::fzf::Glyph::Char(ch) => {
                    target.set_char(ch);
                    target.set_style(cell.style);
                }
                crate::fzf::Glyph::WideTail => {
                    target.set_symbol("");
                    target.set_style(cell.style);
                }
            }
        }
    }
    view.cursor.and_then(|(col, row)| {
        if row >= first && row < grid.rows() && col < width {
            Some(Position::new(area.x + col, top + (row - first)))
        } else {
            None
        }
    })
}

/// Left column: the directory above, with the current directory highlighted.
fn draw_parent(buf: &mut Buffer, area: Rect, app: &mut App) {
    let title = match app.cwd.parent() {
        Some(parent) => fs::display_path(parent),
        None => "/".to_string(),
    };
    let title = truncate_left(&title, area.width.saturating_sub(2) as usize);
    let inner = render_block(buf, area, title, None);
    let width = inner.width as usize;
    let total = app.parent_entries().len();
    let index = app.parent_index();
    let offset = centered_offset(index, total, inner.height as usize);
    app.classify_parent(offset, inner.height as usize);
    render_rows(
        buf,
        inner,
        offset,
        total,
        index,
        |_| false,
        |row| entry_row(&app.parent_entries()[row], width),
    );
}

/// Middle column: the current directory and its cursor.
fn draw_current(buf: &mut Buffer, area: Rect, app: &mut App) {
    let title = fs::display_path(&app.cwd);
    let title = truncate_left(&title, area.width.saturating_sub(2) as usize);
    let bottom = count_label(app.entries.len(), "item", "items");
    let inner = render_block(buf, area, title, Some(bottom));
    app.viewport_rows = inner.height as usize;

    let width = inner.width as usize;
    let total = app.entries.len();
    // Only the visible window is classified and built: a directory with a
    // hundred thousand entries costs the same as one with ten.
    app.classify_entries(app.offset, inner.height as usize);
    let selected = if total == 0 { None } else { Some(app.cursor) };
    let marked = |index| {
        app.selection
            .as_ref()
            .is_some_and(|selection| selection.rows.contains(&index))
    };
    render_rows(buf, inner, app.offset, total, selected, marked, |index| {
        entry_row(&app.entries[index], width)
    });
}

/// Right column: the next level down, a text preview, or nothing.
fn draw_preview(buf: &mut Buffer, area: Rect, app: &App) {
    let selected = app.selected();
    let title = match selected {
        Some(entry) if entry.is_dir() => format!("{}/", entry.name),
        Some(entry) => entry.name.clone(),
        None => "preview".to_string(),
    };
    let title = truncate(
        &fs::sanitize_line(&title),
        area.width.saturating_sub(2) as usize,
    );
    let width = area.width.saturating_sub(2) as usize;

    let bottom = match &app.preview {
        Preview::Dir { entries, total } => {
            if *total > entries.len() {
                Some(format!(
                    "{} (+{} more)",
                    count_label(*total, "entry", "entries"),
                    total - entries.len()
                ))
            } else {
                Some(count_label(*total, "entry", "entries"))
            }
        }
        Preview::Text { lines, truncated } => Some(if *truncated {
            format!("{} (truncated)", count_label(lines.len(), "line", "lines"))
        } else {
            count_label(lines.len(), "line", "lines")
        }),
        Preview::None => match selected {
            Some(entry) if entry.kind == fs::Kind::Text && !app.text_preview => {
                Some("preview disabled".to_string())
            }
            Some(entry) if !entry.is_dir() => Some("binary file".to_string()),
            _ => None,
        },
    };

    let inner = render_block(buf, area, title, bottom);
    let total = match &app.preview {
        Preview::Dir { entries, .. } => entries.len(),
        Preview::Text { lines, .. } => lines.len(),
        Preview::None => 0,
    };
    render_rows(
        buf,
        inner,
        0,
        total,
        None,
        |_| false,
        |index| match &app.preview {
            Preview::Dir { entries, .. } => entry_row(&entries[index], width),
            Preview::Text { lines, .. } => Row::parts(vec![
                (
                    format!("{:>width$} ", index + 1, width = GUTTER - 1),
                    Style::new().fg(Color::DarkGray),
                ),
                (lines[index].clone(), Style::new().fg(Color::Gray)),
            ]),
            Preview::None => Row::text(String::new(), Style::new()),
        },
    );
}

/// Bottom bar: key hints (or the last message) plus details about the selection.
fn draw_status(buf: &mut Buffer, area: Rect, app: &App) {
    let base = Style::new().bg(Color::Indexed(236)).fg(Color::Gray);
    buf.set_style(area, base);

    if let Some(search) = &app.search {
        draw_search(buf, area, search, base);
        return;
    }

    if let Some(prompt) = &app.prompt {
        draw_prompt(buf, area, prompt, base);
        return;
    }

    if let Some(selection) = &app.selection {
        draw_selection_status(buf, area, selection, app, base);
        return;
    }

    const HINTS: &str = "j/k move  h/l up/down  Enter open  v select  p paste  / search  . hidden  O bookmark  o bookmarks  : path  q quit";
    const HINTS_FUZZY: &str = "j/k move  h/l up/down  Enter open  v select  p paste  / search  f fzf  . hidden  O bookmark  o bookmarks  : path  q quit";
    let hints = if app.fuzzy_search { HINTS_FUZZY } else { HINTS };
    let (left, left_style) = match &app.status {
        Some(message) => (message.clone(), base.fg(Color::Yellow)),
        None => (hints.to_string(), base),
    };
    let width = area.width as usize;
    let right = truncate(&selection_info(app), width / 2);
    let right_width = UnicodeWidthStr::width(right.as_str());
    let left = truncate(&left, width.saturating_sub(right_width + 1));
    let left_width = UnicodeWidthStr::width(left.as_str());
    buf.set_stringn(area.x, area.y, &left, width, left_style);

    if right_width > 0 && left_width + right_width < width {
        let x = area.x + (width - right_width) as u16;
        buf.set_stringn(x, area.y, &right, right_width, base.fg(Color::DarkGray));
    }
}

/// Selection mode gets its own line: how many rows are picked and what the keys
/// do right now, or the pending delete/copy confirmation.
fn draw_selection_status(
    buf: &mut Buffer,
    area: Rect,
    selection: &Selection,
    app: &App,
    base: Style,
) {
    let width = area.width as usize;
    let (left, left_style) = match selection.confirm {
        Some((operation, _)) => {
            let (action, key) = match operation {
                Operation::Delete => ("delete", "d"),
                Operation::Copy => ("copy", "c"),
            };
            (
                format!(
                    "{action} {}? press {key} again to confirm",
                    count_label(selection.rows.len(), "item", "items")
                ),
                base.fg(Color::Red),
            )
        }
        None => {
            let moving = match selection.style {
                SelectStyle::Range => "j/k extend · v single mode",
                SelectStyle::Single => "j/k move · v toggle · V range mode",
            };
            (
                format!(
                    "SELECT {} · {moving} · d delete · c copy · other keys cancel",
                    count_label(selection.rows.len(), "item", "items")
                ),
                base.fg(Color::Yellow),
            )
        }
    };

    let right = truncate(&selection_info(app), width / 2);
    let right_width = UnicodeWidthStr::width(right.as_str());
    let left = truncate(&left, width.saturating_sub(right_width + 1));
    let left_width = UnicodeWidthStr::width(left.as_str());
    buf.set_stringn(area.x, area.y, &left, width, left_style);

    if right_width > 0 && left_width + right_width < width {
        let x = area.x + (width - right_width) as u16;
        buf.set_stringn(x, area.y, &right, right_width, base.fg(Color::DarkGray));
    }
}

/// Bookmark list drawn on top of the columns.
fn draw_picker(buf: &mut Buffer, area: Rect, app: &App) {
    let Some(picker) = app.picker.as_ref() else {
        return;
    };
    if area.width < 16 || area.height < 3 {
        return;
    }

    let width = area.width.min(72);
    // Row 0 is the current directory, so there is always at least one row.
    let visible = (app.bookmarks.len() + 1).clamp(1, 10) as u16;
    let height = (visible + 2).min(area.height);
    let x = area.x + (area.width - width) / 2;
    let y = area.y + (area.height - height) / 2;
    let rect = Rect::new(x, y, width, height);

    Clear.render(rect, buf);
    let (border, hint, hint_style) = if picker.confirm_delete {
        (
            Style::new().fg(Color::Red),
            " Delete this bookmark? press D · any other key cancels ",
            Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
        )
    } else {
        (
            Style::new().fg(Color::Yellow),
            " Enter open · o exit here · d delete · Esc cancel ",
            Style::new().fg(Color::DarkGray),
        )
    };
    let block = Block::bordered()
        .border_style(border)
        .title(Line::from(Span::styled(
            " bookmarks ",
            Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        )))
        .title_bottom(Line::from(Span::styled(hint, hint_style)));
    let inner = block.inner(rect);
    block.render(rect, buf);

    let row_width = inner.width as usize;
    // Row 0 is the current directory, the bookmarks follow it.
    let total = app.bookmarks.len() + 1;
    let offset = centered_offset(Some(picker.cursor), total, inner.height as usize);
    render_rows(
        buf,
        inner,
        offset,
        total,
        Some(picker.cursor),
        |_| false,
        |index| {
            if index == 0 {
                Row::text(
                    truncate(&format!("./  {}", fs::display_path(&app.cwd)), row_width),
                    Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                )
            } else {
                Row::text(
                    truncate(
                        &fs::display_path(&fs::expand_home(&app.bookmarks[index - 1])),
                        row_width,
                    ),
                    Style::new().fg(Color::White),
                )
            }
        },
    );
}

/// The `?` overlay: every key binding, grouped, with a scroll position.
fn draw_help(buf: &mut Buffer, area: Rect, app: &mut App) {
    let Some(help) = app.help else {
        return;
    };
    if area.width < 16 || area.height < 4 {
        return;
    }

    let width = area.width.min(76);
    let inner_width = width.saturating_sub(2) as usize;
    let lines = help::lines(inner_width);
    let height = (lines.len() as u16 + 2).min(area.height);
    let visible = height.saturating_sub(2) as usize;
    let last = lines.len().saturating_sub(visible);
    let offset = help.offset.min(last);
    // Record what fits, so the key handler clamps the scroll offset correctly.
    app.help = Some(Help {
        offset,
        rows: visible,
        total: lines.len(),
    });

    let x = area.x + (area.width - width) / 2;
    let y = area.y + (area.height - height) / 2;
    let rect = Rect::new(x, y, width, height);

    let title_style = Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD);
    let title = if last == 0 {
        Line::from(Span::styled(" keys ", title_style))
    } else {
        Line::from(vec![
            Span::styled(" keys ", title_style),
            Span::styled(
                format!(
                    "{}-{} / {} ",
                    offset + 1,
                    (offset + visible).min(lines.len()),
                    lines.len()
                ),
                Style::new().fg(Color::DarkGray),
            ),
        ])
    };

    Clear.render(rect, buf);
    let block = Block::bordered()
        .border_style(Style::new().fg(Color::Cyan))
        .title(title)
        .title_bottom(Line::from(Span::styled(
            " j/k scroll · ? / Esc close ",
            Style::new().fg(Color::DarkGray),
        )));
    let inner = block.inner(rect);
    block.render(rect, buf);
    let row_width = inner.width as usize;
    render_rows(
        buf,
        inner,
        offset,
        lines.len(),
        None,
        |_| false,
        |index| help_row(&lines[index], row_width),
    );
}

/// One line of the `?` overlay, styled by kind.
fn help_row(line: &HelpLine, width: usize) -> Row {
    let text_style = Style::new().fg(Color::Gray);
    match line {
        HelpLine::Heading(title) => Row::text(
            truncate(&format!(" {title} "), width),
            Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        ),
        HelpLine::Binding { keys, text } => Row::parts(vec![
            (
                format!("{keys:<width$}", width = help::KEY_WIDTH),
                Style::new().fg(Color::Yellow),
            ),
            (text.clone(), text_style),
        ]),
        HelpLine::More(text) => Row::parts(vec![
            (" ".repeat(help::KEY_WIDTH), Style::new()),
            (text.clone(), text_style),
        ]),
        HelpLine::Blank => Row::text(String::new(), Style::new()),
    }
}

/// The `:` path prompt, drawn in place of the key hints.
fn draw_prompt(buf: &mut Buffer, area: Rect, prompt: &Prompt, base: Style) {
    let width = area.width as usize;
    let (right, right_style) = match (&prompt.error, &prompt.hint) {
        (Some(error), _) => (error.clone(), base.fg(Color::Red)),
        (None, Some(hint)) => (hint.clone(), base.fg(Color::DarkGray)),
        (None, None) => (String::new(), base),
    };
    let right_width = UnicodeWidthStr::width(right.as_str()).min(width / 2);
    let right = truncate(&right, right_width);

    let available = width
        .saturating_sub(right_width + 1)
        .saturating_sub(MARKER_WIDTH);
    let _ = draw_input(buf, area, ":", &prompt.input, available, base);

    if right_width > 0 {
        let x = area.x + (width - right_width) as u16;
        buf.set_stringn(x, area.y, &right, right_width, right_style);
    }
}

/// The `/` search line: the typed text, then `no match` right after it.
fn draw_search(buf: &mut Buffer, area: Rect, search: &Search, base: Style) {
    let width = area.width as usize;
    let notice = search.error.as_deref().unwrap_or("");
    let notice_width = if notice.is_empty() {
        0
    } else {
        UnicodeWidthStr::width(notice) + NOTICE_GAP
    };
    let available = width.saturating_sub(MARKER_WIDTH + notice_width);
    let (cursor, _) = draw_input(buf, area, "/", &search.input, available, base);

    if notice.is_empty() {
        return;
    }
    let remaining =
        width.saturating_sub(MARKER_WIDTH + (cursor as usize - area.x as usize - MARKER_WIDTH));
    if remaining <= NOTICE_GAP {
        return;
    }
    let text = truncate(notice, remaining - NOTICE_GAP);
    buf.set_stringn(
        cursor.saturating_add(NOTICE_GAP as u16),
        area.y,
        &text,
        remaining - NOTICE_GAP,
        base.fg(Color::Red),
    );
}

/// Draws the prompt marker and the typed text.
///
/// Returns the column right after the text, which is where the block cursor is
/// drawn and where an inline notice would start.
fn draw_input(
    buf: &mut Buffer,
    area: Rect,
    marker: &str,
    input: &str,
    available: usize,
    base: Style,
) -> (u16, usize) {
    let width = area.width as usize;
    buf.set_stringn(area.x, area.y, marker, width, base.fg(Color::Yellow));

    let text = truncate_left(input, available);
    let text_width = UnicodeWidthStr::width(text.as_str());
    buf.set_stringn(
        area.x + MARKER_WIDTH as u16,
        area.y,
        &text,
        available,
        base.fg(Color::White),
    );

    // Block cursor right after the last typed character.
    let cursor = (area.x + MARKER_WIDTH as u16).saturating_add(text_width as u16);
    if cursor < area.right() {
        buf.set_style(
            Rect::new(cursor, area.y, 1, 1),
            base.add_modifier(Modifier::REVERSED),
        );
    }
    (cursor, text_width)
}

/// Draws a bordered pane and returns its inner area.
fn render_block(buf: &mut Buffer, area: Rect, title: String, bottom: Option<String>) -> Rect {
    let mut block = Block::bordered()
        .border_style(Style::new().fg(Color::DarkGray))
        .title(Line::from(Span::styled(
            title,
            Style::new().fg(Color::LightBlue),
        )));
    if let Some(bottom) = bottom {
        block = block.title_bottom(Line::from(Span::styled(
            bottom,
            Style::new().fg(Color::DarkGray),
        )));
    }
    let inner = block.inner(area);
    block.render(area, buf);
    inner
}

/// A line of styled fragments.
struct Row {
    parts: Vec<(String, Style)>,
}

impl Row {
    fn text(text: String, style: Style) -> Self {
        Self {
            parts: vec![(text, style)],
        }
    }

    fn parts(parts: Vec<(String, Style)>) -> Self {
        Self { parts }
    }
}

/// Renders `rows` inside `area`, clipping to the width and honouring the offset.
/// Renders `area.height` rows starting at `start`, building each on demand.
///
/// Rows are produced one at a time, so a listing of a hundred thousand entries
/// costs exactly the same as a listing of ten: only what fits is ever built.
/// `is_marked` paints the rows picked in selection mode.
fn render_rows<F, M>(
    buf: &mut Buffer,
    area: Rect,
    start: usize,
    total: usize,
    selected: Option<usize>,
    is_marked: M,
    mut row: F,
) where
    F: FnMut(usize) -> Row,
    M: Fn(usize) -> bool,
{
    if area.width == 0 || area.height == 0 {
        return;
    }
    let right_edge = area.x as usize + area.width as usize;
    for line in 0..area.height as usize {
        let index = start + line;
        if index >= total {
            break;
        }
        let row = row(index);
        let y = area.y + line as u16;
        let mut x = area.x as usize;
        for (text, style) in &row.parts {
            if x >= right_edge {
                break;
            }
            let remaining = right_edge - x;
            let clipped = truncate(text, remaining);
            if clipped.is_empty() {
                continue;
            }
            let used = UnicodeWidthStr::width(clipped.as_str());
            buf.set_stringn(x as u16, y, &clipped, remaining, *style);
            x += used;
        }
        if is_marked(index) {
            // Only the background changes, so picked rows keep their colours.
            for column in area.x..area.right() {
                let cell = &mut buf[(column, y)];
                let style = cell.style().bg(Color::Indexed(238));
                cell.set_style(style);
            }
        }
        if selected == Some(index) {
            let highlight = Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD);
            buf.set_style(Rect::new(area.x, y, area.width, 1), highlight);
        }
    }
}

/// Picks a scroll offset that keeps `selected` roughly centred.
fn centered_offset(selected: Option<usize>, len: usize, height: usize) -> usize {
    let Some(index) = selected else {
        return 0;
    };
    let height = height.max(1);
    index
        .saturating_sub(height / 2)
        .min(len.saturating_sub(height))
}

/// Builds the display row for a directory entry: name, markers and size.
fn entry_row(entry: &Entry, width: usize) -> Row {
    let style = entry_style(entry);
    let marker = if entry.is_dir() {
        "/"
    } else if entry.broken {
        "!"
    } else if entry.symlink {
        "@"
    } else if entry.executable {
        "*"
    } else {
        ""
    };
    let name = format!("{}{}", fs::sanitize_line(&entry.name), marker);
    let size = if entry.is_dir() {
        String::new()
    } else {
        fs::human_size(entry.size)
    };

    if size.is_empty() || width <= size.len() + 3 {
        return Row::text(truncate(&name, width), style);
    }

    // Keep at least one blank column between the name and the right-aligned size.
    let available = width - size.len();
    let name = truncate(&name, available.saturating_sub(1));
    let name_width = UnicodeWidthStr::width(name.as_str());
    let pad = available.saturating_sub(name_width);
    Row::parts(vec![
        (name, style),
        (" ".repeat(pad), Style::new()),
        (size, Style::new().fg(Color::DarkGray)),
    ])
}

/// Colour scheme borrowed from ranger: blue directories, cyan links, green executables.
fn entry_style(entry: &Entry) -> Style {
    if entry.broken {
        return Style::new().fg(Color::Red).add_modifier(Modifier::DIM);
    }
    if entry.is_dir() {
        return Style::new()
            .fg(Color::LightBlue)
            .add_modifier(Modifier::BOLD);
    }
    if entry.symlink {
        return Style::new().fg(Color::Cyan);
    }
    if entry.executable {
        return Style::new().fg(Color::LightGreen);
    }
    match entry.kind {
        fs::Kind::Dir => Style::new(),
        fs::Kind::Text => Style::new().fg(Color::White),
        fs::Kind::Binary => Style::new().fg(Color::DarkGray),
    }
}

/// Status-bar description of the highlighted entry.
fn selection_info(app: &App) -> String {
    let Some(entry) = app.selected() else {
        return String::new();
    };
    let mut parts = vec![fs::sanitize_line(&entry.name)];
    if entry.is_dir() {
        parts.push("dir".to_string());
    } else {
        parts.push(fs::human_size(entry.size));
        parts.push(entry.kind_label().to_string());
    }
    if entry.symlink {
        parts.push(if entry.broken { "broken" } else { "link" }.to_string());
    }
    let age = fs::age_label(entry.modified);
    if !age.is_empty() {
        parts.push(age);
    }
    parts.join(" · ")
}

/// Clips `text` to `width` display cells, appending `…` when something was cut.
fn truncate(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if UnicodeWidthStr::width(text) <= width {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let step = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + step > width - 1 {
            break;
        }
        out.push(ch);
        used += step;
    }
    out.push('…');
    out
}

/// Clips `text` to `width` cells keeping the *end*, for paths where the tail matters.
fn truncate_left(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if UnicodeWidthStr::width(text) <= width {
        return text.to_string();
    }
    let mut kept = String::new();
    let mut used = 0;
    for ch in text.chars().rev() {
        let step = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + step > width - 1 {
            break;
        }
        kept.push(ch);
        used += step;
    }
    let mut out: String = kept.chars().rev().collect();
    out.insert(0, '…');
    out
}

/// `1 item` / `4 items`-style labels.
fn count_label(count: usize, one: &str, many: &str) -> String {
    if count == 1 {
        format!("1 {one}")
    } else {
        format!("{count} {many}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs as stdfs;
    use std::path::PathBuf;

    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jk-ui-{tag}-{}", std::process::id()));
        let _ = stdfs::remove_dir_all(&dir);
        stdfs::create_dir_all(dir.join("inner")).unwrap();
        stdfs::write(dir.join("readme.txt"), b"alpha\nbeta\ngamma\n").unwrap();
        dir
    }

    fn render(app: &mut App, width: u16, height: u16) -> String {
        let area = Rect::new(0, 0, width, height);
        let mut buf = Buffer::empty(area);
        draw(&mut buf, area, app);
        let mut out = String::new();
        for y in 0..height {
            for x in 0..width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn truncate_respects_display_width() {
        assert_eq!(truncate("abc", 5), "abc");
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(truncate("中文文件名", 5), "中文…");
        assert_eq!(truncate("x", 0), "");
    }

    #[test]
    fn three_columns_show_parent_current_and_preview() {
        let dir = scratch_dir("columns");
        let mut app = App::new(&dir, &crate::config::Config::default()).unwrap();
        let screen = render(&mut app, 110, 24);

        let folder = dir.file_name().unwrap().to_string_lossy().into_owned();
        assert!(screen.contains(&folder), "middle title should show cwd");
        assert!(screen.contains("inner/"), "middle column lists entries");
        assert!(screen.contains("readme.txt"), "middle column lists files");
        // The right column previews the highlighted entry, the "inner" directory.
        assert!(
            screen.contains("0 entries"),
            "preview shows the empty child dir"
        );
        assert!(
            screen.contains("j/k move") && screen.contains("O bookmark"),
            "status bar shows hints"
        );
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn text_files_are_previewed_with_line_numbers() {
        let dir = scratch_dir("text");
        let mut app = App::new(&dir, &crate::config::Config::default()).unwrap();
        app.on_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('G'),
            crossterm::event::KeyModifiers::NONE,
        ));
        let screen = render(&mut app, 110, 24);
        assert!(screen.contains("gamma"), "text preview shows content");
        assert!(screen.contains("3 lines"), "preview reports line count");
        assert_eq!(app.cursor, app.entries.len() - 1);
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn long_names_keep_a_gap_before_the_size() {
        let entry = Entry {
            name: "a-very-long-file-name.md".into(),
            path: PathBuf::from("x"),
            kind: fs::Kind::Text,
            sniffed: true,
            symlink: false,
            broken: false,
            executable: false,
            size: 1536,
            modified: None,
        };
        let row = entry_row(&entry, 20);
        let text: String = row.parts.iter().map(|(part, _)| part.as_str()).collect();
        assert_eq!(UnicodeWidthStr::width(text.as_str()), 20, "{text:?}");
        assert!(text.ends_with(" 1.5K"), "{text:?}");
    }

    #[test]
    fn left_truncation_keeps_the_tail_of_paths() {
        assert_eq!(truncate_left("~/Documents/project/jk", 10), "…roject/jk");
        assert_eq!(truncate_left("/tmp", 10), "/tmp");
        assert_eq!(truncate_left("/tmp", 0), "");
        assert_eq!(truncate_left("中文目录内容", 5), "…内容");
    }

    #[test]
    fn counts_are_pluralised() {
        assert_eq!(count_label(1, "item", "items"), "1 item");
        assert_eq!(count_label(0, "item", "items"), "0 items");
        assert_eq!(count_label(2, "line", "lines"), "2 lines");
    }

    #[test]
    fn cursor_and_parent_directory_are_highlighted() {
        let dir = scratch_dir("highlight");
        let mut app = App::new(&dir, &crate::config::Config::default()).unwrap();
        let area = Rect::new(0, 0, 110, 20);
        let mut buf = Buffer::empty(area);
        draw(&mut buf, area, &mut app);

        let highlighted: Vec<u16> = (0..area.height)
            .filter(|&y| (0..area.width).any(|x| buf[(x, y)].modifier.contains(Modifier::REVERSED)))
            .collect();
        // One row in the middle column, one row in the parent column.
        assert_eq!(highlighted.len(), 2, "highlighted rows: {highlighted:?}");
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn column_widths_come_from_the_configuration() {
        let dir = scratch_dir("widths");

        let wide = crate::config::Config {
            columns: [10, 80, 10],
            ..Default::default()
        };
        let mut app = App::new(&dir, &wide).unwrap();
        let screen = render(&mut app, 100, 10);
        let starts: Vec<usize> = screen
            .lines()
            .next()
            .unwrap()
            .chars()
            .enumerate()
            .filter(|(_, ch)| *ch == '┌')
            .map(|(index, _)| index)
            .collect();
        assert_eq!(
            starts,
            vec![0, 10, 90],
            "10/80/10 should start panes at 0/10/90"
        );

        let narrow = crate::config::Config {
            columns: [45, 10, 45],
            ..Default::default()
        };
        let mut app = App::new(&dir, &narrow).unwrap();
        let screen = render(&mut app, 100, 10);
        let starts: Vec<usize> = screen
            .lines()
            .next()
            .unwrap()
            .chars()
            .enumerate()
            .filter(|(_, ch)| *ch == '┌')
            .map(|(index, _)| index)
            .collect();
        assert_eq!(
            starts,
            vec![0, 45, 55],
            "45/10/45 should start panes at 0/45/55"
        );
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn disabled_text_preview_says_so() {
        let dir = scratch_dir("preview-off");
        let config = crate::config::Config {
            text_preview: false,
            ..Default::default()
        };
        let mut app = App::new(&dir, &config).unwrap();
        app.on_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('G'),
            crossterm::event::KeyModifiers::NONE,
        ));
        let screen = render(&mut app, 110, 20);
        assert!(screen.contains("preview disabled"), "{screen}");
        assert!(!screen.contains("gamma"), "content must not be rendered");
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn the_root_directory_has_no_parent_column() {
        let mut app =
            App::new(std::path::Path::new("/"), &crate::config::Config::default()).unwrap();
        let screen = render(&mut app, 100, 10);
        let starts: Vec<usize> = screen
            .lines()
            .next()
            .unwrap()
            .chars()
            .enumerate()
            .filter(|(_, ch)| *ch == '┌')
            .map(|(index, _)| index)
            .collect();
        assert_eq!(
            starts,
            vec![0, 50],
            "the middle column takes the left column's share at the root"
        );
    }

    #[test]
    fn the_bookmark_picker_draws_over_the_columns() {
        let dir = scratch_dir("picker-draw");
        let config = crate::config::Config {
            bookmarks: vec![PathBuf::from("/tmp"), PathBuf::from("/etc")],
            ..Default::default()
        };
        let mut app = App::new(&dir, &config).unwrap();
        app.on_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('o'),
            crossterm::event::KeyModifiers::NONE,
        ));
        let screen = render(&mut app, 100, 20);
        assert!(screen.contains("bookmarks"), "{screen}");
        assert!(screen.contains("./  "), "the current directory comes first");
        assert!(screen.contains("/tmp"), "{screen}");
        assert!(screen.contains("/etc"), "{screen}");
        assert!(screen.contains("d delete"), "the hint explains deletion");
        assert!(
            screen.contains("o exit here"),
            "the hint explains the second o"
        );

        // `d` on a bookmark row turns the box into a delete confirmation.
        app.on_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('j'),
            crossterm::event::KeyModifiers::NONE,
        ));
        app.on_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('d'),
            crossterm::event::KeyModifiers::NONE,
        ));
        let screen = render(&mut app, 100, 20);
        assert!(screen.contains("press D"), "{screen}");
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn the_path_prompt_replaces_the_hints() {
        let dir = scratch_dir("prompt-draw");
        let mut app = App::new(&dir, &crate::config::Config::default()).unwrap();
        app.on_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char(':'),
            crossterm::event::KeyModifiers::SHIFT,
        ));
        for ch in "/tmp".chars() {
            app.on_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(ch),
                crossterm::event::KeyModifiers::NONE,
            ));
        }
        let screen = render(&mut app, 100, 10);
        assert!(screen.contains(":/tmp"), "{screen}");
        assert!(!screen.contains("j/k move"), "the hints are replaced");

        // A bad path is shown in the prompt line.
        for ch in "-nope".chars() {
            app.on_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(ch),
                crossterm::event::KeyModifiers::NONE,
            ));
        }
        app.on_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ));
        let screen = render(&mut app, 100, 10);
        assert!(screen.contains("no such path"), "{screen}");
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn the_search_line_replaces_the_hints() {
        let dir = scratch_dir("search-draw");
        let mut app = App::new(&dir, &crate::config::Config::default()).unwrap();
        app.on_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('/'),
            crossterm::event::KeyModifiers::NONE,
        ));
        for ch in "re".chars() {
            app.on_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(ch),
                crossterm::event::KeyModifiers::NONE,
            ));
        }
        let screen = render(&mut app, 100, 10);
        assert!(screen.contains("/re"), "{screen}");
        assert!(!screen.contains("j/k move"), "the hints are replaced");
        assert!(
            app.selected().map(|entry| entry.name.as_str()) == Some("readme.txt"),
            "the cursor follows the search"
        );

        // A miss is explained next to the typed text.
        for ch in "zz".chars() {
            app.on_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(ch),
                crossterm::event::KeyModifiers::NONE,
            ));
        }
        let screen = render(&mut app, 100, 10);
        assert!(screen.contains("/rezz"), "{screen}");
        assert!(
            screen.contains("/rezz  no match"),
            "the miss is shown right after the text: {screen}"
        );
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn the_hint_bar_mentions_fzf_only_when_enabled() {
        let dir = scratch_dir("hint-fzf");
        let mut app = App::new(&dir, &crate::config::Config::default()).unwrap();
        let screen = render(&mut app, 110, 20);
        assert!(screen.contains("/ search"), "{screen}");
        assert!(!screen.contains("f fzf"), "off by default: {screen}");

        let config = crate::config::Config {
            fuzzy_search: true,
            ..Default::default()
        };
        let mut app = App::new(&dir, &config).unwrap();
        let screen = render(&mut app, 110, 20);
        assert!(screen.contains("f fzf"), "{screen}");
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn the_finder_region_is_painted_over_the_bottom_rows() {
        let dir = scratch_dir("fzf-region");
        let mut app = App::new(&dir, &crate::config::Config::default()).unwrap();
        let grid = crate::fzf::test_grid(&["stale row", "▌ pick", "  1/20 ──", "f: pick"]);
        let view = crate::fzf::View {
            grid: &grid,
            visible_rows: 3,
            cursor: Some((5, 3)),
        };
        let area = Rect::new(0, 0, 40, 12);
        let mut buf = Buffer::empty(area);
        let cursor = draw_with(&mut buf, area, &mut app, Some(&view));
        let mut out = String::new();
        for y in 0..area.height {
            for x in 0..area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }

        assert!(!out.contains("stale row"), "only the bottom rows are taken");
        assert!(out.contains("▌ pick"), "{out}");
        assert!(out.contains("1/20"), "{out}");
        assert!(out.contains("f: pick"), "{out}");
        assert!(
            out.starts_with('┌'),
            "the browser keeps the rows above: {out}"
        );
        assert_eq!(cursor, Some(Position::new(5, 11)), "cursor is placed");

        // Without a finder nothing is painted and no cursor is requested.
        let mut buf = Buffer::empty(area);
        assert_eq!(draw_with(&mut buf, area, &mut app, None), None);
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn selection_mode_marks_rows_and_explains_itself() {
        let dir = scratch_dir("select-draw");
        let mut app = App::new(&dir, &crate::config::Config::default()).unwrap();
        app.on_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('v'),
            crossterm::event::KeyModifiers::NONE,
        ));
        app.on_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('j'),
            crossterm::event::KeyModifiers::NONE,
        ));

        let area = Rect::new(0, 0, 110, 20);
        let mut buf = Buffer::empty(area);
        draw(&mut buf, area, &mut app);
        let screen: String = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(screen.contains("SELECT 2 items"), "{screen}");
        assert!(screen.contains("j/k extend"), "{screen}");
        let marked = (0..area.height)
            .filter(|&y| {
                (0..area.width).any(|x| buf[(x, y)].style().bg == Some(Color::Indexed(238)))
            })
            .count();
        assert_eq!(marked, 2, "both selected rows are marked");

        // The delete confirmation replaces the hint line.
        app.on_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('d'),
            crossterm::event::KeyModifiers::NONE,
        ));
        let screen = render(&mut app, 110, 20);
        assert!(screen.contains("delete 2 items? press d again"), "{screen}");
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn the_paste_prompt_lists_both_buffers() {
        let dir = scratch_dir("paste-draw");
        let mut app = App::new(&dir, &crate::config::Config::default()).unwrap();
        app.on_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('v'),
            crossterm::event::KeyModifiers::NONE,
        ));
        let copy = |app: &mut App| {
            app.on_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('c'),
                crossterm::event::KeyModifiers::NONE,
            ));
        };
        copy(&mut app);
        copy(&mut app);
        app.on_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('p'),
            crossterm::event::KeyModifiers::NONE,
        ));
        let screen = render(&mut app, 110, 20);
        assert!(screen.contains("paste: d deleted (0)"), "{screen}");
        assert!(screen.contains("c copied (1)"), "{screen}");
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn layout_survives_tiny_terminals() {
        let dir = scratch_dir("tiny");
        let mut app = App::new(&dir, &crate::config::Config::default()).unwrap();
        for (width, height) in [(1, 1), (8, 3), (20, 5), (40, 8)] {
            let _ = render(&mut app, width, height);
        }
        let _ = stdfs::remove_dir_all(&dir);
    }
}
