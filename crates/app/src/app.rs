use std::collections::VecDeque;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

use gpui_kit::component::input::{Enter, Escape, Input, InputState};
use gpui_kit::component::scroll::ScrollableElement;
#[cfg(not(windows))]
use gpui_kit::component::TitleBar;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use ssh_dash_core::{
    delete_remote, download_file, fetch_metrics, format_mac, generate_key, infer_device_kind,
    install_public_key, join_remote, list_remote_dir, load_local_keys, load_ssh_config,
    parent_remote, probe_host, read_remote_text, run_remote_command, ssh_shell_command,
    upload_file, DeviceKind, Favorite, HostStatus, KeyInfo, PersistedState, ProbeResult,
    RemoteEntry, RemoteListing, RemoteMetrics, SshHost, StateStore, TunnelDef, WakeDestination,
};

use crate::brand::*;
use crate::tunnel::{TunnelPoll, TunnelProcess, TunnelSide};
use crate::wake::{wake_and_wait, WaitResult};

mod comparison;
mod discovery;
mod favorites;
mod history;
mod networks;
#[cfg(all(windows, target_arch = "x86_64"))]
mod updates;

use discovery::DiscoveryPanel;
use history::ProbeHistory;

const TCP_TIMEOUT: Duration = Duration::from_millis(2500);
const MAX_TERM_LINES: usize = 500;

fn push_term_line_capped(lines: &mut VecDeque<TermLine>, line: TermLine) {
    lines.push_back(line);
    while lines.len() > MAX_TERM_LINES {
        lines.pop_front();
    }
}

fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("creazione del runtime tokio")
    })
}

fn status_color(status: HostStatus) -> Rgba {
    match status {
        HostStatus::Online => rgb(ACCENT),
        HostStatus::AuthFailed => rgb(AMBER),
        HostStatus::SshUnreachable => rgb(AMBER),
        HostStatus::AdbUnreachable => rgb(AMBER),
        HostStatus::AdbUnauthorized => rgb(AMBER),
        HostStatus::Offline => rgb(RED),
        HostStatus::Unknown => rgb(GRAY),
    }
}

fn display_name(name: &str) -> String {
    let total = name.chars().count();
    if total <= 64 {
        name.to_string()
    } else {
        let head: String = name.chars().take(61).collect();
        format!("{head}…")
    }
}

fn format_size(size: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = size as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{size} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

struct HostState {
    result: ProbeResult,
    checked_at: Option<Instant>,
    history: ProbeHistory,
}

impl HostState {
    fn waiting() -> Self {
        Self {
            result: ProbeResult::pending(),
            checked_at: None,
            history: ProbeHistory::default(),
        }
    }

    fn latency_text(&self) -> String {
        match (self.result.status, self.result.latency_ms) {
            (HostStatus::Online, Some(ms)) => format!("{ms} ms"),
            _ => String::new(),
        }
    }

    fn checked_text(&self) -> String {
        match self.checked_at {
            Some(at) => format!("{}s fa", at.elapsed().as_secs()),
            None => "mai".to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Overview,
    Comparison,
    Networks,
    Files,
    Terminal,
    Metrics,
    Favorites,
    Tunnels,
    Keys,
}

fn wake_tab(destination: WakeDestination) -> Tab {
    match destination {
        WakeDestination::Overview => Tab::Overview,
        WakeDestination::Files => Tab::Files,
        WakeDestination::Terminal => Tab::Terminal,
        WakeDestination::Metrics => Tab::Metrics,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TermKind {
    Command,
    Output,
    Error,
}

#[derive(Debug, Clone)]
struct TermLine {
    kind: TermKind,
    text: String,
}

enum TermEvent {
    Line(TermKind, String),
    Exited,
}

struct TermSession {
    child: tokio::process::Child,
    stdin_tx: tokio::sync::mpsc::UnboundedSender<String>,
}

struct TunnelEntry {
    id: u64,
    host_alias: String,
    side: TunnelSide,
    local_port: u16,
    remote_host: String,
    remote_port: u16,
    child: Option<TunnelProcess>,
    status: TunnelStatus,
}

#[derive(Debug, PartialEq, Eq)]
enum TunnelStatus {
    Saved,
    Starting,
    Active,
    Stopped,
    Failed(String),
}

impl TunnelStatus {
    fn label(&self) -> String {
        match self {
            Self::Saved => "Salvato".into(),
            Self::Starting => "Avvio in corso…".into(),
            Self::Active => "Attivo".into(),
            Self::Stopped => "Fermato".into(),
            Self::Failed(error) => format!("Errore · {error}"),
        }
    }

    fn color(&self) -> Rgba {
        rgb(match self {
            Self::Active => ACCENT,
            Self::Starting => AMBER,
            Self::Failed(_) => ERROR_TEXT,
            Self::Saved | Self::Stopped => MUTED,
        })
    }
}

fn show_toast(title: String, body: String) {
    std::thread::spawn(move || {
        let _ = notify_rust::Notification::new()
            .summary(&title)
            .body(&body)
            .show();
    });
}

pub struct SshDashApp {
    focus_handle: FocusHandle,
    hosts: Vec<SshHost>,
    states: Vec<HostState>,
    selected: usize,
    scanning: bool,
    scan_generation: u64,
    scan_cycle: u64,
    scan_task: Option<tokio::task::AbortHandle>,
    logo: Arc<Image>,
    #[cfg(all(windows, target_arch = "x86_64"))]
    update: crate::updater::Status,
    hosts_loading: bool,
    last_refresh: Option<Instant>,
    ssh_details_open: bool,
    settings_open: bool,
    notice: Option<String>,
    auto_selected: bool,
    persisted: PersistedState,
    state_saves: Option<tokio::sync::mpsc::UnboundedSender<PersistedState>>,
    state_saved: Option<tokio::sync::oneshot::Receiver<()>>,
    state_notice: Option<String>,
    state_save_error: Option<String>,
    _on_quit: Subscription,
    wake_task: Option<tokio::task::AbortHandle>,
    wake_generation: u64,
    favorite_form_open: bool,
    favorite_name_input: Entity<InputState>,
    favorite_command_input: Entity<InputState>,
    rename_input: Entity<InputState>,
    rename_open: bool,
    pending_rename: bool,
    term_input: Entity<InputState>,
    term_lines: VecDeque<TermLine>,
    term_busy: bool,
    term_generation: u64,
    term_session: Option<TermSession>,
    term_session_generation: u64,
    pending_session: bool,
    tun_local_input: Entity<InputState>,
    tun_host_input: Entity<InputState>,
    tun_remote_input: Entity<InputState>,
    tunnel_side: TunnelSide,
    tunnels: Vec<TunnelEntry>,
    next_tunnel_id: u64,
    tunnel_polling: bool,
    metrics_data: Option<RemoteMetrics>,
    metrics_loading: bool,
    metrics_error: Option<String>,
    metrics_generation: u64,
    last_window_save: Option<Instant>,
    prev_memory_pct: Option<f64>,
    prev_disk_pct: Option<f64>,
    keys: Vec<KeyInfo>,
    keys_loading: bool,
    keys_error: Option<String>,
    keys_generation: u64,
    selected_key: Option<usize>,
    key_name_input: Entity<InputState>,
    discovery: DiscoveryPanel,
    network: networks::NetworkPanel,
    toast_cooldown: std::collections::HashMap<String, Instant>,
    tab: Tab,
    files_path: String,
    files_entries: Vec<RemoteEntry>,
    files_loading: bool,
    files_error: Option<String>,
    files_generation: u64,
    files_write_pending: bool,
    files_notice: Option<String>,
    preview_generation: u64,
    selected_file: Option<usize>,
    preview_text: Option<String>,
    preview_name: Option<String>,
    confirm_delete: bool,
}

impl SshDashApp {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        mut state_store: StateStore,
        persisted: PersistedState,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let state_notice = state_store.notice().map(str::to_string);
        let (state_saves, mut saves) = tokio::sync::mpsc::unbounded_channel::<PersistedState>();
        let (result_tx, mut results) = tokio::sync::mpsc::unbounded_channel();
        let (done_tx, state_saved) = tokio::sync::oneshot::channel();
        runtime().spawn_blocking(move || {
            while let Some(mut state) = saves.blocking_recv() {
                while let Ok(latest) = saves.try_recv() {
                    state = latest;
                }
                let _ = result_tx.send(state_store.save(&state));
            }
            let _ = done_tx.send(());
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            while let Some(result) = results.recv().await {
                if this
                    .update(cx, |app, cx| {
                        let message = result.err().map(|error| {
                            log::warn!("salvataggio impostazioni fallito: {error}");
                            format!("Impostazioni non salvate: {error}")
                        });
                        if app.state_save_error != message {
                            app.state_save_error = message;
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let on_quit = cx.on_app_quit(|app, _| {
            app.cancel_scan();
            if let Some(mut session) = app.term_session.take() {
                let _ = session.child.start_kill();
            }
            for tunnel in &mut app.tunnels {
                tunnel.child.take();
            }
            app.cancel_wake();
            app.state_saves.take();
            let saved = app.state_saved.take();
            async move {
                if let Some(saved) = saved {
                    let _ = saved.await;
                }
            }
        });
        let favorite_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Nome, es. Uptime"));
        let favorite_command_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Comando, es. uptime"));
        cx.observe(&favorite_name_input, |_, _, cx| cx.notify())
            .detach();
        cx.observe(&favorite_command_input, |_, _, cx| cx.notify())
            .detach();
        let rename_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Alias personalizzato (vuoto = nome originale)")
        });
        let term_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Comando remoto, es. hostname"));
        let tun_local_input = cx.new(|cx| InputState::new(window, cx).placeholder("8080"));
        let tun_host_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Host remoto (vuoto = IP host)"));
        let tun_remote_input = cx.new(|cx| InputState::new(window, cx).placeholder("22"));
        tun_local_input.update(cx, |input, cx| input.set_value("8080", window, cx));
        tun_remote_input.update(cx, |input, cx| input.set_value("22", window, cx));
        let key_name_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Nome nuova chiave, es. id_ed25519_lavoro")
        });
        key_name_input.update(cx, |input, cx| {
            input.set_value("id_ed25519_ssh-dash", window, cx)
        });
        let discovery = DiscoveryPanel::new(window, cx);
        let restored_tunnels: Vec<TunnelEntry> = persisted
            .tunnels
            .iter()
            .enumerate()
            .map(|(index, def)| TunnelEntry {
                id: index as u64 + 1,
                host_alias: def.host_alias.clone(),
                side: if def.side == "-R" {
                    TunnelSide::Remote
                } else {
                    TunnelSide::Local
                },
                local_port: def.local_port,
                remote_host: def.remote_host.clone(),
                remote_port: def.remote_port,
                child: None,
                status: TunnelStatus::Saved,
            })
            .collect();
        let next_tunnel_id = restored_tunnels.len() as u64 + 1;
        let mut app = Self {
            focus_handle: focus_handle.clone(),
            hosts: Vec::new(),
            states: Vec::new(),
            selected: 0,
            scanning: false,
            #[cfg(all(windows, target_arch = "x86_64"))]
            update: crate::updater::initial_status(),
            scan_generation: 0,
            scan_cycle: 0,
            scan_task: None,
            logo: Arc::new(Image::from_bytes(
                ImageFormat::Png,
                include_bytes!("../../../assets/logo.png").to_vec(),
            )),
            hosts_loading: false,
            last_refresh: None,
            ssh_details_open: false,
            settings_open: false,
            notice: None,
            auto_selected: false,
            persisted,
            state_saves: Some(state_saves),
            state_saved: Some(state_saved),
            state_notice,
            state_save_error: None,
            _on_quit: on_quit,
            wake_task: None,
            wake_generation: 0,
            favorite_form_open: false,
            favorite_name_input,
            favorite_command_input,
            rename_input,
            rename_open: false,
            pending_rename: false,
            term_input,
            term_lines: VecDeque::new(),
            term_busy: false,
            term_generation: 0,
            term_session: None,
            term_session_generation: 0,
            pending_session: false,
            tun_local_input,
            tun_host_input,
            tun_remote_input,
            tunnel_side: TunnelSide::Local,
            tunnels: restored_tunnels,
            next_tunnel_id,
            tunnel_polling: false,
            metrics_data: None,
            metrics_loading: false,
            metrics_error: None,
            metrics_generation: 0,
            last_window_save: None,
            prev_memory_pct: None,
            prev_disk_pct: None,
            keys: Vec::new(),
            keys_loading: false,
            keys_error: None,
            keys_generation: 0,
            selected_key: None,
            key_name_input,
            discovery,
            network: networks::NetworkPanel::new(window, cx),
            toast_cooldown: std::collections::HashMap::new(),
            tab: Tab::Overview,
            files_path: String::new(),
            files_entries: Vec::new(),
            files_loading: false,
            files_error: None,
            files_generation: 0,
            files_write_pending: false,
            files_notice: None,
            preview_generation: 0,
            selected_file: None,
            preview_text: None,
            preview_name: None,
            confirm_delete: false,
        };
        focus_handle.focus(window, cx);
        app.reload_hosts(cx);
        app.start_network_watch(cx);
        app.start_auto_refresh(cx);
        #[cfg(all(windows, target_arch = "x86_64"))]
        app.start_update_checks(cx);
        app
    }

    pub(super) fn cancel_scan(&mut self) {
        self.scan_generation += 1;
        self.scanning = false;
        if let Some(task) = self.scan_task.take() {
            task.abort();
        }
    }

    fn push_term_line(&mut self, line: TermLine) {
        push_term_line_capped(&mut self.term_lines, line);
    }

    fn start_scan(&mut self, cx: &mut Context<Self>) {
        if !self.network.checked || self.hosts_loading || self.scanning {
            return;
        }
        if !self.recover_unknown_network(cx) {
            self.scan_in_scope(cx);
        }
    }

    fn scan_in_scope(&mut self, cx: &mut Context<Self>) {
        let hosts: Vec<_> = self
            .hosts
            .iter()
            .enumerate()
            .filter(|(_, host)| self.host_in_scope(host))
            .map(|(index, host)| (index, host.clone()))
            .collect();
        if hosts.is_empty() {
            return;
        }
        if let Some(prev) = self.scan_task.take() {
            prev.abort();
        }
        self.scanning = true;
        self.scan_cycle += 1;
        let cycle = self.scan_cycle;
        cx.notify();

        let generation = self.scan_generation;
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<(usize, ProbeResult)>();

        let handle = runtime().spawn(async move {
            let mut tasks = tokio::task::JoinSet::new();
            for (index, host) in hosts {
                let sender = sender.clone();
                tasks.spawn(async move {
                    let result = probe_host(&host, TCP_TIMEOUT).await;
                    let _ = sender.send((index, result));
                });
            }
            drop(sender);
            while tasks.join_next().await.is_some() {}
        });
        self.scan_task = Some(handle.abort_handle());

        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            while let Some((index, result)) = receiver.recv().await {
                let updated = this.update(cx, |app, cx| {
                    if app.scan_generation != generation {
                        return;
                    }
                    let Some(host) = app.hosts.get(index).cloned() else {
                        cx.notify();
                        return;
                    };
                    let previous = app.states.get(index).map(|state| state.result.status);
                    let new_status = result.status;
                    let result_detail = result.detail.clone();
                    let result_mac = result.mac;
                    if let Some(state) = app.states.get_mut(index) {
                        state
                            .history
                            .record(cycle, result.status, result.latency_ms);
                        state.result = result;
                        state.checked_at = Some(Instant::now());
                    }
                    if let Some(mac) = result_mac {
                        if app.persisted.set_mac(&host.alias, mac) {
                            app.persist_settings();
                        }
                    }
                    if let Some(previous_status) = previous {
                        if previous_status.is_online() && !new_status.is_online() {
                            app.toast_host_down(&host.alias, new_status, result_detail);
                        } else if !previous_status.is_online()
                            && previous_status != HostStatus::Unknown
                            && new_status.is_online()
                        {
                            app.toast_host_up(&host.alias);
                        }
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |app, cx| {
                if app.scan_generation != generation {
                    return;
                }
                app.scanning = false;
                app.scan_task = None;
                app.last_refresh = Some(Instant::now());
                if !app.auto_selected {
                    app.auto_selected = true;
                    let startup_tab = app.tab;
                    if let Some(index) = app.states.iter().position(|s| s.result.status.is_online())
                    {
                        if index != app.selected {
                            app.select_host(index);
                        }
                    }
                    app.set_tab(startup_tab, cx);
                }
                if app.pending_session {
                    app.pending_session = false;
                    let selected_online = app
                        .hosts
                        .get(app.selected)
                        .and_then(|_| app.states.get(app.selected))
                        .map(|state| state.result.status.is_online())
                        .unwrap_or(false);
                    if selected_online && app.tab == Tab::Terminal {
                        app.start_terminal_session(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_auto_refresh(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this: WeakEntity<Self>, cx| loop {
            let interval = match this.update(cx, |app, _cx| app.persisted.refresh_interval()) {
                Ok(interval) => interval,
                Err(_) => break,
            };
            cx.background_executor().timer(interval).await;
            if this
                .update(cx, |app, cx| {
                    app.start_scan(cx);
                })
                .is_err()
            {
                break;
            }
        })
        .detach();
    }

    fn wake_selected(&mut self, cx: &mut Context<Self>) {
        // Wake-on-LAN/coppia SSH non si applica ai device ADB.
        let Some(host) = self
            .selected_connection()
            .filter(|host| host.is_direct() && !host.is_adb())
        else {
            return;
        };
        if self.wake_task.is_some() {
            return;
        }
        let cached_mac = self
            .persisted
            .profile_mac(&host.alias, host.alternate_aliases());
        let destination = self.wake_destination(&host);
        let name = self.host_display(&host.alias);
        let generation = self.wake_generation;
        self.notice = Some(format!("In attesa di SSH su {name}…"));
        let target = host.clone();
        let task = runtime().spawn(async move { wake_and_wait(&target, cached_mac).await });
        self.wake_task = Some(task.abort_handle());
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let result = task.await.map_err(|error| error.to_string()).and_then(|result| result);
            let _ = this.update(cx, |app, cx| {
                if app.wake_generation != generation {
                    return;
                }
                app.wake_task = None;
                if !app.hosts.get(app.selected).is_some_and(|current| current.same_profile(&host)) {
                    return;
                }
                match result {
                    Ok(result) => {
                        let (probe, message, connect) = match result.status {
                            WaitResult::Connected(probe) => (probe, format!("{name} è online"), true),
                            WaitResult::AuthFailed(probe) => (probe, format!("{name} risponde, ma l’autenticazione SSH è fallita"), false),
                            WaitResult::TimedOut(probe) => (probe, format!("Wake-on-LAN inviato. SSH su {name} non è disponibile dopo 90 secondi"), false),
                        };
                        if let Some(mac) = probe.mac.or(result.mac) {
                            if app.persisted.set_mac(&host.alias, mac) {
                                app.persist_settings();
                            }
                        }
                        let detail = probe.detail.clone();
                        if let Some(state) = app.states.get_mut(app.selected) {
                            state.result = probe;
                            state.checked_at = Some(Instant::now());
                        }
                        app.notice = Some(if let Some(detail) = detail {
                            format!("{message} · {detail}")
                        } else {
                            message
                        });
                        if connect {
                            app.set_tab(wake_tab(destination), cx);
                        }
                    }
                    Err(error) => app.notice = Some(error),
                }
                cx.notify();
            });
        }).detach();
    }

    fn cancel_wake(&mut self) {
        if let Some(task) = self.wake_task.take() {
            self.wake_generation += 1;
            task.abort();
            self.notice = None;
        }
    }

    fn wake_destination(&self, host: &SshHost) -> WakeDestination {
        self.persisted
            .host_preferences(&host.alias, host.alternate_aliases())
            .map(|preferences| preferences.wake_destination)
            .unwrap_or_default()
    }

    fn set_wake_destination(&mut self, destination: WakeDestination, cx: &mut Context<Self>) {
        let Some(host) = self.selected_connection() else {
            return;
        };
        self.persisted
            .edit_host_preferences(&host.alias, host.alternate_aliases())
            .wake_destination = destination;
        self.persist_settings();
        cx.notify();
    }

    fn select_host(&mut self, index: usize) {
        self.cancel_wake();
        self.favorite_form_open = false;
        self.selected = index;
        self.ssh_details_open = false;
        if !matches!(self.tab, Tab::Comparison | Tab::Networks) {
            self.tab = Tab::Overview;
        }
        self.rename_open = false;
        self.term_session_generation += 1;
        if let Some(mut session) = self.term_session.take() {
            let _ = session.child.start_kill();
        }
        self.term_generation += 1;
        self.term_lines.clear();
        self.term_busy = false;
        self.metrics_generation += 1;
        self.metrics_data = None;
        self.metrics_loading = false;
        self.metrics_error = None;
        self.files_generation += 1;
        self.files_path.clear();
        self.files_notice = None;
        self.files_entries.clear();
        self.files_loading = false;
        self.files_error = None;
        self.selected_file = None;
        self.preview_text = None;
        self.preview_name = None;
        self.confirm_delete = false;
    }

    fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
        match tab {
            Tab::Files => {
                if self.files_path.is_empty()
                    && self.files_entries.is_empty()
                    && !self.files_loading
                {
                    self.load_files(String::new(), cx);
                } else {
                    cx.notify();
                }
            }
            Tab::Metrics => {
                if self.metrics_data.is_none() && !self.metrics_loading {
                    self.fetch_metrics_selected(cx);
                } else {
                    cx.notify();
                }
            }
            Tab::Keys => {
                if self.keys.is_empty() && !self.keys_loading {
                    self.load_keys(cx);
                } else {
                    cx.notify();
                }
            }
            _ => cx.notify(),
        }
    }

    fn open_files_tab(&mut self, cx: &mut Context<Self>) {
        self.set_tab(Tab::Files, cx);
    }

    pub fn open_tab_at_startup(&mut self, name: &str, cx: &mut Context<Self>) {
        match name {
            "terminal" => self.set_tab(Tab::Terminal, cx),
            "metrics" => self.set_tab(Tab::Metrics, cx),
            "comparison" => self.set_tab(Tab::Comparison, cx),
            "networks" => self.set_tab(Tab::Networks, cx),
            "tunnels" => self.set_tab(Tab::Tunnels, cx),
            "keys" => self.set_tab(Tab::Keys, cx),
            "favorites" => self.set_tab(Tab::Favorites, cx),
            _ => self.open_files_tab(cx),
        }
    }

    pub fn start_rename_at_startup(&mut self) {
        self.pending_rename = true;
    }

    fn reload_files(&mut self, cx: &mut Context<Self>) {
        let path = self.files_path.clone();
        self.load_files(path, cx);
    }

    fn go_parent(&mut self, cx: &mut Context<Self>) {
        if self.files_path.is_empty() {
            return;
        }
        let parent = parent_remote(&self.files_path);
        if parent != self.files_path {
            self.load_files(parent, cx);
        }
    }

    fn load_files(&mut self, path: String, cx: &mut Context<Self>) {
        let Some(host) = self.selected_connection() else {
            return;
        };
        self.files_generation += 1;
        let generation = self.files_generation;
        if self.files_write_pending {
            self.files_notice = None;
        }
        self.files_loading = true;
        self.files_error = None;
        self.confirm_delete = false;
        cx.notify();

        let (sender, mut receiver) =
            tokio::sync::mpsc::unbounded_channel::<(u64, Result<RemoteListing, String>)>();
        runtime().spawn(async move {
            let result = list_remote_dir(&host, &path).await;
            let _ = sender.send((generation, result));
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            if let Some((generation, result)) = receiver.recv().await {
                let _ = this.update(cx, |app, cx| {
                    if app.files_generation != generation {
                        return;
                    }
                    app.files_loading = false;
                    match result {
                        Ok(listing) => {
                            app.files_path = listing.path;
                            app.files_entries = listing.entries;
                            app.selected_file = None;
                            app.preview_text = None;
                            app.preview_name = None;
                        }
                        Err(error) => {
                            app.files_error = Some(error);
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn on_entry_click(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.files_entries.get(index).cloned() else {
            return;
        };
        if entry.is_dir {
            self.load_files(entry.path, cx);
        } else {
            self.selected_file = Some(index);
            self.preview_generation += 1;
            self.preview_text = None;
            self.preview_name = None;
            self.confirm_delete = false;
            cx.notify();
        }
    }

    fn cancel_delete(&mut self, cx: &mut Context<Self>) {
        self.confirm_delete = false;
        cx.notify();
    }

    fn selected_entry(&self) -> Option<RemoteEntry> {
        self.selected_file
            .and_then(|index| self.files_entries.get(index).cloned())
    }

    fn download_selected(&mut self, cx: &mut Context<Self>) {
        if self.files_loading {
            return;
        }
        let (Some(entry), Some(host)) = (self.selected_entry(), self.selected_connection()) else {
            return;
        };
        let Some(dest) = rfd::FileDialog::new()
            .set_file_name(&entry.name)
            .save_file()
        else {
            return;
        };
        let generation = self.files_generation;
        self.files_error = None;
        self.files_notice = Some(format!("Download di {} in corso…", entry.name));
        cx.notify();
        let task = runtime().spawn(async move {
            download_file(&host, &entry.path, &dest)
                .await
                .map(|()| dest)
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let result = task
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = this.update(cx, |app, cx| {
                if app.files_generation != generation {
                    return;
                }
                app.files_notice = None;
                match result {
                    Ok(path) => app.files_notice = Some(format!("Scaricato in {}", path.display())),
                    Err(error) => app.files_error = Some(format!("Download fallito: {error}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn upload_selected(&mut self, cx: &mut Context<Self>) {
        if self.files_loading || self.files_write_pending || self.files_path.is_empty() {
            return;
        }
        let Some(host) = self.selected_connection() else {
            return;
        };
        let Some(local) = rfd::FileDialog::new().pick_file() else {
            return;
        };
        let Some(file_name) = local
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_string)
        else {
            self.files_error = Some("Nome file locale non valido".into());
            cx.notify();
            return;
        };
        let remote = join_remote(&self.files_path, &file_name);
        let task = runtime().spawn(async move { upload_file(&host, &local, &remote).await });
        self.complete_file_mutation(task, format!("Caricato {file_name}"), "Caricamento", cx);
    }

    fn request_file_delete(&mut self, cx: &mut Context<Self>) {
        if !self.files_loading && !self.files_write_pending && self.selected_entry().is_some() {
            self.confirm_delete = true;
            cx.notify();
        }
    }

    fn delete_selected(&mut self, cx: &mut Context<Self>) {
        if !self.confirm_delete || self.files_loading || self.files_write_pending {
            return;
        }
        let (Some(entry), Some(host)) = (self.selected_entry(), self.selected_connection()) else {
            return;
        };
        self.confirm_delete = false;
        let message = format!("Eliminato {}", entry.name);
        let task =
            runtime().spawn(async move { delete_remote(&host, &entry.path, entry.is_dir).await });
        self.complete_file_mutation(task, message, "Eliminazione", cx);
    }

    fn complete_file_mutation(
        &mut self,
        task: tokio::task::JoinHandle<Result<(), String>>,
        success: String,
        operation: &'static str,
        cx: &mut Context<Self>,
    ) {
        let generation = self.files_generation;
        self.files_write_pending = true;
        self.files_error = None;
        self.files_notice = Some(format!("{operation} in corso…"));
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let result = task
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = this.update(cx, |app, cx| {
                app.files_write_pending = false;
                if app.files_generation == generation {
                    app.files_notice = None;
                    match result {
                        Ok(()) => {
                            app.files_notice = Some(success);
                            app.load_files(app.files_path.clone(), cx);
                        }
                        Err(error) => {
                            app.files_error = Some(format!("{operation} non riuscita: {error}"))
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn preview_selected(&mut self, cx: &mut Context<Self>) {
        if self.files_loading {
            return;
        }
        let (Some(entry), Some(host)) = (self.selected_entry(), self.selected_connection()) else {
            return;
        };
        if entry.is_dir {
            return;
        }
        self.preview_generation += 1;
        let request = (self.files_generation, self.preview_generation);
        let title = entry.name;
        self.files_error = None;
        let task =
            runtime().spawn(async move { read_remote_text(&host, &entry.path, 65536).await });
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let result = task
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = this.update(cx, |app, cx| {
                if (app.files_generation, app.preview_generation) != request {
                    return;
                }
                match result {
                    Ok(text) => {
                        app.preview_name = Some(title);
                        app.preview_text = Some(text);
                    }
                    Err(error) => {
                        app.files_error = Some(format!("Anteprima non disponibile: {error}"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn remote_entry_row(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let entry = &self.files_entries[index];
        let selected = self.selected_file == Some(index);
        div()
            .id(("remote-entry", index))
            .flex()
            .overflow_hidden()
            .items_center()
            .gap_2()
            .px_2()
            .py_2()
            .rounded_md()
            .cursor_pointer()
            .bg(if selected {
                rgb(PANEL_SELECTED)
            } else {
                rgb(BG)
            })
            .hover(|style| style.bg(rgb(PANEL_HOVER)))
            .on_click(cx.listener(move |app, _event, _window, cx| {
                app.on_entry_click(index, cx);
            }))
            .child(
                div()
                    .w(px(76.0))
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if entry.is_dir { rgb(INFO) } else { rgb(MUTED) })
                    .child(if entry.is_dir { "CARTELLA" } else { "FILE" }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(div().text_sm().truncate().child(display_name(&entry.name)))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(entry.modified.clone()),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(if entry.is_dir {
                        "—".to_string()
                    } else {
                        format_size(entry.size)
                    }),
            )
    }

    fn selected_file_card(&self, entry: &RemoteEntry, cx: &mut Context<Self>) -> impl IntoElement {
        let mut card = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_lg()
            .bg(rgb(PANEL_SELECTED))
            .border_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(display_name(&entry.name)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(format_size(entry.size)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(self.action_button(
                        "file-preview",
                        "Anteprima",
                        !self.files_loading,
                        |app, cx| app.preview_selected(cx),
                        cx,
                    ))
                    .child(self.action_button(
                        "file-download",
                        "Scarica…",
                        !self.files_loading,
                        |app, cx| app.download_selected(cx),
                        cx,
                    ))
                    .child(self.action_button(
                        "file-delete",
                        "Elimina",
                        !self.files_loading && !self.files_write_pending && !self.confirm_delete,
                        |app, cx| app.request_file_delete(cx),
                        cx,
                    )),
            );

        if self.confirm_delete {
            card = card
                .child(div().text_xs().text_color(rgb(ERROR_TEXT)).child(format!(
                    "Eliminare {} dal PC remoto? Azione irreversibile.",
                    entry.name
                )))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(self.action_button(
                            "file-delete-confirm",
                            "Sì, elimina",
                            true,
                            |app, cx| app.delete_selected(cx),
                            cx,
                        ))
                        .child(self.action_button(
                            "file-delete-cancel",
                            "Annulla",
                            true,
                            |app, cx| app.cancel_delete(cx),
                            cx,
                        )),
                );
        }
        card
    }

    fn file_browser(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let path_text = if self.files_path.is_empty() {
            "home remota".to_string()
        } else {
            self.files_path.clone()
        };
        let parent = parent_remote(&self.files_path);
        let can_up = !self.files_path.is_empty() && parent != self.files_path;
        let can_favorite = !self.files_path.is_empty()
            && !self.files_loading
            && self.hosts.get(self.selected).is_some_and(|host| {
                !self.favorites_for(host).contains(&Favorite::Folder {
                    path: self.files_path.clone(),
                })
            });
        let can_upload =
            !self.files_path.is_empty() && !self.files_loading && !self.files_write_pending;
        let rows: Vec<_> = (0..self.files_entries.len())
            .map(|index| self.remote_entry_row(index, cx))
            .collect();

        let mut card = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .rounded_lg()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(MUTED))
                                    .child("PERCORSO REMOTO"),
                            )
                            .child(div().text_sm().truncate().child(path_text)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .gap_2()
                            .child(self.action_button(
                                "files-up",
                                "Su",
                                can_up,
                                |app, cx| app.go_parent(cx),
                                cx,
                            ))
                            .child(self.action_button(
                                "files-reload",
                                "Ricarica",
                                !self.files_loading,
                                |app, cx| app.reload_files(cx),
                                cx,
                            ))
                            .child(self.action_button(
                                "files-favorite",
                                "Salva cartella",
                                can_favorite,
                                |app, cx| app.favorite_current_folder(cx),
                                cx,
                            ))
                            .child(self.action_button(
                                "files-upload",
                                "Carica file…",
                                can_upload,
                                |app, cx| app.upload_selected(cx),
                                cx,
                            )),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(if self.files_loading {
                        "lettura cartella in corso…".to_string()
                    } else {
                        format!("{} elementi", self.files_entries.len())
                    }),
            );

        if let Some(notice) = &self.files_notice {
            card = card.child(div().text_xs().text_color(rgb(INFO)).child(notice.clone()));
        }
        if let Some(error) = &self.files_error {
            card = card.child(
                div()
                    .p_3()
                    .rounded_lg()
                    .bg(rgb(ERROR_SURFACE))
                    .border_1()
                    .border_color(rgb(ERROR_BORDER))
                    .text_xs()
                    .text_color(rgb(ERROR_TEXT))
                    .child(error.clone()),
            );
        }

        if rows.is_empty() && !self.files_loading {
            card = card.child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("Nessuna voce in questa cartella."),
            );
        } else {
            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .overflow_hidden()
                    .children(rows),
            );
        }

        if let Some(index) = self.selected_file {
            if let Some(entry) = self.files_entries.get(index) {
                if !entry.is_dir {
                    let entry = entry.clone();
                    card = card.child(self.selected_file_card(&entry, cx));
                }
            }
        }

        if let (Some(text), Some(name)) = (&self.preview_text, &self.preview_name) {
            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded_lg()
                    .bg(rgb(BG))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(MUTED))
                            .child(format!("ANTEPRIMA — {name}")),
                    )
                    .child(div().text_xs().font_family(MONO_FONT).child(text.clone())),
            );
        }

        card
    }

    fn host_display(&self, original: &str) -> String {
        self.hosts
            .iter()
            .find(|host| host.has_alias(original))
            .map(|host| self.profile_name(host).unwrap_or(&host.alias).to_string())
            .unwrap_or_else(|| self.persisted.display_alias(original))
    }

    fn profile_name(&self, host: &SshHost) -> Option<&str> {
        self.persisted
            .profile_alias(&host.alias, host.alternate_aliases())
    }

    fn selected_connection(&self) -> Option<SshHost> {
        self.hosts
            .get(self.selected)
            .filter(|host| host.config_error.is_none() && self.host_in_scope(host))
            .cloned()
    }

    fn toast_host_down(&mut self, original: &str, status: HostStatus, detail: Option<String>) {
        if !self.persisted.notifications_on() || !self.toast_allowed(&format!("{original}:down")) {
            return;
        }
        let title = format!("SSH Dash: {} giu", self.host_display(original));
        let body = format!(
            "{} non risponde piu ({}){}",
            original,
            status.label(),
            detail.map(|d| format!(": {d}")).unwrap_or_default()
        );
        show_toast(title, body);
    }

    fn toast_host_up(&mut self, original: &str) {
        if !self.persisted.notifications_on() || !self.toast_allowed(&format!("{original}:up")) {
            return;
        }
        show_toast(
            format!("SSH Dash: {} di nuovo online", self.host_display(original)),
            format!("{original} risponde di nuovo."),
        );
    }

    fn maybe_save_window(&mut self, window: &Window) {
        let now = Instant::now();
        if self
            .last_window_save
            .map(|t| t.elapsed() < Duration::from_secs(5))
            .unwrap_or(false)
        {
            return;
        }
        self.last_window_save = Some(now);
        let bounds = window.bounds();
        let size = (
            f32::from(bounds.size.width).round().max(0.0) as u32,
            f32::from(bounds.size.height).round().max(0.0) as u32,
        );
        if size.0 >= 320 && size.1 >= 240 && self.persisted.window_size != Some(size) {
            self.persisted.window_size = Some(size);
            self.persist_settings();
        }
    }

    fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.hosts.get(self.selected).cloned() else {
            return;
        };
        let current = self.profile_name(&host).unwrap_or("").to_string();
        self.rename_input
            .update(cx, |input, cx| input.set_value(current, window, cx));
        self.rename_open = true;
        self.rename_input
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn save_rename(&mut self, cx: &mut Context<Self>) {
        let Some(host) = self.hosts.get(self.selected).cloned() else {
            self.rename_open = false;
            return;
        };
        let value = self.rename_input.read(cx).value().trim().to_string();
        self.persisted
            .set_profile_alias(&host.alias, host.alternate_aliases(), &value);
        self.persist_settings();
        self.notice = Some(if value.is_empty() {
            format!("Alias rimosso: vale di nuovo {}", host.alias)
        } else {
            format!("Alias impostato: {value} (era {})", host.alias)
        });
        self.rename_open = false;
        cx.notify();
    }

    fn cancel_rename(&mut self, cx: &mut Context<Self>) {
        self.rename_open = false;
        cx.notify();
    }

    fn rename_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("rename-open")
            .flex()
            .items_center()
            .justify_center()
            .h(px(28.0))
            .px_3()
            .rounded_md()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .text_xs()
            .cursor_pointer()
            .on_click(cx.listener(|app, _event, window, cx| {
                app.start_rename(window, cx);
            }))
            .child("Rinomina")
    }

    fn rename_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let original = self
            .hosts
            .get(self.selected)
            .map(|host| host.alias.clone())
            .unwrap_or_default();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_lg()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(MUTED))
                    .child(format!("ALIAS PERSONALIZZATO PER {original}")),
            )
            .child(
                div()
                    .on_action(cx.listener(|app, _action: &Enter, _window, cx| {
                        app.save_rename(cx);
                    }))
                    .on_action(cx.listener(|app, _action: &Escape, _window, cx| {
                        app.cancel_rename(cx);
                    }))
                    .child(Input::new(&self.rename_input)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("Vuoto = torna al nome originale. Salvato in ~/.ssh-dash/state.json; ~/.ssh/config non viene modificato."),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(self.action_button(
                        "rename-save",
                        "Salva alias",
                        true,
                        |app, cx| app.save_rename(cx),
                        cx,
                    ))
                    .child(self.action_button(
                        "rename-cancel",
                        "Annulla",
                        true,
                        |app, cx| app.cancel_rename(cx),
                        cx,
                    )),
            )
    }

    fn run_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let command = self.term_input.read(cx).value().trim().to_string();
        if command.is_empty() {
            return;
        }
        self.term_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        if let Some(session) = &self.term_session {
            let tx = session.stdin_tx.clone();
            self.push_term_line(TermLine {
                kind: TermKind::Command,
                text: command.clone(),
            });
            let _ = tx.send(command);
            cx.notify();
            return;
        }
        if self.term_busy {
            return;
        }
        self.run_terminal_command(command, cx);
    }

    fn run_terminal_command(&mut self, command: String, cx: &mut Context<Self>) {
        if self.term_busy {
            return;
        }
        let Some(host) = self.selected_connection() else {
            return;
        };
        self.term_generation += 1;
        let generation = self.term_generation;
        self.term_busy = true;
        self.push_term_line(TermLine {
            kind: TermKind::Command,
            text: command.clone(),
        });
        cx.notify();

        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<(
            u64,
            Result<ssh_dash_core::RemoteCommandOutput, String>,
        )>();
        runtime().spawn(async move {
            let result = run_remote_command(&host, &command).await;
            let _ = sender.send((generation, result));
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            if let Some((generation, result)) = receiver.recv().await {
                let _ = this.update(cx, |app, cx| {
                    if app.term_generation != generation {
                        return;
                    }
                    app.term_busy = false;
                    match result {
                        Ok(output) => {
                            if output.text.trim().is_empty() {
                                app.push_term_line(TermLine {
                                    kind: TermKind::Output,
                                    text: "(nessuna uscita)".to_string(),
                                });
                            } else {
                                for line in output.text.lines() {
                                    app.push_term_line(TermLine {
                                        kind: TermKind::Output,
                                        text: line.to_string(),
                                    });
                                }
                            }
                            if !output.success {
                                app.push_term_line(TermLine {
                                    kind: TermKind::Error,
                                    text: "comando terminato con codice di uscita diverso da 0"
                                        .to_string(),
                                });
                            }
                        }
                        Err(error) => {
                            app.push_term_line(TermLine {
                                kind: TermKind::Error,
                                text: error,
                            });
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn terminal_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let host_label = self
            .hosts
            .get(self.selected)
            .map(|host| format!("{} ({})", self.host_display(&host.alias), host.ssh_target()))
            .unwrap_or_default();
        let quick: [(&'static str, &'static str); 4] = [
            ("hostname", "hostname"),
            ("whoami", "whoami"),
            ("pwd / cd", "pwd"),
            ("sistema", "uname -sr"),
        ];
        let chips: Vec<_> = quick
            .iter()
            .map(|(label, command)| {
                let command: &'static str = command;
                div()
                    .id(format!("term-quick-{label}"))
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(24.0))
                    .px_2()
                    .rounded_md()
                    .bg(rgb(PANEL_SELECTED))
                    .text_xs()
                    .cursor_pointer()
                    .on_click(cx.listener(move |app, _event, _window, cx| {
                        app.run_terminal_command(command.to_string(), cx);
                    }))
                    .font_family(MONO_FONT)
                    .child(*label)
            })
            .collect();

        let session_active = self.term_session.is_some();
        let session_controls = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .text_color(if session_active {
                        rgb(ACCENT)
                    } else {
                        rgb(MUTED)
                    })
                    .child(if session_active {
                        "Sessione interattiva attiva: i comandi vanno alla sessione"
                    } else {
                        "Sessione interattiva non attiva"
                    }),
            )
            .child(if session_active {
                self.action_button(
                    "term-session-stop",
                    "Termina sessione",
                    true,
                    |app, cx| app.stop_terminal_session(cx),
                    cx,
                )
            } else {
                self.action_button(
                    "term-session-start",
                    "Avvia sessione interattiva",
                    !self.term_busy,
                    |app, cx| app.start_terminal_session(cx),
                    cx,
                )
            });

        let mut card = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .rounded_lg()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(MUTED))
                            .child("TERMINALE"),
                    )
                    .child(div().text_sm().font_family(MONO_FONT).child(host_label)),
            )
            .child(div().flex().gap_2().children(chips))
            .child(session_controls);

        if self.term_lines.is_empty() {
            card = card.child(div().text_xs().text_color(rgb(MUTED)).child(
                "Nessun comando eseguito. Scrivi un comando qui sotto e premi Invio o Esegui.",
            ));
        } else {
            let lines: Vec<_> = self
                .term_lines
                .iter()
                .map(|line| {
                    let (prefix, color) = match line.kind {
                        TermKind::Command => (">", rgb(ACCENT)),
                        TermKind::Output => ("", rgb(TERMINAL_TEXT)),
                        TermKind::Error => ("!", rgb(ERROR_TEXT)),
                    };
                    let text = if prefix.is_empty() {
                        line.text.clone()
                    } else {
                        format!("{prefix} {}", line.text)
                    };
                    div().w_full().overflow_hidden().child(
                        div()
                            .text_xs()
                            .font_family(MONO_FONT)
                            .text_color(color)
                            .child(text),
                    )
                })
                .collect();
            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(BG))
                    .overflow_hidden()
                    .children(lines),
            );
        }

        if self.term_busy {
            card = card.child(
                div()
                    .text_xs()
                    .text_color(rgb(INFO))
                    .child("esecuzione in corso…"),
            );
        }

        card.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .on_action(cx.listener(|app, _action: &Enter, window, cx| {
                            app.run_terminal(window, cx);
                        }))
                        .child(
                            Input::new(&self.term_input)
                                .font_family(MONO_FONT)
                                .bg(rgb(BG)),
                        ),
                )
                .child(
                    div()
                        .id("term-run")
                        .flex()
                        .items_center()
                        .justify_center()
                        .h(px(28.0))
                        .px_3()
                        .rounded_md()
                        .bg(rgb(ACCENT))
                        .text_color(rgb(BG))
                        .text_xs()
                        .cursor_pointer()
                        .on_click(cx.listener(|app, _event, window, cx| {
                            app.run_terminal(window, cx);
                        }))
                        .child("Esegui"),
                ),
        )
    }

    fn fetch_metrics_selected(&mut self, cx: &mut Context<Self>) {
        if self.metrics_loading {
            return;
        }
        let Some(host) = self.selected_connection() else {
            return;
        };
        self.metrics_generation += 1;
        let generation = self.metrics_generation;
        self.metrics_loading = true;
        self.metrics_error = None;
        cx.notify();

        let (sender, mut receiver) =
            tokio::sync::mpsc::unbounded_channel::<(u64, Result<RemoteMetrics, String>)>();
        runtime().spawn(async move {
            let result = fetch_metrics(&host).await;
            let _ = sender.send((generation, result));
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            if let Some((generation, result)) = receiver.recv().await {
                let _ = this.update(cx, |app, cx| {
                    if app.metrics_generation != generation {
                        return;
                    }
                    app.metrics_loading = false;
                    match result {
                        Ok(metrics) => {
                            app.check_metric_alerts(&metrics);
                            app.metrics_data = Some(metrics);
                        }
                        Err(error) => {
                            app.metrics_error = Some(error);
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn metrics_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let data = self.metrics_data.as_ref();
        let field = |value: Option<&String>| value.cloned().unwrap_or_else(|| "-".to_string());
        let mut card = div()
            .flex()
            .flex_col()
            .gap_1()
            .p_3()
            .rounded_lg()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(MUTED))
                            .child("METRICHE LIVE"),
                    )
                    .child(self.action_button(
                        "metrics-refresh",
                        "Aggiorna",
                        !self.metrics_loading,
                        |app, cx| app.fetch_metrics_selected(cx),
                        cx,
                    )),
            )
            .child(self.info_row("Hostname remoto", field(data.map(|m| &m.hostname))))
            .child(self.info_row("Sistema operativo", field(data.map(|m| &m.os))))
            .child(self.info_row("Uptime", field(data.map(|m| &m.uptime))))
            .child(self.info_row("Carico CPU (load)", field(data.map(|m| &m.cpu))))
            .child(self.info_row("Memoria", field(data.map(|m| &m.memory))))
            .child(self.info_row("Disco", field(data.map(|m| &m.disk))))
            .child({
                let mut warnings: Vec<String> = Vec::new();
                if let Some(pct) = data.and_then(|m| m.disk_used_pct) {
                    if pct >= self.persisted.disk_threshold() {
                        warnings.push(format!("Disco al {pct:.0}%"));
                    }
                }
                if let Some(pct) = data.and_then(|m| m.memory_used_pct) {
                    if pct >= self.persisted.memory_threshold() {
                        warnings.push(format!("Memoria al {pct:.0}%"));
                    }
                }
                if warnings.is_empty() {
                    div()
                } else {
                    div()
                        .mt_1()
                        .p_2()
                        .rounded_md()
                        .bg(rgb(WARNING_SURFACE))
                        .border_1()
                        .border_color(rgb(WARNING_BORDER))
                        .text_xs()
                        .text_color(rgb(WARNING_TEXT))
                        .child(format!("Attenzione: {}", warnings.join(" · ")))
                }
            });

        if self.metrics_loading {
            card = card.child(
                div()
                    .pt_2()
                    .text_xs()
                    .text_color(rgb(INFO))
                    .child("lettura metriche in corso…"),
            );
        }
        if let Some(error) = &self.metrics_error {
            card = card.child(
                div()
                    .mt_2()
                    .p_3()
                    .rounded_lg()
                    .bg(rgb(ERROR_SURFACE))
                    .border_1()
                    .border_color(rgb(ERROR_BORDER))
                    .text_xs()
                    .text_color(rgb(ERROR_TEXT))
                    .child(error.clone()),
            );
        }
        card
    }

    fn start_tunnel_polling(&mut self, cx: &mut Context<Self>) {
        if self.tunnel_polling {
            return;
        }
        self.tunnel_polling = true;
        cx.spawn(async move |this: WeakEntity<Self>, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let keep_polling = this.update(cx, |app, cx| {
                app.poll_tunnels(cx);
                app.tunnel_polling = app.tunnels.iter().any(|entry| entry.child.is_some());
                app.tunnel_polling
            });
            if keep_polling.ok() != Some(true) {
                break;
            }
        })
        .detach();
    }

    fn poll_tunnels(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        for tunnel in &mut self.tunnels {
            let Some(process) = tunnel.child.as_mut() else {
                continue;
            };
            match process.poll() {
                TunnelPoll::Starting => {}
                TunnelPoll::Active if tunnel.status != TunnelStatus::Active => {
                    tunnel.status = TunnelStatus::Active;
                    changed = true;
                }
                TunnelPoll::Active => {}
                TunnelPoll::Ended(reason) => {
                    tunnel.child.take();
                    tunnel.status = TunnelStatus::Failed(reason);
                    changed = true;
                }
            }
        }
        if changed {
            cx.notify();
        }
    }

    fn stop_tunnel(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(tunnel) = self.tunnels.iter_mut().find(|t| t.id == id) {
            tunnel.child.take();
            tunnel.status = TunnelStatus::Stopped;
        }
        cx.notify();
    }

    fn add_tunnel(&mut self, cx: &mut Context<Self>) {
        let Some(host) = self.selected_connection() else {
            return;
        };
        if host.is_adb() {
            self.notice = Some(
                "I tunnel sono della scheda Tunnel SSH: questo host e' Android (ADB), senza SSH."
                    .to_string(),
            );
            cx.notify();
            return;
        }
        let local_port: u16 = self
            .tun_local_input
            .read(cx)
            .value()
            .trim()
            .parse()
            .unwrap_or(0);
        let remote_port: u16 = self
            .tun_remote_input
            .read(cx)
            .value()
            .trim()
            .parse()
            .unwrap_or(0);
        if local_port == 0 || remote_port == 0 {
            self.notice = Some("Porte tunnel non valide: controlla i campi porta".to_string());
            cx.notify();
            return;
        }
        let remote_host_raw = self.tun_host_input.read(cx).value().trim().to_string();
        let remote_host = if remote_host_raw.is_empty() {
            host.host_name.clone()
        } else {
            remote_host_raw
        };
        let side = self.tunnel_side;
        let definition = TunnelDef {
            host_alias: host.alias.clone(),
            side: side.flag().to_string(),
            local_port,
            remote_host,
            remote_port,
        };
        if let Some(index) = self.persisted.tunnels.iter().position(|saved| {
            host.has_alias(&saved.host_alias)
                && saved.side == definition.side
                && saved.local_port == definition.local_port
                && saved.remote_host == definition.remote_host
                && saved.remote_port == definition.remote_port
        }) {
            self.start_tunnel_by_id(self.tunnels[index].id, cx);
            return;
        }
        let id = self.next_tunnel_id;
        self.next_tunnel_id += 1;
        self.tunnels.push(TunnelEntry {
            id,
            host_alias: definition.host_alias.clone(),
            side,
            local_port,
            remote_host: definition.remote_host.clone(),
            remote_port,
            child: None,
            status: TunnelStatus::Saved,
        });
        self.persisted.tunnels.push(definition);
        self.persist_settings();
        self.start_tunnel_by_id(id, cx);
    }

    fn side_chip(
        &self,
        id: &'static str,
        label: &'static str,
        side: TunnelSide,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.tunnel_side == side;
        div()
            .id(id)
            .flex()
            .items_center()
            .h(px(28.0))
            .px_3()
            .rounded_md()
            .bg(if active {
                rgba(ACCENT_TINT)
            } else {
                rgb(PANEL)
            })
            .border_1()
            .border_color(if active { rgb(ACCENT) } else { rgb(BORDER) })
            .text_xs()
            .text_color(if active { rgb(ACCENT) } else { rgb(MUTED) })
            .cursor_pointer()
            .on_click(cx.listener(move |app, _event, _window, cx| {
                app.tunnel_side = side;
                cx.notify();
            }))
            .child(label)
    }

    fn tunnel_row(&self, tunnel: &TunnelEntry, cx: &mut Context<Self>) -> impl IntoElement {
        let id = tunnel.id;
        let active = tunnel.child.is_some();
        div()
            .id(("tunnel-row", id))
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_2()
            .rounded_md()
            .bg(rgb(BG))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(tunnel.status.color())
                    .child(tunnel.side.label()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(
                        div()
                            .text_sm()
                            .font_family(MONO_FONT)
                            .truncate()
                            .child(format!(
                                "{} -> {}:{}",
                                tunnel.local_port, tunnel.remote_host, tunnel.remote_port
                            )),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(tunnel.status.color())
                            .child(tunnel.status.label()),
                    ),
            )
            .child(if active {
                div()
                    .id(("tunnel-stop", id))
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(26.0))
                    .px_3()
                    .rounded_md()
                    .bg(rgb(DESTRUCTIVE_FILL))
                    .text_color(rgb(TEXT))
                    .text_xs()
                    .cursor_pointer()
                    .on_click(cx.listener(move |app, _event, _window, cx| {
                        app.stop_tunnel(id, cx);
                    }))
                    .child("Ferma")
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .gap_2()
                    .child(
                        div()
                            .id(("tunnel-start", id))
                            .flex()
                            .items_center()
                            .justify_center()
                            .h(px(26.0))
                            .px_3()
                            .rounded_md()
                            .bg(rgb(ACCENT))
                            .text_color(rgb(BG))
                            .text_xs()
                            .cursor_pointer()
                            .on_click(cx.listener(move |app, _event, _window, cx| {
                                app.start_tunnel_by_id(id, cx);
                            }))
                            .child("Riavvia"),
                    )
                    .child(
                        div()
                            .id(("tunnel-remove", id))
                            .flex()
                            .items_center()
                            .justify_center()
                            .h(px(26.0))
                            .px_3()
                            .rounded_md()
                            .bg(rgb(PANEL_SELECTED))
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .cursor_pointer()
                            .on_click(cx.listener(move |app, _event, _window, cx| {
                                app.remove_tunnel(id, cx);
                            }))
                            .child("Rimuovi"),
                    )
                    .into_any_element()
            })
    }

    fn tunnels_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let host_label = self
            .hosts
            .get(self.selected)
            .map(|host| self.host_display(&host.alias))
            .unwrap_or_default();
        let rows: Vec<_> = self
            .tunnels
            .iter()
            .map(|tunnel| self.tunnel_row(tunnel, cx))
            .collect();

        let mut card = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .rounded_lg()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(MUTED))
                            .child("TUNNEL SSH"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(format!(
                                "Inoltro tramite {host_label}. ServerAlive attivo, uscita anticipata se la porta e occupata."
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .w(px(104.0))
                            .flex_none()
                            .child(Input::new(&self.tun_local_input).font_family(MONO_FONT)),
                    )
                    .child(self.side_chip("tun-side-local", "Locale (-L)", TunnelSide::Local, cx))
                    .child(self.side_chip("tun-side-remote", "Remoto (-R)", TunnelSide::Remote, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.tun_host_input).font_family(MONO_FONT)),
                    )
                    .child(
                        div()
                            .w(px(84.0))
                            .flex_none()
                            .child(Input::new(&self.tun_remote_input).font_family(MONO_FONT)),
                    )
                    .child(self.action_button(
                        "tunnel-add",
                        "Aggiungi tunnel",
                        true,
                        |app, cx| app.add_tunnel(cx),
                        cx,
                    )),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("Formato: porta locale, direzione, host di destinazione (vuoto = IP dell host selezionato), porta remota."),
            );

        if let Some(notice) = &self.notice {
            card = card.child(div().text_xs().text_color(rgb(INFO)).child(notice.clone()));
        }

        if rows.is_empty() {
            card = card.child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("Nessun tunnel attivo."),
            );
        } else {
            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .overflow_hidden()
                    .children(rows),
            );
        }
        card
    }

    fn start_terminal_session(&mut self, cx: &mut Context<Self>) {
        if self.term_session.is_some() || self.term_busy {
            return;
        }
        let Some(host) = self.selected_connection() else {
            return;
        };
        self.term_session_generation += 1;
        let generation = self.term_session_generation;

        let spawned = ssh_shell_command(&host).spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(error) => {
                self.push_term_line(TermLine {
                    kind: TermKind::Error,
                    text: format!("avvio sessione fallito: {error}"),
                });
                cx.notify();
                return;
            }
        };
        let (Some(mut stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            self.push_term_line(TermLine {
                kind: TermKind::Error,
                text: "sessione: stdin/stdout non disponibili".to_string(),
            });
            let _ = child.start_kill();
            cx.notify();
            return;
        };

        let (tx_cmd, mut rx_cmd) = tokio::sync::mpsc::unbounded_channel::<String>();
        runtime().spawn(async move {
            while let Some(command) = rx_cmd.recv().await {
                if stdin.write_all(command.as_bytes()).await.is_err() {
                    break;
                }
                if stdin.write_all(b"\n").await.is_err() {
                    break;
                }
                let _ = stdin.flush().await;
            }
        });
        let (tx_ev, mut rx_ev) = tokio::sync::mpsc::channel::<TermEvent>(512);
        let tx_err = tx_ev.clone();
        runtime().spawn(async move {
            let mut lines = tokio::io::BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if line.contains("Pseudo-terminal will not be allocated") {
                    continue;
                }
                if tx_err
                    .send(TermEvent::Line(TermKind::Error, line))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
        runtime().spawn(async move {
            let mut reader = tokio::io::BufReader::new(stdout);
            let mut buf = [0u8; 4096];
            let mut pending = String::new();
            'read_loop: loop {
                match tokio::time::timeout(Duration::from_millis(300), reader.read(&mut buf)).await
                {
                    Ok(Ok(0)) | Ok(Err(_)) => break,
                    Ok(Ok(n)) => {
                        pending.push_str(&String::from_utf8_lossy(&buf[..n]));
                        while let Some(pos) = pending.find('\n') {
                            let line: String = pending.drain(..=pos).collect();
                            let clean = line.trim_end_matches(['\n', '\r']).to_string();
                            if tx_ev
                                .send(TermEvent::Line(TermKind::Output, clean))
                                .await
                                .is_err()
                            {
                                break 'read_loop;
                            }
                        }
                    }
                    Err(_) => {
                        if !pending.is_empty()
                            && tx_ev
                                .send(TermEvent::Line(
                                    TermKind::Output,
                                    std::mem::take(&mut pending),
                                ))
                                .await
                                .is_err()
                        {
                            break 'read_loop;
                        }
                    }
                }
            }
            if !pending.is_empty() {
                let _ = tx_ev.send(TermEvent::Line(TermKind::Output, pending)).await;
            }
            let _ = tx_ev.send(TermEvent::Exited).await;
        });

        self.term_session = Some(TermSession {
            child,
            stdin_tx: tx_cmd,
        });
        self.push_term_line(TermLine {
            kind: TermKind::Command,
            text: format!(
                "[sessione interattiva avviata su {}]",
                self.host_display(&host.alias)
            ),
        });
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            while let Some(event) = rx_ev.recv().await {
                let updated = this.update(cx, |app, cx| {
                    if app.term_session_generation != generation {
                        return;
                    }
                    match event {
                        TermEvent::Line(kind, text) => {
                            app.push_term_line(TermLine { kind, text });
                        }
                        TermEvent::Exited => {
                            app.term_session = None;
                            app.push_term_line(TermLine {
                                kind: TermKind::Error,
                                text: "(sessione terminata)".to_string(),
                            });
                        }
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    fn stop_terminal_session(&mut self, cx: &mut Context<Self>) {
        self.term_session_generation += 1;
        if let Some(mut session) = self.term_session.take() {
            let _ = session.child.start_kill();
            self.push_term_line(TermLine {
                kind: TermKind::Error,
                text: "(sessione terminata dall'utente)".to_string(),
            });
        }
        cx.notify();
    }

    pub fn start_terminal_session_at_startup(&mut self, cx: &mut Context<Self>) {
        // Rimandata a fine prima scansione: nel frattempo viene selezionato
        // automaticamente il primo host online.
        self.pending_session = true;
        cx.notify();
    }

    fn load_keys(&mut self, cx: &mut Context<Self>) {
        if self.keys_loading {
            return;
        }
        self.keys_generation += 1;
        let generation = self.keys_generation;
        self.keys_loading = true;
        self.keys_error = None;
        cx.notify();

        let (sender, mut receiver) =
            tokio::sync::mpsc::unbounded_channel::<(u64, Result<Vec<KeyInfo>, String>)>();
        runtime().spawn(async move {
            let result = load_local_keys().await;
            let _ = sender.send((generation, result));
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            if let Some((generation, result)) = receiver.recv().await {
                let _ = this.update(cx, |app, cx| {
                    if app.keys_generation != generation {
                        return;
                    }
                    app.keys_loading = false;
                    match result {
                        Ok(keys) => {
                            let had_selection = app.selected_key.is_some();
                            app.keys = keys;
                            if !had_selection {
                                app.selected_key = (!app.keys.is_empty()).then_some(0);
                            }
                        }
                        Err(error) => {
                            app.keys_error = Some(error);
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn generate_key_selected(&mut self, cx: &mut Context<Self>) {
        if self.keys_loading {
            return;
        }
        let name = self.key_name_input.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.keys_error = Some("Inserisci un nome per la nuova chiave".to_string());
            cx.notify();
            return;
        }
        self.keys_generation += 1;
        let generation = self.keys_generation;
        self.keys_loading = true;
        self.keys_error = None;
        cx.notify();

        let (sender, mut receiver) =
            tokio::sync::mpsc::unbounded_channel::<(u64, Result<KeyInfo, String>)>();
        runtime().spawn(async move {
            let result = generate_key(&name).await;
            let _ = sender.send((generation, result));
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            if let Some((generation, result)) = receiver.recv().await {
                let _ = this.update(cx, |app, cx| {
                    if app.keys_generation != generation {
                        return;
                    }
                    app.keys_loading = false;
                    match result {
                        Ok(info) => {
                            app.notice = Some(format!("Chiave {} generata", info.name));
                            app.load_keys(cx);
                        }
                        Err(error) => {
                            app.keys_error = Some(error);
                            cx.notify();
                        }
                    }
                });
            }
        })
        .detach();
    }

    fn install_selected_key(&mut self, cx: &mut Context<Self>) {
        if self.keys_loading {
            return;
        }
        let (Some(key), Some(host)) = (
            self.selected_key.and_then(|i| self.keys.get(i).cloned()),
            self.selected_connection(),
        ) else {
            return;
        };
        if host.is_adb() {
            self.keys_error = Some(
                "Gli host Android (ADB) non hanno authorized_keys SSH: chiave non installabile."
                    .to_string(),
            );
            cx.notify();
            return;
        }
        self.keys_generation += 1;
        let generation = self.keys_generation;
        self.keys_loading = true;
        self.keys_error = None;
        cx.notify();

        let (sender, mut receiver) =
            tokio::sync::mpsc::unbounded_channel::<(u64, Result<(), String>)>();
        let host_for_install = host.clone();
        runtime().spawn(async move {
            let result = async {
                let text = tokio::fs::read_to_string(&key.public_path)
                    .await
                    .map_err(|error| format!("lettura chiave pubblica fallita: {error}"))?;
                install_public_key(&host_for_install, &text).await?;
                let verify = run_remote_command(&host_for_install, "exit 0").await?;
                if verify.success {
                    Ok(())
                } else {
                    Err("chiave installata ma verifica accesso SSH fallita".to_string())
                }
            }
            .await;
            let _ = sender.send((generation, result));
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            if let Some((generation, result)) = receiver.recv().await {
                let _ = this.update(cx, |app, cx| {
                    if app.keys_generation != generation {
                        return;
                    }
                    app.keys_loading = false;
                    match result {
                        Ok(()) => {
                            app.notice = Some(format!(
                                "Chiave {} installata su {} e accesso verificato",
                                key.name,
                                app.host_display(&host.alias)
                            ));
                        }
                        Err(error) => {
                            app.keys_error = Some(error);
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn copy_selected_key(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.selected_key.and_then(|i| self.keys.get(i).cloned()) else {
            return;
        };
        match std::fs::read_to_string(&key.public_path) {
            Ok(text) => {
                match arboard::Clipboard::new().and_then(|mut clipboard| clipboard.set_text(text)) {
                    Ok(()) => {
                        self.notice = Some(format!(
                            "Chiave pubblica {} copiata negli appunti",
                            key.name
                        ));
                    }
                    Err(error) => {
                        self.notice = Some(format!("Copia negli appunti fallita: {error}"));
                    }
                }
            }
            Err(error) => {
                self.notice = Some(format!("Lettura chiave pubblica fallita: {error}"));
            }
        }
        cx.notify();
    }

    fn key_row(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let key = &self.keys[index];
        let selected = self.selected_key == Some(index);
        div()
            .id(("key-row", index))
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_2()
            .rounded_md()
            .cursor_pointer()
            .bg(if selected {
                rgb(PANEL_SELECTED)
            } else {
                rgb(BG)
            })
            .hover(|style| style.bg(rgb(PANEL_HOVER)))
            .on_click(cx.listener(move |app, _event, _window, cx| {
                app.selected_key = Some(index);
                cx.notify();
            }))
            .child(
                div()
                    .w(px(84.0))
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(INFO))
                    .child(key.key_type.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(div().text_sm().truncate().child(key.name.clone()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .truncate()
                            .font_family(MONO_FONT)
                            .child(format!("{} · {}", key.comment, key.fingerprint)),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(if key.private_path.is_some() {
                        "privata+pubblica"
                    } else {
                        "solo pubblica"
                    }),
            )
    }

    fn keys_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let host = self.hosts.get(self.selected);
        let host_label = host
            .map(|h| self.host_display(&h.alias))
            .unwrap_or_default();
        let rows: Vec<_> = (0..self.keys.len())
            .map(|index| self.key_row(index, cx))
            .collect();

        let mut card = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .rounded_lg()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(MUTED))
                            .child("CHIAVI SSH LOCALI (~/.ssh)"),
                    )
                    .child(self.action_button(
                        "keys-reload",
                        "Ricarica",
                        !self.keys_loading,
                        |app, cx| app.load_keys(cx),
                        cx,
                    )),
            );

        if self.keys_loading {
            card = card.child(
                div()
                    .text_xs()
                    .text_color(rgb(INFO))
                    .child("lettura chiavi in corso…"),
            );
        }
        if let Some(error) = &self.keys_error {
            card = card.child(
                div()
                    .p_3()
                    .rounded_lg()
                    .bg(rgb(ERROR_SURFACE))
                    .border_1()
                    .border_color(rgb(ERROR_BORDER))
                    .text_xs()
                    .text_color(rgb(ERROR_TEXT))
                    .child(error.clone()),
            );
        }

        if rows.is_empty() && !self.keys_loading {
            card = card.child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("Nessuna chiave pubblica trovata in ~/.ssh. Generane una qui sotto."),
            );
        } else {
            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .overflow_hidden()
                    .children(rows),
            );
        }

        if let Some(index) = self.selected_key {
            if let Some(key) = self.keys.get(index) {
                card = card.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_3()
                        .rounded_lg()
                        .bg(rgb(PANEL_SELECTED))
                        .border_1()
                        .border_color(rgb(BORDER))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("{} → {}", key.name, host_label)),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(self.action_button(
                                    "key-copy",
                                    "Copia pubblica",
                                    true,
                                    |app, cx| app.copy_selected_key(cx),
                                    cx,
                                ))
                                .child(self.action_button(
                                    "key-install",
                                    "Installa su host",
                                    !self.keys_loading,
                                    |app, cx| app.install_selected_key(cx),
                                    cx,
                                )),
                        ),
                );
            }
        }

        card = card.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&self.key_name_input).font_family(MONO_FONT)),
                )
                .child(self.action_button(
                    "key-generate",
                    "Genera chiave",
                    !self.keys_loading,
                    |app, cx| app.generate_key_selected(cx),
                    cx,
                )),
        );
        card.child(
            div()
                .text_xs()
                .text_color(rgb(MUTED))
                .child("Generazione ed25519 senza passphrase. Installazione: authorized_keys su Unix, profilo utente (e administrators_authorized_keys per gli admin) su Windows."),
        )
    }

    fn start_tunnel_by_id(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(entry) = self.tunnels.iter().find(|t| t.id == id) else {
            return;
        };
        if entry.child.is_some() {
            return;
        }
        let (alias, side, local_port, remote_host, remote_port) = (
            entry.host_alias.clone(),
            entry.side,
            entry.local_port,
            entry.remote_host.clone(),
            entry.remote_port,
        );
        if !self.hosts.iter().any(|host| {
            host.config_error.is_none()
                && !host.is_adb()
                && host.has_alias(&alias)
                && self.host_in_scope(host)
        }) {
            self.notice = Some(format!(
                "Host tunnel {alias} non disponibile sulla rete corrente"
            ));
            cx.notify();
            return;
        }
        let result = TunnelProcess::start(&alias, side, local_port, &remote_host, remote_port);
        if let Some(entry) = self.tunnels.iter_mut().find(|t| t.id == id) {
            match result {
                Ok(process) => {
                    entry.child = Some(process);
                    entry.status = TunnelStatus::Starting;
                    self.start_tunnel_polling(cx);
                }
                Err(error) => {
                    entry.status = TunnelStatus::Failed(format!("Avvio fallito: {error}"))
                }
            }
        }
        cx.notify();
    }

    fn remove_tunnel(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(position) = self.tunnels.iter().position(|t| t.id == id) {
            self.tunnels.remove(position);
            self.persisted.tunnels.remove(position);
            self.persist_settings();
        }
        cx.notify();
    }

    fn check_metric_alerts(&mut self, metrics: &RemoteMetrics) {
        let Some(host) = self.hosts.get(self.selected).cloned() else {
            return;
        };
        let display = self.host_display(&host.alias);
        let disk_thr = self.persisted.disk_threshold();
        let mem_thr = self.persisted.memory_threshold();
        let notifications_on = self.persisted.notifications_on();
        if let Some(pct) = metrics.disk_used_pct {
            if pct >= disk_thr
                && notifications_on
                && self.prev_disk_pct.map(|v| v < disk_thr).unwrap_or(true)
            {
                show_toast(
                    format!("SSH Dash: disco quasi pieno su {display}"),
                    format!("{}: disco al {pct:.0}% di utilizzo", host.alias),
                );
            }
            self.prev_disk_pct = Some(pct);
        }
        if let Some(pct) = metrics.memory_used_pct {
            if pct >= mem_thr
                && notifications_on
                && self.prev_memory_pct.map(|v| v < mem_thr).unwrap_or(true)
            {
                show_toast(
                    format!("SSH Dash: memoria quasi esaurita su {display}"),
                    format!("{}: memoria al {pct:.0}% di utilizzo", host.alias),
                );
            }
            self.prev_memory_pct = Some(pct);
        }
    }

    fn probe_history(&self, state: &HostState) -> impl IntoElement {
        let history = &state.history;
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .rounded_lg()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Controlli host"),
            );

        let Some(summary) = history.summary() else {
            return panel.child(
                div()
                    .py_3()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child("In attesa del primo controllo"),
            );
        };
        let success = 100.0 * summary.online as f64 / summary.total as f64;
        panel = panel.child(
            div()
                .flex()
                .flex_wrap()
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap_2()
                        .child(
                            div()
                                .text_2xl()
                                .font_weight(FontWeight::SEMIBOLD)
                                .font_family(MONO_FONT)
                                .child(format!("{success:.0}%")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child(format!("{} / {} riusciti", summary.online, summary.total)),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child(format!("Ultimo · {}", state.checked_text())),
                ),
        );

        if let Some(latency) = summary.latency {
            let max = latency.max.max(1) as f32;
            let latency_bars = history.samples().map(|sample| {
                div()
                    .flex_1()
                    .h_full()
                    .flex()
                    .flex_col()
                    .justify_end()
                    .children(sample.latency_ms.map(|ms| {
                        let height = 3.0 + 65.0 * ms as f32 / max;
                        div().w_full().h(px(height)).rounded_t_sm().bg(rgb(INFO))
                    }))
            });
            panel = panel.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(div().text_xs().text_color(rgb(MUTED)).child("Latenza TCP"))
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(MONO_FONT)
                                    .text_color(rgb(MUTED))
                                    .child(format!(
                                        "{}–{} ms · media {} ms",
                                        latency.min, latency.max, latency.mean
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .bg(rgb(BG))
                            .rounded_md()
                            .h(px(76.0))
                            .px_2()
                            .pt_1()
                            .flex()
                            .items_end()
                            .gap(px(2.0))
                            .children(latency_bars),
                    ),
            );
        }

        let outcomes = history.samples().map(|sample| {
            div()
                .flex_1()
                .h(px(7.0))
                .rounded_sm()
                .bg(status_color(sample.status))
        });
        panel
            .child(div().flex().items_center().gap(px(2.0)).children(outcomes))
            .child(
                div().flex().flex_wrap().gap_3().children(
                    [
                        ("Riuscito", ACCENT),
                        ("Errore SSH", AMBER),
                        ("Non raggiungibile", RED),
                    ]
                    .into_iter()
                    .map(|(label, color)| {
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(div().size(px(6.0)).rounded_full().bg(rgb(color)))
                            .child(div().text_xs().text_color(rgb(MUTED)).child(label))
                    }),
                ),
            )
    }

    fn toast_allowed(&mut self, key: &str) -> bool {
        let ttl = Duration::from_secs(120);
        self.toast_cooldown.retain(|_, at| at.elapsed() < ttl);
        if self.toast_cooldown.contains_key(key) {
            return false;
        }
        self.toast_cooldown.insert(key.to_string(), Instant::now());
        true
    }

    fn persist_settings(&mut self) {
        if let Some(saves) = &self.state_saves {
            if saves.send(self.persisted.clone()).is_err() {
                self.state_save_error =
                    Some("Salvataggio delle impostazioni non disponibile".into());
            }
        }
    }

    fn toggle_notifications(&mut self, cx: &mut Context<Self>) {
        let on = !self.persisted.notifications_on();
        self.persisted.notifications_enabled = Some(on);
        self.persist_settings();
        cx.notify();
    }

    fn set_refresh_secs(&mut self, secs: u64, cx: &mut Context<Self>) {
        self.persisted.refresh_secs = Some(secs);
        self.persist_settings();
        cx.notify();
    }

    fn adjust_disk_threshold(&mut self, delta: i32, cx: &mut Context<Self>) {
        let current = self.persisted.disk_threshold();
        self.persisted.threshold_disk_pct = Some((current + delta as f64).clamp(50.0, 99.0));
        self.persist_settings();
        cx.notify();
    }

    fn adjust_memory_threshold(&mut self, delta: i32, cx: &mut Context<Self>) {
        let current = self.persisted.memory_threshold();
        self.persisted.threshold_memory_pct = Some((current + delta as f64).clamp(50.0, 99.0));
        self.persist_settings();
        cx.notify();
    }

    fn compact_status_strip(&self, host: &SshHost, state: &HostState) -> impl IntoElement {
        let latency = state.latency_text();
        let latency_shown = if latency.trim().is_empty() {
            "-".to_string()
        } else {
            latency
        };
        let mac = self
            .persisted
            .profile_mac(&host.alias, host.alternate_aliases())
            .map(format_mac)
            .unwrap_or_else(|| "-".to_string());
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .rounded_lg()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .text_xs()
            .text_color(rgb(MUTED))
            .font_family(MONO_FONT)
            .child(format!(
                "{} · {} · latenza {} · MAC {} · controllo {}",
                host.endpoint(),
                host.user.clone().unwrap_or_else(|| "(default)".to_string()),
                latency_shown,
                mac,
                state.checked_text()
            ))
    }

    fn refresh_dashboard(&mut self, cx: &mut Context<Self>) {
        self.request_network_check(true, cx);
    }

    fn reload_hosts(&mut self, cx: &mut Context<Self>) {
        if self.hosts_loading || self.discovery.importing {
            return;
        }
        self.hosts_loading = true;
        cx.notify();
        let task = runtime().spawn(load_ssh_config());
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let result = task
                .await
                .map_err(std::io::Error::other)
                .and_then(|result| result);
            let _ = this.update(cx, |app, cx| {
                app.hosts_loading = false;
                match result {
                    Ok(hosts) => app.apply_hosts(hosts, cx),
                    Err(error) => {
                        app.notice = Some(format!("Impossibile leggere il config SSH: {error}"));
                        app.start_scan(cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn apply_hosts(&mut self, mut new_hosts: Vec<SshHost>, cx: &mut Context<Self>) {
        // Gli host Android salvati in state.json (ADB TCP) si aggiungono ai
        // profili SSH letti da ~/.ssh/config, senza duplicare alias esistenti.
        new_hosts.extend(self.persisted.adb_host_profiles(&new_hosts));
        let old_selected = self.hosts.get(self.selected);
        let selection = old_selected.and_then(|previous| {
            new_hosts
                .iter()
                .position(|host| host.has_alias(&previous.alias))
                .or_else(|| {
                    new_hosts
                        .iter()
                        .position(|host| previous.same_profile(host))
                })
        });
        let index = selection.unwrap_or(0);
        let reset_selection = old_selected.is_some_and(|previous| {
            !new_hosts.get(index).is_some_and(|host| {
                previous.alias == host.alias && (previous.same_profile(host) || previous == host)
            })
        });
        let mut old_states: Vec<_> = std::mem::take(&mut self.states)
            .into_iter()
            .map(Some)
            .collect();
        self.states = new_hosts
            .iter()
            .map(|host| {
                self.hosts
                    .iter()
                    .position(|previous| {
                        previous.same_profile(host) || previous.alias == host.alias
                    })
                    .and_then(|position| old_states[position].take())
                    .unwrap_or_else(HostState::waiting)
            })
            .collect();
        self.hosts = new_hosts;
        self.selected = index;
        if reset_selection {
            self.select_host(index);
        }
        self.cancel_scan();
        self.refresh_known_imports();
        self.start_scan(cx);
        cx.notify();
    }

    fn settings_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let notifications_on = self.persisted.notifications_on();
        let refresh_secs = self.persisted.refresh_interval().as_secs();
        let mut refresh_chips: Vec<_> = Vec::new();
        for secs in [10u64, 20, 60] {
            let active = refresh_secs == secs;
            refresh_chips.push(
                div()
                    .id(format!("set-refresh-{secs}"))
                    .flex()
                    .items_center()
                    .h(px(26.0))
                    .px_2()
                    .rounded_md()
                    .bg(if active {
                        rgba(ACCENT_TINT)
                    } else {
                        rgb(PANEL_SELECTED)
                    })
                    .text_color(if active { rgb(ACCENT) } else { rgb(MUTED) })
                    .text_xs()
                    .cursor_pointer()
                    .on_click(cx.listener(move |app, _event, _window, cx| {
                        app.set_refresh_secs(secs, cx);
                    }))
                    .child(format!("{secs}s")),
            );
        }

        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_lg()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(MUTED))
                    .child("IMPOSTAZIONI"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .child("Notifiche toast (host giu/su, soglie)"),
                    )
                    .child(
                        div()
                            .id("set-notif")
                            .flex()
                            .items_center()
                            .h(px(26.0))
                            .px_3()
                            .rounded_md()
                            .bg(if notifications_on {
                                rgb(ACCENT)
                            } else {
                                rgb(PANEL_SELECTED)
                            })
                            .text_color(if notifications_on {
                                rgb(BG)
                            } else {
                                rgb(MUTED)
                            })
                            .text_xs()
                            .cursor_pointer()
                            .on_click(cx.listener(|app, _event, _window, cx| {
                                app.toggle_notifications(cx);
                            }))
                            .child(if notifications_on {
                                "Attive"
                            } else {
                                "Silenziose"
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_xs().child("Intervallo scansione host"))
                    .child(div().flex().gap_2().children(refresh_chips)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_xs().child(format!(
                        "Soglia disco: {:.0}%",
                        self.persisted.disk_threshold()
                    )))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(self.action_button(
                                "set-disk-minus",
                                "-",
                                true,
                                |app, cx| app.adjust_disk_threshold(-5, cx),
                                cx,
                            ))
                            .child(self.action_button(
                                "set-disk-plus",
                                "+",
                                true,
                                |app, cx| app.adjust_disk_threshold(5, cx),
                                cx,
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_xs().child(format!(
                        "Soglia memoria: {:.0}%",
                        self.persisted.memory_threshold()
                    )))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(self.action_button(
                                "set-mem-minus",
                                "-",
                                true,
                                |app, cx| app.adjust_memory_threshold(-5, cx),
                                cx,
                            ))
                            .child(self.action_button(
                                "set-mem-plus",
                                "+",
                                true,
                                |app, cx| app.adjust_memory_threshold(5, cx),
                                cx,
                            )),
                    ),
            )
    }

    fn online_count(&self) -> usize {
        self.states
            .iter()
            .filter(|state| state.result.status.is_online())
            .count()
    }

    fn last_refresh_text(&self) -> String {
        match self.last_refresh {
            Some(at) => {
                let seconds = at.elapsed().as_secs();
                if seconds < 3 {
                    "adesso".to_string()
                } else {
                    format!("{seconds}s fa")
                }
            }
            None => "mai".to_string(),
        }
    }

    fn action_button(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        enabled: bool,
        action: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .flex()
            .items_center()
            .justify_center()
            .h(px(28.0))
            .px_3()
            .rounded_md()
            .bg(rgb(PANEL_SELECTED))
            .border_1()
            .border_color(rgb(BORDER))
            .text_color(rgb(if enabled { TEXT } else { MUTED }))
            .text_xs()
            .when(enabled, |button| {
                button
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(PANEL_HOVER)).border_color(rgb(BORDER_STRONG)))
            })
            .on_click(cx.listener(move |app, _event, _window, cx| {
                if enabled {
                    action(app, cx);
                }
            }))
            .child(label.into())
    }

    fn primary_action_button(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        enabled: bool,
        action: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.action_button(id, label, enabled, action, cx)
            .when(enabled, |button| {
                button
                    .bg(rgb(ACCENT))
                    .border_color(rgb(ACCENT))
                    .text_color(rgb(BG))
                    .font_weight(FontWeight::SEMIBOLD)
                    .hover(|style| style.bg(rgb(ACCENT_HOVER)).border_color(rgb(ACCENT_HOVER)))
            })
    }

    fn tab_chip(
        &self,
        id: &'static str,
        label: &'static str,
        active: bool,
        tab: Tab,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(id)
            .flex()
            .items_center()
            .px_3()
            .py_1()
            .rounded_full()
            .cursor_pointer()
            .bg(if active {
                rgba(ACCENT_TINT)
            } else {
                rgb(PANEL)
            })
            .border_1()
            .border_color(if active { rgb(ACCENT) } else { rgb(BORDER) })
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(if active { rgb(ACCENT) } else { rgb(MUTED) })
            .on_click(cx.listener(move |app, _event, _window, cx| {
                app.set_tab(tab, cx);
            }))
            .child(label)
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "f5" {
            self.refresh_dashboard(cx);
            return;
        }
        if !event.keystroke.modifiers.control {
            return;
        }
        match event.keystroke.key.as_str() {
            "b" => self.set_tab(
                if self.tab == Tab::Files {
                    Tab::Overview
                } else {
                    Tab::Files
                },
                cx,
            ),
            "r" => match self.tab {
                Tab::Files => self.reload_files(cx),
                Tab::Metrics => self.fetch_metrics_selected(cx),
                _ => self.refresh_dashboard(cx),
            },
            _ => {}
        }
    }

    fn info_row(&self, label: &'static str, value: String) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .justify_between()
            .py_1()
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(div().text_xs().text_color(rgb(MUTED)).child(label))
            .child(
                div()
                    .text_xs()
                    .font_family(MONO_FONT)
                    .min_w_0()
                    .child(value),
            )
    }

    pub(super) fn host_device_kind(&self, host: &SshHost) -> DeviceKind {
        let saved = self
            .persisted
            .profile_device_kind(&host.alias, host.alternate_aliases());
        infer_device_kind(host, &self.host_display(&host.alias), saved)
    }

    pub(super) fn device_status_icon(
        kind: DeviceKind,
        status: HostStatus,
        surface_bg: u32,
    ) -> impl IntoElement {
        div()
            .relative()
            .w(px(28.0))
            .h(px(28.0))
            .rounded_md()
            .bg(rgb(BG))
            .border_1()
            .border_color(rgb(BORDER))
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .child(
                svg()
                    .path(kind.icon_path())
                    .size(px(16.0))
                    .text_color(rgb(if status.is_online() { TEXT } else { MUTED })),
            )
            .child(
                div()
                    .absolute()
                    .top(px(-2.0))
                    .right(px(-2.0))
                    .w(px(9.0))
                    .h(px(9.0))
                    .rounded_full()
                    .bg(status_color(status))
                    .border_2()
                    .border_color(rgb(surface_bg)),
            )
    }

    fn host_row(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let host = &self.hosts[index];
        let state = &self.states[index];
        let in_scope = self.host_in_scope(host);
        let status = if in_scope {
            state.result.status
        } else {
            HostStatus::Unknown
        };
        let selected = index == self.selected;

        div()
            .id(("host-row", index))
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_2()
            .rounded_md()
            .cursor_pointer()
            .bg(if selected {
                rgb(PANEL_SELECTED)
            } else {
                rgb(PANEL)
            })
            .hover(|style| style.bg(rgb(PANEL_HOVER)))
            .on_click(cx.listener(move |app, _event, _window, cx| {
                app.auto_selected = true;
                if app.tab == Tab::Networks {
                    app.tab = Tab::Overview;
                }
                app.select_host(index);
                cx.notify();
            }))
            .child(Self::device_status_icon(
                self.host_device_kind(host),
                status,
                if selected { PANEL_SELECTED } else { PANEL },
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .overflow_hidden()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .truncate()
                            .child(self.host_display(&host.alias)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_family(MONO_FONT)
                            .text_color(rgb(MUTED))
                            .truncate()
                            .child({
                                let endpoint = host.endpoint();
                                match self.profile_name(host) {
                                    Some(_) => format!("{endpoint} · {}", host.alias),
                                    None => endpoint,
                                }
                            }),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(status_color(status))
                    .font_family(MONO_FONT)
                    .child(if in_scope {
                        state.latency_text()
                    } else {
                        self.out_of_scope_label().into()
                    }),
            )
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.network_sidebar_rows(cx);

        div()
            .w(px(235.0))
            .flex_shrink_0()
            .h_full()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .flex_1()
                    .overflow_y_scrollbar()
                    .children(rows),
            )
    }

    fn connection_details(&self, host: &SshHost, cx: &mut Context<Self>) -> impl IntoElement {
        let mut connection = div()
            .flex()
            .flex_col()
            .gap_1()
            .p_3()
            .rounded_lg()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER));
        if host.is_adb() {
            connection = connection
                .child(self.info_row("Tipo", "Android via ADB TCP (niente SSH)".to_string()));
        }
        connection = connection
            .child(self.info_row(
                "Utente",
                host.user.clone().unwrap_or_else(|| "(default)".to_string()),
            ))
            .child(self.info_row("Porta", host.port.to_string()))
            .child(self.info_row(
                "Chiave",
                if host.is_adb() {
                    "(non applicabile: ADB)".to_string()
                } else {
                    host.identity_file
                        .as_ref()
                        .map(|path| path.display().to_string())
                        .unwrap_or_else(|| "(default)".to_string())
                },
            ))
            .child(self.info_row("Endpoint", host.endpoint()))
            .child(
                self.info_row(
                    "MAC",
                    self.persisted
                        .profile_mac(&host.alias, host.alternate_aliases())
                        .map(format_mac)
                        .unwrap_or_else(|| "-".to_string()),
                ),
            );

        if self.ssh_details_open && !host.alternate_aliases().is_empty() {
            connection = connection
                .child(self.info_row("Altri alias SSH", host.alternate_aliases().join(", ")));
        }

        connection = connection.child(self.device_kind_selector(host, cx));

        connection.child(self.rename_button(cx))
    }

    fn device_kind_selector(&self, host: &SshHost, cx: &mut Context<Self>) -> impl IntoElement {
        let saved = self
            .persisted
            .profile_device_kind(&host.alias, host.alternate_aliases());
        let detected = self.host_device_kind(host);
        let alias = host.alias.clone();
        let alternates = host.alternate_aliases().to_vec();

        let chip = |id: SharedString,
                    label: String,
                    active: bool,
                    choice: Option<DeviceKind>,
                    alias: String,
                    alternates: Vec<String>| {
            div()
                .id(id)
                .px_2()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .border_1()
                .text_xs()
                .bg(if active { rgba(ACCENT_TINT) } else { rgb(BG) })
                .border_color(if active { rgb(ACCENT) } else { rgb(BORDER) })
                .text_color(if active { rgb(ACCENT) } else { rgb(MUTED) })
                .on_click(cx.listener(move |app, _event, _window, cx| {
                    if app.persisted.set_device_kind(&alias, &alternates, choice) {
                        app.persist_settings();
                        cx.notify();
                    }
                }))
                .child(label)
        };

        div()
            .flex()
            .flex_col()
            .gap_1()
            .pt_1()
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(format!("Dispositivo ({})", detected.label())),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .child(chip(
                        "dev-kind-auto".into(),
                        "Auto".to_string(),
                        saved.is_none(),
                        None,
                        alias.clone(),
                        alternates.clone(),
                    ))
                    .children(DeviceKind::ALL.iter().map(|&kind| {
                        chip(
                            format!("dev-kind-{}", kind.label()).into(),
                            kind.label().to_string(),
                            saved == Some(kind),
                            Some(kind),
                            alias.clone(),
                            alternates.clone(),
                        )
                    })),
            )
    }

    fn tab_navigation(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div().flex().gap_2().flex_wrap().children(
            [
                ("tab-overview", "Panoramica", Tab::Overview),
                ("tab-comparison", "Confronto PC", Tab::Comparison),
                ("tab-files", "Browser file", Tab::Files),
                ("tab-terminal", "Terminale", Tab::Terminal),
                ("tab-metrics", "Metriche", Tab::Metrics),
                ("tab-favorites", "Preferiti", Tab::Favorites),
                ("tab-keys", "Chiavi", Tab::Keys),
                ("tab-tunnels", "Tunnel", Tab::Tunnels),
                ("tab-networks", "Reti", Tab::Networks),
            ]
            .into_iter()
            .map(|(id, label, tab)| self.tab_chip(id, label, self.tab == tab, tab, cx)),
        )
    }

    fn details(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.tab == Tab::Networks {
            return self.networks_view(cx).into_any_element();
        }
        let scroll_id = if self.tab == Tab::Overview {
            self.discovery.details_scroll_id()
        } else {
            "host-details"
        };
        let Some(host) = self.hosts.get(self.selected) else {
            if self.tab == Tab::Comparison {
                return self.comparison_view(cx).into_any_element();
            }
            let message = if self.hosts_loading {
                "Lettura della configurazione SSH…"
            } else {
                self.notice
                    .as_deref()
                    .unwrap_or("Nessun host trovato in ~/.ssh/config")
            };
            let empty = div()
                .flex()
                .flex_col()
                .flex_1()
                .overflow_y_scrollbar()
                .id(scroll_id)
                .p_4()
                .gap_3()
                .text_sm()
                .text_color(rgb(MUTED))
                .child(self.tab_navigation(cx))
                .child(message.to_string());
            return if self.discovery.open {
                empty.child(self.discovery_card(cx)).into_any_element()
            } else {
                empty
                    .child(self.action_button(
                        "discover-empty",
                        "Scopri host",
                        !self.hosts_loading,
                        |app, cx| app.open_discovery(cx),
                        cx,
                    ))
                    .into_any_element()
            };
        };
        if self.tab == Tab::Comparison {
            return self.comparison_view(cx).into_any_element();
        }
        if !self.host_in_scope(host) {
            let group = self.host_network(host).unwrap_or_default();
            return div()
                .id(scroll_id)
                .flex_1()
                .h_full()
                .overflow_y_scrollbar()
                .p_5()
                .flex()
                .flex_col()
                .gap_3()
                .child(self.tab_navigation(cx))
                .child(
                    div()
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(self.host_display(&host.alias)),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(MUTED))
                        .child(format!("{} · {group}", self.out_of_scope_label())),
                )
                .when(self.discovery.open && self.tab == Tab::Overview, |panel| {
                    panel.child(self.discovery_card(cx))
                })
                .into_any_element();
        }
        let state = &self.states[self.selected];
        let status = state.result.status;
        let color = status_color(status);

        let pill = div()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .rounded_full()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(color)
            .text_xs()
            .text_color(color)
            .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(color))
            .child(status.label());

        let mut column = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_xl()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(self.host_display(&host.alias)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(MONO_FONT)
                                    .text_color(rgb(MUTED))
                                    .child({
                                        let target = host.ssh_target();
                                        match self.profile_name(host) {
                                            Some(_) => format!("{} · {}", host.alias, target),
                                            None => target,
                                        }
                                    }),
                            ),
                    )
                    .child(pill),
            )
            .child(self.tab_navigation(cx));

        match self.tab {
            Tab::Comparison => return self.comparison_view(cx).into_any_element(),
            Tab::Networks => unreachable!("la scheda Reti è gestita prima del singolo host"),
            Tab::Files => {
                column = column
                    .child(self.compact_status_strip(host, state))
                    .child(self.file_browser(cx));
            }
            Tab::Terminal => {
                column = column
                    .child(self.compact_status_strip(host, state))
                    .child(self.terminal_view(cx));
            }
            Tab::Metrics => {
                column = column
                    .child(self.compact_status_strip(host, state))
                    .child(self.metrics_view(cx));
            }
            Tab::Favorites => {
                column = column.child(self.favorites_view(host, cx));
            }
            Tab::Tunnels => {
                column = column
                    .child(self.compact_status_strip(host, state))
                    .child(self.tunnels_view(cx));
            }
            Tab::Keys => {
                column = column
                    .child(self.compact_status_strip(host, state))
                    .child(self.keys_view(cx));
            }
            Tab::Overview => {
                column = column.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(self.primary_action_button(
                            "wake",
                            "Accendi e collegati",
                            host.is_direct() && !host.is_adb() && self.wake_task.is_none(),
                            |app, cx| app.wake_selected(cx),
                            cx,
                        ))
                        .child(self.action_button(
                            "open-discovery",
                            "Scopri host",
                            true,
                            |app, cx| app.open_discovery(cx),
                            cx,
                        ))
                        .children(self.wake_task.as_ref().map(|_| {
                            self.action_button(
                                "wake-cancel",
                                "Annulla attesa",
                                true,
                                |app, cx| {
                                    app.cancel_wake();
                                    cx.notify();
                                },
                                cx,
                            )
                        })),
                );

                if let Some(notice) = &self.notice {
                    column =
                        column.child(div().text_xs().text_color(rgb(INFO)).child(notice.clone()));
                }
                if self.discovery.open {
                    column = column.child(self.discovery_card(cx));
                }
                column = column.child(self.probe_history(state));
                if let Some(detail) = &state.result.detail {
                    column = column.child(
                        div()
                            .p_3()
                            .rounded_lg()
                            .bg(rgb(WARNING_SURFACE))
                            .border_1()
                            .border_color(rgb(WARNING_BORDER))
                            .text_xs()
                            .text_color(rgb(WARNING_TEXT))
                            .child(detail.clone()),
                    );
                }

                if self.rename_open {
                    column = column.child(self.rename_card(cx));
                }

                column = column.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(self.action_button(
                            "toggle-ssh-details",
                            if self.ssh_details_open {
                                if host.is_adb() {
                                    "Nascondi dettagli ADB"
                                } else {
                                    "Nascondi dettagli SSH"
                                }
                            } else if host.is_adb() {
                                "Dettagli ADB"
                            } else {
                                "Dettagli SSH"
                            },
                            true,
                            |app, cx| {
                                app.ssh_details_open = !app.ssh_details_open;
                                cx.notify();
                            },
                            cx,
                        ))
                        .child(self.action_button(
                            "toggle-settings",
                            if self.settings_open {
                                "Nascondi impostazioni"
                            } else {
                                "Impostazioni"
                            },
                            true,
                            |app, cx| {
                                app.settings_open = !app.settings_open;
                                cx.notify();
                            },
                            cx,
                        )),
                );
                if self.ssh_details_open {
                    column = column.child(self.connection_details(host, cx));
                }
                if self.settings_open {
                    column = column.child(self.settings_card(cx));
                }
            }
        }

        div()
            .flex_1()
            .h_full()
            .overflow_y_scrollbar()
            .id(scroll_id)
            .p_5()
            .child(column)
            .into_any_element()
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current_hosts = self
            .hosts
            .iter()
            .filter(|host| self.host_in_scope(host))
            .count();
        let other_hosts = self.hosts.len() - current_hosts;
        let status = if self.hosts_loading {
            "Caricamento host…".into()
        } else if self.scanning {
            format!(
                "{} / {} online · controllo…",
                self.online_count(),
                current_hosts
            )
        } else {
            format!(
                "{} / {} online · {}",
                self.online_count(),
                current_hosts,
                self.last_refresh_text()
            )
        };
        let status = if other_hosts == 0 {
            status
        } else {
            if self.active_network_group().is_some() {
                format!("{status} · {other_hosts} fuori rete")
            } else {
                format!("{status} · {other_hosts} da verificare")
            }
        };
        let content =
            div()
                .flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            img(self.logo.clone())
                                .size(px(28.0))
                                .flex_shrink_0()
                                .object_fit(ObjectFit::Contain),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(crate::APP_TITLE),
                        )
                        .child(div().w(px(1.0)).h(px(14.0)).bg(rgb(BORDER)))
                        .child(div().size(px(7.0)).rounded_full().bg(rgb(
                            if self.online_count() > 0 {
                                ACCENT
                            } else {
                                GRAY
                            },
                        )))
                        .child(div().text_xs().text_color(rgb(MUTED)).child(status)),
                )
                .child({
                    let actions = div().flex().flex_shrink_0().items_center().gap_2();
                    #[cfg(all(windows, target_arch = "x86_64"))]
                    let actions = actions.child(self.update_button(cx));
                    actions.child(self.action_button(
                        "refresh-header",
                        "Aggiorna",
                        !self.hosts_loading,
                        |app, cx| app.refresh_dashboard(cx),
                        cx,
                    ))
                });

        #[cfg(windows)]
        return content.px_4().py_2().border_b_1().border_color(rgb(BORDER));
        #[cfg(not(windows))]
        TitleBar::new()
            .h(px(42.0))
            .bg(rgb(BG))
            .border_color(rgb(BORDER))
            .child(content.pr_3())
    }
}

impl Render for SshDashApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.pending_rename && self.auto_selected && !self.hosts.is_empty() {
            self.pending_rename = false;
            cx.defer_in(window, |app, window, cx| app.start_rename(window, cx));
        }
        self.maybe_save_window(window);
        let header = self.header(cx);
        #[cfg(all(windows, target_arch = "x86_64"))]
        let update_status = self.update_status();
        #[cfg(not(all(windows, target_arch = "x86_64")))]
        let update_status: Option<Div> = None;
        let sidebar = (self.tab != Tab::Comparison).then(|| self.sidebar(cx));
        let details = self.details(cx);

        div()
            .id("ssh-dash-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .w_full()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .child(header)
            .children(update_status)
            .children(
                self.state_notice
                    .iter()
                    .chain(&self.state_save_error)
                    .map(|notice| {
                        div()
                            .px_4()
                            .py_2()
                            .text_sm()
                            .text_color(rgb(AMBER))
                            .child(notice.clone())
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .overflow_hidden()
                    .children(sidebar)
                    .child(details),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{push_term_line_capped, TermKind, TermLine, MAX_TERM_LINES};
    use std::collections::VecDeque;

    #[test]
    fn term_lines_ring_buffer_caps_and_evicts_oldest() {
        let mut lines = VecDeque::new();
        for idx in 0..(MAX_TERM_LINES + 25) {
            push_term_line_capped(
                &mut lines,
                TermLine {
                    kind: TermKind::Output,
                    text: format!("line-{idx}"),
                },
            );
        }
        assert_eq!(lines.len(), MAX_TERM_LINES);
        assert_eq!(lines.front().unwrap().text, "line-25");
        assert_eq!(
            lines.back().unwrap().text,
            format!("line-{}", MAX_TERM_LINES + 24)
        );
    }
}
