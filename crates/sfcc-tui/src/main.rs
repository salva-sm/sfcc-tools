//! Reads the state the other tools write, and runs them for anything that acts.

mod actions;

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use actions::{Action, SHOWN};
use anyhow::Result;
use ratatui::Frame;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Cell, Paragraph, Row, Table, TableState};
use sfcc_core::activity::{self, Role};
use sfcc_core::daemon;
use sfcc_core::ods::{self, Operation};
use sfcc_core::pipeline;
use sfcc_core::state::{self, errors, now_seconds, sandbox, sessions, upload};

const REFRESH: Duration = Duration::from_secs(1);
const ACTIVITY_LINES: usize = 200;
const PROBE: Duration = Duration::from_millis(50);
const STREAM_LINES: usize = 2000;
const NOTICE_SECONDS: i64 = 8;
/// Columns the left/right arrows move the panel by.
const HSTEP: isize = 8;
/// The DevTools port the watcher reloads through (its `--reload` default) and the browser opens on.
const DEVTOOLS_PORT: u16 = 9222;
/// Where a sandbox-log record's body starts, past `sfcc-upload`'s `[stamp] label`
/// column (its `tail.rs` PREFIX_WIDTH); continuation lines are blank up to here.
const LOG_BODY_AT: usize = 24;
/// The cleaned log's two fixed columns, `[LEVEL]` then `[controller]`, so the
/// message always starts at the same place.
const LEVEL_WIDTH: usize = 7;
const CONTROLLER_WIDTH: usize = 20;

struct Watcher {
    identity: String,
    status: upload::Status,
    heartbeat: Option<i64>,
    process: bool,
    /// `zzzz-001`, when the watcher's host is an on-demand sandbox.
    label: Option<String>,
    /// What `sfcc-upload sandbox` last recorded about it.
    sandbox: Option<sandbox::Status>,
}

impl Watcher {
    fn running(&self) -> bool {
        self.heartbeat
            .is_some_and(|age| age <= state::STALE_SECONDS)
    }

    fn stalled(&self) -> bool {
        self.process && !self.running()
    }

    /// No live process and no fresh heartbeat: the watcher is down and nothing is being uploaded.
    fn stopped(&self) -> bool {
        !self.running() && !self.stalled()
    }

    /// The watcher's probe while it runs, ODS otherwise.
    fn sandbox_down(&self) -> Option<String> {
        if self.running() {
            return self.status.down.clone();
        }
        let ods = self.sandbox.as_ref().filter(|it| it.is_known())?;
        (ods.state != "started").then(|| format!("ODS says {}", ods.state))
    }

    fn state(&self) -> (String, Color) {
        let down = self.sandbox_down().is_some();
        let (state, colour) = match (self.running(), self.status.state) {
            _ if self.stalled() => ("stalled", Color::Red),
            (true, _) if down => ("waiting", Color::Red),
            // Red, not grey: a stopped watcher means saves are silently not reaching the sandbox.
            (false, _) => ("stopped", Color::Red),
            (true, upload::State::Synced) => ("synced", Color::Green),
            (true, upload::State::Uploading) => ("uploading", Color::Yellow),
            (true, upload::State::Failed) => ("failed", Color::Red),
            (true, upload::State::Held) => ("held", Color::Magenta),
            (true, upload::State::Stopped) => ("stopped", Color::Red),
        };
        match down {
            true => (format!("{state} (SB down)"), Color::Red),
            false => (state.to_string(), colour),
        }
    }

    fn errors_watched(&self) -> bool {
        daemon::running(&errors::daemon(&self.identity)).is_some()
    }

    /// What `S` does to its sandbox, from the state ODS last reported.
    fn power(&self) -> Option<Operation> {
        let state = &self.sandbox.as_ref().filter(|it| it.is_known())?.state;
        [Operation::Start, Operation::Stop]
            .into_iter()
            .find(|operation| operation.allowed_in(state))
    }

    fn restartable(&self) -> bool {
        self.sandbox
            .as_ref()
            .is_some_and(|it| it.is_known() && Operation::Restart.allowed_in(&it.state))
    }

    /// Where `sfcc-upload` and `log-diff` find this checkout's dw.json.
    fn checkout(&self) -> PathBuf {
        let cartridges = Path::new(&self.status.cartridges);
        cartridges.parent().unwrap_or(cartridges).to_path_buf()
    }
}

/// A long-running command whose output the TUI shows; stopped with it.
struct Stream {
    child: Option<Child>,
    lines: Arc<Mutex<Vec<String>>>,
}

impl Stream {
    fn start(program: &str, arguments: &[String], dir: &Path) -> Stream {
        let lines = Arc::new(Mutex::new(vec![format!(
            "$ {program} {}",
            arguments.join(" ")
        )]));
        let spawned = Command::new(program)
            .args(arguments)
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let child = match spawned {
            Ok(mut child) => {
                if let Some(out) = child.stdout.take() {
                    follow(out, Arc::clone(&lines));
                }
                if let Some(err) = child.stderr.take() {
                    follow(err, Arc::clone(&lines));
                }
                Some(child)
            }
            Err(error) => {
                push_line(&lines, format!("cannot run {program}: {error}"));
                None
            }
        };
        Stream { child, lines }
    }

    fn lines(&self) -> Vec<String> {
        self.lines
            .lock()
            .map(|lines| lines.clone())
            .unwrap_or_default()
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
        }
    }
}

fn follow(source: impl Read + Send + 'static, lines: Arc<Mutex<Vec<String>>>) {
    std::thread::spawn(move || {
        for line in BufReader::new(source).lines().map_while(Result::ok) {
            push_line(&lines, strip_ansi(&line));
        }
    });
}

fn push_line(lines: &Mutex<Vec<String>>, line: String) {
    if let Ok(mut lines) = lines.lock() {
        lines.push(line);
        let excess = lines.len().saturating_sub(STREAM_LINES);
        lines.drain(..excess);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum View {
    #[default]
    Uploads,
    SandboxLog,
    SandboxStatus,
    LogDiff,
    Conflicts,
}

impl View {
    fn name(self) -> &'static str {
        match self {
            View::Uploads => "uploads",
            View::SandboxLog => "sandbox log",
            View::SandboxStatus => "sandbox status",
            View::LogDiff => "log-diff",
            View::Conflicts => "conflicts",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum Focus {
    #[default]
    Watchers,
    Panel,
}

#[derive(Default)]
struct App {
    watchers: Vec<Watcher>,
    /// With how its watcher runs: `start`ed, in a terminal or task, or not at all.
    errors: Vec<(errors::Status, Watching)>,
    /// What the last action said, until the next one or until it times out.
    notice: Option<String>,
    /// So a stale notice can clear itself.
    notice_at: i64,
    /// With whether its adapter still answers: one killed outright leaves its file behind.
    sessions: Vec<(sessions::Session, bool)>,
    selected: TableState,
    activity: Vec<String>,
    view: View,
    focus: Focus,
    /// Lines up from the bottom; 0 follows the end.
    scroll: usize,
    /// Columns right of the left edge; 0 shows the start of each line.
    hscroll: usize,
    /// Whether the panel holds more lines than it shows, as of the last frame.
    scrollable: bool,
    /// Whether any shown line runs wider than the panel, as of the last frame.
    wide: bool,
    sandbox_log: Option<Stream>,
    /// Show the sandbox log raw, rather than cut back to the record that matters.
    raw: bool,
    /// The sandbox-log line the cursor rests on, shown with its controller in full.
    log_cursor: Option<usize>,
    /// Show the cursor's line as its whole raw record, not just cleaned.
    log_reveal: bool,
    /// Whether to ask ODS at all: not for `--print`, which draws once and leaves.
    live: bool,
    /// Sandbox labels with an `sfcc-upload sandbox` run under way.
    busy: Arc<Mutex<HashSet<String>>>,
    /// When each label was last asked for, in case a run records nothing.
    asked: HashMap<String, i64>,
    /// What background runs said, for the notice line.
    reports: Arc<Mutex<Vec<String>>>,
    /// An action shown as needing its key once more before it runs.
    armed: Option<Action>,
    /// Which held file the conflicts panel points at, for overwrite or keep.
    conflict_cursor: usize,
    /// A watcher runs for the directory the TUI was opened in: quitting offers to stop it.
    cwd_watcher: bool,
    /// Quit was asked once and is waiting for the key that confirms stopping the watcher.
    quitting: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Watching {
    Detached,
    Elsewhere,
    Stopped,
}

fn watching(identity: &str) -> Watching {
    let files = errors::daemon(identity);
    match (daemon::running(&files), files.is_beating()) {
        (Some(_), _) => Watching::Detached,
        (None, true) => Watching::Elsewhere,
        (None, false) => Watching::Stopped,
    }
}

impl App {
    fn refresh(&mut self) {
        self.watchers = upload::named()
            .into_iter()
            .map(|(identity, status)| {
                let label = ods::label(&status.hostname);
                let files = upload::daemon(&identity);
                Watcher {
                    heartbeat: files.heartbeat_age(),
                    process: daemon::running(&files).is_some(),
                    sandbox: label.as_deref().and_then(sandbox::of),
                    label,
                    identity,
                    status,
                }
            })
            .collect();
        self.watchers.sort_by_key(|watcher| !watcher.running());
        self.errors = errors::named()
            .into_iter()
            .filter(|(_, status)| now_seconds() - status.at <= errors::STALE_SECONDS)
            .map(|(identity, status)| (status, watching(&identity)))
            .collect();
        // All ports at once: this is the render thread, so the stall is one PROBE, not one per port.
        let sessions = sessions::all();
        let alive: Vec<bool> = std::thread::scope(|scope| {
            let probes: Vec<_> = sessions
                .iter()
                .map(|session| {
                    let port = session.port;
                    scope.spawn(move || {
                        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
                        TcpStream::connect_timeout(&address, PROBE).is_ok()
                    })
                })
                .collect();
            probes
                .into_iter()
                .map(|probe| probe.join().unwrap_or(false))
                .collect()
        });
        self.sessions = sessions.into_iter().zip(alive).collect();
        let last = self.watchers.len().saturating_sub(1);
        match self.selected.selected() {
            Some(at) if at <= last => {}
            _ if self.watchers.is_empty() => self.selected.select(None),
            _ => self.selected.select(Some(0)),
        }
        self.activity = self
            .current()
            .map(|watcher| plain(upload::daemon(&watcher.identity).tail(ACTIVITY_LINES)))
            .unwrap_or_default();
        if self.live {
            self.ask_sandboxes();
        }
        self.clear_stale_notice();
        if let Some(said) = self.reports.lock().ok().and_then(|mut it| it.pop()) {
            self.notify(said);
        }
        let held = self.current().map_or(0, |it| it.status.held.len());
        self.conflict_cursor = self.conflict_cursor.min(held.saturating_sub(1));
    }

    /// Runs `sfcc-upload sandbox status` for each sandbox whose recorded state is old enough,
    /// in the background: it goes to Account Manager and to ODS, and the screen must not wait.
    fn ask_sandboxes(&mut self) {
        let now = now_seconds();
        let mut seen = HashSet::new();
        let mut due = Vec::new();
        for watcher in &self.watchers {
            let Some(label) = watcher.label.clone() else {
                continue;
            };
            if !seen.insert(label.clone()) {
                continue;
            }
            let stale = watcher.sandbox.as_ref().is_none_or(sandbox::Status::is_due);
            // A run that records nothing (an sfcc-upload without `sandbox`) is not retried soon.
            let wait = match watcher.sandbox {
                Some(_) => sandbox::MOVING_SECONDS,
                None => sandbox::UNKNOWN_SECONDS,
            };
            let recent = self.asked.get(&label).is_some_and(|at| now - at < wait);
            if stale && !recent {
                due.push((label, watcher.checkout()));
            }
        }
        for (label, dir) in due {
            self.asked.insert(label.clone(), now);
            self.in_background(&label, &["sandbox", "status"], dir, false);
        }
    }

    /// `sfcc-upload <arguments>` for a sandbox, one run per label at a time.
    fn in_background(&self, label: &str, arguments: &[&str], dir: PathBuf, report: bool) {
        let Ok(mut busy) = self.busy.lock() else {
            return;
        };
        if !busy.insert(label.to_string()) {
            return;
        }
        let mut arguments = owned(arguments);
        arguments.extend(owned(&["--color", "never"]));
        let (busy, reports, label) = (
            Arc::clone(&self.busy),
            Arc::clone(&self.reports),
            label.to_string(),
        );
        std::thread::spawn(move || {
            let said = last_line("sfcc-upload", &arguments, &dir);
            if let Ok(mut busy) = busy.lock() {
                busy.remove(&label);
            }
            if report && let Ok(mut reports) = reports.lock() {
                reports.push(said);
            }
        });
    }

    fn is_busy(&self, label: &str) -> bool {
        self.busy.lock().is_ok_and(|busy| busy.contains(label))
    }

    /// Say something, stamped, so it clears once it is stale.
    fn notify(&mut self, text: String) {
        self.notice = Some(text);
        self.notice_at = now_seconds();
    }

    /// Asked to quit: with a watcher for this directory, arm the confirmation and stay; otherwise
    /// leave at once. Returns whether to leave now.
    fn request_quit(&mut self) -> bool {
        if !self.cwd_watcher {
            return true;
        }
        self.quitting = true;
        self.notify("stop the watcher and quit? press q again; any other key stays".to_string());
        false
    }

    /// Drop a notice once it has had its say, so "starting…" does not outlive the
    /// sandbox it announced. An armed action goes with it: its prompt is gone.
    fn clear_stale_notice(&mut self) {
        if self.notice.is_some() && now_seconds() - self.notice_at > NOTICE_SECONDS {
            self.notice = None;
            self.armed = None;
        }
    }

    /// What the action does for the selected row, or `None` when it does nothing there.
    fn label(&self, action: Action) -> Option<String> {
        let watcher = self.current();
        let selected = watcher.is_some();
        if home(action).is_some_and(|view| view != self.view) {
            return None;
        }
        // The sandbox's keys wait for a run in progress.
        let sandbox_idle = watcher
            .and_then(|it| it.label.as_deref())
            .is_some_and(|label| !self.is_busy(label));
        let text = |on: bool, what: &str| on.then(|| what.to_string());
        match action {
            // Tab is the one way between the menu and the panel, so it shows whenever
            // there is a panel to step into or out of.
            Action::Focus => text(
                selected,
                match self.focus {
                    Focus::Watchers => "open panel",
                    Focus::Panel => "back",
                },
            ),
            Action::Move(_) => match self.focus {
                Focus::Watchers => text(self.arrows_choose(), "watcher"),
                Focus::Panel if self.view == View::Conflicts => {
                    text(watcher.is_some_and(|it| !it.status.held.is_empty()), "move")
                }
                Focus::Panel if self.view == View::SandboxLog && !self.raw => {
                    text(selected, "select")
                }
                Focus::Panel => text(self.scrollable, "scroll"),
            },
            Action::Page(_) => text(self.scrollable, "page"),
            Action::View(_) => match self.focus {
                Focus::Watchers => text(selected, "panel"),
                Focus::Panel => text(self.wide, "scroll ↔"),
            },
            Action::Follow => text(self.scroll > 0, "follow"),
            Action::Uploads => text(selected && self.view != View::Uploads, "uploads"),
            Action::SandboxLog => text(selected && self.view != View::SandboxLog, "sandbox log"),
            Action::SandboxStatus => text(
                watcher.is_some_and(|it| it.label.is_some()) && self.view != View::SandboxStatus,
                "sandbox status",
            ),
            Action::LogDiff => text(selected && self.view != View::LogDiff, "log-diff"),
            Action::Conflicts => {
                watcher
                    .filter(|_| selected)
                    .map(|it| match it.status.held.len() {
                        0 => "conflicts".to_string(),
                        held => format!("conflicts ({held})"),
                    })
            }
            Action::Overwrite => self
                .selected_conflict()
                .map(|conflict| format!("overwrite {}", basename(&conflict.path))),
            Action::Keep => self
                .selected_conflict()
                .map(|_| "keep sandbox copy".to_string()),
            Action::WatchErrors => watcher.map(|it| match it.errors_watched() {
                true => "stop watching errors".to_string(),
                false => "watch errors".to_string(),
            }),
            Action::Push => text(selected, "push"),
            Action::StartWatcher => {
                watcher
                    .filter(|it| !it.running())
                    .map(|it| match it.stalled() {
                        true => "restart".to_string(),
                        false => "start".to_string(),
                    })
            }
            Action::StopWatcher => watcher
                .filter(|it| it.running())
                .map(|_| "stop".to_string()),
            Action::Browser => text(selected, "browser"),
            Action::Errors => text(selected, "errors"),
            Action::RawLog => text(selected, if self.raw { "clean" } else { "raw" }),
            Action::Reveal => text(
                self.focus == Focus::Panel && !self.raw && selected,
                if self.log_reveal {
                    "hide raw"
                } else {
                    "raw line"
                },
            ),
            Action::PowerSandbox => watcher
                .filter(|_| sandbox_idle)
                .and_then(Watcher::power)
                .map(|operation| format!("{operation} sandbox")),
            Action::RestartSandbox => text(
                sandbox_idle && watcher.is_some_and(Watcher::restartable),
                "restart sandbox",
            ),
            Action::Quit => text(true, "quit"),
        }
    }

    /// Taking the sandbox down asks for its key twice: everyone on it loses it. So does a push
    /// to a sandbox known to be down.
    fn needs_confirmation(&self, action: Action) -> bool {
        match action {
            Action::Push => self.current().is_some_and(|it| it.sandbox_down().is_some()),
            // It replaces another writer's change on the sandbox: ask before clobbering it.
            Action::Overwrite => true,
            Action::RestartSandbox => true,
            Action::PowerSandbox => self
                .current()
                .and_then(Watcher::power)
                .is_some_and(|operation| operation == Operation::Stop),
            _ => false,
        }
    }

    /// Whether the action may run now; the first press of one that needs confirming arms it.
    fn confirmed(&mut self, action: Action, what: &str) -> bool {
        if !self.needs_confirmation(action) || self.armed == Some(action) {
            self.armed = None;
            return true;
        }
        self.armed = Some(action);
        let down = self.current().and_then(Watcher::sandbox_down);
        self.notify(match (action, down) {
            (Action::Push, Some(why)) => format!(
                "the sandbox is down ({why}) - {} again to push anyway, any other key cancels",
                action.keys()
            ),
            _ => format!("{} again to {what} - any other key cancels", action.keys()),
        });
        false
    }

    /// Runs the action, or returns the command that takes the terminal over.
    fn perform(&mut self, action: Action, page: isize) -> Option<&'static [&'static str]> {
        let Some(what) = self.label(action) else {
            self.armed = None;
            return None;
        };
        if !self.confirmed(action, &what) {
            return None;
        }
        match action {
            Action::Focus => {
                self.focus = match self.focus {
                    Focus::Watchers => Focus::Panel,
                    Focus::Panel => Focus::Watchers,
                };
            }
            Action::Move(step) => self.move_by(step),
            Action::Page(direction) => {
                self.focus = Focus::Panel;
                self.move_by(direction * page);
            }
            // In a panel the arrows scroll it sideways; from the menu they walk the panels.
            Action::View(step) => match self.focus {
                Focus::Panel => self.hscroll = self.hscroll.saturating_add_signed(step * HSTEP),
                Focus::Watchers => self.cycle_view(step),
            },
            Action::Follow => {
                self.scroll = 0;
                self.rest_cursor();
            }
            Action::Uploads => self.show(View::Uploads),
            Action::SandboxLog => self.show(View::SandboxLog),
            Action::SandboxStatus => self.show(View::SandboxStatus),
            Action::LogDiff => self.show(View::LogDiff),
            Action::Conflicts => self.show(View::Conflicts),
            Action::Overwrite => {
                if let Some(path) = self.selected_conflict().map(|it| it.path.clone()) {
                    self.quietly(&["sfcc-upload", "resolve", &path]);
                }
            }
            Action::Keep => {
                if let Some(path) = self.selected_conflict().map(|it| it.path.clone()) {
                    self.quietly(&["sfcc-upload", "resolve", "--keep", &path]);
                }
            }
            Action::WatchErrors => match self.current().is_some_and(Watcher::errors_watched) {
                true => self.quietly(&["log-diff", "stop"]),
                false => self.quietly(&["log-diff", "start"]),
            },
            Action::Push => return Some(&["sfcc-upload", "push"]),
            Action::StartWatcher => {
                if self.current().is_some_and(Watcher::stalled) {
                    self.quietly(&["sfcc-upload", "stop"]);
                }
                // --reload so a save reloads the storefront tab: the whole point of running the TUI.
                self.quietly(&["sfcc-upload", "start", "--reload"]);
            }
            Action::StopWatcher => self.quietly(&["sfcc-upload", "stop"]),
            Action::Browser => {
                if let Some(host) = self.current().map(|it| it.status.hostname.clone()) {
                    self.open_browser(&host);
                }
            }
            Action::Errors => return Some(&["log-diff", "list", "--pending"]),
            Action::RawLog => {
                self.raw = !self.raw;
                self.hscroll = 0;
                self.rest_cursor();
            }
            Action::Reveal => {
                let last = self.sandbox_log.as_ref().map_or(0, |log| log.lines().len());
                self.log_cursor = Some(self.log_cursor.unwrap_or(last.saturating_sub(1)));
                self.log_reveal = !self.log_reveal;
            }
            Action::PowerSandbox => {
                if let Some(operation) = self.current().and_then(Watcher::power) {
                    self.operate(operation);
                }
            }
            Action::RestartSandbox => self.operate(Operation::Restart),
            Action::Quit => {}
        }
        None
    }

    fn operate(&mut self, operation: Operation) {
        let Some(watcher) = self.current() else {
            return;
        };
        let Some(label) = watcher.label.clone() else {
            return;
        };
        let dir = watcher.checkout();
        self.notify(format!("{operation} requested for {label}…"));
        self.in_background(&label, &["sandbox", operation.name()], dir, true);
    }

    fn current(&self) -> Option<&Watcher> {
        self.watchers.get(self.selected.selected()?)
    }

    /// Whether the arrows choose a watcher: with one there is nothing to choose.
    fn arrows_choose(&self) -> bool {
        self.focus == Focus::Watchers && self.watchers.len() > 1
    }

    fn move_by(&mut self, step: isize) {
        match self.focus {
            Focus::Watchers if self.arrows_choose() => {
                let at = self.selected.selected().unwrap_or(0) as isize + step;
                let at = at.clamp(0, self.watchers.len() as isize - 1) as usize;
                if Some(at) != self.selected.selected() {
                    self.selected.select(Some(at));
                    // Their output is another checkout's.
                    self.sandbox_log = None;
                    self.view = View::Uploads;
                    self.scroll = 0;
                    self.hscroll = 0;
                    self.rest_cursor();
                }
            }
            // In the conflicts panel the arrows pick a held file rather than scroll.
            Focus::Panel if self.view == View::Conflicts => {
                let held = self.current().map_or(0, |it| it.status.held.len());
                if held > 0 {
                    let at = self.conflict_cursor as isize + step;
                    self.conflict_cursor = at.clamp(0, held as isize - 1) as usize;
                }
            }
            // In the cleaned sandbox log the arrows walk a cursor over the records.
            Focus::Panel if self.view == View::SandboxLog && !self.raw => {
                let len = self.sandbox_log.as_ref().map_or(0, |log| log.lines().len());
                if len > 0 {
                    let at = self.log_cursor.unwrap_or(len - 1) as isize + step;
                    self.log_cursor = Some(at.clamp(0, len as isize - 1) as usize);
                }
            }
            // Scrolling belongs to the panel; at the menu with one watcher nothing moves.
            Focus::Panel => self.scroll = self.scroll.saturating_add_signed(-step),
            Focus::Watchers => {}
        }
    }

    /// Stop hovering a sandbox-log line and following its raw record.
    fn rest_cursor(&mut self) {
        self.log_cursor = None;
        self.log_reveal = false;
    }

    /// Walk the panels in a fixed ring, so ←/→ reach every view the letters do.
    fn cycle_view(&mut self, step: isize) {
        const RING: [View; 5] = [
            View::Uploads,
            View::SandboxLog,
            View::LogDiff,
            View::SandboxStatus,
            View::Conflicts,
        ];
        if self.current().is_none() {
            return;
        }
        let at = RING.iter().position(|view| *view == self.view).unwrap_or(0) as isize;
        self.show(RING[(at + step).rem_euclid(RING.len() as isize) as usize]);
    }

    /// The held file the conflicts panel points at, when that panel is shown.
    fn selected_conflict(&self) -> Option<&upload::Conflict> {
        if self.view != View::Conflicts {
            return None;
        }
        self.current()?.status.held.get(self.conflict_cursor)
    }

    fn show(&mut self, view: View) {
        self.view = view;
        self.scroll = 0;
        self.hscroll = 0;
        self.conflict_cursor = 0;
        self.rest_cursor();
        let Some(watcher) = self.current() else {
            return;
        };
        let dir = watcher.checkout();
        let version = watcher.status.code_version.clone();
        let label = watcher.label.clone();
        match (view, label) {
            (View::SandboxLog, _) if self.sandbox_log.is_none() => {
                let arguments = ["logger", "--color", "never", "--code-version", &version];
                self.sandbox_log = Some(Stream::start("sfcc-upload", &owned(&arguments), &dir));
            }
            // Opening it asks ODS again, rather than showing what a minute ago said.
            (View::SandboxStatus, Some(label)) => {
                self.in_background(&label, &["sandbox", "status"], dir, false);
            }
            _ => {}
        }
    }

    /// The sandbox as ODS last reported it, one fact to a line.
    fn sandbox_lines(&self) -> Vec<String> {
        let Some(watcher) = self.current() else {
            return Vec::new();
        };
        let Some(label) = &watcher.label else {
            return vec![format!(
                "{} is not an on-demand sandbox - the Sandbox API only knows those",
                watcher.status.hostname
            )];
        };
        let mut lines = vec![
            format!("sandbox      {label}"),
            format!("host         {}", watcher.status.hostname),
        ];
        match &watcher.sandbox {
            None => lines.push("state        not asked yet".to_string()),
            Some(status) => {
                let moving = match self.is_busy(label) {
                    true => " (asking ODS…)",
                    false => "",
                };
                lines.push(format!("state        {}{moving}", status.state));
                lines.push(format!("checked      {}", ago(status.at)));
                if let Some(day) = status.eol.as_deref().and_then(|eol| eol.get(..10)) {
                    lines.push(format!("deleted by   ODS on {day}"));
                }
                if let Some(detail) = &status.detail {
                    lines.push(String::new());
                    lines.push(format!("ODS said: {detail}"));
                }
            }
        }
        lines
    }

    fn panel(&self) -> (String, Vec<String>) {
        let version = self
            .current()
            .map(|watcher| watcher.status.code_version.clone())
            .unwrap_or_default();
        match self.view {
            View::Uploads => (format!(" Uploads · {version} "), self.activity.clone()),
            View::SandboxLog => {
                // The raw lines; `draw` cleans them unless raw, so the cursor can
                // reveal one line's controller or whole record on its own.
                let mode = if self.raw { "raw" } else { "clean" };
                (
                    format!(" Sandbox log · {mode} · {version} "),
                    self.sandbox_log
                        .as_ref()
                        .map(Stream::lines)
                        .unwrap_or_default(),
                )
            }
            View::SandboxStatus => (
                format!(
                    " Sandbox · {} ",
                    self.current()
                        .and_then(|watcher| watcher.label.clone())
                        .unwrap_or_default()
                ),
                self.sandbox_lines(),
            ),
            View::LogDiff => (
                format!(" log-diff · {version} "),
                self.current()
                    .map(|watcher| plain(errors::daemon(&watcher.identity).tail(ACTIVITY_LINES)))
                    .unwrap_or_default(),
            ),
            View::Conflicts => {
                let held = self.current().map(|it| it.status.held.len()).unwrap_or(0);
                let title = match held {
                    0 => format!(" Conflicts · {version} "),
                    _ => format!(" Conflicts · {held} held · {version} "),
                };
                (title, self.conflict_lines())
            }
        }
    }

    /// One held file to a line: its path, and when the sandbox copy that holds it was written.
    fn conflict_lines(&self) -> Vec<String> {
        let Some(watcher) = self.current() else {
            return Vec::new();
        };
        let held = &watcher.status.held;
        if held.is_empty() {
            return vec![
                "no held files - everything this checkout sent is on the sandbox".to_string(),
            ];
        }
        let column = held
            .iter()
            .map(|it| it.path.len())
            .max()
            .unwrap_or(0)
            .min(60);
        held.iter()
            .enumerate()
            .map(|(at, conflict)| {
                let when = match (&conflict.reason, conflict.sandbox_at) {
                    (Some(reason), _) => reason.clone(),
                    (None, Some(seconds)) => format!("sandbox changed {}", ago(seconds)),
                    (None, None) => "sandbox changed, time unknown".to_string(),
                };
                let cursor = if at == self.conflict_cursor {
                    "▸ "
                } else {
                    "  "
                };
                format!("{cursor}{:<column$}  {when}", conflict.path)
            })
            .collect()
    }
}

impl App {
    /// For what ends at once: its last line is all there is to say.
    fn quietly(&mut self, command: &[&str]) {
        let Some(watcher) = self.current() else {
            return;
        };
        let [program, arguments @ ..] = command else {
            return;
        };
        let mut arguments = owned(arguments);
        if *program == "sfcc-upload" {
            arguments.extend([
                "--code-version".to_string(),
                watcher.status.code_version.clone(),
            ]);
        }
        let said = last_line(program, &arguments, &watcher.checkout());
        self.notify(said);
    }

    /// Open a Chromium browser with the DevTools bridge the watcher reloads through, on the host
    /// this watcher uploads to. A dedicated, persistent profile: the port only opens on a fresh
    /// instance, so sharing the everyday profile would keep it shut if the browser were already
    /// running - and keeping the profile means a storefront login survives between runs.
    fn open_browser(&mut self, host: &str) {
        let Some(browser) = chromium_browser() else {
            self.notify("no Brave, Chrome or Edge found - set SFCC_BROWSER to one".to_string());
            return;
        };
        let profile = state::uploader_dir().join("browser-devtools");
        let url = format!("https://{host}/");
        let started = Command::new(&browser)
            .arg(format!("--remote-debugging-port={DEVTOOLS_PORT}"))
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg(&url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match started {
            Ok(_) => self.notify(format!("opened {url} - reloads land on :{DEVTOOLS_PORT}")),
            Err(error) => self.notify(format!("cannot open the browser: {error}")),
        }
    }
}

/// Brave first, then Chrome, then Edge - all Chromium, all speak the DevTools protocol the reload
/// uses. `SFCC_BROWSER` overrides the search with a full path to any of them.
fn chromium_browser() -> Option<PathBuf> {
    if let Some(configured) = std::env::var_os("SFCC_BROWSER") {
        let path = PathBuf::from(configured);
        if path.exists() {
            return Some(path);
        }
    }
    browser_candidates().into_iter().find(|path| path.exists())
}

#[cfg(windows)]
fn browser_candidates() -> Vec<PathBuf> {
    let relatives = [
        r"BraveSoftware\Brave-Browser\Application\brave.exe",
        r"Google\Chrome\Application\chrome.exe",
        r"Microsoft\Edge\Application\msedge.exe",
    ];
    let roots = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"];
    relatives
        .iter()
        .flat_map(|relative| {
            roots
                .iter()
                .filter_map(move |root| std::env::var_os(root).map(|base| (base, relative)))
        })
        .map(|(base, relative)| PathBuf::from(base).join(relative))
        .collect()
}

#[cfg(target_os = "macos")]
fn browser_candidates() -> Vec<PathBuf> {
    [
        "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    ]
    .iter()
    .map(PathBuf::from)
    .collect()
}

#[cfg(all(unix, not(target_os = "macos")))]
fn browser_candidates() -> Vec<PathBuf> {
    [
        "/usr/bin/brave-browser",
        "/usr/bin/brave",
        "/snap/bin/brave",
        "/usr/bin/google-chrome",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/usr/bin/microsoft-edge",
    ]
    .iter()
    .map(PathBuf::from)
    .collect()
}

/// The panel an action belongs to: it is listed, and answers, only while that one is shown.
/// Moving, focus and choosing a panel belong to none.
fn home(action: Action) -> Option<View> {
    match action {
        Action::Push | Action::StartWatcher | Action::StopWatcher | Action::Browser => {
            Some(View::Uploads)
        }
        Action::WatchErrors | Action::Errors => Some(View::LogDiff),
        Action::RawLog | Action::Reveal => Some(View::SandboxLog),
        Action::PowerSandbox | Action::RestartSandbox => Some(View::SandboxStatus),
        Action::Overwrite | Action::Keep => Some(View::Conflicts),
        _ => None,
    }
}

/// Runs a command to its end; its last line is all there is to say.
fn last_line(program: &str, arguments: &[String], dir: &Path) -> String {
    let ran = Command::new(program)
        .args(arguments)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output();
    match ran {
        Ok(output) => {
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            text.lines()
                .map(strip_ansi)
                .map(|line| line.trim().to_string())
                .rfind(|line| !line.is_empty())
                .unwrap_or_else(|| format!("{program} {}: done", arguments.join(" ")))
        }
        Err(error) => format!("cannot run {program}: {error}"),
    }
}

fn owned(arguments: &[&str]) -> Vec<String> {
    arguments
        .iter()
        .map(|argument| argument.to_string())
        .collect()
}

const USAGE: &str = concat!(
    "sfcc-tui ",
    env!("CARGO_PKG_VERSION"),
    "

",
    "One terminal screen for the SFCC tools: the uploader's watchers, the errors
",
    "log-diff has pending, and debug sessions. It reads the state they write and
",
    "runs them for anything that acts.

",
    "  --print     draw one frame to stdout and exit
",
    "  --version   print the version

",
    "https://github.com/salva-sm/sfcc-tools"
);

fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let asked = |names: &[&str]| arguments.iter().any(|it| names.contains(&it.as_str()));
    if asked(&["--version", "-V"]) {
        println!("sfcc-tui {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if asked(&["--help", "-h"]) {
        println!("{USAGE}");
        return Ok(());
    }

    let mut app = App::default();
    app.refresh();

    if asked(&["--print"]) {
        let mut terminal = ratatui::Terminal::new(TestBackend::new(118, 34))?;
        terminal.draw(|frame| draw(frame, &mut app))?;
        let buffer = terminal.backend().buffer();
        for y in 0..buffer.area.height {
            let row: String = (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect();
            println!("{}", row.trim_end());
        }
        return Ok(());
    }

    app.live = true;
    start_cwd_watcher(&mut app);
    app.refresh();
    let mut terminal = ratatui::init();
    let outcome = run(&mut terminal, &mut app);
    ratatui::restore();
    outcome
}

/// Start the watcher for the directory the TUI was opened in, or reuse the one already running
/// there: `sfcc-upload start` resolves the dw.json and refuses to start a second. Quitting then
/// offers to stop it.
fn start_cwd_watcher(app: &mut App) {
    let Ok(dir) = std::env::current_dir() else {
        return;
    };
    let said = last_line("sfcc-upload", &owned(&["start", "--reload"]), &dir);
    app.cwd_watcher = said.contains("running");
    app.notify(said);
}

/// Stop the watcher for the directory the TUI was opened in, on the way out.
fn stop_cwd_watcher() {
    if let Ok(dir) = std::env::current_dir() {
        let _ = last_line("sfcc-upload", &owned(&["stop"]), &dir);
    }
}

fn run(terminal: &mut ratatui::DefaultTerminal, app: &mut App) -> Result<()> {
    loop {
        terminal.draw(|frame| draw(frame, app))?;
        if !event::poll(REFRESH)? {
            app.refresh();
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        // The quit asked once waits here for its answer: `q` stops the watcher and leaves, anything
        // else stays.
        if std::mem::take(&mut app.quitting) {
            if key.code == KeyCode::Char('q') {
                stop_cwd_watcher();
                return Ok(());
            }
            app.notify("still watching - the watcher keeps running".to_string());
            continue;
        }
        let page = terminal.size()?.height as isize / 2;
        let command = match Action::of(key.code, key.modifiers) {
            Some(Action::Quit) if !app.request_quit() => None,
            Some(Action::Quit) => return Ok(()),
            Some(action) => app.perform(action, page),
            None => {
                app.armed = None;
                None
            }
        };
        let checkout = app
            .current()
            .map(|watcher| (watcher.checkout(), watcher.status.code_version.clone()));
        if let (Some([program, arguments @ ..]), Some((dir, version))) = (command, checkout) {
            let mut arguments = owned(arguments);
            if *program == "sfcc-upload" {
                arguments.extend(["--code-version".to_string(), version]);
            }
            ratatui::restore();
            hand_over(program, &arguments, &dir);
            *terminal = ratatui::init();
        }
        app.refresh();
    }
}

/// The terminal is the command's until it ends, so `push` can ask before overwriting.
fn hand_over(program: &str, arguments: &[String], dir: &Path) {
    println!("$ {program} {}\n", arguments.join(" "));
    if let Err(error) = Command::new(program)
        .args(arguments)
        .current_dir(dir)
        .status()
    {
        println!("cannot run {program}: {error}");
    }
    println!("\nEnter to go back");
    let _ = std::io::stdin().read_line(&mut String::new());
}

fn draw(frame: &mut Frame, app: &mut App) {
    let [watchers, middle, panel, notice, keys] = Layout::vertical([
        Constraint::Length(app.watchers.len().max(1) as u16 + 3),
        Constraint::Length(app.errors.len().max(app.sessions.len()).max(1) as u16 + 3),
        Constraint::Min(5),
        Constraint::Length(1),
        // One row for the panels, one for what acts, each wrapping if it must.
        Constraint::Length(3),
    ])
    .areas(frame.area());
    let [errors_area, sessions_area] =
        Layout::horizontal([Constraint::Percentage(55), Constraint::Percentage(45)]).areas(middle);

    let focus = app.focus;
    let block = move |of: Focus, title: String| match focus == of {
        true => Block::bordered()
            .title(Span::from(format!(" ▶{title}")).style(Style::new().fg(Color::Cyan).bold()))
            .border_style(Style::new().fg(Color::Cyan)),
        false => Block::bordered()
            .title(title)
            .border_style(Style::new().fg(Color::DarkGray)),
    };
    frame.render_stateful_widget(
        watcher_table(app).block(block(Focus::Watchers, " Watchers ".to_string())),
        watchers,
        &mut app.selected,
    );
    frame.render_widget(error_table(app), errors_area);
    frame.render_widget(session_table(app), sessions_area);

    let (title, source) = app.panel();
    let height = panel.height.saturating_sub(2).max(1) as usize;
    let inner = panel.width.saturating_sub(2) as usize;
    let clean = app.view == View::SandboxLog && !app.raw;

    // The hovered line shows its controller in full, or its whole raw record.
    let cursor = clean
        .then_some(app.log_cursor)
        .flatten()
        .filter(|_| !source.is_empty())
        .map(|at| at.min(source.len() - 1));
    if clean {
        app.log_cursor = cursor; // keep the stored cursor within the live buffer
    }
    let lines: Vec<String> = match clean {
        false => source,
        true => source
            .iter()
            .enumerate()
            .map(|(at, raw)| match cursor == Some(at) {
                true if app.log_reveal => raw.clone(),
                true => clean_log_line(raw, Fit::Full),
                false => clean_log_line(raw, Fit::Column),
            })
            .collect(),
    };

    let widest = lines
        .iter()
        .map(|line| line.chars().count())
        .max()
        .unwrap_or(0);
    app.scrollable = lines.len() > height;
    app.wide = widest > inner;
    app.scroll = app.scroll.min(lines.len().saturating_sub(height));
    app.hscroll = app.hscroll.min(widest.saturating_sub(inner));
    // Keep the hovered line on screen, moving the view the least.
    if let Some(at) = cursor {
        let bottom = lines.len() - app.scroll;
        if at + 1 > bottom {
            app.scroll = lines.len() - at - 1;
        } else if at + height < bottom {
            app.scroll = lines.len() - height - at;
        }
    }
    let end = lines.len() - app.scroll;
    let start = end.saturating_sub(height);
    let shown: Vec<Line> = lines[start..end]
        .iter()
        .enumerate()
        .map(|(row, line)| {
            let painted = if clean {
                clean_line(line)
            } else {
                activity_line(line)
            };
            match cursor == Some(start + row) {
                true => highlight(painted),
                false => painted,
            }
        })
        .collect();
    let title = match app.scroll {
        0 => title,
        up => format!("{title}· {up} lines up, End to follow "),
    };
    frame.render_widget(
        Paragraph::new(shown)
            .scroll((0, app.hscroll as u16))
            .block(block(Focus::Panel, title)),
        panel,
    );

    frame.render_widget(Paragraph::new(help_lines(app, keys.width)), keys);

    // Above any transient notice: a stopped watcher is not uploading and must never pass for a working one.
    let stopped = app
        .current()
        .filter(|watcher| watcher.stopped())
        .map(|_| "watcher stopped - saves are NOT uploading; press s to start".to_string());
    // Why the sandbox's state is unknown, while no action has anything to say.
    let unknown = app
        .current()
        .and_then(|watcher| watcher.sandbox.as_ref()?.detail.clone())
        .map(|detail| format!("ODS: {detail}"));
    if let Some(text) = stopped {
        frame.render_widget(
            Paragraph::new(text).style(Style::new().fg(Color::Red).add_modifier(Modifier::BOLD)),
            notice,
        );
    } else if let Some(text) = app.notice.clone().or(unknown) {
        frame.render_widget(
            Paragraph::new(text).style(Style::new().fg(Color::Yellow)),
            notice,
        );
    }
}

fn watcher_table(app: &App) -> Table<'static> {
    let rows: Vec<Row> = app
        .watchers
        .iter()
        .map(|watcher| {
            let (state, colour) = watcher.state();
            let detail = match (&watcher.status.detail, watcher.status.files) {
                (Some(detail), _) => detail.clone(),
                (None, 0) => String::new(),
                (None, files) => format!("{files} file(s)"),
            };
            Row::new(vec![
                Cell::from(state).style(Style::new().fg(colour).add_modifier(Modifier::BOLD)),
                Cell::from(short_host(&watcher.status.hostname)),
                sandbox_cell(app, watcher),
                Cell::from(watcher.status.code_version.clone()),
                Cell::from(checkout_name(&watcher.status.cartridges)),
                Cell::from(match watcher.heartbeat {
                    Some(age) => format!("{age}s"),
                    None => "-".to_string(),
                }),
                Cell::from(detail),
            ])
        })
        .collect();
    let table = Table::new(
        rows,
        [
            Constraint::Length(17),
            Constraint::Length(10),
            Constraint::Length(10),
            Constraint::Length(16),
            Constraint::Length(12),
            Constraint::Length(6),
            Constraint::Min(10),
        ],
    )
    .header(header(&[
        "STATE", "SANDBOX", "ODS", "VERSION", "CHECKOUT", "BEAT", "",
    ]));
    match app.focus {
        Focus::Watchers => table
            .row_highlight_style(Style::new().reversed())
            .highlight_symbol("▶ "),
        Focus::Panel => table
            .row_highlight_style(Style::new().add_modifier(Modifier::BOLD))
            .highlight_symbol("▷ "),
    }
}

/// The sandbox's state as ODS last reported it: red when it cannot take an upload.
fn sandbox_cell(app: &App, watcher: &Watcher) -> Cell<'static> {
    let Some(label) = &watcher.label else {
        return Cell::from("");
    };
    let Some(status) = &watcher.sandbox else {
        return Cell::from("?").style(Style::new().fg(Color::DarkGray));
    };
    let colour = match status.state.as_str() {
        _ if !status.is_known() => Color::DarkGray,
        "started" => Color::Green,
        "stopped" | "failed" | "deleting" | "deleted" => Color::Red,
        state if ods::is_transition(state) => Color::Yellow,
        _ => Color::Gray,
    };
    let text = match app.is_busy(label) {
        true => format!("{}…", status.state),
        false => status.state.clone(),
    };
    Cell::from(text).style(Style::new().fg(colour))
}

fn error_table(app: &App) -> Table<'static> {
    let rows: Vec<Row> = app
        .errors
        .iter()
        .map(|(status, watching)| {
            let pending = Cell::from(status.pending.to_string()).style(match status.pending {
                0 => Style::new().fg(Color::Green),
                _ => Style::new().fg(Color::Red).bold(),
            });
            let (watch, colour) = match watching {
                Watching::Detached => ("watching", Color::Green),
                Watching::Elsewhere => ("in a task", Color::Green),
                Watching::Stopped => ("stopped", Color::DarkGray),
            };
            Row::new(vec![
                Cell::from(watch).style(Style::new().fg(colour).add_modifier(Modifier::BOLD)),
                Cell::from(short_host(&status.hostname)),
                Cell::from(checkout_name(&status.cartridges)),
                pending,
                Cell::from(status.new.to_string()),
                Cell::from(ago(status.at)),
            ])
        })
        .collect();
    Table::new(
        rows,
        [
            Constraint::Length(10),
            Constraint::Length(10),
            Constraint::Length(10),
            Constraint::Length(8),
            Constraint::Length(4),
            Constraint::Min(6),
        ],
    )
    .header(header(&[
        "LOG-DIFF", "SANDBOX", "CHECKOUT", "PENDING", "NEW", "CHECKED",
    ]))
    .block(Block::bordered().title(" SFCC errors · log-diff "))
}

fn session_table(app: &App) -> Table<'static> {
    let rows: Vec<Row> = app
        .sessions
        .iter()
        .map(|(session, alive)| {
            let (state, colour) = match alive {
                true => ("attached", Color::Green),
                false => ("gone", Color::DarkGray),
            };
            Row::new(vec![
                Cell::from(state).style(Style::new().fg(colour).add_modifier(Modifier::BOLD)),
                Cell::from(checkout_name(&session.cartridges)),
                Cell::from(format!("127.0.0.1:{}", session.port)),
            ])
        })
        .collect();
    let title = match app.sessions.iter().any(|(_, alive)| *alive) {
        true => " Debugging ",
        false => " Debugging · none attached ",
    };
    Table::new(
        rows,
        [
            Constraint::Length(9),
            Constraint::Length(12),
            Constraint::Min(10),
        ],
    )
    .header(header(&["STATE", "CHECKOUT", "HOVER ENDPOINT"]))
    .block(Block::bordered().title(title))
}

fn header(names: &[&'static str]) -> Row<'static> {
    Row::new(names.to_vec()).style(Style::new().fg(Color::Cyan).bold())
}

fn key(name: &'static str, what: String) -> Span<'static> {
    Span::from(format!(" {name} {what} ")).style(Style::new().fg(Color::Black).bg(Color::Gray))
}

fn open(name: &'static str, what: &str) -> Span<'static> {
    Span::from(format!(" {name} {what} "))
        .style(Style::new().fg(Color::Black).bg(Color::Cyan).bold())
}

fn shows(action: Action) -> Option<View> {
    match action {
        Action::Uploads => Some(View::Uploads),
        Action::SandboxLog => Some(View::SandboxLog),
        Action::SandboxStatus => Some(View::SandboxStatus),
        Action::LogDiff => Some(View::LogDiff),
        Action::Conflicts => Some(View::Conflicts),
        _ => None,
    }
}

/// The keys that choose what the panel shows, grouped apart from what acts on a
/// watcher, and reached by the arrows as well as by letter.
fn is_view(action: Action) -> bool {
    shows(action).is_some() || matches!(action, Action::View(_))
}

/// The help, in two labelled rows: the panels, then what acts on the selected
/// watcher. The open panel shows lit by name; the rest, and every action, show
/// only while their key does something.
fn help_lines(app: &App, width: u16) -> Vec<Line<'static>> {
    let chip = |action: Action| match shows(action) {
        Some(view) if view == app.view && app.current().is_some() => {
            Some(open(action.keys(), view.name()))
        }
        _ => Some(key(action.keys(), app.label(action)?)),
    };
    let groups = [("Panels", true), ("Actions", false)];
    let pad = groups.iter().map(|(name, _)| name.len()).max().unwrap_or(0);
    let mut lines: Vec<Line> = Vec::new();
    for (name, keep) in groups {
        let chips = SHOWN
            .iter()
            .copied()
            .filter(|action| is_view(*action) == keep)
            .filter_map(chip);
        let row: Vec<Span> = std::iter::once(group(name, pad)).chain(chips).collect();
        if row.len() > 1 {
            lines.extend(wrapped(row, width));
        }
    }
    if lines.is_empty() {
        lines.push(Line::default());
    }
    lines
}

/// The dim word that names a group of keys, padded so every row's keys line up.
fn group(name: &str, pad: usize) -> Span<'static> {
    Span::from(format!(" {name:<pad$} ")).style(Style::new().fg(Color::DarkGray).bold())
}

/// The keys on as many lines as the width needs, never splitting one across two.
fn wrapped(keys: Vec<Span<'static>>, width: u16) -> Vec<Line<'static>> {
    let mut lines = vec![Line::default()];
    for key in keys {
        let used = lines.last().map_or(0, Line::width);
        if used > 0 && used + key.width() > usize::from(width) {
            lines.push(Line::default());
        }
        if let Some(line) = lines.last_mut() {
            line.push_span(key);
        }
    }
    lines
}

/// Colours an upload line from the same roles the uploader paints by, so the
/// panel and a plain terminal read a line the same way.
fn activity_line(line: &str) -> Line<'static> {
    let spans: Vec<Span<'static>> = activity::segments(line)
        .into_iter()
        .map(|segment| Span::styled(segment.text, role_style(segment.role)))
        .collect();
    Line::from(spans)
}

fn role_style(role: Role) -> Style {
    match role {
        // White carries the eye to what changed; the rest sits back in grey.
        Role::Cartridge | Role::File => Style::new().fg(Color::White).add_modifier(Modifier::BOLD),
        Role::Timestamp | Role::Folder => Style::new().fg(Color::DarkGray),
        Role::Uploaded | Role::Ok => Style::new().fg(Color::Green),
        Role::Deleted | Role::Warn => Style::new().fg(Color::Yellow),
        Role::Error => Style::new().fg(Color::Red),
        Role::Tag => Style::new().fg(Color::Cyan),
        Role::Plain => Style::new().fg(Color::Gray),
    }
}

/// `abcd-003.my.commercecloud...` as `abcd-003`.
fn short_host(host: &str) -> String {
    host.split('.').next().unwrap_or(host).to_string()
}

/// `C:\...\storefront\source\cartridges` as `storefront`.
fn checkout_name(cartridges: &str) -> String {
    Path::new(cartridges)
        .ancestors()
        .skip(1)
        .filter_map(|folder| folder.file_name()?.to_str())
        .find(|name| *name != "source")
        .unwrap_or(cartridges)
        .to_string()
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn ago(at: i64) -> String {
    match now_seconds() - at {
        seconds if seconds < 60 => format!("{seconds}s ago"),
        seconds if seconds < 3600 => format!("{}m ago", seconds / 60),
        seconds => format!("{}h ago", seconds / 3600),
    }
}

fn plain(lines: Vec<String>) -> Vec<String> {
    lines.iter().map(|line| strip_ansi(line)).collect()
}

/// Whether the controller is cut to its column or shown whole (for the hovered line).
#[derive(Clone, Copy)]
enum Fit {
    Column,
    Full,
}

/// A storefront record as `[stamp] [LEVEL] [controller] message`, its level and
/// controller in fixed columns so the message always starts at the same place; a
/// line that is not a record stays whole.
fn clean_log_line(line: &str, fit: Fit) -> String {
    if !line.starts_with('[') || !line.is_char_boundary(LOG_BODY_AT) {
        return line.to_string();
    }
    let (prefix, body) = line.split_at(LOG_BODY_AT);
    let (Some(record), Some((stamp, _))) = (pipeline::clean(body), prefix.split_once(']')) else {
        return line.to_string();
    };
    format!(
        "{stamp}] {:<LEVEL_WIDTH$} {} {}",
        bracket(record.level.as_deref()),
        controller(record.controller.as_deref(), fit),
        record.message,
    )
}

fn bracket(value: Option<&str>) -> String {
    format!("[{}]", value.unwrap_or("-"))
}

/// The `[controller]` cell, padded to its column and, for `Fit::Column`, cut to it.
fn controller(name: Option<&str>, fit: Fit) -> String {
    let name = name.unwrap_or("-");
    if matches!(fit, Fit::Column) && name.chars().count() + 2 > CONTROLLER_WIDTH {
        let kept: String = name.chars().take(CONTROLLER_WIDTH - 3).collect();
        return format!("[{kept}…]");
    }
    format!("{:<CONTROLLER_WIDTH$}", bracket(Some(name)))
}

/// A cleaned sandbox line painted by its parts: the level by severity, the
/// controller in white. A line not in that shape falls back to the plain colours.
fn clean_line(line: &str) -> Line<'static> {
    styled_clean(line).unwrap_or_else(|| activity_line(line))
}

fn styled_clean(line: &str) -> Option<Line<'static>> {
    let close = line.find(']')?;
    let stamp = &line[..=close];
    if !is_stamp(stamp) {
        return None;
    }
    let (before_level, level_cell, rest) = bracket_at(&line[close + 1..])?;
    let (before_name, name_cell, message) = bracket_at(rest)?;
    let level = &level_cell[1..level_cell.len() - 1];
    if level != "-" && !is_level(level) {
        return None;
    }
    Some(Line::from(vec![
        Span::styled(stamp.to_string(), Style::new().fg(Color::DarkGray)),
        Span::raw(before_level.to_string()),
        Span::styled(level_cell.to_string(), Style::new().fg(level_colour(level))),
        Span::raw(before_name.to_string()),
        Span::styled(
            name_cell.to_string(),
            Style::new().fg(Color::White).add_modifier(Modifier::BOLD),
        ),
        Span::styled(message.to_string(), Style::new().fg(Color::Gray)),
    ]))
}

/// A leading `[word]` after optional spaces: the spaces, the bracketed word, and
/// what follows. `None` when the next thing is not a bracket.
fn bracket_at(text: &str) -> Option<(&str, &str, &str)> {
    let open = text.find('[')?;
    if !text[..open].bytes().all(|byte| byte == b' ') {
        return None;
    }
    let close = open + text[open..].find(']')?;
    Some((&text[..open], &text[open..=close], &text[close + 1..]))
}

fn is_stamp(text: &str) -> bool {
    text.len() == 10
        && text.starts_with('[')
        && text.ends_with(']')
        && text[1..9]
            .bytes()
            .enumerate()
            .all(|(index, byte)| match index {
                2 | 5 => byte == b':',
                _ => byte.is_ascii_digit(),
            })
}

fn is_level(word: &str) -> bool {
    level_colour(word) != Color::Gray
}

/// The level's colour, coherent with the other tools: red, yellow, light blue, grey.
fn level_colour(level: &str) -> Color {
    match level {
        "ERROR" | "FATAL" | "SEVERE" => Color::Red,
        "WARN" | "WARNING" => Color::Yellow,
        "INFO" => Color::LightBlue,
        "DEBUG" | "TRACE" => Color::DarkGray,
        _ => Color::Gray,
    }
}

/// The same line under a reversed background, to mark the cursor.
fn highlight(line: Line<'static>) -> Line<'static> {
    let reversed = Style::new().add_modifier(Modifier::REVERSED);
    Line::from(
        line.spans
            .into_iter()
            .map(|span| Span::styled(span.content, span.style.patch(reversed)))
            .collect::<Vec<_>>(),
    )
}

fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_a_checkout_by_its_folder_not_by_source() {
        assert_eq!(
            checkout_name("/work/storefront/source/cartridges"),
            "storefront"
        );
        assert_eq!(checkout_name("/work/shop/cartridges"), "shop");
    }

    #[test]
    fn a_stream_collects_what_its_command_prints_or_why_it_could_not_run() {
        let stream = Stream::start("rustc", &owned(&["--version"]), Path::new("."));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !stream.lines().iter().any(|line| line.starts_with("rustc ")) {
            assert!(std::time::Instant::now() < deadline, "{:?}", stream.lines());
            std::thread::sleep(Duration::from_millis(20));
        }
        let missing = Stream::start("no-such-program-here", &[], Path::new("."));
        assert!(missing.lines()[1].starts_with("cannot run no-such-program-here"));
    }

    fn watcher_on(state: Option<&str>, detail: Option<&str>) -> Watcher {
        Watcher {
            identity: "zzzz-005_dx__develop".into(),
            status: upload::Status {
                state: upload::State::Synced,
                cartridges: "/work/storefront/source/cartridges".into(),
                hostname: "zzzz-005.dx.commercecloud.salesforce.com".into(),
                code_version: "develop".into(),
                files: 0,
                detail: None,
                held: Vec::new(),
                down: None,
                at: 0,
            },
            heartbeat: Some(1),
            process: false,
            label: Some("zzzz-005".into()),
            sandbox: state.map(|state| sandbox::Status {
                label: "zzzz-005".into(),
                state: state.into(),
                eol: None,
                detail: detail.map(str::to_string),
                at: now_seconds(),
            }),
        }
    }

    #[test]
    fn the_sandbox_keys_follow_the_state_ods_reported() {
        let started = watcher_on(Some("started"), None);
        assert_eq!(started.power(), Some(Operation::Stop));
        assert!(started.restartable());

        let stopped = watcher_on(Some("stopped"), None);
        assert_eq!(stopped.power(), Some(Operation::Start));
        assert!(!stopped.restartable());

        let starting = watcher_on(Some("starting"), None);
        assert_eq!(starting.power(), None);
        assert!(!starting.restartable());

        assert_eq!(watcher_on(None, None).power(), None);
        let unknown = watcher_on(Some("unknown"), Some("no Sandbox API access"));
        assert_eq!(unknown.power(), None);
    }

    #[test]
    fn scrolling_is_listed_only_when_the_panel_has_more_than_it_shows() {
        let mut app = App {
            watchers: vec![watcher_on(Some("started"), None)],
            focus: Focus::Panel,
            ..App::default()
        };
        app.selected.select(Some(0));
        assert_eq!(app.label(Action::Move(1)), None);
        assert_eq!(app.label(Action::Page(1)), None);
        assert_eq!(app.label(Action::Follow), None);
        // Tab always steps back out of a panel.
        assert_eq!(app.label(Action::Focus).as_deref(), Some("back"));

        app.scrollable = true;
        assert_eq!(app.label(Action::Move(1)).as_deref(), Some("scroll"));
        assert_eq!(app.label(Action::Page(1)).as_deref(), Some("page"));
    }

    #[test]
    fn one_watcher_scrolls_only_after_tab_into_the_panel() {
        let mut app = App {
            watchers: vec![watcher_on(Some("started"), None)],
            scrollable: true,
            ..App::default()
        };
        app.selected.select(Some(0));
        assert_eq!(app.focus, Focus::Watchers);
        // At the menu with one watcher the arrows have nothing to move.
        assert_eq!(app.label(Action::Move(-1)), None);
        assert_eq!(app.label(Action::Focus).as_deref(), Some("open panel"));
        app.move_by(-3);
        assert_eq!(app.scroll, 0);
        // Tab into the panel, and now the arrows scroll it.
        app.perform(Action::Focus, 10);
        assert_eq!(app.focus, Focus::Panel);
        assert_eq!(app.label(Action::Move(-1)).as_deref(), Some("scroll"));
        app.move_by(-3);
        assert_eq!(app.scroll, 3);
        assert_eq!(app.selected.selected(), Some(0));
    }

    #[test]
    fn with_several_watchers_the_way_back_to_them_stays_listed() {
        let mut app = App {
            watchers: vec![
                watcher_on(Some("started"), None),
                watcher_on(Some("stopped"), None),
            ],
            focus: Focus::Panel,
            ..App::default()
        };
        app.selected.select(Some(0));
        assert_eq!(app.label(Action::Focus).as_deref(), Some("back"));
        app.focus = Focus::Watchers;
        assert_eq!(app.label(Action::Focus).as_deref(), Some("open panel"));
        assert_eq!(app.label(Action::Move(1)).as_deref(), Some("watcher"));
    }

    #[test]
    fn each_action_is_listed_only_in_the_panel_it_belongs_to() {
        let mut app = App {
            watchers: vec![watcher_on(Some("started"), None)],
            ..App::default()
        };
        app.selected.select(Some(0));
        let listed = |app: &App| -> Vec<Action> {
            [
                Action::Push,
                Action::StopWatcher,
                Action::WatchErrors,
                Action::Errors,
            ]
            .into_iter()
            .filter(|action| app.label(*action).is_some())
            .collect()
        };
        app.view = View::Uploads;
        assert_eq!(listed(&app), vec![Action::Push, Action::StopWatcher]);
        app.view = View::LogDiff;
        assert_eq!(listed(&app), vec![Action::WatchErrors, Action::Errors]);
        app.view = View::SandboxLog;
        assert!(listed(&app).is_empty());
    }

    #[test]
    fn the_arrows_walk_the_panels_in_a_ring() {
        let mut app = App {
            watchers: vec![watcher_on(Some("started"), None)],
            ..App::default()
        };
        app.selected.select(Some(0));
        assert_eq!(app.view, View::Uploads);
        app.perform(Action::View(1), 0);
        assert_eq!(app.view, View::SandboxLog);
        app.perform(Action::View(-1), 0);
        assert_eq!(app.view, View::Uploads);
        // Left from the first panel wraps to the last.
        app.perform(Action::View(-1), 0);
        assert_eq!(app.view, View::Conflicts);
    }

    #[test]
    fn with_no_watcher_the_arrows_have_nothing_to_show() {
        let mut app = App::default();
        assert_eq!(app.label(Action::View(1)), None);
        app.perform(Action::View(1), 0);
        assert_eq!(app.view, View::Uploads);
    }

    #[test]
    fn a_notice_clears_once_it_is_stale() {
        let mut app = App::default();
        app.notify("start requested for zzzz-005…".to_string());
        app.armed = Some(Action::PowerSandbox);
        app.clear_stale_notice();
        assert!(app.notice.is_some(), "a fresh notice stays");

        app.notice_at = now_seconds() - NOTICE_SECONDS - 1;
        app.clear_stale_notice();
        assert_eq!(app.notice, None);
        assert_eq!(app.armed, None, "its arming prompt goes with it");
    }

    fn streamed(lines: &[&str]) -> Stream {
        Stream {
            child: None,
            lines: Arc::new(Mutex::new(
                lines.iter().map(|line| line.to_string()).collect(),
            )),
        }
    }

    fn screen(app: &mut App, width: u16, height: u16) -> String {
        let mut terminal = ratatui::Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw(frame, app)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn log_line(level: &str, pipe: &str, message: &str) -> String {
        format!(
            "[09:26:33] {:<12} [2026-11-24 10:00:00.000 GMT] {level} PipelineCallServlet|1|Sites-guess-Site|{pipe} custom.x {message}",
            "custominfo",
        )
    }

    #[test]
    fn the_sandbox_log_hands_draw_the_raw_lines_and_the_title_shows_the_mode() {
        let raw = log_line("DEBUG", "Account-Show|PipelineCall|-a1", "hi");
        let mut app = App {
            watchers: vec![watcher_on(Some("started"), None)],
            sandbox_log: Some(streamed(&[&raw])),
            view: View::SandboxLog,
            ..App::default()
        };
        app.selected.select(Some(0));
        let (title, lines) = app.panel();
        assert!(title.contains("clean"), "{title}");
        assert_eq!(lines, vec![raw.clone()]);
        app.perform(Action::RawLog, 0);
        assert!(app.panel().0.contains("raw"));
    }

    #[test]
    fn clean_log_line_rebuilds_records_and_leaves_the_rest_whole() {
        let cleaned = clean_log_line(
            &log_line("INFO", "Foo-Bar|PipelineCall|-abc123", "msg"),
            Fit::Column,
        );
        assert!(cleaned.starts_with("[09:26:33] [INFO]"), "{cleaned}");
        assert!(cleaned.ends_with("msg"), "{cleaned}");
        assert!(!cleaned.contains("custominfo") && !cleaned.contains("PipelineCallServlet"));
        // The controller sits at a fixed column, past the stamp and the level cell.
        assert_eq!(
            cleaned.find("[Foo-Bar]"),
            Some("[09:26:33] ".len() + LEVEL_WIDTH + 1)
        );

        assert_eq!(
            clean_log_line("$ sfcc-upload logger --color never", Fit::Column),
            "$ sfcc-upload logger --color never"
        );
        assert_eq!(clean_log_line("short", Fit::Column), "short");
    }

    #[test]
    fn a_long_controller_is_cut_to_its_column_but_shown_in_full_on_request() {
        let line = log_line("INFO", "HandlerInclude-CachedHook|PipelineCall|-a1", "hi");
        let short = clean_log_line(&line, Fit::Column);
        assert!(
            short.contains('…') && !short.contains("CachedHook"),
            "{short}"
        );
        assert!(clean_log_line(&line, Fit::Full).contains("[HandlerInclude-CachedHook]"));
    }

    #[test]
    fn a_cleaned_line_is_painted_by_level_and_controller() {
        let warn = clean_log_line(
            &log_line("WARN", "Account-Show|PipelineCall|-a1", "offline"),
            Fit::Column,
        );
        let line = clean_line(&warn);
        let level = line
            .spans
            .iter()
            .find(|s| s.content.contains("WARN"))
            .unwrap();
        assert_eq!(level.style.fg, Some(Color::Yellow));
        let name = line
            .spans
            .iter()
            .find(|s| s.content.contains("Account-Show"))
            .unwrap();
        assert_eq!(name.style.fg, Some(Color::White));

        // A badge line (not a cleaned record) is left to the plain colourer.
        assert!(styled_clean("[09:26:33] [ok      ] following 3 logs").is_none());
    }

    #[test]
    fn the_cursor_reveals_the_full_controller_then_the_raw_record() {
        let long = log_line(
            "INFO",
            "HandlerInclude-CachedHook|PipelineCall|-a2",
            "long one",
        );
        let mut app = App {
            watchers: vec![watcher_on(Some("started"), None)],
            sandbox_log: Some(streamed(&[
                &log_line("INFO", "Cart-Show|PipelineCall|-a1", "short one"),
                &long,
            ])),
            view: View::SandboxLog,
            focus: Focus::Panel,
            ..App::default()
        };
        app.selected.select(Some(0));

        // With no cursor the long controller is cut.
        assert!(screen(&mut app, 160, 24).contains('…'));

        // Hover the long line: its controller shows in full.
        app.perform(Action::Move(1), 0);
        let hovered = screen(&mut app, 160, 24);
        assert!(hovered.contains("HandlerInclude-CachedHook"), "{hovered}");
        assert!(
            !hovered.contains("Sites-guess-Site"),
            "still cleaned, not raw"
        );

        // Enter reveals its whole raw record.
        app.perform(Action::Reveal, 0);
        assert!(screen(&mut app, 160, 24).contains("Sites-guess-Site"));
    }

    #[test]
    fn arrows_scroll_sideways_in_a_panel_and_clamp_to_the_content() {
        let mut app = App {
            watchers: vec![watcher_on(Some("started"), None)],
            focus: Focus::Panel,
            wide: true,
            ..App::default()
        };
        app.selected.select(Some(0));
        // In a panel the arrows scroll sideways rather than switch view.
        app.perform(Action::View(1), 0);
        assert_eq!(app.hscroll, HSTEP as usize);
        assert_eq!(app.view, View::Uploads);
        app.perform(Action::View(-1), 0);
        assert_eq!(app.hscroll, 0);

        // A panel with nothing wider than itself clamps any overscroll back to the start.
        app.hscroll = 50;
        let mut terminal = ratatui::Terminal::new(TestBackend::new(80, 20)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert_eq!(app.hscroll, 0);
    }

    #[test]
    fn the_conflicts_panel_lists_each_held_file_and_when_the_sandbox_changed_it() {
        let mut watcher = watcher_on(Some("started"), None);
        watcher.status.state = upload::State::Held;
        watcher.status.held = vec![
            upload::Conflict {
                path: "app_x/cartridge/order.js".into(),
                sandbox_at: Some(now_seconds() - 240),
                reason: None,
            },
            upload::Conflict {
                path: "app_x/cartridge/home.isml".into(),
                sandbox_at: None,
                reason: None,
            },
        ];
        let mut app = App {
            watchers: vec![watcher],
            focus: Focus::Panel,
            ..App::default()
        };
        app.selected.select(Some(0));
        app.view = View::Conflicts;

        let (title, lines) = app.panel();
        assert!(title.contains("2 held"), "{title}");
        assert!(
            lines[0].starts_with("▸") && lines[0].contains("order.js"),
            "{}",
            lines[0]
        );
        assert!(lines[0].contains("sandbox changed 4m ago"), "{}", lines[0]);
        assert!(
            lines[1].starts_with("  ")
                && lines[1].contains("home.isml")
                && lines[1].contains("time unknown"),
            "{}",
            lines[1]
        );
        // The key carries the count, so an open conflict shows without opening the panel.
        assert_eq!(
            app.label(Action::Conflicts).as_deref(),
            Some("conflicts (2)")
        );

        // Overwrite and keep act on the file the cursor points at; the arrows move it.
        assert_eq!(
            app.label(Action::Overwrite).as_deref(),
            Some("overwrite order.js")
        );
        assert_eq!(
            app.label(Action::Keep).as_deref(),
            Some("keep sandbox copy")
        );
        app.move_by(1);
        assert_eq!(app.conflict_cursor, 1);
        assert_eq!(
            app.label(Action::Overwrite).as_deref(),
            Some("overwrite home.isml")
        );
    }

    #[test]
    fn overwrite_and_keep_show_only_in_the_conflicts_panel() {
        let mut watcher = watcher_on(Some("started"), None);
        watcher.status.held = vec![upload::Conflict {
            path: "app_x/cartridge/a.js".into(),
            sandbox_at: None,
            reason: None,
        }];
        let mut app = App {
            watchers: vec![watcher],
            ..App::default()
        };
        app.selected.select(Some(0));
        for view in [View::Uploads, View::SandboxLog, View::LogDiff] {
            app.view = view;
            assert_eq!(app.label(Action::Overwrite), None);
            assert_eq!(app.label(Action::Keep), None);
        }
        app.view = View::Conflicts;
        assert!(app.label(Action::Overwrite).is_some());
        assert!(app.label(Action::Keep).is_some());
    }

    #[test]
    fn the_sandbox_keys_show_only_in_the_sandbox_panel() {
        let mut app = App {
            watchers: vec![watcher_on(Some("started"), None)],
            ..App::default()
        };
        app.selected.select(Some(0));
        for view in [View::Uploads, View::SandboxLog, View::LogDiff] {
            app.view = view;
            assert_eq!(app.label(Action::PowerSandbox), None);
            assert_eq!(app.label(Action::RestartSandbox), None);
        }
        app.view = View::SandboxStatus;
        assert!(app.label(Action::PowerSandbox).is_some());
        assert!(app.label(Action::RestartSandbox).is_some());
        assert_eq!(app.label(Action::SandboxStatus), None);
    }

    #[test]
    fn the_status_panel_says_what_ods_reported_and_why_it_could_not() {
        let mut app = App {
            watchers: vec![watcher_on(Some("stopped"), None)],
            view: View::SandboxStatus,
            ..App::default()
        };
        app.selected.select(Some(0));
        let (title, lines) = app.panel();
        assert_eq!(title, " Sandbox · zzzz-005 ");
        assert!(lines.contains(&"state        stopped".to_string()));

        app.watchers = vec![watcher_on(Some("unknown"), Some("no Sandbox API access"))];
        let lines = app.panel().1;
        assert!(lines.contains(&"ODS said: no Sandbox API access".to_string()));

        let mut elsewhere = watcher_on(None, None);
        elsewhere.label = None;
        app.watchers = vec![elsewhere];
        assert_eq!(app.label(Action::SandboxStatus), None);
        assert!(app.panel().1[0].contains("not an on-demand sandbox"));
    }

    #[test]
    fn only_taking_the_sandbox_down_asks_twice() {
        let mut app = App {
            watchers: vec![watcher_on(Some("started"), None)],
            view: View::SandboxStatus,
            ..App::default()
        };
        app.selected.select(Some(0));
        assert_eq!(
            app.label(Action::PowerSandbox).as_deref(),
            Some("stop sandbox")
        );
        assert!(!app.confirmed(Action::PowerSandbox, "stop sandbox"));
        assert_eq!(app.armed, Some(Action::PowerSandbox));
        assert!(app.confirmed(Action::PowerSandbox, "stop sandbox"));
        assert_eq!(app.armed, None);

        app.watchers = vec![watcher_on(Some("stopped"), None)];
        assert_eq!(
            app.label(Action::PowerSandbox).as_deref(),
            Some("start sandbox")
        );
        assert!(app.confirmed(Action::PowerSandbox, "start sandbox"));
        assert_eq!(app.label(Action::RestartSandbox), None);
    }

    #[test]
    fn a_key_that_does_not_fit_goes_whole_to_the_next_line() {
        let keys = vec![
            key("q", "quit".to_string()),
            key("S", "stop sandbox".to_string()),
        ];
        let lines = wrapped(keys, 20);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1].to_string(), " S stop sandbox ");
        assert_eq!(wrapped(Vec::new(), 20).len(), 1);
    }

    #[test]
    fn shows_a_log_line_without_its_colours() {
        assert_eq!(strip_ansi("\u{1b}[32mOK\u{1b}[0m done"), "OK done");
    }

    #[test]
    fn the_state_says_when_the_sandbox_is_down_and_when_the_watcher_hangs() {
        let mut stopped = watcher_on(Some("stopped"), None);
        stopped.heartbeat = None;
        assert_eq!(stopped.state().0, "stopped (SB down)");
        assert_eq!(watcher_on(Some("started"), None).state().0, "synced");

        let mut waiting = watcher_on(Some("started"), None);
        waiting.status.down = Some("sandbox unavailable (operation timed out)".into());
        assert_eq!(waiting.state().0, "waiting (SB down)");
        let mut synced = watcher_on(Some("stopped"), None);
        synced.status.down = None;
        assert_eq!(synced.state().0, "synced");

        let mut hung = watcher_on(Some("started"), None);
        (hung.heartbeat, hung.process) = (Some(5352), true);
        assert_eq!(hung.state().0, "stalled");
        let mut app = App {
            watchers: vec![hung],
            ..App::default()
        };
        app.selected.select(Some(0));
        assert_eq!(app.label(Action::StartWatcher).as_deref(), Some("restart"));
    }

    #[test]
    fn a_stopped_watcher_is_flagged_in_red_not_dimmed() {
        let mut down = watcher_on(None, None);
        (down.heartbeat, down.process) = (None, false);
        assert!(down.stopped());
        assert_eq!(down.state(), ("stopped".to_string(), Color::Red));

        let mut hung = watcher_on(None, None);
        (hung.heartbeat, hung.process) = (Some(5352), true);
        assert!(!hung.stopped(), "a live-but-stalled watcher is not stopped");

        let live = watcher_on(None, None);
        assert!(!live.stopped(), "a beating watcher is not stopped");
    }

    #[test]
    fn quitting_arms_only_when_a_cwd_watcher_runs() {
        let mut app = App::default();
        assert!(app.request_quit(), "no cwd watcher - quit leaves at once");
        assert!(!app.quitting);

        app.cwd_watcher = true;
        assert!(
            !app.request_quit(),
            "a cwd watcher - first quit arms, does not leave"
        );
        assert!(app.quitting);
        assert!(app.notice.unwrap().contains("stop the watcher"));
    }

    #[test]
    fn a_push_to_a_sandbox_known_to_be_down_asks_twice() {
        let mut stopped = watcher_on(Some("stopped"), None);
        stopped.heartbeat = None;
        let mut app = App {
            watchers: vec![stopped],
            ..App::default()
        };
        app.selected.select(Some(0));
        assert!(!app.confirmed(Action::Push, "push"));
        assert!(app.notice.as_deref().unwrap().contains("ODS says stopped"));
        assert!(app.confirmed(Action::Push, "push"));

        app.watchers = vec![watcher_on(Some("started"), None)];
        assert!(app.confirmed(Action::Push, "push"));
    }

    #[test]
    fn the_focus_and_the_panel_shown_are_marked() {
        let mut app = App {
            watchers: vec![watcher_on(Some("started"), None)],
            ..App::default()
        };
        app.selected.select(Some(0));
        let watchers = screen(&mut app, 140, 24);
        assert!(watchers.contains("▶ Watchers"));
        assert!(watchers.contains(" Uploads · develop "));
        assert!(!watchers.contains("▶ Uploads"));
        assert!(watchers.contains(" u uploads "));

        // Switching view keeps the menu focus; Tab is what steps into the panel.
        app.show(View::LogDiff);
        app.focus = Focus::Panel;
        let panel = screen(&mut app, 140, 24);
        assert!(panel.contains("▶ log-diff · develop"));
        assert!(!panel.contains("▶ Watchers"));
        assert!(panel.contains(" d log-diff "));
    }
}
