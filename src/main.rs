//! anacron-tui — a tiny TUI to manage a per-user anacrontab.
//!
//! Files:
//!   ~/.anacron/anacrontab   job table (anacrontab(5) format)
//!   ~/.anacron/spool/<id>   last-run timestamps (written by anacron)
//!   ~/.config/systemd/user/anacron-user.{service,timer}  hourly trigger

use std::{
    fs,
    io,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    thread,
    time::Duration,
};

use ratatui::{
    crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Cell, Clear, Paragraph, Row, Table, TableState, Wrap},
    DefaultTerminal, Frame,
};

const DEFAULT_PREAMBLE: &str = "\
# Per-user anacrontab, managed by anacron-tui
# period(days|@monthly|@yearly)  delay(min)  job-id  command
SHELL=/bin/bash
PATH=/usr/local/bin:/usr/bin:/bin
MAILTO=\"\"
";

const SERVICE_UNIT: &str = "\
[Unit]
Description=Run per-user anacron jobs

[Service]
Type=oneshot
ExecStart=/usr/sbin/anacron -d -s -t %h/.anacron/anacrontab -S %h/.anacron/spool
";

const TIMER_UNIT: &str = "\
[Unit]
Description=Hourly trigger for per-user anacron

[Timer]
OnBootSec=5min
OnCalendar=hourly
Persistent=true

[Install]
WantedBy=timers.target
";

#[derive(Clone, Default)]
struct Job {
    period: String,
    delay: String,
    id: String,
    command: String,
}

struct Paths {
    tab: PathBuf,
    spool: PathBuf,
    units: PathBuf,
}

impl Paths {
    fn new() -> Self {
        let home = PathBuf::from(std::env::var("HOME").expect("HOME not set"));
        let base = home.join(".anacron");
        Paths {
            tab: base.join("anacrontab"),
            spool: base.join("spool"),
            units: home.join(".config/systemd/user"),
        }
    }
}

fn is_job_line(line: &str) -> bool {
    let first = line.split_whitespace().next().unwrap_or("");
    !line.trim_start().starts_with('#')
        && (first.starts_with('@') || first.chars().all(|c| c.is_ascii_digit()) && !first.is_empty())
}

fn parse_job(line: &str) -> Option<Job> {
    // Take three whitespace-separated fields; everything after is the command verbatim.
    let mut rest = line.trim();
    let mut fields = Vec::with_capacity(3);
    for _ in 0..3 {
        let end = rest.find(char::is_whitespace)?;
        fields.push(rest[..end].to_string());
        rest = rest[end..].trim_start();
    }
    if rest.is_empty() {
        return None;
    }
    let [period, delay, id] = <[String; 3]>::try_from(fields).ok()?;
    Some(Job { period, delay, id, command: rest.into() })
}

fn load(paths: &Paths) -> (Vec<String>, Vec<Job>) {
    let Ok(text) = fs::read_to_string(&paths.tab) else {
        return (DEFAULT_PREAMBLE.lines().map(String::from).collect(), vec![]);
    };
    let mut preamble = vec![];
    let mut jobs = vec![];
    for line in text.lines() {
        match is_job_line(line).then(|| parse_job(line)).flatten() {
            Some(j) => jobs.push(j),
            None => preamble.push(line.to_string()),
        }
    }
    while preamble.last().is_some_and(|l| l.trim().is_empty()) {
        preamble.pop();
    }
    (preamble, jobs)
}

fn save(paths: &Paths, preamble: &[String], jobs: &[Job]) -> io::Result<()> {
    fs::create_dir_all(paths.tab.parent().unwrap())?;
    fs::create_dir_all(&paths.spool)?;
    let mut out = preamble.join("\n");
    out.push_str("\n\n");
    for j in jobs {
        out.push_str(&format!("{}\t{}\t{}\t{}\n", j.period, j.delay, j.id, j.command));
    }
    let tmp = paths.tab.with_extension("tmp");
    fs::write(&tmp, out)?;
    fs::rename(tmp, &paths.tab)
}

fn last_run(paths: &Paths, id: &str) -> String {
    fs::read_to_string(paths.spool.join(id))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| s.len() == 8)
        .map(|s| format!("{}-{}-{}", &s[..4], &s[4..6], &s[6..]))
        .unwrap_or_else(|| "never".into())
}

fn timer_status() -> String {
    Command::new("systemctl")
        .args(["--user", "is-active", "anacron-user.timer"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|_| "unknown".into())
}

fn install_timer(paths: &Paths) -> Result<String, String> {
    fs::create_dir_all(&paths.units).map_err(|e| e.to_string())?;
    fs::create_dir_all(&paths.spool).map_err(|e| e.to_string())?;
    fs::write(paths.units.join("anacron-user.service"), SERVICE_UNIT).map_err(|e| e.to_string())?;
    fs::write(paths.units.join("anacron-user.timer"), TIMER_UNIT).map_err(|e| e.to_string())?;
    for args in [
        vec!["--user", "daemon-reload"],
        vec!["--user", "enable", "--now", "anacron-user.timer"],
    ] {
        let o = Command::new("systemctl").args(&args).output().map_err(|e| e.to_string())?;
        if !o.status.success() {
            return Err(String::from_utf8_lossy(&o.stderr).trim().to_string());
        }
    }
    Ok("Timer installed: anacron runs hourly + 5 min after boot".into())
}

/// Run a job now (bypassing its period), then record today as its last run.
fn run_job(spool: &Path, job: &Job) -> String {
    let out = Command::new("bash").arg("-c").arg(&job.command).output();
    match out {
        Err(e) => format!("failed to spawn: {e}"),
        Ok(o) => {
            if o.status.success() {
                let today = chrono_today();
                let _ = fs::create_dir_all(spool);
                let _ = fs::write(spool.join(&job.id), format!("{today}\n"));
            }
            let mut s = format!("exit: {}\n", o.status);
            s.push_str(&String::from_utf8_lossy(&o.stdout));
            s.push_str(&String::from_utf8_lossy(&o.stderr));
            s
        }
    }
}

/// Files referenced by a command, in order: `(token as written, resolved path)`.
/// Handles `~`, `$HOME`, `${HOME}`, quotes and redirections (`>>file`, `2>file`).
/// Only tokens that resolve to an existing file are returned.
fn command_files(cmd: &str) -> Vec<(String, PathBuf)> {
    let home = std::env::var("HOME").unwrap_or_default();
    cmd.split_whitespace()
        .filter_map(|tok| {
            let shown = tok
                .trim_start_matches(|c: char| c.is_ascii_digit() || matches!(c, '>' | '<' | '&'))
                .trim_matches(|c| matches!(c, '"' | '\'' | ';'));
            let expanded = if let Some(rest) = shown.strip_prefix("~/") {
                format!("{home}/{rest}")
            } else {
                shown.replace("${HOME}", &home).replace("$HOME", &home)
            };
            let path = PathBuf::from(expanded);
            (!shown.is_empty() && path.is_absolute() && path.is_file()).then(|| (shown.to_string(), path))
        })
        .collect()
}

/// The script a job runs: the first existing file in its command.
fn job_script(job: &Job) -> Option<PathBuf> {
    command_files(&job.command).into_iter().next().map(|(_, p)| p)
}

fn file_url(path: &Path) -> String {
    let mut url = String::from("file://");
    for b in path.to_string_lossy().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => url.push(b as char),
            _ => url.push_str(&format!("%{b:02X}")),
        }
    }
    url
}

/// Turn every on-screen occurrence of `text` inside `area` into an OSC 8 hyperlink to `url`
/// (Ctrl/Cmd+click in most terminals). Each cell is wrapped on its own so partial redraws
/// keep the link; a shared `id` lets the terminal highlight the whole link on hover.
fn hyperlink(buf: &mut ratatui::buffer::Buffer, area: Rect, text: &str, url: &str) {
    use ratatui::buffer::CellDiffOption;
    use std::num::NonZeroU16;
    let chars: Vec<char> = text.chars().collect();
    let area = area.intersection(buf.area);
    if chars.is_empty() || (area.width as usize) < chars.len() {
        return;
    }
    let id = url.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32));
    for y in area.top()..area.bottom() {
        let mut x = area.left();
        while x as usize + chars.len() <= area.right() as usize {
            let hit = chars.iter().enumerate().all(|(i, c)| {
                let mut s = buf[(x + i as u16, y)].symbol().chars();
                s.next() == Some(*c) && s.next().is_none()
            });
            if !hit {
                x += 1;
                continue;
            }
            for (i, c) in chars.iter().enumerate() {
                buf[(x + i as u16, y)]
                    .set_symbol(&format!("\x1b]8;id={id:x};{url}\x1b\\{c}\x1b]8;;\x1b\\"))
                    .set_diff_option(CellDiffOption::ForcedWidth(NonZeroU16::MIN));
            }
            x += chars.len() as u16;
        }
    }
}

fn chrono_today() -> String {
    Command::new("date")
        .arg("+%Y%m%d")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

enum Mode {
    List,
    Form { editing: Option<usize>, fields: [String; 4], focus: usize },
    ConfirmDelete,
    Output { title: String, text: String, scroll: u16 },
}

struct App {
    paths: Paths,
    preamble: Vec<String>,
    jobs: Vec<Job>,
    table: TableState,
    mode: Mode,
    status: String,
    timer: String,
    running: Option<mpsc::Receiver<(String, String)>>,
    /// File to open in $EDITOR on the next loop iteration (needs the terminal).
    edit_request: Option<PathBuf>,
}

const FIELD_NAMES: [&str; 4] = ["Period (days or @monthly)", "Delay (minutes)", "Job id", "Command"];

impl App {
    fn new() -> Self {
        let paths = Paths::new();
        let (preamble, jobs) = load(&paths);
        let mut table = TableState::default();
        if !jobs.is_empty() {
            table.select(Some(0));
        }
        App {
            paths,
            preamble,
            jobs,
            table,
            mode: Mode::List,
            status: "Ready".into(),
            timer: timer_status(),
            running: None,
            edit_request: None,
        }
    }

    fn persist(&mut self) {
        self.status = match save(&self.paths, &self.preamble, &self.jobs) {
            Ok(()) => format!("Saved {}", self.paths.tab.display()),
            Err(e) => format!("Save failed: {e}"),
        };
    }

    fn selected(&self) -> Option<usize> {
        self.table.selected().filter(|&i| i < self.jobs.len())
    }

    /// Returns false when the app should quit.
    fn on_key(&mut self, code: KeyCode, mods: KeyModifiers) -> bool {
        match &mut self.mode {
            Mode::List => match code {
                KeyCode::Char('q') | KeyCode::Esc => return false,
                KeyCode::Down | KeyCode::Char('j') => self.table.select_next(),
                KeyCode::Up | KeyCode::Char('k') => self.table.select_previous(),
                KeyCode::Char('a') => {
                    self.mode = Mode::Form {
                        editing: None,
                        fields: ["1".into(), "5".into(), String::new(), String::new()],
                        focus: 2,
                    }
                }
                KeyCode::Char('e') | KeyCode::Enter => {
                    if let Some(i) = self.selected() {
                        let j = &self.jobs[i];
                        self.mode = Mode::Form {
                            editing: Some(i),
                            fields: [j.period.clone(), j.delay.clone(), j.id.clone(), j.command.clone()],
                            focus: 3,
                        }
                    }
                }
                KeyCode::Char('d') if self.selected().is_some() => self.mode = Mode::ConfirmDelete,
                KeyCode::Char('r') => {
                    if let (Some(i), None) = (self.selected(), &self.running) {
                        let job = self.jobs[i].clone();
                        let spool = self.paths.spool.clone();
                        let (tx, rx) = mpsc::channel();
                        thread::spawn(move || {
                            let out = run_job(&spool, &job);
                            let _ = tx.send((job.id, out));
                        });
                        self.running = Some(rx);
                        self.status = format!("Running {}…", self.jobs[i].id);
                    }
                }
                KeyCode::Char('t') => {
                    self.status = install_timer(&self.paths).unwrap_or_else(|e| format!("Timer install failed: {e}"));
                    self.timer = timer_status();
                }
                KeyCode::Char('v') => {
                    self.mode = Mode::Output {
                        title: self.paths.tab.display().to_string(),
                        text: fs::read_to_string(&self.paths.tab).unwrap_or_else(|_| "(not created yet)".into()),
                        scroll: 0,
                    }
                }
                KeyCode::Char('o') | KeyCode::Char('s') => {
                    let Some(i) = self.selected() else { return true };
                    match job_script(&self.jobs[i]) {
                        None => self.status = format!("No existing file found in the command of {}", self.jobs[i].id),
                        Some(p) if code == KeyCode::Char('o') => self.edit_request = Some(p),
                        Some(p) => {
                            self.mode = Mode::Output {
                                title: p.display().to_string(),
                                text: fs::read_to_string(&p).unwrap_or_else(|e| format!("(cannot read: {e})")),
                                scroll: 0,
                            }
                        }
                    }
                }
                _ => {}
            },
            Mode::ConfirmDelete => {
                if let (KeyCode::Char('y'), Some(i)) = (code, self.selected()) {
                    let j = self.jobs.remove(i);
                    self.persist();
                    self.status = format!("Deleted {}", j.id);
                }
                self.mode = Mode::List;
            }
            Mode::Output { scroll, .. } => match code {
                KeyCode::Down | KeyCode::Char('j') => *scroll = scroll.saturating_add(1),
                KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
                _ => self.mode = Mode::List,
            },
            Mode::Form { editing, fields, focus } => match code {
                KeyCode::Esc => self.mode = Mode::List,
                KeyCode::Tab | KeyCode::Down => *focus = (*focus + 1) % 4,
                KeyCode::BackTab | KeyCode::Up => *focus = (*focus + 3) % 4,
                KeyCode::Backspace => {
                    fields[*focus].pop();
                }
                KeyCode::Char('u') if mods.contains(KeyModifiers::CONTROL) => fields[*focus].clear(),
                KeyCode::Char(c) => fields[*focus].push(c),
                KeyCode::Enter => {
                    let f: Vec<String> = fields.iter().map(|s| s.trim().to_string()).collect();
                    let period_ok = f[0].starts_with('@') || (!f[0].is_empty() && f[0].chars().all(|c| c.is_ascii_digit()));
                    let delay_ok = !f[1].is_empty() && f[1].chars().all(|c| c.is_ascii_digit());
                    let id_ok = !f[2].is_empty() && !f[2].contains(char::is_whitespace) && !f[2].contains('/');
                    let dup = self.jobs.iter().enumerate().any(|(i, j)| j.id == f[2] && Some(i) != *editing);
                    self.status = if !period_ok {
                        "Period must be a number of days or @monthly/@yearly".into()
                    } else if !delay_ok {
                        "Delay must be a number of minutes".into()
                    } else if !id_ok {
                        "Job id must be non-empty, no spaces or '/'".into()
                    } else if dup {
                        "Job id already exists".into()
                    } else if f[3].is_empty() {
                        "Command is required".into()
                    } else {
                        let job = Job { period: f[0].clone(), delay: f[1].clone(), id: f[2].clone(), command: f[3].clone() };
                        let idx = match *editing {
                            Some(i) => {
                                self.jobs[i] = job;
                                i
                            }
                            None => {
                                self.jobs.push(job);
                                self.jobs.len() - 1
                            }
                        };
                        self.table.select(Some(idx));
                        self.mode = Mode::List;
                        self.persist();
                        return true;
                    };
                }
                _ => {}
            },
        }
        true
    }

    fn poll_running(&mut self) {
        if let Some(rx) = &self.running {
            if let Ok((id, out)) = rx.try_recv() {
                self.running = None;
                self.status = format!("Finished {id}");
                self.mode = Mode::Output { title: format!("Run: {id}"), text: out, scroll: 0 };
            }
        }
    }

    fn draw(&mut self, f: &mut Frame) {
        let [header, body, footer] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(3), Constraint::Length(2)]).areas(f.area());

        let timer_style = if self.timer == "active" { Color::Green } else { Color::Yellow };
        f.render_widget(
            Line::from(vec![
                Span::styled(" anacron-tui ", Style::new().bold().reversed()),
                Span::raw(format!("  {}   timer: ", self.paths.tab.display())),
                Span::styled(&self.timer, Style::new().fg(timer_style).bold()),
            ]),
            header,
        );

        let rows: Vec<Row> = self
            .jobs
            .iter()
            .map(|j| {
                Row::new(vec![
                    Cell::from(j.id.clone()).bold(),
                    Cell::from(j.period.clone()),
                    Cell::from(format!("{}m", j.delay)),
                    Cell::from(last_run(&self.paths, &j.id)),
                    Cell::from(command_line(&j.command)),
                ])
            })
            .collect();
        let script = self.selected().and_then(|i| job_script(&self.jobs[i]));
        let script_title = match &script {
            Some(p) => Line::from(vec![
                Span::raw(" script: "),
                Span::styled(p.display().to_string(), Style::new().fg(Color::Cyan).underlined()),
                Span::raw(" · o edit · s show ").dim(),
            ]),
            None => Line::default(),
        };
        let table = Table::new(
            rows,
            [
                Constraint::Length(20),
                Constraint::Length(9),
                Constraint::Length(7),
                Constraint::Length(12),
                Constraint::Fill(1),
            ],
        )
        .header(Row::new(["ID", "PERIOD", "DELAY", "LAST RUN", "COMMAND"]).style(Style::new().fg(Color::Cyan).bold()))
        .row_highlight_style(Style::new().bg(Color::DarkGray).add_modifier(Modifier::BOLD))
        .highlight_symbol("▶ ")
        .block(Block::bordered().border_type(BorderType::Rounded).title(" Jobs ").title_bottom(script_title));
        f.render_stateful_widget(table, body, &mut self.table);
        // Make file paths clickable (OSC 8). Only done in list mode: popups would cover them.
        if matches!(self.mode, Mode::List) {
            let buf = f.buffer_mut();
            let tab = self.paths.tab.display().to_string();
            hyperlink(buf, header, &tab, &file_url(&self.paths.tab));
            if let Some(p) = &script {
                hyperlink(buf, body, &p.display().to_string(), &file_url(p));
            }
            for j in &self.jobs {
                for (shown, path) in command_files(&j.command) {
                    hyperlink(buf, body, &shown, &file_url(&path));
                }
            }
        }
        if self.jobs.is_empty() {
            let inner = body.inner(ratatui::layout::Margin::new(2, 2));
            f.render_widget(Paragraph::new("No jobs yet — press 'a' to add one.").dim(), inner);
        }

        let keys = "a add  e edit  d delete  r run now  o edit script  s show script  t install timer  v view anacrontab  q quit";
        f.render_widget(
            Paragraph::new(vec![Line::from(self.status.as_str()).yellow(), Line::from(keys).dim()]),
            footer,
        );

        match &self.mode {
            Mode::List => {}
            Mode::ConfirmDelete => {
                let id = self.selected().map(|i| self.jobs[i].id.clone()).unwrap_or_default();
                let area = centered(f.area(), 44, 3);
                f.render_widget(Clear, area);
                f.render_widget(
                    Paragraph::new(format!("Delete job '{id}'? (y/N)"))
                        .block(Block::bordered().border_type(BorderType::Rounded).red()),
                    area,
                );
            }
            Mode::Output { title, text, scroll } => {
                let area = centered(f.area(), f.area().width.saturating_sub(8), f.area().height.saturating_sub(4));
                f.render_widget(Clear, area);
                f.render_widget(
                    Paragraph::new(text.as_str())
                        .wrap(Wrap { trim: false })
                        .scroll((*scroll, 0))
                        .block(
                            Block::bordered()
                                .border_type(BorderType::Rounded)
                                .title(format!(" {title} "))
                                .title_bottom(" ↑↓ scroll · any key to close "),
                        ),
                    area,
                );
            }
            Mode::Form { editing, fields, focus } => {
                let area = centered(f.area(), f.area().width.saturating_sub(10).min(100), 14);
                f.render_widget(Clear, area);
                let title = if editing.is_some() { " Edit job " } else { " New job " };
                let block = Block::bordered()
                    .border_type(BorderType::Rounded)
                    .title(title)
                    .title_bottom(" Tab next · Enter save · Esc cancel · Ctrl-U clear ");
                let inner = block.inner(area);
                f.render_widget(block, area);
                let slots = Layout::vertical([Constraint::Length(3); 4]).split(inner);
                for (i, slot) in slots.iter().enumerate() {
                    let active = i == *focus;
                    let style = if active { Style::new().fg(Color::Cyan) } else { Style::new().dim() };
                    f.render_widget(
                        Paragraph::new(fields[i].as_str())
                            .block(Block::bordered().title(FIELD_NAMES[i]).border_style(style)),
                        *slot,
                    );
                    if active {
                        let x = (slot.x + 1 + fields[i].chars().count() as u16).min(slot.right().saturating_sub(2));
                        f.set_cursor_position((x, slot.y + 1));
                    }
                }
            }
        }
    }
}

/// The command, dimmed, with the files it references underlined.
fn command_line(cmd: &str) -> Line<'static> {
    let files: Vec<String> = command_files(cmd).into_iter().map(|(s, _)| s).collect();
    let mut spans = vec![];
    let mut rest = cmd;
    while let Some((pos, len)) = files.iter().filter_map(|s| rest.find(s.as_str()).map(|p| (p, s.len()))).min() {
        spans.push(Span::raw(rest[..pos].to_string()).dim());
        spans.push(Span::styled(rest[pos..pos + len].to_string(), Style::new().fg(Color::Cyan).underlined()));
        rest = &rest[pos + len..];
    }
    spans.push(Span::raw(rest.to_string()).dim());
    Line::from(spans)
}

/// Suspend the TUI, open `path` in $VISUAL / $EDITOR (vi if unset), then resume.
fn edit_file(terminal: &mut DefaultTerminal, path: &Path) -> String {
    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_else(|_| "vi".into());
    ratatui::restore();
    // Through the shell, so EDITOR="code --wait" works.
    let res = Command::new("sh").arg("-c").arg(format!("{editor} \"$1\"")).arg("sh").arg(path).status();
    *terminal = ratatui::init();
    let _ = terminal.clear();
    match res {
        Ok(s) if s.success() => format!("Edited {}", path.display()),
        Ok(s) => format!("{editor} exited with {s}"),
        Err(e) => format!("Could not start {editor}: {e}"),
    }
}

fn centered(r: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(r.width);
    let h = h.min(r.height);
    Rect { x: r.x + (r.width - w) / 2, y: r.y + (r.height - h) / 2, width: w, height: h }
}

fn run(terminal: &mut DefaultTerminal) -> io::Result<()> {
    let mut app = App::new();
    loop {
        app.poll_running();
        if let Some(path) = app.edit_request.take() {
            app.status = edit_file(terminal, &path);
        }
        terminal.draw(|f| app.draw(f))?;
        if event::poll(Duration::from_millis(200))? {
            if let Event::Key(k) = event::read()? {
                if k.kind == KeyEventKind::Press && !app.on_key(k.code, k.modifiers) {
                    return Ok(());
                }
            }
        }
    }
}

fn main() -> io::Result<()> {
    let mut terminal = ratatui::init();
    let res = run(&mut terminal);
    ratatui::restore();
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    #[test]
    fn script_paths_are_detected_and_linked() {
        let home = std::env::temp_dir().join(format!("anacron-tui-test-{}", std::process::id()));
        fs::create_dir_all(home.join(".anacron/jobs")).unwrap();
        fs::write(home.join(".anacron/jobs/demo.sh"), "echo hi\n").unwrap();
        fs::write(
            home.join(".anacron/anacrontab"),
            "SHELL=/bin/bash\n\n1\t10\tdemo\t$HOME/.anacron/jobs/demo.sh >> $HOME/missing.log 2>&1\n",
        )
        .unwrap();
        // SAFETY: single test touching the environment.
        unsafe { std::env::set_var("HOME", &home) };

        let mut app = App::new();
        let script = home.join(".anacron/jobs/demo.sh");
        assert_eq!(job_script(&app.jobs[0]), Some(script.clone()));
        assert_eq!(command_files(&app.jobs[0].command).len(), 1, "missing log is not linked");

        let mut term = Terminal::new(TestBackend::new(200, 12)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        let url = file_url(&script);
        let linked = term.backend().buffer().content().iter().filter(|c| c.symbol().contains(&url)).count();
        // "$HOME/.anacron/jobs/demo.sh" in the command + full path in the footer title.
        assert_eq!(linked, "$HOME/.anacron/jobs/demo.sh".len() + script.display().to_string().len());
        fs::remove_dir_all(home).unwrap();
    }
}
