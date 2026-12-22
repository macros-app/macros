//! In-window application menu bar for Windows and Linux.
//!
//! macOS renders `cx.set_menus(app_menus())` in the OS top menu bar; Windows
//! and Linux store those same [`OwnedMenu`](gpui::OwnedMenu)s in GPUI and
//! surface them via `cx.get_menus()`. This module renders them inside the
//! workspace title bar so every native menu item is available across all three
//! platforms from a single definition.

use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, OwnedMenu, OwnedMenuItem, ParentElement,
    SharedString, Styled, div, px,
};

use super::*;

impl Workspace {
    /// Whether the workspace renders an in-window menu bar inside the title bar
    /// (always on Windows and Linux; macOS uses the OS global menu bar).
    pub(super) fn shows_in_window_menubar() -> bool {
        !cfg!(target_os = "macos")
    }

    /// Close any open in-window app menu.
    pub(super) fn close_app_menu(&mut self, cx: &mut Context<Self>) {
        if self.open_app_menu.take().is_some() {
            cx.notify();
        }
    }

    /// Toggle top-level menu `index` (closing any open title-bar dropdown).
    pub(super) fn toggle_app_menu(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.open_app_menu == Some(index) {
            self.open_app_menu = None;
        } else {
            self.open_app_menu = Some(index);
            self.editor
                .update(cx, |editor, cx| editor.titlebar_dropdown_close(cx));
        }
        cx.notify();
    }

    /// Switch to top-level menu `index` on hover while a menu is already open.
    pub(super) fn hover_app_menu(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.open_app_menu.is_some() && self.open_app_menu != Some(index) {
            self.open_app_menu = Some(index);
            cx.notify();
        }
    }

    /// Transparent full-window backdrop behind an open in-window app menu.
    pub(super) fn render_app_menubar_backdrop(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .occlude()
            .absolute()
            .inset_0()
            .on_scroll_wheel(|_ev, _window, cx| cx.stop_propagation())
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _ev, _window, cx| {
                    this.close_app_menu(cx);
                    cx.stop_propagation();
                }),
            )
            .into_any_element()
    }

    /// Render the horizontal in-window menu bar (`Macros  File  Edit  View  Window  Help`)
    /// from GPUI's registered `OwnedMenu`s.
    pub(super) fn render_app_menubar(
        &self,
        menus: &[OwnedMenu],
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.global::<Theme>();
        let fg = theme.foreground();
        let resting_fg = fg.opacity(0.82);
        let mut hover_bg = colors.dim;
        hover_bg.alpha = 0.16;

        let mut row = div().flex().flex_row().items_center().gap(px(2.)).h_full();

        for (index, menu) in menus.iter().enumerate() {
            if menu.disabled {
                continue;
            }
            let is_open = self.open_app_menu == Some(index);
            let mut trigger = div()
                .id(("app-menubar-item", index))
                .px(px(8.))
                .h(px(26.))
                .rounded(px(5.))
                .flex()
                .items_center()
                .text_size(px(12.5))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(if is_open { fg } else { resting_fg })
                .cursor(gpui::CursorStyle::PointingHand)
                .hover(move |s| s.bg(hover_bg).text_color(fg))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _ev, _window, cx| {
                        this.toggle_app_menu(index, cx);
                        cx.stop_propagation();
                    }),
                )
                .on_mouse_move(cx.listener(move |this, _ev, _window, cx| {
                    this.hover_app_menu(index, cx);
                }))
                .child(menu.name.clone());
            if is_open {
                trigger = trigger.bg(hover_bg);
            }

            let mut slot = div()
                .relative()
                .h_full()
                .flex()
                .items_center()
                .child(trigger);
            if is_open {
                slot = slot.child(self.render_app_menu_popup(menu, colors, cx));
            }
            row = row.child(slot);
        }

        row.into_any_element()
    }

    fn render_app_menu_popup(
        &self,
        menu: &OwnedMenu,
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.global::<Theme>();
        let fg = theme.foreground();
        let mut hairline = colors.dim;
        hairline.alpha *= 0.4;
        let mut hover_bg = colors.dim;
        hover_bg.alpha = 0.16;

        let glass = cx.global::<crate::settings::Settings>().liquid_glass();
        let dark = crate::glass::is_dark(colors.mode_line_bg);
        let mut panel = div()
            .flex()
            .flex_col()
            .py_1()
            .min_w(px(210.))
            .whitespace_nowrap()
            .overflow_hidden()
            .text_size(px(12.))
            .text_color(fg)
            .on_scroll_wheel(|_ev, _window, cx| cx.stop_propagation());
        if glass {
            panel = panel
                .backdrop_blur(crate::glass::OVERLAY_BLUR)
                .bg(crate::glass::floating_fill(colors.mode_line_bg, true))
                .border_1()
                .border_color(crate::glass::floating_border(dark, hairline, true))
                .rounded(px(11.))
                .rounded_smoothing_ios()
                .shadow(crate::glass::floating_shadows(dark));
        } else {
            panel = panel
                .bg(colors.mode_line_bg)
                .border_1()
                .border_color(hairline)
                .rounded_lg()
                .shadow_md();
        }

        for (item_idx, item) in menu.items.iter().enumerate() {
            match item {
                OwnedMenuItem::Separator => {
                    panel = panel.child(div().my(px(3.)).mx(px(6.)).h(px(1.)).bg(hairline));
                }
                OwnedMenuItem::SystemMenu(_) => {}
                OwnedMenuItem::Submenu(sub) => {
                    // Render nested submenu items inline under a dim heading so
                    // nothing is unreachable in the flat popup.
                    panel = panel.child(
                        div()
                            .px(px(10.))
                            .pt(px(4.))
                            .pb(px(2.))
                            .text_size(px(10.5))
                            .text_color(colors.dim)
                            .child(sub.name.clone()),
                    );
                }
                OwnedMenuItem::Action {
                    name,
                    action,
                    checked,
                    disabled,
                    ..
                } => {
                    let action_box = action.boxed_clone();
                    let label = name.clone();
                    let is_disabled = *disabled;
                    let mut row = div()
                        .id(("app-menu-action", item_idx))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_4()
                        .mx_1()
                        .px(px(8.))
                        .h(px(24.))
                        .rounded_md()
                        .text_color(if is_disabled { colors.dim } else { fg })
                        .child(label);
                    if *checked {
                        row = row.child(
                            div()
                                .text_color(colors.prompt_color)
                                .text_size(px(11.))
                                .child(SharedString::from("✓")),
                        );
                    }
                    if !is_disabled {
                        row = row
                            .cursor(gpui::CursorStyle::PointingHand)
                            .hover(move |s| s.bg(hover_bg))
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(move |this, _ev, window, cx| {
                                    this.close_app_menu(cx);
                                    let act = action_box.boxed_clone();
                                    // Defer dispatch until after this mouse listener unwinds
                                    // so no Workspace window handle is borrowed on the stack.
                                    window.defer(cx, move |window, cx| {
                                        window.dispatch_action(act, cx);
                                    });
                                    cx.stop_propagation();
                                }),
                            );
                    }
                    panel = panel.child(row);
                }
            }
        }

        gpui::deferred(
            div()
                .occlude()
                .absolute()
                .top(TITLE_BAR_HEIGHT - px(2.))
                .left_0()
                .child(panel),
        )
        .priority(2)
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn app_menubar_toggles_switches_on_hover_and_closes(cx: &mut gpui::TestAppContext) {
        crate::editor::test_context(cx);
        let editor = cx.new(Editor::new);
        let ws = cx.new(|cx| Workspace::new(editor, cx));

        ws.update(cx, |ws, cx| {
            assert_eq!(ws.open_app_menu, None);

            // Hovering while closed does not open a menu.
            ws.hover_app_menu(1, cx);
            assert_eq!(ws.open_app_menu, None);

            // Clicking opens menu 0; hovering switches to menu 2.
            ws.toggle_app_menu(0, cx);
            assert_eq!(ws.open_app_menu, Some(0));
            ws.hover_app_menu(2, cx);
            assert_eq!(ws.open_app_menu, Some(2));

            // Clicking the active menu toggles it closed.
            ws.toggle_app_menu(2, cx);
            assert_eq!(ws.open_app_menu, None);

            // Closing explicitly clears an open menu.
            ws.toggle_app_menu(1, cx);
            ws.close_app_menu(cx);
            assert_eq!(ws.open_app_menu, None);
        });
    }
}
