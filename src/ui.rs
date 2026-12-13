//! Rendering: three columns plus a status bar, drawn straight into the frame buffer.

use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Widget};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{App, Prompt};
use crate::fs::{self, Entry, Preview};

/// Width of the line-number gutter used for text previews.
const GUTTER: usize = 5;

/// Draws the whole interface into `buf`.
pub fn draw(buf: &mut Buffer, area: Rect, app: &mut App) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let [main, status] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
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
}

/// Left column: the directory above, with the current directory highlighted.
fn draw_parent(buf: &mut Buffer, area: Rect, app: &App) {
    let title = match app.cwd.parent() {
        Some(parent) => fs::display_path(parent),
        None => "/".to_string(),
    };
    let title = truncate_left(&title, area.width.saturating_sub(2) as usize);
    let inner = render_block(buf, area, title, None);
    let width = inner.width as usize;
    let rows: Vec<Row> = app
        .parent_entries
        .iter()
        .map(|entry| entry_row(entry, width))
        .collect();
    let offset = centered_offset(app.parent_index, rows.len(), inner.height as usize);
    render_rows(buf, inner, &rows, app.parent_index, offset);
}

/// Middle column: the current directory and its cursor.
fn draw_current(buf: &mut Buffer, area: Rect, app: &mut App) {
    let title = fs::display_path(&app.cwd);
    let title = truncate_left(&title, area.width.saturating_sub(2) as usize);
    let bottom = count_label(app.entries.len(), "item", "items");
    let inner = render_block(buf, area, title, Some(bottom));
    app.viewport_rows = inner.height as usize;

    let width = inner.width as usize;
    let rows: Vec<Row> = app
        .entries
        .iter()
        .map(|entry| entry_row(entry, width))
        .collect();
    let selected = if rows.is_empty() { None } else { Some(app.cursor) };
    render_rows(buf, inner, &rows, selected, app.offset);
}

/// Right column: the next level down, a text preview, or nothing.
fn draw_preview(buf: &mut Buffer, area: Rect, app: &App) {
    let selected = app.selected();
    let title = match selected {
        Some(entry) if entry.is_dir() => format!("{}/", entry.name),
        Some(entry) => entry.name.clone(),
        None => "preview".to_string(),
    };
    let title = truncate(&fs::sanitize_line(&title), area.width.saturating_sub(2) as usize);
    let width = area.width.saturating_sub(2) as usize;

    let (rows, bottom) = match &app.preview {
        Preview::Dir { entries, total } => {
            let rows: Vec<Row> = entries
                .iter()
                .map(|entry| entry_row(entry, width))
                .collect();
            let bottom = if *total > entries.len() {
                format!(
                    "{} (+{} more)",
                    count_label(*total, "entry", "entries"),
                    total - entries.len()
                )
            } else {
                count_label(*total, "entry", "entries")
            };
            (rows, Some(bottom))
        }
        Preview::Text { lines, truncated } => {
            let rows: Vec<Row> = lines
                .iter()
                .enumerate()
                .map(|(index, line)| {
                    Row::parts(vec![
                        (
                            format!("{:>width$} ", index + 1, width = GUTTER - 1),
                            Style::new().fg(Color::DarkGray),
                        ),
                        (line.clone(), Style::new().fg(Color::Gray)),
                    ])
                })
                .collect();
            let bottom = if *truncated {
                format!("{} (truncated)", count_label(lines.len(), "line", "lines"))
            } else {
                count_label(lines.len(), "line", "lines")
            };
            (rows, Some(bottom))
        }
        Preview::None => {
            let bottom = match selected {
                Some(entry) if entry.kind == fs::Kind::Text && !app.text_preview => {
                    Some("preview disabled".to_string())
                }
                Some(entry) if !entry.is_dir() => Some("binary file".to_string()),
                _ => None,
            };
            (Vec::new(), bottom)
        }
    };

    let inner = render_block(buf, area, title, bottom);
    render_rows(buf, inner, &rows, None, 0);
}

/// Bottom bar: key hints (or the last message) plus details about the selection.
fn draw_status(buf: &mut Buffer, area: Rect, app: &App) {
    let base = Style::new().bg(Color::Indexed(236)).fg(Color::Gray);
    buf.set_style(area, base);

    if let Some(prompt) = &app.prompt {
        draw_prompt(buf, area, prompt, base);
        return;
    }

    const HINTS: &str =
        "j/k move  h/l up/down  Enter open  . hidden  O bookmark  o bookmarks  : path  g/G first/last  ^d/^u half  PgUp/PgDn  q quit";
    let (left, left_style) = match &app.status {
        Some(message) => (message.clone(), base.fg(Color::Yellow)),
        None => (HINTS.to_string(), base),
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
            Style::new()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )))
        .title_bottom(Line::from(Span::styled(hint, hint_style)));
    let inner = block.inner(rect);
    block.render(rect, buf);

    let row_width = inner.width as usize;
    let mut rows: Vec<Row> = Vec::with_capacity(app.bookmarks.len() + 1);
    // The row that turns `o` into "leave jk in this directory".
    rows.push(Row::text(
        truncate(
            &format!("./  {}", fs::display_path(&app.cwd)),
            row_width,
        ),
        Style::new()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    ));
    rows.extend(app.bookmarks.iter().map(|bookmark| {
        Row::text(
            truncate(
                &fs::display_path(&fs::expand_home(bookmark)),
                row_width,
            ),
            Style::new().fg(Color::White),
        )
    }));
    let offset = centered_offset(Some(picker.cursor), rows.len(), inner.height as usize);
    render_rows(buf, inner, &rows, Some(picker.cursor), offset);
}

/// The `:` path prompt, drawn in place of the key hints.
fn draw_prompt(buf: &mut Buffer, area: Rect, prompt: &Prompt, base: Style) {
    let width = area.width as usize;
    buf.set_stringn(area.x, area.y, ":", 1, base.fg(Color::Yellow));

    let (right, right_style) = match (&prompt.error, &prompt.hint) {
        (Some(error), _) => (error.clone(), base.fg(Color::Red)),
        (None, Some(hint)) => (hint.clone(), base.fg(Color::DarkGray)),
        (None, None) => (String::new(), base),
    };
    let right_width = UnicodeWidthStr::width(right.as_str()).min(width / 2);
    let right = truncate(&right, right_width);

    let available = width.saturating_sub(right_width + 2);
    let text = truncate_left(&prompt.input, available);
    let text_width = UnicodeWidthStr::width(text.as_str());
    buf.set_stringn(area.x + 1, area.y, &text, available, base.fg(Color::White));

    // Block cursor right after the last typed character.
    let cursor = area.x + 1 + text_width as u16;
    if cursor < area.right() {
        buf.set_style(
            Rect::new(cursor, area.y, 1, 1),
            base.add_modifier(Modifier::REVERSED),
        );
    }

    if right_width > 0 {
        let x = area.x + (width - right_width) as u16;
        buf.set_stringn(x, area.y, &right, right_width, right_style);
    }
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
fn render_rows(buf: &mut Buffer, area: Rect, rows: &[Row], selected: Option<usize>, offset: usize) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let right_edge = area.x as usize + area.width as usize;
    for (line, index) in (offset..rows.len()).take(area.height as usize).enumerate() {
        let y = area.y + line as u16;
        let mut x = area.x as usize;
        for (text, style) in &rows[index].parts {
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
        return Style::new()
            .fg(Color::Red)
            .add_modifier(Modifier::DIM);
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
        assert!(screen.contains("0 entries"), "preview shows the empty child dir");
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
            .filter(|&y| {
                (0..area.width).any(|x| buf[(x, y)].modifier.contains(Modifier::REVERSED))
            })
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
        assert_eq!(starts, vec![0, 10, 90], "10/80/10 should start panes at 0/10/90");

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
        assert_eq!(starts, vec![0, 45, 55], "45/10/45 should start panes at 0/45/55");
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
        let mut app = App::new(
            std::path::Path::new("/"),
            &crate::config::Config::default(),
        )
        .unwrap();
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
        assert!(screen.contains("o exit here"), "the hint explains the second o");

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
    fn layout_survives_tiny_terminals() {
        let dir = scratch_dir("tiny");
        let mut app = App::new(&dir, &crate::config::Config::default()).unwrap();
        for (width, height) in [(1, 1), (8, 3), (20, 5), (40, 8)] {
            let _ = render(&mut app, width, height);
        }
        let _ = stdfs::remove_dir_all(&dir);
    }
}
