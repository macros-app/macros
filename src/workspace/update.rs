//! The title-bar update pill: its click-driven state machine and rendering.

use super::*;

/// The lifecycle of the title-bar update pill, advanced by the user's clicks.
/// The launch-time check only ever sets [`UpdatePhase::Available`] — nothing is
/// downloaded until the user asks for it.
#[derive(Clone)]
pub(super) enum UpdatePhase {
    /// A newer release exists. Click to start downloading it.
    Available,
    /// The artifact is downloading; `percent` is 0–100.
    Downloading { percent: u8 },
    /// The new build is installed (or, on Windows, staged to install on exit).
    /// Click to relaunch into it.
    Ready,
}

/// The state behind the title-bar update pill: the resolved release plus the
/// phase its click cycles through.
#[derive(Clone)]
pub(super) struct UpdateStatus {
    /// The newer release found by the check, carrying the download URLs.
    available: crate::update::UpdateAvailable,
    phase: UpdatePhase,
}

impl Workspace {
    /// Update lifecycle, spawned once at startup: on macOS, offer to relocate a
    /// bundle stuck on a read-only volume (a mounted DMG or a Gatekeeper-
    /// translocated download can't self-update); otherwise run a once-a-day
    /// check against macros.dev and surface a newer release as a title-bar
    /// pill. All network/IO happens on the background executor; the modal
    /// prompts run on the main thread between awaits. Detached so it never
    /// blocks the startup reveal path.
    pub fn spawn_update_check(window: &mut Window, cx: &mut Context<Self>) {
        use gpui::PromptLevel;
        use std::time::Duration;

        cx.spawn_in(window, async move |workspace, cx| {
            // Let the window reveal before any modal appears.
            cx.background_executor().timer(Duration::from_secs(2)).await;

            // macOS: a bundle on a read-only volume (mounted DMG or
            // Gatekeeper App Translocation) can't self-update. Offer to
            // move it into /Applications and relaunch from there; if the
            // user accepts, we quit and skip the update check this run.
            if crate::update::needs_relocation() {
                let answer = cx
                    .update(|window, cx| {
                        window.prompt(
                            PromptLevel::Warning,
                            "Move Macros to the Applications folder?",
                            Some(
                                "Macros is running from a read-only location (a disk \
                             image or a quarantined download), so automatic updates \
                             can't be installed. Macros can move itself to \
                             Applications and relaunch from there.",
                            ),
                            &["Move to Applications", "Not Now"],
                            cx,
                        )
                    })
                    .ok();
                if let Some(rx) = answer
                    && matches!(rx.await, Ok(0))
                {
                    let moved = cx
                        .background_executor()
                        .spawn(async { crate::update::relocate() })
                        .await;
                    match moved {
                        Ok(()) => {
                            // Quit through the normal path (unsaved-buffer prompt
                            // + every window's kill-emacs-hook). The reopen helper
                            // waits for this process to exit, so a cancelled
                            // prompt just defers the relaunch to the next quit.
                            workspace
                                .update(cx, |ws, cx| {
                                    ws.confirm_quit(cx);
                                })
                                .ok();
                        }
                        Err(err) => {
                            cx.update(|window, cx| {
                                window.prompt(
                                    PromptLevel::Critical,
                                    "Couldn't move Macros to Applications",
                                    Some(&format!(
                                        "{err}\n\nYou can move Macros.app there yourself \
                                     with Finder."
                                    )),
                                    &["OK"],
                                    cx,
                                )
                            })
                            .ok();
                        }
                    }
                }
                return;
            }

            // macOS `.app` bundles: auto-link `/usr/local/bin/macros` silently
            // when writable, or offer a one-time prompt when admin privileges
            // are required (no-op on dev builds, Linux, and Windows).
            let startup_cli = cx
                .background_executor()
                .spawn(async { crate::cli_install::check_startup_cli_install() })
                .await;
            match startup_cli {
                crate::cli_install::StartupCliAction::AutoInstalled(outcome) => {
                    workspace
                        .update(cx, |ws, cx| ws.log_message(outcome.message(), cx))
                        .ok();
                }
                crate::cli_install::StartupCliAction::PromptForInstall => {
                    cx.background_executor()
                        .spawn(async { crate::cli_install::mark_startup_cli_prompted() })
                        .await;
                    let answer = cx
                        .update(|window, cx| {
                            window.prompt(
                                PromptLevel::Info,
                                "Install the 'macros' command-line tool?",
                                Some(
                                    "Macros can link /usr/local/bin/macros so you can open \
                                     files and tab groups from your terminal (for example, \
                                     'macros file.rs'). You can also install or remove it \
                                     anytime from the Macros menu.",
                                ),
                                &["Install 'macros'", "Not Now"],
                                cx,
                            )
                        })
                        .ok();
                    if let Some(rx) = answer
                        && matches!(rx.await, Ok(0))
                    {
                        let installed = cx
                            .background_executor()
                            .spawn(async { crate::cli_install::install_cli() })
                            .await;
                        match installed {
                            Ok(outcome) => {
                                workspace
                                    .update(cx, |ws, cx| ws.log_message(outcome.message(), cx))
                                    .ok();
                            }
                            Err(err) => {
                                workspace.update(cx, |ws, cx| ws.log_message(err, cx)).ok();
                            }
                        }
                    }
                }
                crate::cli_install::StartupCliAction::Done => {}
            }

            // Once-a-day update check, honoring the `auto-update`
            // option (default on; `(set-auto-update #f)` turns it
            // off). Silent on network error so a flaky connection
            // never nags the user at launch.
            let auto_update = cx
                .update(|_, cx| cx.global::<crate::settings::Settings>().auto_update())
                .unwrap_or(true);
            if !auto_update {
                return;
            }
            // Skip silently when the once-a-day gate hasn't elapsed —
            // only announce a check in `*Messages*` when we actually
            // hit the network this launch.
            if !crate::update::due_for_check() {
                return;
            }
            workspace
                .update(cx, |ws, cx| ws.log_message("Checking for updates…", cx))
                .ok();
            let found = cx
                .background_executor()
                .spawn(async { crate::update::check_gated() })
                .await;
            let available = match found {
                Ok(Some(available)) => available,
                // Already current: report it, then stop. Errors stay
                // quiet so a flaky connection never nags at launch.
                Ok(None) => {
                    workspace
                        .update(cx, |ws, cx| {
                            ws.log_message(
                                format!(
                                    "Macros is up to date (v{}).",
                                    crate::update::current_version()
                                ),
                                cx,
                            )
                        })
                        .ok();
                    return;
                }
                Err(_) => return,
            };

            // Don't download anything yet — just surface the update
            // as a pill on the right of the title bar. The user clicks
            // it to download (with a live progress ticker) and then to
            // restart; that flow lives in `Workspace`.
            workspace
                .update(cx, |ws, cx| {
                    ws.log_message(format!("Macros {} is available.", available.version), cx);
                    ws.show_update_available(available, cx);
                })
                .ok();
        })
        .detach();
    }

    /// Announce that a newer release is available. Called by the launch-time
    /// check once it resolves an update; nothing is downloaded yet — the pill
    /// starts in [`UpdatePhase::Available`] and the user clicks to download.
    pub fn show_update_available(
        &mut self,
        available: crate::update::UpdateAvailable,
        cx: &mut Context<Self>,
    ) {
        self.update_status = Some(UpdateStatus {
            available,
            phase: UpdatePhase::Available,
        });
        cx.notify();
    }

    /// Run an on-demand update check (`Macros → Check for Updates…`), bypassing
    /// the once-a-day launch gate and reporting the outcome in the echo area.
    pub fn check_for_updates_now(&mut self, cx: &mut Context<Self>) {
        self.log_message("Checking for updates…", cx);
        cx.spawn(async move |workspace, cx| {
            let found = cx
                .background_executor()
                .spawn(async { crate::update::check() })
                .await;
            let _ = workspace.update(cx, |ws, cx| match found {
                Ok(Some(available)) => {
                    ws.log_message(
                        format!(
                            "Macros {} is available — click the update pill in the title bar to install.",
                            available.version
                        ),
                        cx,
                    );
                    ws.show_update_available(available, cx);
                }
                Ok(None) => {
                    ws.log_message(
                        format!("Macros is up to date (v{}).", crate::update::current_version()),
                        cx,
                    );
                }
                Err(err) => {
                    ws.log_message(format!("Update check failed: {err}"), cx);
                }
            });
        })
        .detach();
    }

    /// Advance the pill to a new phase and repaint.
    pub(super) fn set_update_phase(&mut self, phase: UpdatePhase, cx: &mut Context<Self>) {
        if let Some(status) = self.update_status.as_mut() {
            status.phase = phase;
            cx.notify();
        }
    }

    /// Handle a click on the update pill, dispatching on its current phase:
    /// `Available` starts the download,
    /// `Downloading` is inert, and `Ready` relaunches into the staged build.
    pub(super) fn on_update_pill_click(&mut self, cx: &mut Context<Self>) {
        let Some(status) = self.update_status.clone() else {
            return;
        };
        match status.phase {
            UpdatePhase::Available => self.start_update_download(status.available, cx),
            // A download is in flight; ignore clicks until it resolves.
            UpdatePhase::Downloading { .. } => {}
            // Same unsaved-buffer prompt as any other quit; the relaunch helper
            // is only spawned once the quit is confirmed.
            UpdatePhase::Ready => {
                self.editor
                    .update(cx, |editor, cx| editor.confirm_quit_and_relaunch(cx));
            }
        }
    }

    /// Download + install the update in the background, streaming the
    /// percent-complete back to the pill, then flip it to [`UpdatePhase::Ready`]
    /// (or back to `Available` so the user can retry on failure).
    pub(super) fn start_update_download(
        &mut self,
        available: crate::update::UpdateAvailable,
        cx: &mut Context<Self>,
    ) {
        use futures::StreamExt;

        self.set_update_phase(UpdatePhase::Downloading { percent: 0 }, cx);
        self.log_message(format!("Downloading Macros {}…", available.version), cx);

        cx.spawn(async move |this, cx| {
            // The blocking install runs on the background executor and reports
            // progress through an unbounded channel; the sender drops when the
            // install returns, ending the loop below.
            let (tx, mut rx) = futures::channel::mpsc::unbounded::<u8>();
            let install = cx.background_executor().spawn(async move {
                crate::update::install(&available, move |pct| {
                    let _ = tx.unbounded_send(pct);
                })
            });

            while let Some(percent) = rx.next().await {
                this.update(cx, |ws, cx| {
                    ws.set_update_phase(UpdatePhase::Downloading { percent }, cx)
                })
                .ok();
            }

            let outcome = install.await;
            this.update(cx, |ws, cx| match outcome {
                Ok(crate::update::InstallOutcome::Staged) => {
                    ws.log_message("Update downloaded — restart Macros to finish.", cx);
                    ws.set_update_phase(UpdatePhase::Ready, cx);
                }
                // A build the updater can't verify or own (unsigned dev build,
                // a binary not from our package): the download page was opened
                // instead of auto-installing.
                Ok(crate::update::InstallOutcome::OpenedDownloadPage) => {
                    ws.log_message(
                        "This build can't update itself — opened the download page instead.",
                        cx,
                    );
                    ws.set_update_phase(UpdatePhase::Available, cx);
                }
                Err(err) => {
                    ws.log_message(format!("Update download failed: {err}"), cx);
                    ws.set_update_phase(UpdatePhase::Available, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// The update pill that sits on the right of the title bar. `None` when no
    /// update has been found. Its label and interactivity track the phase:
    /// available (click to download), downloading (a live percent ticker, inert),
    /// and ready (click to restart). The download/restart click is wired to
    /// [`on_update_pill_click`]; a trailing `✕` dismisses the pill for this run
    /// (the launch check resurfaces it on the next start while the update is
    /// still pending).
    pub(super) fn render_update_pill(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let status = self.update_status.clone()?;
        let theme = cx.global::<Theme>();
        let foreground = theme.foreground();
        let dim = theme.color("dim", foreground);
        let accent = theme.color("minibuffer-prompt", foreground);
        let panel_bg = theme.title_bar_pill_bg();
        let pill_border = theme.title_bar_pill_border();

        // The label, plus whether a click does anything in this phase.
        let (label, interactive): (SharedString, bool) = match &status.phase {
            UpdatePhase::Available => ("Update available — click to download".into(), true),
            UpdatePhase::Downloading { percent } => {
                (format!("Downloading… {percent}%").into(), false)
            }
            UpdatePhase::Ready => ("Restart to update".into(), true),
        };
        // Ready stands out (accent border); downloading is muted.
        let border = if matches!(status.phase, UpdatePhase::Ready) {
            accent
        } else {
            pill_border
        };

        // The label is its own click target (download / restart) so the trailing
        // ✕ can dismiss independently of it.
        let mut label_el = div().child(label);
        if interactive {
            label_el = label_el
                .cursor(gpui::CursorStyle::PointingHand)
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _ev, _window, cx| {
                        this.on_update_pill_click(cx);
                        cx.stop_propagation();
                    }),
                );
        }

        // The dismiss ✕: hides the pill for this run. The launch check resurfaces
        // it next time the app starts and finds the update still pending.
        let close = div()
            .pl_1()
            .cursor(gpui::CursorStyle::PointingHand)
            .text_color(dim)
            .child(SharedString::from("✕"))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _ev, _window, cx| {
                    this.update_status = None;
                    cx.notify();
                    cx.stop_propagation();
                }),
            );

        let dark = panel_bg.lightness < 0.5;
        let mut top = panel_bg;
        let mut bottom = panel_bg;
        if dark {
            top.lightness = (panel_bg.lightness + 0.025).min(1.0);
            bottom.lightness = (panel_bg.lightness - 0.015).max(0.0);
        } else {
            top.lightness = (panel_bg.lightness + 0.03).min(1.0);
            bottom.lightness = (panel_bg.lightness - 0.025).max(0.0);
        }
        let pill_fill = gpui::linear_gradient(
            180.,
            gpui::linear_color_stop(top, 0.),
            gpui::linear_color_stop(bottom, 1.),
        );
        let shadows = if dark {
            vec![
                gpui::BoxShadow::new(px(0.), px(1.), gpui::black().opacity(0.35))
                    .blur_radius(px(3.)),
                gpui::BoxShadow::new(px(0.), px(0.), gpui::white().opacity(0.13))
                    .blur_radius(px(7.))
                    .inset(),
                gpui::BoxShadow::new(px(0.), px(1.), gpui::white().opacity(0.11))
                    .blur_radius(px(1.))
                    .inset(),
            ]
        } else {
            vec![
                gpui::BoxShadow::new(px(0.), px(1.), gpui::black().opacity(0.08))
                    .blur_radius(px(3.)),
                gpui::BoxShadow::new(px(0.), px(0.), gpui::white().opacity(0.75))
                    .blur_radius(px(6.))
                    .inset(),
                gpui::BoxShadow::new(px(0.), px(1.), gpui::white().opacity(0.9))
                    .blur_radius(px(1.))
                    .inset(),
            ]
        };
        let pill = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .h(px(28.))
            .px(px(10.))
            .bg(pill_fill)
            .border_1()
            .border_color(border)
            .shadow(shadows)
            .rounded(px(8.))
            .rounded_smoothing_ios()
            .text_size(px(12.))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(if interactive { foreground } else { dim })
            .child(label_el)
            .child(close);

        // Sits at the right end of the title bar's flex row, vertically
        // centered. `occlude` blocks the drag hitbox behind it so clicking the
        // pill never starts a window drag.
        Some(
            div()
                .occlude()
                .flex_none()
                .h_full()
                .flex()
                .items_center()
                .child(pill)
                .into_any_element(),
        )
    }
}
