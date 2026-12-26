//! Drawing. Sticks to 16 colours and characters the Linux console font has.
use crate::app::{Action, App, Screen, KEYS, KEY_ACTIONS};
use diskfetch_core::install::contents;
use diskfetch_core::progress::{human, Phase};
use diskfetch_core::resize;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Gauge, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::Frame;

const HILITE: Style = Style::new().fg(Color::Black).bg(Color::Cyan);
const DIM: Style = Style::new().fg(Color::DarkGray);
const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);

pub fn draw(f: &mut Frame, app: &App) {
    let [head, body, foot] = Layout::vertical([Constraint::Length(1), Constraint::Min(3), Constraint::Length(1)]).areas(f.area());
    f.render_widget(Line::from(format!(" DiskFetch  {}", title(app))).style(BOLD.fg(Color::Cyan)), head);
    let mut help = "Up/Down: move   Enter: choose   Esc: back";
    match app.stack.last() {
        Some(Screen::Cores { sel }) => {
            help = "Up/Down: move   Enter: choose   Tab: all cores   Esc: quit";
            let mut rows: Vec<_> = app
                .cores()
                .iter()
                .map(|(c, n)| (c.name.clone(), if *n == 0 { "-".into() } else { format!("{n} available") }))
                .collect();
            rows.push((if app.show_all { "[ Show only cores with downloads ]" } else { "[ Show all cores ]" }.into(), String::new()));
            let mut area = body;
            if let Some(note) = &app.note {
                let [n, rest] = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(body);
                f.render_widget(Line::from(format!(" {note}")).style(Color::Yellow), n);
                area = rest;
            }
            list(f, area, &rows, *sel);
        }
        Some(Screen::Packages { core, sel }) => {
            let rows: Vec<_> = app
                .db
                .packages_for(core)
                .map(|p| {
                    let n = app.copies(core, &p.id).len();
                    let mark = if n > 0 { "installed  " } else { "" };
                    (p.title.clone(), format!("{mark}{}", human(p.download_size())))
                })
                .collect();
            list(f, body, &rows, *sel);
        }
        Some(Screen::Package { core, package, sel }) => {
            let p = app.package(package);
            let mut lines = vec![Line::from(p.description.clone())];
            if let Some(s) = &p.source {
                lines.push(Line::from(format!("From the list {s}")).style(DIM));
            }
            if let Some(n) = &p.notes {
                lines.push(Line::from(n.clone()).style(Color::Yellow));
            }
            lines.push(Line::from(format!(
                "{}   {} download, {} on disk",
                contents(app.core(core), p),
                human(p.download_size()),
                human(p.installed_size())
            )));
            let [top, rest] = Layout::vertical([Constraint::Length(lines.len() as u16 + 3), Constraint::Min(3)]).areas(body);
            f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }).block(Block::bordered()), top);
            let copies = app.copies(core, package);
            let rows: Vec<_> = app
                .package_rows(core, package)
                .into_iter()
                .enumerate()
                .map(|(i, r)| match copies.get(i) {
                    Some(c) => (r, if app.is_mounted(c) { "loads at start" } else { "installed" }.into()),
                    None => (format!("[ {r} ]"), String::new()),
                })
                .collect();
            list(f, rest, &rows, *sel);
        }
        Some(Screen::Copy { sel, .. }) => {
            let rows = ["Load at next start", "Reset to original", "Remove"].map(|s| (s.to_string(), String::new()));
            list(f, body, &rows, *sel);
        }
        Some(Screen::Drives { req, sel }) => {
            let home = app.storage.home(app.core(&req.core).core_name()).map(|h| h.drive);
            let rows: Vec<_> = app
                .drive_rows()
                .into_iter()
                .enumerate()
                .map(|(i, (l, free))| (if Some(i) == home { format!("{l}  (used now)") } else { l }, free))
                .collect();
            list(f, body, &rows, *sel);
        }
        Some(Screen::Name { kb, .. }) => {
            help = "Arrows + Enter: pick keys, or type   Esc: back";
            let [text, msg, keys] =
                Layout::vertical([Constraint::Length(3), Constraint::Length(1), Constraint::Min(6)]).areas(body);
            f.render_widget(Paragraph::new(format!("{}_", kb.text)).block(Block::bordered().title(" Name for this copy ")), text);
            if let Some(e) = &kb.error {
                f.render_widget(Line::from(format!(" {e}")).style(Color::Yellow), msg);
            }
            let mut lines: Vec<Line> = KEYS
                .iter()
                .enumerate()
                .map(|(r, row)| {
                    Line::from_iter(row.chars().enumerate().map(|(c, ch)| {
                        let ch = if kb.shift { ch.to_ascii_uppercase() } else { ch };
                        key(format!(" {ch} "), kb.row == r && kb.col == c)
                    }))
                })
                .collect();
            lines.push(Line::from_iter(KEY_ACTIONS.iter().enumerate().map(|(c, a)| {
                let label = if *a == "Shift" && kb.shift { "SHIFT" } else { a };
                key(format!(" {label} "), kb.row == KEYS.len() && kb.col == c)
            })));
            f.render_widget(Paragraph::new(lines).block(Block::bordered()), keys);
        }
        Some(Screen::Size { req, sel }) => {
            let published = app.package(&req.package).files().next().map_or(0, |f| f.size);
            let rows: Vec<_> = app
                .sizes(req)
                .into_iter()
                .map(|s| (resize::label(s.unwrap_or(published)), if s.is_none() { "as published" } else { "" }.to_string()))
                .collect();
            list(f, body, &rows, *sel);
        }
        Some(Screen::Confirm { title, lines, yes, no, sel, .. }) => {
            let [text, buttons] = Layout::vertical([Constraint::Min(3), Constraint::Length(4)]).areas(body);
            paragraph(f, text, title, lines);
            let rows = [yes, no].map(|s| (s.clone(), String::new()));
            list(f, buttons, &rows, *sel);
        }
        Some(Screen::Message { title, lines }) => {
            help = "Enter: OK";
            paragraph(f, body, title, lines);
        }
        Some(Screen::Working) | None => {
            let saving = app.job.as_ref().is_some_and(|j| j.progress.snapshot().0 == Phase::Saving);
            help = if saving { "Esc: don't keep it" } else { "Esc: stop (you can continue later)" };
            working(f, body, app);
        }
    }
    f.render_widget(Line::from(format!(" {help}")).style(DIM), foot);
}

fn title(app: &App) -> String {
    let named = app.stack.iter().rev().find_map(|s| match s {
        Screen::Packages { core, .. } => Some(app.core(core).name.clone()),
        Screen::Package { package, .. } => Some(app.package(package).title.clone()),
        Screen::Copy { install, .. } => Some(install.title().to_string()),
        Screen::Name { req, .. } | Screen::Confirm { action: Action::Download(req), .. } => {
            Some(app.package(&req.package).title.clone())
        }
        Screen::Size { .. } => Some("How big should the disk be?".into()),
        Screen::Drives { .. } => Some("Where should it go?".into()),
        _ => None,
    });
    named.unwrap_or_else(|| "Choose a core".into())
}

fn key(label: String, on: bool) -> Span<'static> {
    Span::styled(label, if on { HILITE } else { Style::new() })
}

fn paragraph(f: &mut Frame, area: Rect, title: &str, lines: &[String]) {
    let text: Vec<Line> = lines.iter().map(|l| Line::from(l.clone())).collect();
    f.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }).block(Block::bordered().title(format!(" {title} "))), area);
}

fn list(f: &mut Frame, area: Rect, rows: &[(String, String)], sel: usize) {
    let width = area.width.saturating_sub(4) as usize;
    let items: Vec<ListItem> = rows
        .iter()
        .map(|(l, r)| {
            let room = width.saturating_sub(r.chars().count() + 1);
            let left: String = l.chars().take(room).collect();
            ListItem::new(format!(" {left:<room$} {r} "))
        })
        .collect();
    let mut state = ListState::default().with_selected(Some(sel));
    f.render_stateful_widget(List::new(items).block(Block::bordered()).highlight_style(HILITE), area, &mut state);
}

fn working(f: &mut Frame, area: Rect, app: &App) {
    let Some(job) = &app.job else { return };
    let (phase, label, done, total) = job.progress.snapshot();
    let block = Block::bordered().title(format!(" {} ", job.title));
    let inner = block.inner(area);
    f.render_widget(block, area);
    let [what, bar, numbers, speed] =
        Layout::vertical([Constraint::Length(2), Constraint::Length(1), Constraint::Length(1), Constraint::Length(1)])
            .spacing(1)
            .areas(inner);
    let verb = match phase {
        _ if job.progress.cancelled() && phase != Phase::Saving => "Stopping...",
        Phase::Starting => "Starting...",
        Phase::Downloading => "Downloading",
        Phase::Verifying => "Checking what's already here",
        Phase::Extracting => "Extracting",
        Phase::Resizing => "Making the disk bigger",
        Phase::Writing => "Writing the disk",
        Phase::Saving => "Stopping: keeping what was downloaded",
    };
    f.render_widget(Paragraph::new(vec![Line::from(verb).style(BOLD), Line::from(label)]), what);
    let ratio = if total == 0 { 0.0 } else { (done as f64 / total as f64).clamp(0.0, 1.0) };
    if total == 0 {
        return;
    }
    f.render_widget(Gauge::default().ratio(ratio).gauge_style(Style::new().fg(Color::Cyan).bg(Color::Black)), bar);
    f.render_widget(Line::from(format!("{} of {}", human(done), human(total))), numbers);
    if let Some(rate) = job.meter.rate() {
        let left = if rate >= 1.0 { format!("   {} left", clock((total.saturating_sub(done)) as f64 / rate)) } else { "   waiting for data".into() };
        f.render_widget(Line::from(format!("{}/s{left}", human(rate as u64))), speed);
    }
}

fn clock(secs: f64) -> String {
    let s = secs as u64;
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m {:02}s", s / 60, s % 60),
        _ => format!("{}h {:02}m", s / 3600, s % 3600 / 60),
    }
}
