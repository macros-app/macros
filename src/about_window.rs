//! Native standalone "About Macros" OS window (`Macros → About Macros`).

use gpui::{
    App, Bounds, ColorExt, Context, FocusHandle, Global, KeyDownEvent, SharedString, Window,
    WindowBounds, WindowHandle, WindowOptions, div, prelude::*, px, size,
};

use crate::theme::Theme;
use crate::workspace::{Workspace, caption_buttons};

#[derive(Default)]
struct AboutWindowSlot {
    handle: Option<WindowHandle<AboutWindow>>,
}

impl Global for AboutWindowSlot {}

/// Schedule opening (or focusing) the native About window on the next turn.
pub fn open_about_window_async(cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.update(open_about_window);
    })
    .detach();
}

/// Open the singleton "About Macros" window, or bring it forward if open.
pub fn open_about_window(cx: &mut App) {
    if let Some(handle) = cx
        .try_global::<AboutWindowSlot>()
        .and_then(|slot| slot.handle)
        && handle
            .update(cx, |_view, window, cx| {
                window.activate();
                cx.notify();
            })
            .is_ok()
    {
        cx.activate(true);
        return;
    }

    let bounds = Bounds::centered(None, size(px(400.0), px(350.0)), cx);
    let initial_backdrop = cx
        .try_global::<crate::settings::Settings>()
        .map(|s| crate::glass::uses_window_backdrop(s.liquid_glass(), s.title_bar_opacity()))
        .unwrap_or(true);
    let mut window_options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(gpui::TitlebarOptions {
            title: Some("About Macros".into()),
            appears_transparent: true,
            traffic_light_position: Some(gpui::point(px(14.), px(14.))),
        }),
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        app_id: Some("macros".into()),
        focus: true,
        show: true,
        ..Default::default()
    };
    crate::glass::configure_window_options(&mut window_options, initial_backdrop);
    let Ok(handle) = cx.open_window(window_options, |_window, cx| cx.new(AboutWindow::new)) else {
        return;
    };

    cx.set_global(AboutWindowSlot {
        handle: Some(handle),
    });
    let _ = handle.update(cx, |view, window, cx| {
        window.focus(&view.focus_handle, cx);
        window.activate();
    });
    cx.activate(true);
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum AboutUpdateState {
    Idle,
    Checking,
    UpToDate,
    Available(String),
    Error(String),
}

pub struct AboutWindow {
    focus_handle: FocusHandle,
    update_state: AboutUpdateState,
    window_activation_observer: Option<gpui::Subscription>,
    window_appearance_observer: Option<gpui::Subscription>,
    last_glass: Option<(bool, bool)>,
}

impl AboutWindow {
    fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            update_state: AboutUpdateState::Idle,
            window_activation_observer: None,
            window_appearance_observer: None,
            last_glass: None,
        }
    }

    fn check_updates(&mut self, cx: &mut Context<Self>) {
        if matches!(self.update_state, AboutUpdateState::Checking) {
            return;
        }
        self.update_state = AboutUpdateState::Checking;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async { crate::update::check() })
                .await;
            let _ = this.update(cx, |view, cx| match result {
                Ok(Some(available)) => {
                    let version = available.version.clone();
                    view.update_state = AboutUpdateState::Available(version);
                    // Surface the downloadable update pill on open workspace windows.
                    for win in cx.windows() {
                        if let Some(ws) = win.downcast::<Workspace>() {
                            let avail = available.clone();
                            let _ = ws.update(cx, |workspace, _window, cx| {
                                workspace.show_update_available(avail, cx);
                            });
                        }
                    }
                    cx.notify();
                }
                Ok(None) => {
                    view.update_state = AboutUpdateState::UpToDate;
                    cx.notify();
                }
                Err(err) => {
                    view.update_state = AboutUpdateState::Error(err);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn open_licenses(cx: &mut App) {
        if let Some(ws) = cx
            .windows()
            .into_iter()
            .find_map(|w| w.downcast::<Workspace>())
        {
            let _ = ws.update(cx, |workspace, window, cx| {
                workspace
                    .editor()
                    .update(cx, |editor, cx| editor.run_scheme_command("licenses", cx));
                window.activate();
            });
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = &event.keystroke.modifiers;
        if key == "escape" || (key == "w" && (mods.platform || mods.control)) {
            window.remove_window();
            cx.stop_propagation();
        }
    }
}

impl Render for AboutWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.window_activation_observer.is_none() {
            self.window_activation_observer =
                Some(cx.observe_window_activation(window, |_, _, cx| cx.notify()));
        }
        if self.window_appearance_observer.is_none() {
            self.window_appearance_observer =
                Some(cx.observe_window_appearance(window, |this, _window, cx| {
                    this.last_glass = None;
                    cx.notify();
                }));
        }
        let (glass, title_bar_opacity) = cx
            .try_global::<crate::settings::Settings>()
            .map(|s| (s.liquid_glass(), s.title_bar_opacity()))
            .unwrap_or((true, None));
        let uses_backdrop = crate::glass::uses_window_backdrop(glass, title_bar_opacity);
        let theme = cx.global::<Theme>();
        let bg = theme.title_bar_bg_for_active(window.is_window_active());
        let dark = crate::glass::is_dark(theme.title_bar_bg());
        if self.last_glass != Some((uses_backdrop, dark)) {
            crate::glass::apply_window_background(window, uses_backdrop, dark);
            self.last_glass = Some((uses_backdrop, dark));
        }
        let frame_fill = crate::glass::frame_fill(bg, glass, title_bar_opacity);
        let card_bg = crate::glass::buffer_card_bg(theme.background(), glass);
        let fg = theme.foreground();
        let dim = theme.color("dim", fg.opacity(0.65));
        let accent = theme.color("minibuffer-prompt", fg);
        let border = if dark {
            gpui::white().opacity(0.10)
        } else {
            gpui::black().opacity(0.10)
        };
        let btn_bg = if dark {
            gpui::white().opacity(0.08)
        } else {
            gpui::black().opacity(0.06)
        };
        let btn_hover = if dark {
            gpui::white().opacity(0.14)
        } else {
            gpui::black().opacity(0.11)
        };

        let version_label = SharedString::from(format!(
            "Version {} ({})",
            crate::update::current_version(),
            crate::update::platform_key()
        ));

        let status_text: Option<(SharedString, gpui::Hsla)> = match &self.update_state {
            AboutUpdateState::Idle => None,
            AboutUpdateState::Checking => Some(("Checking for updates…".into(), dim)),
            AboutUpdateState::UpToDate => Some(("Macros is up to date.".into(), accent)),
            AboutUpdateState::Available(v) => Some((
                SharedString::from(format!(
                    "Macros {v} is available — click the update pill in the title bar to install."
                )),
                accent,
            )),
            AboutUpdateState::Error(err) => Some((
                SharedString::from(format!("Update check failed: {err}")),
                dim,
            )),
        };

        let mut title_bar = div().w_full().h(px(40.)).flex_none().relative().child(
            div()
                .absolute()
                .inset_0()
                .window_control_area(gpui::WindowControlArea::Drag),
        );
        if cfg!(target_os = "windows") {
            title_bar = title_bar.child(caption_buttons(window, fg, window.is_window_active()));
        } else if !cfg!(target_os = "macos") {
            title_bar = title_bar.child(
                div()
                    .occlude()
                    .absolute()
                    .right_0()
                    .top_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .id("about-close")
                            .w(px(36.))
                            .h_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .hover(move |s| s.bg(crate::theme::rgb(0xc42b1c)))
                            .on_click(|_, window, _| window.remove_window())
                            .child(gpui::svg().path("icons/x.svg").size(px(14.)).text_color(fg)),
                    ),
            );
        }

        let button = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .px(px(12.))
                .py(px(6.))
                .rounded(px(6.))
                .bg(btn_bg)
                .border_1()
                .border_color(border)
                .text_size(px(12.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(fg)
                .cursor(gpui::CursorStyle::PointingHand)
                .hover(move |s| s.bg(btn_hover))
                .child(label)
        };

        let mut body = div()
            .flex_1()
            .mx(px(16.))
            .mb(px(16.))
            .px(px(20.))
            .py(px(18.))
            .rounded(px(10.))
            .bg(card_bg)
            .border_1()
            .border_color(border)
            .flex()
            .flex_col()
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        gpui::svg()
                            .path("brand/logo.svg")
                            .size(px(52.))
                            .text_color(accent),
                    )
                    .child(
                        div()
                            .mt(px(4.))
                            .text_size(px(20.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(fg)
                            .child("Macros"),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(dim)
                            .child(version_label),
                    )
                    .child(
                        div()
                            .mt(px(4.))
                            .text_size(px(12.5))
                            .text_color(fg.opacity(0.85))
                            .child("An Emacs-style GPUI editor scripted in R7RS Scheme"),
                    ),
            );

        if let Some((text, color)) = status_text {
            body = body.child(
                div()
                    .w_full()
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .bg(btn_bg)
                    .text_size(px(11.5))
                    .text_color(color)
                    .text_center()
                    .child(text),
            );
        }

        body = body
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(button("about-check-updates", "Check for Updates").on_click(
                        cx.listener(|this, _, _window, cx| {
                            this.check_updates(cx);
                        }),
                    ))
                    .child(
                        button("about-licenses", "Licenses").on_click(|_, _window, cx| {
                            Self::open_licenses(cx);
                        }),
                    )
                    .child(
                        button("about-website", "macros.dev").on_click(|_, _window, cx| {
                            cx.open_url("https://macros.dev");
                        }),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(dim)
                    .child("Copyright © 2026 Kyle Gwinnup · MIT License"),
            );

        div()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(frame_fill)
            .text_color(fg)
            .child(title_bar)
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn about_window_opens_and_closes(cx: &mut gpui::TestAppContext) {
        crate::editor::test_context(cx);
        cx.update(open_about_window);
        cx.run_until_parked();
        let has_slot = cx.read_global::<AboutWindowSlot, _>(|slot, _| slot.handle.is_some());
        assert!(has_slot);
        // Re-opening focuses the existing singleton rather than spawning another.
        let count_before = cx.update(|cx| cx.windows().len());
        cx.update(open_about_window);
        cx.run_until_parked();
        let count_after = cx.update(|cx| cx.windows().len());
        assert_eq!(count_before, count_after);
    }
}
