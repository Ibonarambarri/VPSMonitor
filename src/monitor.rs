//! Watches one VPS with two sleeping threads: one for SSH and one for Coolify.

use crate::alerts::{Alert, Alerts, FAILURES_BEFORE_DOWN, Health, Notification, Source, for_projects};
use crate::config::{Preferences, Profile, load_token};
use crate::coolify::{Client, Project};
use crate::metrics::Metrics;
use crate::ssh::Session;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const LIVE: Duration = Duration::from_secs(2);
const RETRY: Duration = Duration::from_secs(15);
const SLOW: Duration = Duration::from_secs(30);

#[derive(Clone, Copy)]
pub enum Command {
    /// The menu is open.
    Live(bool),
    /// The Mac sleeps or has no network.
    Pause,
    /// Start again after a delay, with a new connection.
    Resume(Duration),
}

#[derive(Default)]
pub struct State {
    pub metrics: Option<Metrics>,
    pub ssh_error: Option<String>,
    pub projects: Option<Vec<Project>>,
    pub coolify_error: Option<String>,
    pub alerts: Alerts,
    /// As read from the Keychain; `None` until then.
    pub token: Option<String>,
}

pub struct Monitor {
    pub profile: Profile,
    state: Arc<Mutex<State>>,
    threads: Vec<Sender<Command>>,
}

/// Called from the worker threads after every check.
pub type OnChange = fn(profile_id: &str, notifications: Vec<Notification>);

impl Monitor {
    /// Dropping the monitor closes its channels, which ends the threads.
    pub fn start(profile: Profile, preferences: Preferences, paused: bool, on_change: OnChange) -> Monitor {
        let state = Arc::new(Mutex::new(State::default()));
        let mut threads = Vec::new();
        let mut spawn = |name: &str, configured: bool, run: fn(Worker)| {
            if !configured {
                return;
            }
            let (sender, commands) = channel();
            let worker = Worker {
                profile: profile.clone(),
                preferences,
                state: state.clone(),
                on_change,
                pacer: Pacer { commands, live: false, paused, last: None, next: Instant::now() },
            };
            let thread = std::thread::Builder::new().name(name.into()).stack_size(256 * 1024);
            thread.spawn(move || run(worker)).expect("the system can create a thread");
            threads.push(sender);
        };
        spawn("ssh", !profile.configuration.host.trim().is_empty(), watch_ssh);
        spawn("coolify", !profile.configuration.coolify_url.trim().is_empty(), watch_coolify);
        Monitor { profile, state, threads }
    }

    #[cfg(debug_assertions)]
    pub fn with_state(profile: Profile, state: State) -> Monitor {
        Monitor { profile, state: Arc::new(Mutex::new(state)), threads: Vec::new() }
    }

    pub fn send(&self, command: Command) {
        for thread in &self.threads {
            let _ = thread.send(command);
        }
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
}

impl State {
    pub fn health(&self) -> Health {
        let checked = if self.metrics.is_some() || self.projects.is_some() { Health::Healthy } else { Health::Unknown };
        self.alerts.active.iter().map(|a| a.health).max().unwrap_or(checked)
    }
}

struct Worker {
    profile: Profile,
    preferences: Preferences,
    state: Arc<Mutex<State>>,
    on_change: OnChange,
    pacer: Pacer,
}

struct Pacer {
    commands: Receiver<Command>,
    live: bool,
    paused: bool,
    last: Option<Instant>,
    next: Instant,
}

enum Wake {
    Check,
    /// Check after a pause: the old connection is gone.
    CheckAgain,
    Stop,
}

impl Pacer {
    /// Sleeps until the next check is due. No timer runs while paused.
    fn wait(&mut self, interval: impl Fn(bool) -> Duration) -> Wake {
        let mut resumed = false;
        if let Some(last) = self.last {
            self.next = last + interval(self.live);
        }
        loop {
            let command = if self.paused {
                self.commands.recv().map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                self.commands.recv_timeout(self.next.saturating_duration_since(Instant::now()))
            };
            match command {
                Ok(Command::Live(live)) => {
                    self.live = live;
                    if let Some(last) = self.last
                        && !resumed
                    {
                        self.next = last + interval(live);
                    }
                }
                Ok(Command::Pause) => self.paused = true,
                Ok(Command::Resume(delay)) => {
                    self.paused = false;
                    resumed = true;
                    self.next = Instant::now() + delay;
                }
                Err(RecvTimeoutError::Timeout) => {
                    return if resumed { Wake::CheckAgain } else { Wake::Check };
                }
                Err(RecvTimeoutError::Disconnected) => return Wake::Stop,
            }
        }
    }

    /// Commands may have arrived during a check; its result no longer matters if the app
    /// paused or dropped this monitor.
    fn finish_check(&mut self) -> bool {
        self.last = Some(Instant::now());
        loop {
            match self.commands.try_recv() {
                Ok(Command::Live(live)) => self.live = live,
                Ok(Command::Pause) => {
                    self.paused = true;
                    return false;
                }
                Ok(Command::Resume(delay)) => {
                    self.paused = false;
                    self.last = None;
                    self.next = Instant::now() + delay;
                    return false;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return true,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => return false,
            }
        }
    }
}

fn watch_ssh(mut worker: Worker) {
    let base = Duration::from_secs_f64(worker.preferences.interval);
    let mut session: Option<Session> = None;
    let mut metrics = Metrics::default();
    let mut last_full: Option<Instant> = None;
    let mut failures = 0;
    loop {
        let warming_up = session.is_some() && metrics.cpu.is_none();
        match worker.pacer.wait(|live| match () {
            _ if failures > 0 => base.min(RETRY),
            _ if warming_up => Duration::from_secs(1),
            _ if live => LIVE,
            _ => base,
        }) {
            Wake::Stop => return,
            Wake::Check => {}
            Wake::CheckAgain => {
                session = None;
                failures = 0;
            }
        }

        let full = last_full.is_none_or(|t| t.elapsed() + Duration::from_secs(1) >= SLOW);
        let reused = session.is_some();
        let mut result = check_ssh(&worker.profile, &mut session, &mut metrics, full);
        if result.is_err() && reused {
            // An idle connection may die for many reasons; only a new one says if the server is down.
            result = check_ssh(&worker.profile, &mut session, &mut metrics, full);
        }
        if !worker.pacer.finish_check() {
            session = None;
            continue;
        }

        let now = Instant::now();
        let mut notifications = Vec::new();
        {
            let mut state = worker.state.lock().unwrap();
            let mut down = Vec::new();
            match result {
                Ok(()) => {
                    failures = 0;
                    if full {
                        last_full = Some(now);
                    }
                    state.ssh_error = None;
                    let candidates = state.alerts.for_metrics(&metrics, &worker.preferences);
                    notifications = state.alerts.update(Source::Metrics, candidates, now);
                    state.metrics = Some(metrics.clone());
                }
                Err(error) => {
                    failures += 1;
                    last_full = None;
                    state.alerts.forget_pending();
                    if failures >= FAILURES_BEFORE_DOWN {
                        down.push(Alert::new(Source::Ssh, "ssh", Health::Critical, "Servidor sin respuesta", &error));
                    }
                    state.ssh_error = Some(error);
                }
            }
            notifications.extend(state.alerts.update(Source::Ssh, down, now));
        }
        (worker.on_change)(&worker.profile.id, notifications);
    }
}

fn check_ssh(profile: &Profile, session: &mut Option<Session>, metrics: &mut Metrics, full: bool) -> Result<(), String> {
    let mut connection = match session.take() {
        Some(connection) => connection,
        None => {
            metrics.restart_cpu();
            Session::open(&profile.configuration)?
        }
    };
    metrics.update(&connection.sample(full)?)?;
    *session = Some(connection);
    Ok(())
}

fn watch_coolify(mut worker: Worker) {
    let base = Duration::from_secs_f64(worker.preferences.interval).max(SLOW);
    let token = load_token(&worker.profile.id).unwrap_or_default();
    worker.state.lock().unwrap().token = Some(token.clone());
    let mut client = Client::new(&worker.profile.configuration.coolify_url, &token);
    let mut failures = 0;
    loop {
        match worker.pacer.wait(|live| match () {
            _ if failures > 0 => RETRY,
            _ if live => SLOW,
            _ => base,
        }) {
            Wake::Stop => return,
            Wake::Check => {}
            Wake::CheckAgain => failures = 0,
        }
        let result = client.as_mut().map_err(|e| e.clone()).and_then(Client::fetch);
        if !worker.pacer.finish_check() {
            continue;
        }

        let now = Instant::now();
        let mut notifications = Vec::new();
        {
            let mut state = worker.state.lock().unwrap();
            let mut down = Vec::new();
            match result {
                Ok(projects) => {
                    failures = 0;
                    state.coolify_error = None;
                    notifications = state.alerts.update(Source::Resources, for_projects(&projects), now);
                    state.projects = Some(projects);
                }
                Err(error) => {
                    failures += 1;
                    if failures >= FAILURES_BEFORE_DOWN {
                        down.push(Alert::new(Source::Coolify, "coolify", Health::Warning, "Coolify no responde", &error));
                    }
                    state.coolify_error = Some(error);
                }
            }
            notifications.extend(state.alerts.update(Source::Coolify, down, now));
        }
        (worker.on_change)(&worker.profile.id, notifications);
    }
}
