use super::*;

impl SshDashApp {
    pub(super) fn favorites_for(&self, host: &SshHost) -> &[Favorite] {
        self.persisted
            .host_preferences(&host.alias, host.alternate_aliases())
            .map(|preferences| preferences.favorites.as_slice())
            .unwrap_or_default()
    }

    fn add_favorite(&mut self, favorite: Favorite, cx: &mut Context<Self>) -> bool {
        let Some(host) = self.selected_connection() else {
            return false;
        };
        if self.favorites_for(&host).contains(&favorite) {
            return false;
        }
        self.persisted
            .edit_host_preferences(&host.alias, host.alternate_aliases())
            .favorites
            .push(favorite);
        self.persist_settings();
        cx.notify();
        true
    }

    pub(super) fn favorite_current_folder(&mut self, cx: &mut Context<Self>) {
        if !self.files_loading
            && !self.files_path.is_empty()
            && self.add_favorite(
                Favorite::Folder {
                    path: self.files_path.clone(),
                },
                cx,
            )
        {
            self.files_notice = Some("Cartella aggiunta ai preferiti".into());
            cx.notify();
        }
    }

    fn save_favorite_command(&mut self, cx: &mut Context<Self>) {
        let command = self
            .favorite_command_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let name = self.favorite_name_input.read(cx).value().trim().to_string();
        if command.is_empty() || name.is_empty() || command.contains(['\n', '\r']) {
            return;
        }
        if self.add_favorite(Favorite::Command { name, command }, cx) {
            self.favorite_form_open = false;
            self.notice = None;
        } else {
            self.notice = Some("Questo comando è già nei preferiti del PC".into());
        }
        cx.notify();
    }

    fn remove_favorite(&mut self, favorite: &Favorite, cx: &mut Context<Self>) {
        let Some(host) = self.selected_connection() else {
            return;
        };
        self.persisted
            .edit_host_preferences(&host.alias, host.alternate_aliases())
            .favorites
            .retain(|entry| entry != favorite);
        self.persist_settings();
        cx.notify();
    }

    fn use_favorite(&mut self, favorite: &Favorite, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_connection().is_none() {
            return;
        }
        match favorite {
            Favorite::Folder { path } => {
                self.tab = Tab::Files;
                self.load_files(path.clone(), cx);
            }
            Favorite::Command { command, .. } => {
                self.set_tab(Tab::Terminal, cx);
                self.term_input.update(cx, |input, cx| {
                    input.set_value(command.clone(), window, cx);
                    input.focus(window, cx);
                });
                cx.notify();
            }
        }
    }

    pub(super) fn favorites_view(
        &self,
        host: &SshHost,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let favorites = self.favorites_for(host);
        let destination = self.wake_destination(host);
        let usable = host.config_error.is_none();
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
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Preferiti di questo PC"),
            );

        if favorites.is_empty() {
            card = card.child(
                div()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child("Salva una cartella dal Browser file o aggiungi un comando qui."),
            );
        }
        for (index, favorite) in favorites.iter().enumerate() {
            let (title, subtitle, action_label) = match favorite {
                Favorite::Folder { path } => ("Cartella SFTP".to_string(), path.clone(), "Apri"),
                Favorite::Command { name, command } => (name.clone(), command.clone(), "Prepara"),
            };
            let open = favorite.clone();
            let remove = favorite.clone();
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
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
                                    .truncate()
                                    .font_family(MONO_FONT)
                                    .child(subtitle),
                            ),
                    )
                    .child(
                        div()
                            .id(("favorite-open", index))
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(ACCENT))
                            .text_color(rgb(BG))
                            .hover(|style| style.bg(rgb(ACCENT_HOVER)))
                            .cursor_pointer()
                            .text_xs()
                            .child(action_label)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                app.use_favorite(&open, window, cx)
                            })),
                    )
                    .child(self.action_button(
                        ("favorite-remove", index),
                        "Rimuovi",
                        usable,
                        move |app, cx| {
                            app.remove_favorite(&remove, cx);
                        },
                        cx,
                    )),
            );
        }

        if self.favorite_form_open {
            let can_save = usable
                && !self.favorite_name_input.read(cx).value().trim().is_empty()
                && !self
                    .favorite_command_input
                    .read(cx)
                    .value()
                    .trim()
                    .is_empty();
            card = card
                .child(Input::new(&self.favorite_name_input))
                .child(Input::new(&self.favorite_command_input).font_family(MONO_FONT))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(self.action_button(
                            "favorite-save",
                            "Salva comando",
                            can_save,
                            |app, cx| app.save_favorite_command(cx),
                            cx,
                        ))
                        .child(self.action_button(
                            "favorite-cancel",
                            "Annulla",
                            true,
                            |app, cx| {
                                app.favorite_form_open = false;
                                cx.notify();
                            },
                            cx,
                        )),
                );
        } else if usable {
            card = card.child(
                div()
                    .id("new-favorite")
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(rgb(ACCENT))
                    .text_color(rgb(BG))
                    .hover(|style| style.bg(rgb(ACCENT_HOVER)))
                    .cursor_pointer()
                    .text_sm()
                    .child("Aggiungi comando")
                    .on_click(cx.listener(|app, _, window, cx| {
                        app.favorite_name_input.update(cx, |input, cx| {
                            input.set_value("", window, cx);
                            input.focus(window, cx);
                        });
                        app.favorite_command_input
                            .update(cx, |input, cx| input.set_value("", window, cx));
                        app.favorite_form_open = true;
                        cx.notify();
                    })),
            );
        }

        if host.is_direct() {
            card = card
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Scheda dopo il risveglio"),
                )
                .child(
                    div().flex().flex_wrap().gap_2().children(
                        [
                            (WakeDestination::Overview, "Panoramica"),
                            (WakeDestination::Files, "Browser file"),
                            (WakeDestination::Terminal, "Terminale"),
                            (WakeDestination::Metrics, "Metriche"),
                        ]
                        .into_iter()
                        .enumerate()
                        .map(|(index, (choice, label))| {
                            div()
                                .id(("wake-destination", index))
                                .px_3()
                                .py_1()
                                .rounded_md()
                                .bg(if choice == destination {
                                    rgba(ACCENT_TINT)
                                } else {
                                    rgb(PANEL_HOVER)
                                })
                                .text_color(rgb(if choice == destination { ACCENT } else { TEXT }))
                                .text_xs()
                                .cursor_pointer()
                                .child(label)
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    app.set_wake_destination(choice, cx);
                                }))
                        }),
                    ),
                );
        }
        if let Some(notice) = &self.notice {
            card = card.child(div().text_xs().text_color(rgb(MUTED)).child(notice.clone()));
        }
        card
    }
}
