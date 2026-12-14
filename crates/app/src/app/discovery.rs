use std::path::PathBuf;

use ssh_dash_core::{
    discover_ssh_hosts_on_ports, discovery_ports, import_discovered_host, known_host_entries,
    local_ipv4, probe_adb_endpoint, probe_ssh_endpoint, subnet_base, DiscoveredHost, SshEndpoint,
};

use super::*;

struct ImportDraft {
    endpoint: SshEndpoint,
    hostname: Option<String>,
    identity: Option<PathBuf>,
    network_id: Option<String>,
}

pub(super) struct DiscoveryPanel {
    pub(super) open: bool,
    pub(super) importing: bool,
    scanning: bool,
    generation: u64,
    subnet: Option<String>,
    scanned_ports: String,
    devices: Vec<DiscoveredHost>,
    manual: Option<DiscoveredHost>,
    manual_check: bool,
    known: Vec<SshEndpoint>,
    draft: Option<ImportDraft>,
    error: Option<String>,
    address: Entity<InputState>,
    port: Entity<InputState>,
    extra_ports: Entity<InputState>,
    user: Entity<InputState>,
}

impl DiscoveryPanel {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SshDashApp>) -> Self {
        let address = cx.new(|cx| InputState::new(window, cx).placeholder("Indirizzo IP o nome"));
        let port = cx.new(|cx| InputState::new(window, cx).placeholder("22"));
        let extra_ports = cx.new(|cx| InputState::new(window, cx).placeholder("Es. 2200, 8022"));
        let user = cx.new(|cx| InputState::new(window, cx).placeholder("Es. user"));
        cx.observe(&address, |_, _, cx| cx.notify()).detach();
        Self {
            open: false,
            importing: false,
            scanning: false,
            generation: 0,
            subnet: None,
            scanned_ports: String::new(),
            devices: Vec::new(),
            manual: None,
            manual_check: false,
            known: Vec::new(),
            draft: None,
            error: None,
            address,
            port,
            extra_ports,
            user,
        }
    }

    pub(super) fn details_scroll_id(&self) -> &'static str {
        match (self.open, self.draft.is_some()) {
            (true, true) => "discovery-configuration",
            (true, false) => "discovery-results",
            (false, _) => "host-details",
        }
    }

    pub(super) fn network_changed(&mut self) {
        self.generation += 1;
        self.scanning = false;
        self.manual_check = false;
        self.subnet = None;
        self.devices.clear();
        self.manual = None;
        self.draft = None;
        self.error = self
            .open
            .then(|| "La rete è cambiata. Avvia una nuova ricerca.".into());
    }

    fn found(&self) -> impl Iterator<Item = &DiscoveredHost> {
        self.manual
            .iter()
            .filter(|manual| {
                !self
                    .devices
                    .iter()
                    .any(|device| device.endpoint == manual.endpoint)
            })
            .chain(&self.devices)
    }
}

impl SshDashApp {
    fn discovery_group(&self, endpoint: &SshEndpoint) -> Option<&str> {
        let local = self.network.current.as_ref()?.ip;
        if subnet_base(local) == subnet_base(endpoint.ipv4()?) {
            self.active_network_group()
        } else {
            None
        }
    }

    fn discovery_configured(&self, endpoint: &SshEndpoint) -> bool {
        let group = self.discovery_group(endpoint);
        self.hosts.iter().any(|host| {
            endpoint.matches_profile(host)
                && (group.is_none()
                    || self.host_network(host).is_none()
                    || self.host_network(host) == group)
        })
    }

    pub(super) fn refresh_known_imports(&mut self) {
        self.discovery.known = known_host_entries()
            .into_iter()
            .filter(|entry| !entry.is_configured(&self.hosts))
            .filter(|entry| {
                !self
                    .discovery
                    .found()
                    .any(|device| &device.endpoint == entry)
            })
            .collect();
    }

    pub(super) fn open_discovery(&mut self, cx: &mut Context<Self>) {
        if self.discovery.open {
            return;
        }
        self.discovery.open = true;
        self.refresh_known_imports();
        self.start_discovery_scan(cx);
    }

    pub fn open_discovery_at_startup(&mut self, cx: &mut Context<Self>) {
        self.tab = Tab::Overview;
        self.open_discovery(cx);
    }

    fn close_discovery(&mut self, cx: &mut Context<Self>) {
        self.discovery.open = false;
        self.discovery.draft = None;
        self.discovery.error = None;
        cx.notify();
    }

    pub(super) fn start_discovery_scan(&mut self, cx: &mut Context<Self>) {
        if !self.network.checked || self.discovery.scanning || self.discovery.importing {
            return;
        }
        let Some(ip) = self
            .network
            .current
            .as_ref()
            .map(|network| network.ip)
            .or_else(local_ipv4)
        else {
            self.discovery.error = Some(
                "Rete locale non disponibile. Puoi controllare un indirizzo direttamente.".into(),
            );
            cx.notify();
            return;
        };
        let base = subnet_base(ip);
        let ports = match discovery_ports(&self.discovery.extra_ports.read(cx).value()) {
            Ok(ports) => ports,
            Err(error) => {
                self.discovery.error = Some(error.into());
                cx.notify();
                return;
            }
        };
        self.discovery.scanning = true;
        self.discovery.subnet = Some(format!("{base}/24"));
        self.discovery.scanned_ports = ports
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        self.discovery.error = None;
        cx.notify();
        let generation = self.discovery.generation;
        let task = runtime().spawn(discover_ssh_hosts_on_ports(base, ports));
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let result = task.await;
            let _ = this.update(cx, |app, cx| {
                if app.discovery.generation != generation {
                    return;
                }
                app.discovery.scanning = false;
                match result {
                    Ok(devices) => {
                        app.discovery.devices = devices;
                        app.refresh_known_imports();
                    }
                    Err(error) => {
                        app.discovery.error = Some(format!("Ricerca in rete interrotta: {error}"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn check_discovery_address(&mut self, cx: &mut Context<Self>) {
        if self.discovery.manual_check || self.discovery.importing {
            return;
        }
        let address = self.discovery.address.read(cx).value();
        let raw_port = self.discovery.port.read(cx).value();
        let port = if raw_port.trim().is_empty() {
            Some(22)
        } else {
            raw_port.trim().parse().ok()
        };
        let Some(endpoint) = port.and_then(|port| SshEndpoint::new(address.trim(), port)) else {
            self.discovery.error =
                Some("Inserisci un indirizzo valido e una porta compresa tra 1 e 65535.".into());
            cx.notify();
            return;
        };
        self.discovery.manual_check = true;
        self.discovery.manual = None;
        self.discovery.error = None;
        let label = endpoint.label();
        let generation = self.discovery.generation;
        let protocol = if endpoint.port() == 5555 {
            "ADB"
        } else {
            "SSH"
        };
        let task = runtime().spawn(async move {
            if endpoint.port() == 5555 {
                probe_adb_endpoint(endpoint).await
            } else {
                probe_ssh_endpoint(endpoint).await
            }
        });
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let result = task.await;
            let _ = this.update(cx, |app, cx| {
                if app.discovery.generation != generation {
                    return;
                }
                app.discovery.manual_check = false;
                match result {
                    Ok(Some(device)) => app.discovery.manual = Some(device),
                    Ok(None) => {
                        app.discovery.error =
                            Some(format!("Nessuna risposta {protocol} da {label}."))
                    }
                    Err(error) => {
                        app.discovery.error =
                            Some(format!("Controllo di {label} interrotto: {error}"))
                    }
                }
                app.refresh_known_imports();
                cx.notify();
            });
        })
        .detach();
    }

    fn add_adb_discovered_host(&mut self, endpoint: SshEndpoint, cx: &mut Context<Self>) {
        if self.hosts_loading || self.discovery.importing || self.discovery_configured(&endpoint) {
            return;
        }
        let alias = format!(
            "adb-{}-{}",
            endpoint.host().replace('.', "-"),
            endpoint.port()
        );
        let changed = self
            .persisted
            .upsert_adb_host(&alias, endpoint.host(), endpoint.port());
        let group = self.discovery_group(&endpoint).map(str::to_owned);
        if group.is_some() {
            self.persisted
                .networks
                .assign(&alias, &[], group.as_deref());
        }
        if changed || group.is_some() {
            self.persist_settings();
        }
        self.notice = Some(format!(
            "Aggiunto device Android {} ({})",
            alias,
            endpoint.label()
        ));
        self.reload_hosts(cx);
        cx.notify();
    }

    fn choose_discovered_host(
        &mut self,
        endpoint: SshEndpoint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if endpoint.port() == 5555 {
            self.add_adb_discovered_host(endpoint, cx);
            return;
        }
        if self.hosts_loading || self.discovery.importing || self.discovery_configured(&endpoint) {
            return;
        }
        let network_id = self
            .network
            .current
            .as_ref()
            .map(|network| network.id.clone());
        let hostname = self
            .discovery
            .found()
            .find(|host| host.endpoint == endpoint)
            .and_then(|host| host.hostname.clone());
        self.discovery.draft = Some(ImportDraft {
            endpoint,
            hostname,
            identity: None,
            network_id,
        });
        self.discovery.error = None;
        self.discovery.user.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        self.load_keys(cx);
        cx.notify();
    }

    fn choose_import_key(&mut self, identity: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.discovery.importing {
            return;
        }
        if let Some(draft) = &mut self.discovery.draft {
            draft.identity = identity;
            self.discovery.error = None;
            cx.notify();
        }
    }

    fn browse_import_key(&mut self, cx: &mut Context<Self>) {
        let mut picker = rfd::FileDialog::new().set_title("Scegli una chiave SSH privata");
        if let Some(directory) =
            ssh_dash_core::keys::ssh_dir().filter(|directory| directory.is_dir())
        {
            picker = picker.set_directory(directory);
        }
        if let Some(path) = picker.pick_file() {
            self.choose_import_key(Some(path), cx);
        }
    }

    fn save_discovered_host(&mut self, cx: &mut Context<Self>) {
        if self.discovery.importing || self.hosts_loading {
            return;
        }
        let Some(draft) = &self.discovery.draft else {
            return;
        };
        let endpoint = draft.endpoint.clone();
        let hostname = draft.hostname.clone();
        let identity = draft.identity.clone();
        let group = self.discovery_group(&endpoint).map(str::to_owned);
        let network_id = draft.network_id.clone();
        let other_network_aliases: Vec<_> = self
            .hosts
            .iter()
            .filter(|host| {
                group.is_some()
                    && self
                        .host_network(host)
                        .is_some_and(|host_group| Some(host_group) != group.as_deref())
            })
            .map(|host| host.alias.clone())
            .collect();
        let user = self.discovery.user.read(cx).value().trim().to_string();
        self.discovery.importing = true;
        self.discovery.error = None;
        let task = runtime().spawn(async move {
            let current = tokio::task::spawn_blocking(crate::network::detect)
                .await
                .ok()
                .flatten()
                .map(|network| network.id);
            let result = if current != network_id {
                Err("La rete è cambiata. Ripeti la ricerca prima di salvare.".into())
            } else {
                import_discovered_host(
                    &endpoint,
                    &user,
                    identity.as_deref(),
                    &other_network_aliases,
                )
                .await
            };
            (endpoint, result, group, hostname)
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let result = task.await;
            let _ = this.update(cx, |app, cx| {
                app.discovery.importing = false;
                match result {
                    Ok((endpoint, Ok(imported), group, hostname)) => {
                        app.discovery.draft = None;
                        if let Some(group) = group.as_deref() {
                            app.persisted
                                .networks
                                .assign(&imported.alias, &[], Some(group));
                        }
                        if let Some(hostname) = &hostname {
                            app.persisted.set_alias(&imported.alias, Some(hostname));
                        }
                        if group.is_some() || hostname.is_some() {
                            app.persist_settings();
                        }
                        let backup = if imported.backup.is_some() {
                            " · backup creato"
                        } else {
                            ""
                        };
                        app.notice = Some(format!(
                            "Salvato {} ({}){backup}",
                            hostname.as_deref().unwrap_or(&imported.alias),
                            endpoint.label()
                        ));
                        app.reload_hosts(cx);
                    }
                    Ok((_, Err(error), _, _)) => app.discovery.error = Some(error),
                    Err(error) => app.discovery.error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn discovered_row(
        &self,
        endpoint: &SshEndpoint,
        hostname: Option<&str>,
        source: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let label = endpoint.label();
        let title = hostname.map_or_else(|| label.clone(), |name| format!("{name} · {label}"));
        let target = endpoint.clone();
        let configured = self.discovery_configured(&target);
        let working = self.discovery.importing || self.hosts_loading;
        let mut row = div()
            .id(format!("disc-row-{label}"))
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .rounded_md()
            .bg(rgb(BG))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().truncate().child(title))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .font_family(MONO_FONT)
                            .truncate()
                            .child(source.to_string()),
                    ),
            );
        if configured {
            row = row.child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("Già configurato"),
            );
        } else if target.port() == 5555 {
            // ADB: niente utente/chiave SSH da configurare, si salva e basta.
            row = row.child(
                div()
                    .id("add-adb-discovery")
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(rgb(if working { PANEL_HOVER } else { ACCENT }))
                    .text_color(rgb(if working { MUTED } else { BG }))
                    .text_xs()
                    .cursor_pointer()
                    .child("Aggiungi ADB")
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.add_adb_discovered_host(target.clone(), cx);
                    })),
            );
        } else {
            row = row.child(
                div()
                    .id("configure-discovery")
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(rgb(if working { PANEL_HOVER } else { ACCENT }))
                    .text_color(rgb(if working { MUTED } else { BG }))
                    .text_xs()
                    .cursor_pointer()
                    .child("Configura")
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.choose_discovered_host(target.clone(), window, cx);
                    })),
            );
        }
        row
    }

    fn discovery_form(&self, draft: &ImportDraft, cx: &mut Context<Self>) -> impl IntoElement {
        let mut users = self
            .hosts
            .iter()
            .filter_map(|host| host.user.as_deref())
            .collect::<Vec<_>>();
        users.sort_unstable();
        users.dedup();
        let mut choices = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(self.discovery_key_choice(
                "disc-key-default",
                "Predefinita OpenSSH".into(),
                None,
                draft,
                cx,
            ));
        for (index, key) in self.keys.iter().enumerate() {
            if let Some(path) = &key.private_path {
                choices = choices.child(self.discovery_key_choice(
                    ("disc-private-key", index),
                    display_name(&key.name),
                    Some(path.clone()),
                    draft,
                    cx,
                ));
            }
        }
        choices = choices.child(self.action_button(
            "disc-key-browse",
            "Sfoglia…",
            !self.discovery.importing,
            |app, cx| app.browse_import_key(cx),
            cx,
        ));
        let key_detail = if let Some(path) = &draft.identity {
            path.display().to_string()
        } else if self.keys_loading {
            "Lettura delle chiavi locali…".into()
        } else if self.keys_error.is_some() {
            "Elenco delle chiavi non disponibile. Puoi selezionare un file.".into()
        } else {
            "Usa le identità previste dalla configurazione OpenSSH.".into()
        };
        let mut form = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .rounded_lg()
            .bg(rgb(BG))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!("Configura {}", draft.endpoint.label())),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("Utente SSH remoto (vuoto per usare quello predefinito)"),
            )
            .child(Input::new(&self.discovery.user).font_family(MONO_FONT));
        if !users.is_empty() {
            form = form.child(div().flex().flex_wrap().gap_2().children(
                users.into_iter().enumerate().map(|(index, user)| {
                    let name = user.to_string();
                    div()
                        .id(("disc-user", index))
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(PANEL_HOVER))
                        .text_xs()
                        .cursor_pointer()
                        .child(name.clone())
                        .on_click(cx.listener(move |app, _, window, cx| {
                            if !app.discovery.importing {
                                app.discovery.user.update(cx, |input, cx| {
                                    input.set_value(name.clone(), window, cx)
                                });
                            }
                        }))
                }),
            ));
        }
        form.child(
            div()
                .text_xs()
                .text_color(rgb(MUTED))
                .child("Chiave privata SSH"),
        )
        .child(choices)
        .child(div().text_xs().text_color(rgb(MUTED)).child(key_detail))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(self.primary_action_button(
                    "disc-save",
                    if self.discovery.importing {
                        "Salvataggio…"
                    } else {
                        "Salva host"
                    },
                    !self.discovery.importing && !self.hosts_loading,
                    |app, cx| app.save_discovered_host(cx),
                    cx,
                ))
                .child(self.action_button(
                    "disc-back",
                    "Annulla",
                    !self.discovery.importing,
                    |app, cx| {
                        app.discovery.draft = None;
                        app.discovery.error = None;
                        cx.notify();
                    },
                    cx,
                ))
                .child(
                    div().text_xs().text_color(rgb(MUTED)).child(
                        self.discovery_group(&draft.endpoint)
                            .map(|group| format!("Gruppo: {group}"))
                            .unwrap_or_else(|| "Senza gruppo".into()),
                    ),
                ),
        )
    }

    fn discovery_key_choice(
        &self,
        id: impl Into<ElementId>,
        name: String,
        identity: Option<PathBuf>,
        draft: &ImportDraft,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = draft.identity == identity;
        div()
            .id(id)
            .px_3()
            .py_2()
            .rounded_md()
            .bg(if active {
                rgba(ACCENT_TINT)
            } else {
                rgb(PANEL_HOVER)
            })
            .text_color(rgb(if active { ACCENT } else { TEXT }))
            .text_xs()
            .cursor_pointer()
            .child(name)
            .on_click(cx.listener(move |app, _, _, cx| app.choose_import_key(identity.clone(), cx)))
    }

    pub(super) fn discovery_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let discovery = &self.discovery;
        let mut card = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .rounded_lg()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Scopri host"),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(self.primary_action_button(
                                "disc-scan",
                                if discovery.scanning {
                                    "Ricerca…"
                                } else {
                                    "Scansiona rete locale"
                                },
                                !discovery.scanning && !discovery.importing,
                                |app, cx| app.start_discovery_scan(cx),
                                cx,
                            ))
                            .child(self.action_button(
                                "disc-close",
                                "Chiudi",
                                !discovery.importing,
                                |app, cx| app.close_discovery(cx),
                                cx,
                            )),
                    ),
            );
        if let Some(error) = &discovery.error {
            card = card.child(
                div()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(rgb(ERROR_SURFACE))
                    .text_sm()
                    .text_color(rgb(AMBER))
                    .child(error.clone()),
            );
        }
        if let Some(draft) = &discovery.draft {
            return card.child(self.discovery_form(draft, cx));
        }

        if self.network.current.is_some() && self.active_network_group().is_none() {
            card = card.child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("Imposta il gruppo nella scheda Reti per raggruppare i nuovi PC."),
            );
        }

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
                        .child("Porte di rete: 22, 2222, 22222, 5555 (ADB)"),
                )
                .child(div().text_xs().text_color(rgb(MUTED)).child("Porte extra"))
                .child(
                    div()
                        .w(px(150.0))
                        .child(Input::new(&discovery.extra_ports).font_family(MONO_FONT)),
                ),
        );
        card = card.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(150.0))
                        .child(Input::new(&discovery.address).font_family(MONO_FONT)),
                )
                .child(
                    div()
                        .w(px(70.0))
                        .child(Input::new(&discovery.port).font_family(MONO_FONT)),
                )
                .child(self.action_button(
                    "disc-check-address",
                    if discovery.manual_check {
                        "Verifica…"
                    } else {
                        "Cerca indirizzo"
                    },
                    !discovery.manual_check
                        && !discovery.address.read(cx).value().trim().is_empty(),
                    |app, cx| app.check_discovery_address(cx),
                    cx,
                )),
        );
        if let Some(subnet) = &discovery.subnet {
            let text = if discovery.scanning {
                format!(
                    "Ricerca SSH/ADB in {subnet} · porte {}…",
                    discovery.scanned_ports
                )
            } else {
                let new = discovery
                    .devices
                    .iter()
                    .filter(|device| !self.discovery_configured(&device.endpoint))
                    .count();
                format!(
                    "{new} nuovi host in {subnet} · {} in totale · porte {}",
                    discovery.devices.len(),
                    discovery.scanned_ports
                )
            };
            card = card.child(div().text_xs().text_color(rgb(MUTED)).child(text));
        }
        let mut found = discovery.found().collect::<Vec<_>>();
        found.sort_by_key(|host| self.discovery_configured(&host.endpoint));
        card = card.children(found.into_iter().map(|host| {
            self.discovered_row(&host.endpoint, host.hostname.as_deref(), &host.banner, cx)
        }));
        if !discovery.known.is_empty() {
            card = card
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child("Connessioni SSH precedenti"),
                )
                .children(
                    discovery
                        .known
                        .iter()
                        .map(|endpoint| self.discovered_row(endpoint, None, "In known_hosts", cx)),
                );
        }
        card
    }
}
