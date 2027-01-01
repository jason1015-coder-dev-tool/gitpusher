//! Git Pusher guest for Press.
//!
//! The crate is named `ratatui` because the Rust frontend picks the crate that
//! matches `steal( ratatui @ rust )`. It wraps the real `ratatui` crate
//! (`ratatui_real`, built without crossterm) and draws a terminal UI with
//! ratatui's `TestBackend`, writing ANSI frames to stdout.
//!
//! Guest code runs as WASM lowered into the native binary. Host bindings from
//! `ecosystems/rust.toml` let the guest run `sh -c` through libc `system`, and
//! raw WASI `fd_prestat_*` calls tell it the sandbox path used for temp files.
//! Git commands run with the binary's working directory as the repository.

use std::io::Write;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicU32, Ordering};

use ratatui_real::backend::TestBackend;
use ratatui_real::layout::{Constraint, Layout};
use ratatui_real::style::{Color, Modifier, Style};
use ratatui_real::text::{Line, Span, Text};
use ratatui_real::widgets::{Block, Borders, List, ListItem, Paragraph, Wrap};
use ratatui_real::{Frame, Terminal};

static COUNTER: AtomicU32 = AtomicU32::new(0);

#[link(wasm_import_module = "wasi_snapshot_preview1")]
extern "C" {
    fn fd_prestat_get(fd: i32, buf: *mut u8) -> i32;
    fn fd_prestat_dir_name(fd: i32, path: *mut u8, len: usize) -> i32;
}

#[link(wasm_import_module = "env")]
extern "C" {
    #[link_name = "gp_malloc"]
    fn host_calloc(n: u64, size: u64) -> u64;
    #[link_name = "gp_read"]
    fn host_pread(fd: i32, buf: u64, n: u64, off: i64) -> i64;
    #[link_name = "gp_system"]
    fn host_system(cmd: u64) -> i32;
    #[link_name = "gp_free"]
    fn host_free(p: u64);
    #[link_name = "gp_getpid"]
    fn host_getpid() -> i32;
}

/// Path of the WASI preopen directory (the Rust sandbox). Temp files live
/// there so guest `std::fs` can reach them; the shell sees the same path.
fn preopen_dir() -> String {
    let mut buf = [0u8; 8];
    if unsafe { fd_prestat_get(3, buf.as_mut_ptr()) } != 0 {
        return "/".to_string();
    }
    let len = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]) as usize;
    let mut name = vec![0u8; len];
    if unsafe { fd_prestat_dir_name(3, name.as_mut_ptr(), len) } != 0 {
        return "/".to_string();
    }
    String::from_utf8_lossy(&name).to_string()
}

/// Run a command line through the host `sh -c` and return its exit status.
fn sh(command: &str) -> i32 {
    let pid = unsafe { host_getpid() };
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = format!("{}/.gitpusher-cmd-{pid}-{n}.sh", preopen_dir());
    let mut data = command.as_bytes().to_vec();
    data.push(0);
    if std::fs::write(&path, &data).is_err() {
        return -1;
    }
    let file = match std::fs::File::open(&path) {
        Ok(f) => f,
        Err(_) => return -1,
    };
    let fd = file.as_raw_fd();
    let ptr = unsafe { host_calloc(1, data.len() as u64) };
    if ptr == 0 {
        let _ = std::fs::remove_file(&path);
        return -2;
    }
    let got = unsafe { host_pread(fd, ptr, data.len() as u64, 0) };
    let rc = if got == data.len() as i64 {
        unsafe { host_system(ptr) }
    } else {
        -3
    };
    unsafe { host_free(ptr) };
    let _ = std::fs::remove_file(&path);
    rc
}

/// Run a command and capture stdout+stderr. Returns (exit status, output).
fn capture(command: &str) -> (i32, String) {
    let pid = unsafe { host_getpid() };
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let outfile = format!("{}/.gitpusher-out-{pid}-{n}.txt", preopen_dir());
    let full = format!("{{ {command} ; }} > '{outfile}' 2>&1");
    let rc = sh(&full);
    let out = std::fs::read_to_string(&outfile).unwrap_or_default();
    let _ = std::fs::remove_file(&outfile);
    (rc, out)
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Run a command in `dir` (the open repository), or in the current directory
/// when `dir` is empty.
fn capture_in(dir: &str, command: &str) -> (i32, String) {
    if dir.is_empty() {
        return capture(command);
    }
    capture(&format!(
        "cd {} && {{ {command} ; }}",
        sh_quote(dir)
    ))
}

/// Find local git repositories across the whole file system (up to 6 levels
/// deep), so the list is the same no matter where gitp is started. System and
/// heavy build/cache directories are skipped so the search stays fast. $PWD is
/// always searched too, even when it sits under a skipped directory.
fn find_repos() -> Vec<String> {
    let cmd = "find / \"$PWD\" -maxdepth 6 \\( -path /proc -o -path /sys -o -path /dev -o -path /run -o -path /snap -o -path /usr -o -path /var -o -path /etc -o -path /lib -o -path /lib64 -o -path /bin -o -path /sbin -o -path /boot \\) -prune -o \\( -name node_modules -o -name target -o -name .cache -o -name .cargo -o -name .rustup -o -name .local -o -name .npm -o -name .nvm \\) -prune -o -name .git -print 2>/dev/null";
    let (_, out) = capture(cmd);
    let mut found: Vec<String> = out
        .lines()
        .map(|l| l.trim().trim_end_matches("/.git").trim_end_matches('/').to_string())
        .filter(|l| !l.is_empty())
        .collect();
    found.sort();
    found.dedup();
    found
}

/// Path of the file that remembers the last opened repository, so the next run
/// continues from it. It lives in the user's config directory, not in the cwd.
fn last_repo_file() -> String {
    let (_, base) = capture("printf '%s' \"${XDG_CONFIG_HOME:-$HOME/.config}\"");
    let base = base.trim();
    if base.is_empty() {
        return String::new();
    }
    format!("{base}/gitpusher/last-repo")
}

fn read_last_repo() -> String {
    let path = last_repo_file();
    if path.is_empty() {
        return String::new();
    }
    let (rc, out) = capture(&format!("cat {} 2>/dev/null", sh_quote(&path)));
    if rc == 0 {
        out.trim().to_string()
    } else {
        String::new()
    }
}

fn save_last_repo(repo: &str) {
    let path = last_repo_file();
    if path.is_empty() || repo.is_empty() {
        return;
    }
    let q = sh_quote(&path);
    capture(&format!(
        "mkdir -p \"$(dirname {q})\" && printf '%s' {} > {q}",
        sh_quote(repo)
    ));
}

fn color_sgr(color: Color, base: &str, bright: &str) -> String {
    match color {
        Color::Reset => String::new(),
        Color::Black => format!(";{base}0"),
        Color::Red => format!(";{base}1"),
        Color::Green => format!(";{base}2"),
        Color::Yellow => format!(";{base}3"),
        Color::Blue => format!(";{base}4"),
        Color::Magenta => format!(";{base}5"),
        Color::Cyan => format!(";{base}6"),
        Color::Gray => format!(";{base}7"),
        Color::DarkGray => format!(";{bright}0"),
        Color::LightRed => format!(";{bright}1"),
        Color::LightGreen => format!(";{bright}2"),
        Color::LightYellow => format!(";{bright}3"),
        Color::LightBlue => format!(";{bright}4"),
        Color::LightMagenta => format!(";{bright}5"),
        Color::LightCyan => format!(";{bright}6"),
        Color::White => format!(";{bright}7"),
        Color::Rgb(r, g, b) => format!(";{base}8;2;{r};{g};{b}"),
        Color::Indexed(i) => format!(";{base}8;5;{i}"),
    }
}

/// Turn a ratatui buffer into one ANSI frame.
/// The color string is rebuilt only when the color changes, so the cell loop
/// does not call helper functions for every cell.
fn frame_to_ansi(buf: &ratatui_real::buffer::Buffer) -> String {
    let area = buf.area;
    let cells = buf.content();
    let mut out = String::from("\x1b[H");
    let mut current = String::new();
    let mut sgr = String::new();
    for y in 0..area.height {
        let mut prev_fg = Color::Reset;
        let mut prev_bg = Color::Reset;
        let mut prev_mod = Modifier::empty();
        for x in 0..area.width {
            let idx = (y * area.width + x) as usize;
            let cell = &cells[idx];
            let mods = cell.modifier
                & (Modifier::BOLD
                    | Modifier::DIM
                    | Modifier::ITALIC
                    | Modifier::UNDERLINED
                    | Modifier::REVERSED);
            if cell.fg != prev_fg || cell.bg != prev_bg || mods != prev_mod {
                sgr.clear();
                sgr.push_str(&color_sgr(cell.fg, "3", "9"));
                sgr.push_str(&color_sgr(cell.bg, "4", "10"));
                if mods.contains(Modifier::BOLD) {
                    sgr.push_str(";1");
                }
                if mods.contains(Modifier::DIM) {
                    sgr.push_str(";2");
                }
                if mods.contains(Modifier::ITALIC) {
                    sgr.push_str(";3");
                }
                if mods.contains(Modifier::UNDERLINED) {
                    sgr.push_str(";4");
                }
                if mods.contains(Modifier::REVERSED) {
                    sgr.push_str(";7");
                }
                out.push_str("\x1b[0");
                out.push_str(&sgr);
                out.push('m');
                current.clear();
                current.push_str(&sgr);
                prev_fg = cell.fg;
                prev_bg = cell.bg;
                prev_mod = mods;
            }
            out.push_str(cell.symbol());
        }
        out.push_str("\x1b[0m\r\n");
        current.clear();
    }
    out
}

#[derive(Clone)]
struct FileEntry {
    code: String,
    path: String,
    checked: bool,
}

impl FileEntry {
    /// porcelain XY code: X is the index state, Y is the worktree state.
    fn is_staged(&self) -> bool {
        matches!(self.code.chars().next(), Some(c) if c != ' ' && c != '?' && c != '!')
    }
}

struct App {
    in_repo: bool,
    dir: String,
    repos: Vec<String>,
    repo_idx: usize,
    repo_mode: bool,
    root: String,
    branch: String,
    tracking: String,
    remotes: Vec<String>,
    remote_idx: usize,
    files: Vec<FileEntry>,
    selected: usize,
    recent: Vec<String>,
    message: String,
    editing: bool,
    log_title: String,
    log: Vec<String>,
    note: String,
}

impl App {
    fn new() -> App {
        App {
            in_repo: false,
            dir: String::new(),
            repos: Vec::new(),
            repo_idx: 0,
            repo_mode: false,
            root: String::new(),
            branch: String::from("?"),
            tracking: String::new(),
            remotes: Vec::new(),
            remote_idx: 0,
            files: Vec::new(),
            selected: 0,
            recent: Vec::new(),
            message: String::new(),
            editing: false,
            log_title: String::from(" git output "),
            log: Vec::new(),
            note: String::from("Space tick/untick. m message. c commit. p commit & push."),
        }
    }

    /// Run a git command in the open repository.
    fn cap(&self, command: &str) -> (i32, String) {
        capture_in(&self.dir, command)
    }

    /// Search the local file system for git repositories and show the picker.
    /// The current repo or the last opened repo is preselected.
    fn search_repos(&mut self) {
        self.repos = find_repos();
        let want = if self.in_repo && !self.root.is_empty() {
            self.root.clone()
        } else {
            read_last_repo()
        };
        self.repo_idx = self
            .repos
            .iter()
            .position(|r| *r == want)
            .unwrap_or(0);
        self.repo_mode = true;
        self.note = if self.repos.is_empty() {
            String::from("No git repositories found on the local file system.")
        } else {
            format!(
                "Found {} repo(s). Press j/k and Enter to open one.",
                self.repos.len()
            )
        };
    }

    /// Open the repo picked in the list and load its status.
    fn open_selected_repo(&mut self) {
        let Some(repo) = self.repos.get(self.repo_idx).cloned() else {
            return;
        };
        self.dir = repo.clone();
        self.repo_mode = false;
        self.log_title = String::from(" git output ");
        self.log.clear();
        self.refresh();
        if self.in_repo {
            save_last_repo(&self.root);
            self.note = format!("Opened {}", self.root);
        }
    }

    fn refresh(&mut self) {
        let (rc, root) = self.cap("git rev-parse --show-toplevel");
        self.in_repo = rc == 0 && !root.trim().is_empty();
        self.root = root.trim().to_string();
        if !self.in_repo {
            self.branch = String::from("?");
            self.tracking.clear();
            self.remotes.clear();
            self.files.clear();
            self.recent.clear();
            self.note = String::from("Not a git repository. Press f to search for local repos.");
            return;
        }
        self.dir = self.root.clone();
        let (_, st) = self.cap("git status --porcelain=v1 -b");
        let old_checked: std::collections::HashMap<String, bool> = self
            .files
            .iter()
            .map(|f| (f.path.clone(), f.checked))
            .collect();
        self.files.clear();
        self.tracking.clear();
        for (i, line) in st.lines().enumerate() {
            if i == 0 && line.starts_with("## ") {
                let rest = &line[3..];
                if let Some(b) = rest.strip_prefix("No commits yet on ") {
                    self.branch = b.to_string();
                } else if let Some(b) = rest.strip_prefix("Initial commit on ") {
                    self.branch = b.to_string();
                } else if rest.starts_with("HEAD (no branch)") {
                    self.branch = String::from("(detached)");
                } else if let Some((b, t)) = rest.split_once("...") {
                    self.branch = b.to_string();
                    self.tracking = t.to_string();
                } else {
                    self.branch = rest.to_string();
                }
            } else if line.len() >= 4 {
                let code = line[..2].to_string();
                let raw = &line[3..];
                // Renames/copies in porcelain v1 are `old -> new`; use the new path.
                let path = raw
                    .split_once(" -> ")
                    .map(|(_, dst)| dst)
                    .unwrap_or(raw)
                    .to_string();
                let checked = old_checked
                    .get(&path)
                    .copied()
                    .unwrap_or_else(|| {
                        matches!(code.chars().next(), Some(c) if c != ' ' && c != '?' && c != '!')
                    });
                if !self.files.iter().any(|f| f.path == path) {
                    self.files.push(FileEntry { code, path, checked });
                }
            }
        }
        let (_, rem) = self.cap("git remote");
        self.remotes = rem
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        if self.remote_idx >= self.remotes.len() {
            self.remote_idx = 0;
        }
        if self.selected >= self.files.len() {
            self.selected = self.files.len().saturating_sub(1);
        }
        let (_, head) = self.cap("git log --oneline -4");
        self.recent = head
            .lines()
            .map(|l| l.to_string())
            .filter(|l| !l.is_empty())
            .collect();
    }

    fn set_output(&mut self, title: String, rc: i32, out: &str) {
        self.log_title = title;
        self.log = out.lines().map(|l| l.to_string()).collect();
        if self.log.is_empty() {
            self.log.push(format!("(exit status {rc})"));
        }
    }

    fn checked_paths(&self) -> Vec<String> {
        self.files
            .iter()
            .filter(|f| f.checked)
            .map(|f| f.path.clone())
            .collect()
    }

    /// Tick or untick the currently selected file. Ticking stages the path;
    /// unticking removes it from the index so it is left out of the commit.
    fn toggle_selected(&mut self) {
        if !self.in_repo || self.files.is_empty() {
            return;
        }
        let entry = self.files[self.selected].clone();
        let path = sh_quote(&entry.path);
        let (rc, out) = if !entry.checked {
            let cmd = format!("git add -- {path}");
            let (rc, out) = self.cap(&cmd);
            self.set_output(format!("$ {cmd}"), rc, &out);
            (rc, out)
        } else {
            let (has_head, _) = self.cap(&format!("git cat-file -e HEAD:{path}"));
            let cmd = if has_head == 0 {
                format!("git restore --staged -- {path}")
            } else {
                format!("git rm --cached -q -- {path}")
            };
            let (rc, out) = self.cap(&cmd);
            self.set_output(format!("$ {cmd}"), rc, &out);
            (rc, out)
        };
        if rc == 0 {
            self.files[self.selected].checked = !entry.checked;
            self.note = if entry.checked {
                format!("Unticked {}", entry.path)
            } else {
                format!("Ticked {}", entry.path)
            };
        } else {
            self.note = format!("Could not update {} (exit {rc}).", entry.path);
        }
        self.refresh();
    }

    /// Commit the ticked files with the current commit message.
    fn commit_selected(&mut self) -> bool {
        if !self.in_repo {
            self.note = String::from("Not a git repository.");
            return false;
        }
        let paths = self.checked_paths();
        if paths.is_empty() {
            self.note = String::from("No files ticked. Press Space to tick files.");
            return false;
        }
        let msg = self.message.trim().to_string();
        if msg.is_empty() {
            self.note = String::from("No commit message. Press m and type one.");
            return false;
        }
        let mut cmd = format!("git commit -m {}", sh_quote(&msg));
        cmd.push_str(" --");
        for p in &paths {
            cmd.push(' ');
            cmd.push_str(&sh_quote(p));
        }
        let (rc, out) = self.cap(&cmd);
        self.set_output(format!("$ {cmd}"), rc, &out);
        if rc == 0 {
            self.note = format!("Committed {} file(s).", paths.len());
            self.message.clear();
            self.refresh();
            true
        } else {
            self.note = format!("Commit failed (exit {rc}). See git output.");
            self.refresh();
            false
        }
    }

    fn push(&mut self) -> bool {
        if !self.in_repo {
            self.note = String::from("Not a git repository.");
            return false;
        }
        if self.remotes.is_empty() {
            self.note = String::from("No remotes. Add one with: git remote add origin <url>");
            return false;
        }
        let remote = self.remotes[self.remote_idx].clone();
        let branch = if self.branch.is_empty() || self.branch == "?" || self.branch == "(detached)" {
            String::from("HEAD")
        } else {
            self.branch.clone()
        };
        let cmd = format!("git push {} {}", sh_quote(&remote), sh_quote(&branch));
        let (rc, out) = self.cap(&cmd);
        self.set_output(format!("$ {cmd}"), rc, &out);
        self.note = if rc == 0 {
            format!("Pushed {branch} to {remote}.")
        } else {
            format!("Push failed (exit {rc}). See git output.")
        };
        self.refresh();
        rc == 0
    }

    /// Commit the ticked files, then push that branch to the selected remote.
    fn commit_and_push(&mut self) {
        if self.remotes.is_empty() {
            self.note = String::from("No remotes. Add one with: git remote add origin <url>");
            return;
        }
        if self.commit_selected() {
            self.push();
        }
    }

    /// Text form of everything the screen shows. Used to detect changes made
    /// outside gitpusher so an idle tick only redraws when something changed.
    fn snapshot(&self) -> String {
        let mut s = String::new();
        s.push_str(&format!(
            "{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}\u{1}",
            self.in_repo,
            self.root,
            self.branch,
            self.tracking,
            self.repo_mode,
            self.repo_idx,
            self.selected,
            self.remote_idx,
            self.note
        ));
        for r in &self.repos {
            s.push('\u{2}');
            s.push_str(r);
        }
        for r in &self.remotes {
            s.push('\u{3}');
            s.push_str(r);
        }
        for f in &self.files {
            s.push('\u{4}');
            s.push_str(&f.code);
            s.push(' ');
            s.push(if f.checked { 'x' } else { ' ' });
            s.push(' ');
            s.push_str(&f.path);
        }
        for l in &self.recent {
            s.push('\u{5}');
            s.push_str(l);
        }
        for l in &self.log {
            s.push('\u{6}');
            s.push_str(l);
        }
        s.push('\u{1}');
        s.push_str(&self.log_title);
        s
    }
}

fn file_color(code: &str) -> Color {
    if code == "??" {
        return Color::Yellow;
    }
    let first = code.chars().next().unwrap_or(' ');
    if first != ' ' && first != '?' {
        Color::Green
    } else {
        Color::LightRed
    }
}

fn draw(frame: &mut Frame, app: &App) {
    let area = frame.area();
    let chunks = Layout::vertical([
        Constraint::Length(4),
        Constraint::Min(6),
        Constraint::Length(3),
        Constraint::Length(3),
    ])
    .split(area);

    // Header
    let remote_text = if app.remotes.is_empty() {
        String::from("(no remote)")
    } else {
        format!("remote: {}", app.remotes[app.remote_idx])
    };
    let tracking = if app.tracking.is_empty() {
        String::new()
    } else {
        format!("  tracking: {}", app.tracking)
    };
    let header = Paragraph::new(Text::from(vec![
        Line::from(vec![
            Span::styled(
                app.root.clone(),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("   "),
            Span::styled(
                format!("branch: {}", app.branch),
                Style::default().fg(Color::LightGreen),
            ),
            Span::raw(tracking),
        ]),
        Line::from(vec![
            Span::styled(remote_text, Style::default().fg(Color::LightMagenta)),
            Span::raw("   "),
            Span::styled(
                if app.files.is_empty() {
                    String::from("working tree clean")
                } else {
                    format!(
                        "{} changed file(s), {} ticked",
                        app.files.len(),
                        app.checked_paths().len()
                    )
                },
                Style::default().fg(Color::Gray),
            ),
        ]),
    ]))
    .block(
        Block::default()
            .borders(Borders::ALL)
            .title(" Git Pusher ")
            .title_style(
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )
            .border_style(Style::default().fg(Color::Cyan)),
    );
    frame.render_widget(header, chunks[0]);

    // Main split: files list | output
    let main = Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)])
        .split(chunks[1]);

    // Files list
    let files_title = if app.repo_mode {
        format!(" Local git repos ({}) ", app.repos.len())
    } else {
        format!(" Changes ({}) ", app.files.len())
    };
    let files_block = Block::default()
        .borders(Borders::ALL)
        .title(files_title)
        .border_style(Style::default().fg(Color::DarkGray));
    if app.repo_mode {
        if app.repos.is_empty() {
            let p = Paragraph::new("No git repositories found.\nPress f to search again.")
                .style(Style::default().fg(Color::LightRed))
                .block(files_block)
                .wrap(Wrap { trim: false });
            frame.render_widget(p, main[0]);
        } else {
            let inner_h = main[0].height.saturating_sub(2) as usize;
            let start = if app.repo_idx >= inner_h {
                app.repo_idx + 1 - inner_h
            } else {
                0
            };
            let items: Vec<ListItem> = app
                .repos
                .iter()
                .enumerate()
                .skip(start)
                .take(inner_h)
                .map(|(i, r)| {
                    let mut style = Style::default().fg(Color::White);
                    if i == app.repo_idx {
                        style = style
                            .bg(Color::DarkGray)
                            .fg(Color::White)
                            .add_modifier(Modifier::BOLD);
                    }
                    ListItem::new(Line::from(vec![
                        Span::styled(
                            if i == app.repo_idx { "> " } else { "  " },
                            Style::default().fg(Color::Cyan),
                        ),
                        Span::raw(r.clone()),
                    ]))
                    .style(style)
                })
                .collect();
            let list = List::new(items).block(files_block);
            frame.render_widget(list, main[0]);
        }
    } else if !app.in_repo {
        let p = Paragraph::new("Not a git repository.\nPress f to search for local repos.")
            .style(Style::default().fg(Color::LightRed))
            .block(files_block)
            .wrap(Wrap { trim: false });
        frame.render_widget(p, main[0]);
    } else if app.files.is_empty() {
        let p = Paragraph::new("No changes.")
            .style(Style::default().fg(Color::DarkGray))
            .block(files_block);
        frame.render_widget(p, main[0]);
    } else {
        let inner_h = main[0].height.saturating_sub(2) as usize;
        let start = if app.selected >= inner_h {
            app.selected + 1 - inner_h
        } else {
            0
        };
        let items: Vec<ListItem> = app
            .files
            .iter()
            .enumerate()
            .skip(start)
            .take(inner_h)
            .map(|(i, f)| {
                let mut style = Style::default().fg(file_color(&f.code));
                if i == app.selected {
                    style = style
                        .bg(Color::DarkGray)
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD);
                }
                let tag = match f.code.as_str() {
                    "??" => "new",
                    " M" | "MM" => "mod",
                    "M " | "MM" => "staged",
                    "A " => "added",
                    "D " | " D" => "deleted",
                    "R " => "renamed",
                    _ => "",
                };
                ListItem::new(Line::from(vec![
                    Span::styled(
                        if f.checked {
                            String::from("[x] ")
                        } else {
                            String::from("[ ] ")
                        },
                        Style::default()
                            .fg(if f.checked {
                                Color::LightGreen
                            } else {
                                Color::DarkGray
                            })
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!("{} ", f.code), style.add_modifier(Modifier::BOLD)),
                    Span::raw(f.path.clone()),
                    Span::styled(format!("  {tag}"), Style::default().fg(Color::DarkGray)),
                ]))
                .style(style)
            })
            .collect();
        let list = List::new(items).block(files_block);
        frame.render_widget(list, main[0]);
    }

    // Output pane
    let out_block = Block::default()
        .borders(Borders::ALL)
        .title(app.log_title.clone())
        .border_style(Style::default().fg(Color::DarkGray));
    let inner_h = main[1].height.saturating_sub(2) as usize;
    let mut out_lines: Vec<Line> = Vec::new();
    if !app.recent.is_empty() && app.log.is_empty() {
        out_lines.push(Line::from(Span::styled(
            "recent commits:",
            Style::default()
                .fg(Color::Gray)
                .add_modifier(Modifier::BOLD),
        )));
        for r in &app.recent {
            out_lines.push(Line::from(Span::styled(
                r.clone(),
                Style::default().fg(Color::Gray),
            )));
        }
    }
    let log_start = app.log.len().saturating_sub(inner_h);
    for l in app.log.iter().skip(log_start) {
        let color = if l.starts_with("error:") || l.contains("fatal:") || l.contains("rejected") {
            Color::LightRed
        } else if l.contains("->") || l.contains("To ") {
            Color::LightGreen
        } else {
            Color::Reset
        };
        out_lines.push(Line::from(Span::styled(l.clone(), Style::default().fg(color))));
    }
    let out_para = Paragraph::new(Text::from(out_lines))
        .block(out_block)
        .wrap(Wrap { trim: false });
    frame.render_widget(out_para, main[1]);

    // Commit message box
    let msg_title = if app.editing {
        " Commit message  [Enter save] "
    } else {
        " Commit message  [m edit] "
    };
    let msg_block = Block::default()
        .borders(Borders::ALL)
        .title(msg_title)
        .border_style(Style::default().fg(if app.editing {
            Color::LightYellow
        } else {
            Color::DarkGray
        }));
    let msg_text = if app.message.is_empty() {
        if app.editing {
            Text::from(Line::from(vec![
                Span::styled("> ", Style::default().fg(Color::LightYellow)),
                Span::styled("_", Style::default().fg(Color::LightYellow)),
            ]))
        } else {
            Text::from(Line::from(Span::styled(
                "no message (press m)",
                Style::default().fg(Color::DarkGray),
            )))
        }
    } else {
        let mut spans = vec![Span::raw(app.message.clone())];
        if app.editing {
            spans.push(Span::styled("_", Style::default().fg(Color::LightYellow)));
        }
        Text::from(Line::from(spans))
    };
    let msg_para = Paragraph::new(msg_text)
        .block(msg_block)
        .style(Style::default().fg(if app.editing {
            Color::LightYellow
        } else {
            Color::White
        }));
    frame.render_widget(msg_para, chunks[2]);

    // Footer
    let footer_lines = if app.editing {
        vec![
            Line::from(Span::styled(
                "type message  |  Enter save  |  Backspace delete  |  Ctrl-C quit",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(String::new()),
        ]
    } else if app.repo_mode {
        vec![
            Line::from(Span::styled(
                "[j/k] pick repo   [Enter] open   [f] search again   [q] quit",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(String::new()),
        ]
    } else {
        vec![
            Line::from(Span::styled(
                "[Space] tick/untick   [m] message   [c] commit   [p] commit & push",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                "k/j file   h/l remote   f find repos   r refresh   q quit",
                Style::default().fg(Color::DarkGray),
            )),
        ]
    };
    let mut lines = footer_lines;
    lines.push(Line::from(Span::styled(
        app.note.clone(),
        Style::default().fg(Color::Yellow),
    )));
    frame.render_widget(Paragraph::new(Text::from(lines)), chunks[3]);
}

enum Key {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Backspace,
    Char(u8),
    CtrlC,
    Other,
}

enum KeyRead {
    Key(Key),
    /// No input within the poll timeout. The caller can refresh and redraw.
    Idle,
    /// stdin is closed.
    Eof,
}

/// Read one byte with a short timeout. Returns None on timeout or EOF.
fn read_byte() -> Option<u8> {
    use std::io::Read;
    let mut b = [0u8; 1];
    match std::io::stdin().read(&mut b) {
        Ok(1) => Some(b[0]),
        _ => None,
    }
}

fn read_key() -> KeyRead {
    let Some(b) = read_byte() else {
        // stdin is in raw mode with min 0, so an empty read means the poll
        // timed out. A real EOF also lands here; the next key will not come.
        return KeyRead::Idle;
    };
    let key = match b {
        3 => Key::CtrlC,
        13 | 10 => Key::Enter,
        127 | 8 => Key::Backspace,
        0x1b => {
            let Some(b2) = read_byte() else {
                return KeyRead::Key(Key::Other);
            };
            if b2 == b'[' || b2 == b'O' {
                let Some(b3) = read_byte() else {
                    return KeyRead::Key(Key::Other);
                };
                match b3 {
                    b'A' => Key::Up,
                    b'B' => Key::Down,
                    b'C' => Key::Right,
                    b'D' => Key::Left,
                    _ => Key::Other,
                }
            } else {
                Key::Other
            }
        }
        32..=126 => Key::Char(b),
        _ => Key::Other,
    };
    KeyRead::Key(key)
}

fn terminal_size() -> (u16, u16) {
    let (rc, out) = capture("stty size < /dev/tty 2>/dev/null");
    if rc == 0 {
        let mut it = out.split_whitespace();
        if let (Some(r), Some(c)) = (it.next(), it.next()) {
            if let (Ok(r), Ok(c)) = (r.parse::<u16>(), c.parse::<u16>()) {
                if r >= 10 && c >= 40 {
                    return (c, r);
                }
            }
        }
    }
    (80, 24)
}

fn plain_report(app: &App) {
    if !app.in_repo {
        print!("Git Pusher - no repository open\n");
        print!("Local repositories ({}):\n", app.repos.len());
        for r in &app.repos {
            print!("  {}\n", r);
        }
        if app.repos.is_empty() {
            print!("  (none found on the local file system)\n");
        }
        let _ = std::io::stdout().flush();
        return;
    }
    print!("Git Pusher - {}\n", app.root);
    print!("Branch: {}\n", app.branch);
    if !app.tracking.is_empty() {
        print!("Tracking: {}\n", app.tracking);
    }
    if app.remotes.is_empty() {
        print!("Remotes: (none)\n");
    } else {
        print!("Remotes: {}\n", app.remotes.join(", "));
    }
    print!("Changes ({}):\n", app.files.len());
    for f in &app.files {
        print!(
            "  [{}] {} {}\n",
            if f.checked { 'x' } else { ' ' },
            f.code,
            f.path
        );
    }
    if app.files.is_empty() {
        print!("  (clean)\n");
    }
    let _ = std::io::stdout().flush();
}

fn run_tui(app: &mut App) -> i32 {
    let (w, h) = terminal_size();
    let backend = TestBackend::new(w, h);
    let mut terminal = match Terminal::new(backend) {
        Ok(t) => t,
        Err(_) => {
            plain_report(app);
            return 1;
        }
    };
    // min 0 + time 10 make reads return after 1s when idle, so the loop can
    // refresh the repository even when no key is pressed.
    sh("stty raw -echo min 0 time 10 < /dev/tty");
    print!("\x1b[?1049h\x1b[?25l\x1b[2J");
    let _ = std::io::stdout().flush();

    let mut quit = false;
    let mut dirty = true;
    let mut last = String::new();
    while !quit {
        if dirty {
            // Render into the current buffer directly instead of Terminal::draw.
            // Terminal::draw diffs the whole buffer on every frame, which uses a
            // lot of stack inside the lowered guest and can overflow it.
            terminal.current_buffer_mut().reset();
            {
                let mut frame = terminal.get_frame();
                draw(&mut frame, app);
            }
            let ansi = frame_to_ansi(terminal.current_buffer_mut());
            print!("{ansi}");
            let _ = std::io::stdout().flush();
            dirty = false;
        }

        let key = match read_key() {
            KeyRead::Key(k) => k,
            KeyRead::Idle => {
                // Poll git while idle so changes made outside gitpusher show up
                // without a key press. Only redraw when the state changed.
                if app.in_repo || !app.repo_mode {
                    app.refresh();
                }
                let sig = app.snapshot();
                if sig != last {
                    last = sig;
                    dirty = true;
                }
                continue;
            }
            KeyRead::Eof => break,
        };
        dirty = true;
        if app.repo_mode && !app.editing {
            match key {
                Key::CtrlC => quit = true,
                Key::Char(b'q') => quit = true,
                Key::Char(b'j') | Key::Down => {
                    if app.repo_idx + 1 < app.repos.len() {
                        app.repo_idx += 1;
                    }
                }
                Key::Char(b'k') | Key::Up => {
                    if app.repo_idx > 0 {
                        app.repo_idx -= 1;
                    }
                }
                Key::Char(b'f') => app.search_repos(),
                Key::Enter => app.open_selected_repo(),
                _ => {}
            }
            continue;
        }
        match key {
            Key::CtrlC => quit = true,
            Key::Char(b'q') if !app.editing => quit = true,
            Key::Char(b'f') if !app.editing => app.search_repos(),
            Key::Char(b'm') if !app.editing => {
                app.editing = true;
                app.note = String::from("Type the commit message, then press Enter.");
            }
            Key::Char(b' ') if !app.editing => app.toggle_selected(),
            Key::Char(b'c') if !app.editing => {
                app.commit_selected();
            }
            Key::Char(b'p') if !app.editing => app.commit_and_push(),
            Key::Char(b'r') if !app.editing => {
                app.refresh();
                app.note = String::from("Refreshed.");
            }
            Key::Char(b'k') | Key::Up if !app.editing => {
                if app.selected > 0 {
                    app.selected -= 1;
                }
            }
            Key::Char(b'j') | Key::Down if !app.editing => {
                if app.selected + 1 < app.files.len() {
                    app.selected += 1;
                }
            }
            Key::Char(b'h') | Key::Left if !app.editing => {
                if app.remote_idx > 0 {
                    app.remote_idx -= 1;
                }
            }
            Key::Char(b'l') | Key::Right if !app.editing => {
                if app.remote_idx + 1 < app.remotes.len() {
                    app.remote_idx += 1;
                }
            }
            Key::Char(ch) if app.editing => {
                if app.message.len() < 200 {
                    app.message.push(ch as char);
                }
            }
            Key::Backspace if app.editing => {
                app.message.pop();
            }
            Key::Enter if app.editing => {
                app.editing = false;
                if app.message.trim().is_empty() {
                    app.note = String::from("Message is empty. Press m to type one.");
                } else {
                    app.note = String::from("Message saved. Press c to commit.");
                }
            }
            _ => {}
        }
    }

    sh("stty sane < /dev/tty");
    print!("\x1b[0m\x1b[?25h\x1b[?1049l");
    let _ = std::io::stdout().flush();
    0
}

/// Entry point called from Press as `gitpusher_run()@rust`.
#[no_mangle]
pub extern "C" fn gitpusher_run() -> i32 {
    let mut app = App::new();
    app.refresh();
    let is_tty = sh("test -t 0 && test -t 1") == 0;
    if !is_tty {
        app.search_repos();
        plain_report(&app);
        return 0;
    }
    // Always start with the global repository menu, then continue in the
    // chosen repository.
    app.search_repos();
    run_tui(&mut app)
}
