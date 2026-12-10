use std::collections::BTreeMap;

use super::*;
use crate::network::{self, LocalNetwork};

pub(super) struct NetworkPanel {
    pub(super) current: Option<LocalNetwork>,
    pub(super) checked: bool,
    open: bool,
    name: Entity<InputState>,
    expanded: BTreeMap<String, bool>,
    message: Option<&'static str>,
}

impl NetworkPanel {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SshDashApp>) -> Self {
        Self {
            current: None,
            checked: false,
            open: false,
            name: cx.new(|cx| InputState::new(window, cx).placeholder("Nome gruppo, es. Casa")),
            expanded: BTreeMap::new(),
            message: None,
        }
    }
}

impl SshDashApp {
    pub(super) fn start_network_watch(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this: WeakEntity<Self>, cx| loop {
            let current = cx
                .background_executor()
                .spawn(async { network::detect() })
                .await;
            if this
                .update(cx, |app, cx| app.update_network(current, cx))
                .is_err()
            {
                break;
            }
            cx.background_executor().timer(Duration::from_secs(3)).await;
        })
        .detach();
    }

    fn update_network(&mut self, current: Option<LocalNetwork>, cx: &mut Context<Self>) {
        let initialized = self.network.checked;
        if initialized && self.network.current == current {
            return;
        }
        self.network.checked = true;
        self.network.current = current;
        self.network.expanded.clear();
        self.network.message = None;
        if initialized {
            self.discovery.network_changed();
        } else if self.discovery.open {
            self.start_discovery_scan(cx);
        }
        self.refresh_network_hosts(cx);
    }

    fn refresh_network_hosts(&mut self, cx: &mut Context<Self>) {
        self.scan_generation += 1;
        self.scanning = false;
        let active = self.active_network_group().map(str::to_owned);
        let groups = &self.persisted.networks;
        let reachable = |host: &SshHost| {
            groups.reachable(&host.alias, host.alternate_aliases(), active.as_deref())
        };
        for (host, state) in self.hosts.iter().zip(&mut self.states) {
            if !reachable(host) {
                state.result = HostState::waiting().result;
                state.checked_at = None;
            }
        }
        for tunnel in &mut self.tunnels {
            if self
                .hosts
                .iter()
                .any(|host| host.has_alias(&tunnel.host_alias) && !reachable(host))
                && tunnel.child.take().is_some()
            {
                tunnel.status = TunnelStatus::Stopped;
            }
        }
        if self
            .hosts
            .get(self.selected)
            .is_some_and(|host| !reachable(host))
        {
            let next = self
                .hosts
                .iter()
                .position(reachable)
                .unwrap_or(self.selected);
            self.select_host(next);
            self.pending_session = false;
        }
        self.refresh_known_imports();
        self.start_scan(cx);
        cx.notify();
    }

    pub(super) fn active_network_group(&self) -> Option<&str> {
        self.network
            .current
            .as_ref()
            .and_then(|current| self.persisted.networks.current(&current.id))
    }

    pub(super) fn host_network(&self, host: &SshHost) -> Option<&str> {
        self.persisted
            .networks
            .group(&host.alias, host.alternate_aliases())
    }

    pub(super) fn host_in_scope(&self, host: &SshHost) -> bool {
        self.persisted.networks.reachable(
            &host.alias,
            host.alternate_aliases(),
            self.active_network_group(),
        )
    }

    fn save_network_group(&mut self, bind: bool, cx: &mut Context<Self>) {
        if self.discovery.importing {
            return;
        }
        let typed = self.network.name.read(cx).value().trim().to_owned();
        if typed.is_empty() || typed.chars().count() > 40 || typed.chars().any(char::is_control) {
            self.network.message = Some("Inserisci un nome da 1 a 40 caratteri.");
            cx.notify();
            return;
        }
        let groups = &mut self.persisted.networks;
        let name = groups
            .profiles
            .keys()
            .find(|name| name.eq_ignore_ascii_case(&typed))
            .cloned()
            .unwrap_or(typed);
        if bind {
            let Some(current) = &self.network.current else {
                return;
            };
            for ids in groups.profiles.values_mut() {
                ids.retain(|id| id != &current.id);
            }
            groups
                .profiles
                .entry(name)
                .or_default()
                .push(current.id.clone());
            self.network.expanded.clear();
            self.network.message = Some("Rete associata al gruppo.");
        } else {
            groups.profiles.entry(name).or_default();
            self.network.message = Some("Gruppo disponibile per l’assegnazione.");
        }
        self.persist_settings();
        self.refresh_network_hosts(cx);
    }

    fn assign_network_hosts(&mut self, group: Option<&str>, all: bool, cx: &mut Context<Self>) {
        if self.discovery.importing {
            return;
        }
        for (index, host) in self.hosts.iter().enumerate() {
            let assign = if all {
                self.host_network(host).is_none()
            } else {
                index == self.selected
            };
            if assign {
                self.persisted
                    .networks
                    .assign(&host.alias, host.alternate_aliases(), group);
            }
        }
        self.persist_settings();
        self.refresh_network_hosts(cx);
    }

    pub(super) fn network_sidebar_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let active = self.active_network_group();
        let mut groups: Vec<_> = self.persisted.networks.profiles.keys().collect();
        groups.sort_by_key(|name| Some(name.as_str()) != active);
        let mut rows = vec![self.network_controls(cx).into_any_element()];
        for name in groups {
            let current = Some(name.as_str()) == active;
            let expanded = self.network.expanded.get(name).copied().unwrap_or(current);
            let hosts: Vec<_> = self
                .hosts
                .iter()
                .enumerate()
                .filter_map(|(index, host)| {
                    (self.host_network(host) == Some(name)).then_some(index)
                })
                .collect();
            let toggle = name.clone();
            let mut section = div().flex().flex_col().gap_1().child(
                div()
                    .id(format!("network-group-{name}"))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .px_2()
                    .py_2()
                    .rounded_md()
                    .bg(rgb(PANEL_SELECTED))
                    .hover(|style| style.bg(rgb(PANEL_HOVER)))
                    .cursor_pointer()
                    .text_xs()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(name.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(rgb(if current { ACCENT } else { MUTED }))
                            .child(format!(
                                "{} {}{}",
                                if expanded { "−" } else { "+" },
                                hosts.len(),
                                if current { " · Qui" } else { "" }
                            )),
                    )
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.network.expanded.insert(toggle.clone(), !expanded);
                        cx.notify();
                    })),
            );
            if self.network.open {
                let selected = name.clone();
                let all = name.clone();
                section = section.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_1()
                        .child(self.action_button(
                            format!("assign-selected-{name}"),
                            "Assegna PC",
                            !self.hosts.is_empty(),
                            move |app, cx| app.assign_network_hosts(Some(&selected), false, cx),
                            cx,
                        ))
                        .child(
                            self.action_button(
                                format!("assign-ungrouped-{name}"),
                                "Assegna non raggruppati",
                                self.hosts
                                    .iter()
                                    .any(|host| self.host_network(host).is_none()),
                                move |app, cx| app.assign_network_hosts(Some(&all), true, cx),
                                cx,
                            ),
                        ),
                );
            }
            if expanded {
                section = section.children(hosts.into_iter().map(|index| self.host_row(index, cx)));
            }
            rows.push(section.into_any_element());
        }
        let ungrouped: Vec<_> = self
            .hosts
            .iter()
            .enumerate()
            .filter_map(|(index, host)| self.host_network(host).is_none().then_some(index))
            .collect();
        if !ungrouped.is_empty() && !self.persisted.networks.profiles.is_empty() {
            rows.push(
                div()
                    .px_2()
                    .pt_2()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("Senza gruppo")
                    .into_any_element(),
            );
        }
        rows.extend(
            ungrouped
                .into_iter()
                .map(|index| self.host_row(index, cx).into_any_element()),
        );
        rows
    }

    fn network_controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let label = match (self.active_network_group(), &self.network.current) {
            (Some(group), _) => format!("Rete attuale · {group}"),
            (None, Some(network)) => format!("Rilevata · {}", network.name),
            _ if !self.network.checked => "Rilevamento rete…".into(),
            _ => "Rete non identificata".into(),
        };
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .rounded_md()
            .bg(rgb(PANEL))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .truncate()
                    .child(label),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .child(self.action_button(
                        "network-settings",
                        if self.network.open {
                            "Chiudi reti"
                        } else {
                            "Gestisci reti"
                        },
                        true,
                        |app, cx| {
                            app.network.open = !app.network.open;
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(self.action_button(
                        "network-discover",
                        "Scopri host",
                        true,
                        |app, cx| {
                            app.set_tab(Tab::Overview, cx);
                            app.open_discovery(cx);
                        },
                        cx,
                    )),
            );
        if self.network.open {
            panel = panel
                .child(Input::new(&self.network.name))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_1()
                        .child(self.primary_action_button(
                            "bind-network",
                            "Associa rete",
                            self.network.current.is_some(),
                            |app, cx| app.save_network_group(true, cx),
                            cx,
                        ))
                        .child(self.action_button(
                            "create-network",
                            "Crea gruppo",
                            true,
                            |app, cx| app.save_network_group(false, cx),
                            cx,
                        )),
                )
                .children(
                    self.network
                        .message
                        .map(|message| div().text_xs().text_color(rgb(MUTED)).child(message)),
                );
            if self
                .hosts
                .get(self.selected)
                .is_some_and(|host| self.host_network(host).is_some())
            {
                panel = panel.child(self.action_button(
                    "clear-network-assignment",
                    "Togli PC dal gruppo",
                    true,
                    |app, cx| app.assign_network_hosts(None, false, cx),
                    cx,
                ));
            }
        }
        panel
    }
}
