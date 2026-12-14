use crate::updater::{self, Status};

use super::*;

impl SshDashApp {
    pub(super) fn start_update_checks(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let executor = cx.background_executor().clone();
            executor.timer(Duration::from_secs(3)).await;
            loop {
                if this
                    .update(cx, |app, cx| app.check_updates(false, cx))
                    .is_err()
                {
                    break;
                }
                executor.timer(Duration::from_secs(30 * 60)).await;
            }
        })
        .detach();
    }

    fn check_updates(&mut self, manual: bool, cx: &mut Context<Self>) {
        match self.update {
            Status::Checking | Status::Available(_) | Status::Installing => return,
            Status::Failed(_) if !manual => return,
            _ => {}
        }
        self.update = Status::Checking;
        cx.notify();
        let check = cx.background_executor().spawn(async { updater::check() });
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let result = check.await;
            let _ = this.update(cx, |app, cx| {
                app.update = match result {
                    Ok(Some(update)) => Status::Available(update),
                    Ok(None) if manual => Status::Current,
                    Ok(None) => Status::Idle,
                    Err(error) if manual => {
                        Status::Failed(format!("Verifica aggiornamenti fallita. {error}"))
                    }
                    Err(error) => {
                        log::warn!("Verifica aggiornamenti SSH Dash: {error}");
                        Status::Idle
                    }
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn install_update(&mut self, cx: &mut Context<Self>) {
        let Status::Available(update) = &self.update else {
            return;
        };
        let update = update.clone();
        self.update = Status::Installing;
        cx.notify();
        let install = cx
            .background_executor()
            .spawn(async move { updater::install_on_exit(&update) });
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let result = install.await;
            let _ = this.update(cx, |app, cx| match result {
                Ok(()) => cx.quit(),
                Err(error) => {
                    app.update = Status::Failed(format!("Aggiornamento non applicato. {error}"));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn update_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        if let Status::Available(update) = &self.update {
            return self.primary_action_button(
                "install-update",
                format!("⬇ Aggiorna v{}", update.version),
                true,
                |app, cx| app.install_update(cx),
                cx,
            );
        }
        let (label, enabled) = match self.update {
            Status::Checking => ("Verifica in corso…", false),
            Status::Installing => ("Download aggiornamento…", false),
            _ => ("Verifica aggiornamenti", true),
        };
        self.action_button(
            "check-updates",
            label,
            enabled,
            |app, cx| app.check_updates(true, cx),
            cx,
        )
    }

    pub(super) fn update_status(&self) -> Option<Div> {
        let (message, color) = match &self.update {
            Status::Available(update) => {
                (format!("SSH Dash {} disponibile", update.version), ACCENT)
            }
            Status::Current => (format!("SSH Dash {} è aggiornato", updater::CURRENT), MUTED),
            Status::Failed(error) => (error.clone(), ERROR_TEXT),
            _ => return None,
        };
        Some(
            div()
                .px_4()
                .py_2()
                .bg(rgb(PANEL))
                .text_xs()
                .text_color(rgb(color))
                .child(message),
        )
    }
}
