use super::history::{ComparisonScale, Sample};
use super::*;

const HOST_COLUMN: f32 = 180.0;
const AXIS_COLUMN: f32 = 48.0;
const PLOT_HEIGHT: f32 = 72.0;
const PLOT_BLUE: u32 = 0x75a8ff;

impl SshDashApp {
    pub(super) fn comparison_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let scale = ComparisonScale::new(
            self.scan_cycle,
            self.states.iter().map(|state| &state.history),
        );
        let content = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(self.tab_navigation(cx))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Confronto PC"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(format!("Latenza TCP · scala comune 0–{} ms", scale.max_ms)),
                    ),
            );
        let content = if self.hosts.is_empty() {
            content.child(div().py_4().text_sm().text_color(rgb(MUTED)).child(
                if self.hosts_loading {
                    "Caricamento dei PC…"
                } else {
                    "Aggiungi un PC da Panoramica → Scopri host."
                },
            ))
        } else {
            content
                .children(self.hosts.iter().zip(&self.states).enumerate().map(
                    |(index, (host, state))| self.comparison_row(index, host, state, scale, cx),
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child("Ultimi 60 cicli · dal meno recente al più recente"),
                        )
                        .child(outcome_legend()),
                )
        };
        div()
            .flex_1()
            .h_full()
            .overflow_y_scrollbar()
            .id("host-comparison")
            .p_4()
            .child(content)
    }

    fn comparison_row(
        &self,
        index: usize,
        host: &SshHost,
        state: &HostState,
        scale: ComparisonScale,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let samples = scale.row(&state.history);
        let (online, checked) = samples
            .iter()
            .flatten()
            .fold((0, 0), |(online, total), sample| {
                (online + usize::from(sample.status.is_online()), total + 1)
            });
        let result = if checked == 0 {
            "In attesa".to_string()
        } else {
            format!("{:.0}% riusciti", 100.0 * online as f64 / checked as f64)
        };
        let latency = state
            .result
            .latency_ms
            .filter(|_| state.result.status.is_online())
            .map(|ms| format!("{ms} ms"))
            .unwrap_or_else(|| "—".into());

        let selected = self.selected == index;
        div()
            .id(("comparison-host", index))
            .flex()
            .items_center()
            .gap_3()
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(rgb(if selected { 0x4272b6 } else { BORDER }))
            .bg(rgb(if selected { PANEL_SELECTED } else { PANEL }))
            .hover(|style| style.bg(rgb(PANEL_HOVER)))
            .cursor_pointer()
            .on_click(cx.listener(move |app, _, _, cx| {
                if app.selected != index {
                    app.auto_selected = true;
                    app.select_host(index);
                    cx.notify();
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .w(px(HOST_COLUMN))
                    .flex_shrink_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .size(px(7.0))
                                    .rounded_full()
                                    .flex_shrink_0()
                                    .bg(status_color(state.result.status)),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(self.host_display(&host.alias)),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .truncate()
                            .child(state.result.status.label()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap_2()
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(latency),
                            )
                            .child(div().text_xs().text_color(rgb(MUTED)).child(result)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .justify_between()
                                    .h(px(PLOT_HEIGHT))
                                    .w(px(AXIS_COLUMN))
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(rgb(MUTED))
                                    .child(format!("{} ms", scale.max_ms))
                                    .child("0 ms"),
                            )
                            .child(latency_plot(samples.clone(), scale.max_ms)),
                    )
                    .child(
                        div()
                            .ml(px(AXIS_COLUMN + 8.0))
                            .h(px(6.0))
                            .flex()
                            .gap(px(2.0))
                            .children(samples.iter().map(|sample| {
                                div().h_full().flex_1().min_w_0().rounded_sm().bg(sample
                                    .map(|sample| status_color(sample.status))
                                    .unwrap_or_else(|| rgb(BORDER)))
                            })),
                    ),
            )
    }
}

fn latency_plot(samples: Vec<Option<Sample>>, max_ms: u128) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let origin = bounds.origin;
            let grid_step = bounds.size.height / 2.0;
            for step in [0.0, 1.0, 2.0] {
                let y = origin.y + (grid_step - px(0.5)) * step;
                window.paint_quad(fill(
                    Bounds {
                        origin: point(origin.x, y),
                        size: size(bounds.size.width, px(1.0)),
                    },
                    rgb(BORDER),
                ));
            }
            if samples.is_empty() {
                return;
            }

            let width = bounds.size.width / samples.len() as f32;
            let height = bounds.size.height - px(4.0);
            let mut path = PathBuilder::stroke(px(1.5));
            let mut previous = false;
            for (index, sample) in samples.iter().enumerate() {
                let Some(ms) = sample.and_then(|sample| sample.latency_ms) else {
                    previous = false;
                    continue;
                };
                let ratio = ms as f32 / max_ms as f32;
                let x = origin.x + width * (index as f32 + 0.5);
                let y = origin.y + px(2.0) + height * (1.0 - ratio);
                let current = point(x, y);
                if previous {
                    path.line_to(current);
                } else {
                    path.move_to(current);
                }
                let next_is_gap = samples
                    .get(index + 1)
                    .copied()
                    .flatten()
                    .and_then(|sample| sample.latency_ms)
                    .is_none();
                if !previous && next_is_gap {
                    window.paint_quad(fill(
                        Bounds {
                            origin: point(x - px(1.5), y - px(1.5)),
                            size: size(px(3.0), px(3.0)),
                        },
                        rgb(PLOT_BLUE),
                    ));
                }
                previous = true;
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, rgb(PLOT_BLUE));
            }
        },
    )
    .h(px(PLOT_HEIGHT))
    .flex_1()
    .min_w_0()
}

fn outcome_legend() -> impl IntoElement {
    div().flex().flex_wrap().gap_3().children(
        [
            ("Riuscito", GREEN),
            ("Errore SSH", YELLOW),
            ("Non raggiungibile", RED),
            ("Senza dati", BORDER),
        ]
        .into_iter()
        .map(|(label, color)| {
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(div().size(px(7.0)).rounded_sm().bg(rgb(color)))
                .child(div().text_xs().text_color(rgb(MUTED)).child(label))
        }),
    )
}
