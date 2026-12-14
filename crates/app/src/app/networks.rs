use std::collections::BTreeMap;

use super::*;
use crate::network::{self, LocalNetwork};

#[derive(Clone, PartialEq, Eq)]
enum MoveTarget {
    Host(String),
    Ungrouped,
}

pub(super) struct NetworkPanel {
    pub(super) current: Option<LocalNetwork>,
    pub(super) checked: bool,
    checking: bool,
    reload_after_check: bool,
    link_open: bool,
    link_name: Entity<InputState>,
    link_error: Option<&'static str>,
    create_open: bool,
    group_name: Entity<InputState>,
    group_error: Option<&'static str>,
    move_target: Option<MoveTarget>,
    expanded: BTreeMap<String, bool>,
}

impl NetworkPanel {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SshDashApp>) -> Self {
        let link_name = cx.new(|cx| InputState::new(window, cx).placeholder("Es. Casa"));
        let group_name = cx.new(|cx| InputState::new(window, cx).placeholder("Es. Azienda"));
        cx.observe(&link_name, |_, _, cx| cx.notify()).detach();
        cx.observe(&group_name, |_, _, cx| cx.notify()).detach();
        Self {
            current: None,
            checked: false,
            checking: false,
            reload_after_check: false,
            link_open: false,
            link_name,
            link_error: None,
            create_open: false,
            group_name,
            group_error: None,
            move_target: None,
            expanded: BTreeMap::new(),
        }
    }
}

impl SshDashApp {
    pub(super) fn start_network_watch(&mut self, cx: &mut Context<Self>) {
        self.request_network_check(false, cx);
        cx.spawn(async move |this: WeakEntity<Self>, cx| loop {
            cx.background_executor().timer(Duration::from_secs(3)).await;
            if this
                .update(cx, |app, cx| app.request_network_check(false, cx))
                .is_err()
            {
                break;
            }
        })
        .detach();
    }

    pub(super) fn request_network_check(&mut self, reload: bool, cx: &mut Context<Self>) {
        self.network.reload_after_check |= reload;
        if self.network.checking {
            return;
        }
        self.network.checking = true;
        let task = cx.background_executor().spawn(async { network::detect() });
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let current = task.await;
            let _ = this.update(cx, |app, cx| {
                app.network.checking = false;
                let reload = std::mem::take(&mut app.network.reload_after_check);
                if reload {
                    app.reload_hosts(cx);
                }
                app.update_network(current, cx);
                if reload && app.tab == Tab::Overview && app.discovery.open {
                    app.start_discovery_scan(cx);
                }
            });
        })
        .detach();
    }

    fn update_network(&mut self, mut current: Option<LocalNetwork>, cx: &mut Context<Self>) {
        let initialized = self.network.checked;
        if let (Some(next), Some(old)) = (&mut current, &self.network.current) {
            if next.id == old.id && next.ip == old.ip && next.gateway.is_none() {
                next.gateway.clone_from(&old.gateway);
            }
        }
        if initialized && self.network.current == current {
            return;
        }
        self.network.checked = true;
        self.network.current = current;
        if let Some(group) = self.active_network_group().map(str::to_owned) {
            self.remember_current_network(&group, false);
        }
        self.network.expanded.clear();
        self.network.link_open = false;
        self.network.link_error = None;
        if initialized {
            self.discovery.network_changed();
        }
        if self.discovery.open {
            self.start_discovery_scan(cx);
        }
        self.refresh_network_hosts(cx);
    }

    fn refresh_network_hosts(&mut self, cx: &mut Context<Self>) {
        self.cancel_scan();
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
        self.network.current.as_ref().and_then(|current| {
            self.persisted
                .networks
                .current_on(&current.id, current.gateway.as_deref())
        })
    }

    pub(super) fn out_of_scope_label(&self) -> &'static str {
        if self.active_network_group().is_some() {
            "Fuori rete"
        } else {
            "Rete da associare"
        }
    }

    fn remember_current_network(&mut self, group: &str, explicit: bool) {
        let Some(current) = &self.network.current else {
            return;
        };
        let networks = &mut self.persisted.networks;
        let old_group = networks.current(&current.id).map(str::to_owned);
        let mut changed = networks.link_identity(group, &current.id);
        if let Some(gateway) = &current.gateway {
            let gateway_group = networks.current(gateway);
            if gateway_group.is_none() || (explicit && gateway_group == old_group.as_deref()) {
                changed |= networks.link_identity(group, gateway);
            }
        }
        if changed {
            self.persist_settings();
        }
    }

    pub(super) fn recover_unknown_network(&mut self, cx: &mut Context<Self>) -> bool {
        if self.active_network_group().is_some() {
            return false;
        }
        let Some(current) = &self.network.current else {
            return false;
        };
        let candidates =
            network::recovery_candidates(current.ip, &self.hosts, &self.persisted.networks);
        if candidates.is_empty() {
            return false;
        }
        if let Some(prev) = self.scan_task.take() {
            prev.abort();
        }
        self.scanning = true;
        cx.notify();
        let generation = self.scan_generation;
        let task = runtime().spawn(network::recover_group(candidates));
        self.scan_task = Some(task.abort_handle());
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let group = task.await.ok().flatten();
            let _ = this.update(cx, |app, cx| {
                if app.scan_generation != generation {
                    return;
                }
                app.scanning = false;
                app.scan_task = None;
                if let Some(group) = group {
                    app.remember_current_network(&group, false);
                    app.refresh_network_hosts(cx);
                } else {
                    app.scan_in_scope(cx);
                    cx.notify();
                }
            });
        })
        .detach();
        true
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

    fn normalized_group_name(&self, typed: &str) -> Option<String> {
        let typed = typed.trim();
        if typed.is_empty() || typed.chars().count() > 40 || typed.chars().any(char::is_control) {
            return None;
        }
        Some(
            self.persisted
                .networks
                .profiles
                .keys()
                .find(|name| name.eq_ignore_ascii_case(typed))
                .cloned()
                .unwrap_or_else(|| typed.to_owned()),
        )
    }

    fn link_current_network(&mut self, cx: &mut Context<Self>) {
        if self.discovery.importing {
            return;
        }
        if self.network.current.is_none() {
            return;
        }
        let Some(name) = self.normalized_group_name(&self.network.link_name.read(cx).value())
        else {
            self.network.link_error = Some("Usa un nome da 1 a 40 caratteri.");
            cx.notify();
            return;
        };
        self.remember_current_network(&name, true);
        self.network.expanded.clear();
        self.network.link_open = false;
        self.network.link_error = None;
        self.refresh_network_hosts(cx);
    }

    fn create_network_group(&mut self, cx: &mut Context<Self>) {
        if self.discovery.importing {
            return;
        }
        let Some(name) = self.normalized_group_name(&self.network.group_name.read(cx).value())
        else {
            self.network.group_error = Some("Usa un nome da 1 a 40 caratteri.");
            cx.notify();
            return;
        };
        if self.persisted.networks.profiles.contains_key(&name) {
            self.network.group_error = Some("C’è già un gruppo con questo nome.");
            cx.notify();
            return;
        }
        self.persisted.networks.profiles.insert(name, Vec::new());
        self.network.create_open = false;
        self.network.group_error = None;
        self.persist_settings();
        cx.notify();
    }

    fn move_network_hosts(&mut self, destination: Option<&str>, cx: &mut Context<Self>) {
        if self.discovery.importing
            || destination
                .is_some_and(|group| !self.persisted.networks.profiles.contains_key(group))
        {
            return;
        }
        let Some(target) = self.network.move_target.take() else {
            return;
        };
        for host in &self.hosts {
            let move_host = match &target {
                MoveTarget::Host(alias) => host.has_alias(alias),
                MoveTarget::Ungrouped => self.host_network(host).is_none(),
            };
            if move_host {
                self.persisted
                    .networks
                    .assign(&host.alias, host.alternate_aliases(), destination);
            }
        }
        self.persist_settings();
        self.refresh_network_hosts(cx);
    }

    fn toggle_move_target(&mut self, target: MoveTarget, cx: &mut Context<Self>) {
        self.network.move_target =
            (self.network.move_target.as_ref() != Some(&target)).then_some(target);
        cx.notify();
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
            (None, Some(network)) => format!("Rete attuale · {}", network.name),
            _ if !self.network.checked => "Rilevamento rete…".into(),
            _ => "Rete non identificata".into(),
        };
        div()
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
                    .gap_1()
                    .child(self.action_button(
                        "network-settings",
                        "Reti",
                        true,
                        |app, cx| app.set_tab(Tab::Networks, cx),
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
            )
    }

    pub(super) fn networks_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("network-settings-page")
            .flex_1()
            .h_full()
            .overflow_y_scrollbar()
            .p_5()
            .flex()
            .flex_col()
            .gap_4()
            .child(self.tab_navigation(cx))
            .child(self.current_network_card(cx))
            .child(self.network_hosts_card(cx))
    }

    fn current_network_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let network = self.network.current.as_ref();
        let group = self.active_network_group();
        let network_name =
            network
                .map(|network| network.name.as_str())
                .unwrap_or(if self.network.checked {
                    "Rete non identificata"
                } else {
                    "Rilevamento in corso…"
                });
        let mut card = network_card()
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Rete a cui sei collegato"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(network_name.to_string()),
                    )
                    .children(network.map(|_| {
                        div()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(PANEL_SELECTED))
                            .text_xs()
                            .text_color(rgb(if group.is_some() { ACCENT } else { MUTED }))
                            .child(
                                group
                                    .map(|name| format!("Gruppo {name}"))
                                    .unwrap_or_else(|| "Senza gruppo".into()),
                            )
                    })),
            );
        if network.is_none() {
            return card;
        }
        if !self.network.link_open {
            let label = if group.is_some() {
                "Cambia gruppo della rete"
            } else {
                "Imposta gruppo per questa rete"
            };
            let preset = group.unwrap_or_default().to_owned();
            return card.child(
                div().flex().child(
                    div()
                        .id("edit-network-link")
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(rgb(if group.is_some() {
                            PANEL_SELECTED
                        } else {
                            ACCENT
                        }))
                        .text_color(rgb(if group.is_some() { TEXT } else { BG }))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .cursor_pointer()
                        .on_click(cx.listener(move |app, _, window, cx| {
                            app.network.link_name.update(cx, |input, cx| {
                                input.set_value(preset.clone(), window, cx);
                                input.focus(window, cx);
                            });
                            app.network.link_open = true;
                            cx.notify();
                        }))
                        .child(label),
                ),
            );
        }
        if !self.persisted.networks.profiles.is_empty() {
            card = card.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child("Gruppi esistenti"),
                    )
                    .children(self.persisted.networks.profiles.keys().map(|name| {
                        let choice = name.clone();
                        div()
                            .id(format!("choose-network-{name}"))
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(PANEL_SELECTED))
                            .hover(|style| style.bg(rgb(PANEL_HOVER)))
                            .text_xs()
                            .cursor_pointer()
                            .child(name.clone())
                            .on_click(cx.listener(move |app, _, window, cx| {
                                app.network.link_name.update(cx, |input, cx| {
                                    input.set_value(choice.clone(), window, cx)
                                });
                                cx.notify();
                            }))
                    })),
            );
        }
        card.child(
            div()
                .text_xs()
                .text_color(rgb(MUTED))
                .child("Nome del gruppo"),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .min_w(px(155.0))
                        .max_w(px(290.0))
                        .flex_1()
                        .child(Input::new(&self.network.link_name)),
                )
                .child(self.primary_action_button(
                    "save-network-link",
                    "Salva rete attuale",
                    !self.discovery.importing
                        && !self.network.link_name.read(cx).value().trim().is_empty(),
                    |app, cx| app.link_current_network(cx),
                    cx,
                ))
                .child(self.action_button(
                    "cancel-network-link",
                    "Annulla",
                    true,
                    |app, cx| {
                        app.network.link_open = false;
                        app.network.link_error = None;
                        cx.notify();
                    },
                    cx,
                )),
        )
        .children(self.network.link_error.map(network_error))
    }

    fn network_hosts_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let groups = &self.persisted.networks.profiles;
        let ungrouped = self
            .hosts
            .iter()
            .filter(|host| self.host_network(host).is_none())
            .count();
        let can_move = !groups.is_empty() && !self.discovery.importing;
        let mut card = network_card().child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap_2()
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("PC e gruppi"),
                )
                .child(self.action_button(
                    "new-offsite-group",
                    "Nuovo gruppo per un’altra rete",
                    !self.network.create_open,
                    |app, cx| {
                        app.network.create_open = true;
                        cx.notify();
                    },
                    cx,
                )),
        );
        if self.network.create_open {
            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded_md()
                    .bg(rgb(BG))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child("Associa questo gruppo quando sarai su quella rete."),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .min_w(px(155.0))
                                    .max_w(px(290.0))
                                    .flex_1()
                                    .child(Input::new(&self.network.group_name)),
                            )
                            .child(self.primary_action_button(
                                "create-offsite-group",
                                "Crea gruppo",
                                !self.discovery.importing
                                    && !self.network.group_name.read(cx).value().trim().is_empty(),
                                |app, cx| app.create_network_group(cx),
                                cx,
                            ))
                            .child(self.action_button(
                                "cancel-offsite-group",
                                "Annulla",
                                true,
                                |app, cx| {
                                    app.network.create_open = false;
                                    app.network.group_error = None;
                                    cx.notify();
                                },
                                cx,
                            )),
                    )
                    .children(self.network.group_error.map(network_error)),
            );
        }
        if self.hosts.is_empty() {
            return card.child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("I PC salvati da Scopri host compariranno qui."),
            );
        }
        if ungrouped > 1 && can_move {
            let open = self.network.move_target == Some(MoveTarget::Ungrouped);
            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(MUTED))
                                    .child(format!("{ungrouped} PC senza gruppo")),
                            )
                            .child(self.action_button(
                                "choose-bulk-move",
                                if open { "Annulla" } else { "Sposta tutti" },
                                true,
                                |app, cx| app.toggle_move_target(MoveTarget::Ungrouped, cx),
                                cx,
                            )),
                    )
                    .children(open.then(|| self.destination_buttons("bulk", None, cx))),
            );
        }
        card.children(
            self.hosts
                .iter()
                .map(|host| self.network_host_row(host, can_move, cx)),
        )
    }

    fn network_host_row(
        &self,
        host: &SshHost,
        can_move: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let target = MoveTarget::Host(host.alias.clone());
        let open = self.network.move_target.as_ref() == Some(&target);
        let group = self.host_network(host);
        div()
            .flex()
            .flex_col()
            .gap_2()
            .border_t_1()
            .border_color(rgb(BORDER))
            .pt_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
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
                                    .text_color(rgb(MUTED))
                                    .child(group.unwrap_or("Senza gruppo").to_owned()),
                            ),
                    )
                    .child(self.action_button(
                        format!("choose-host-move-{}", host.alias),
                        if open {
                            "Annulla"
                        } else if group.is_some() {
                            "Sposta PC"
                        } else {
                            "Assegna PC"
                        },
                        can_move,
                        move |app, cx| app.toggle_move_target(target.clone(), cx),
                        cx,
                    )),
            )
            .children(open.then(|| self.destination_buttons(&host.alias, group, cx)))
    }

    fn destination_buttons(
        &self,
        scope: &str,
        current: Option<&str>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap_2()
            .p_2()
            .rounded_md()
            .bg(rgb(BG))
            .child(div().text_xs().text_color(rgb(MUTED)).child("Sposta in"))
            .children(
                self.persisted
                    .networks
                    .profiles
                    .keys()
                    .filter(|name| Some(name.as_str()) != current)
                    .map(|name| {
                        let destination = name.clone();
                        div()
                            .id(format!("network-destination-{scope}-{name}"))
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(BORDER))
                            .bg(rgb(PANEL_SELECTED))
                            .hover(|style| style.bg(rgb(PANEL_HOVER)))
                            .text_xs()
                            .cursor_pointer()
                            .child(name.clone())
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.move_network_hosts(Some(&destination), cx)
                            }))
                    }),
            )
            .children(current.map(|_| {
                self.action_button(
                    format!("network-unassign-{scope}"),
                    "Senza gruppo",
                    true,
                    |app, cx| app.move_network_hosts(None, cx),
                    cx,
                )
            }))
    }
}

fn network_card() -> Div {
    div()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .rounded_lg()
        .border_1()
        .border_color(rgb(BORDER))
        .bg(rgb(PANEL))
}

fn network_error(error: &'static str) -> Div {
    div().text_xs().text_color(rgb(ERROR_TEXT)).child(error)
}
