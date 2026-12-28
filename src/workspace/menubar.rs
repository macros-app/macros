//! In-window application menus for Windows and Linux.
//!
//! macOS renders `cx.set_menus(app_menus())` in the OS top menu bar; Windows
//! and Linux store those same [`OwnedMenu`](gpui::OwnedMenu)s in GPUI and
//! surface them via `cx.get_menus()`.
//!
//! Two presentations are supported via the `menu-bar-style` option:
//! - **Compact** (default): a single hamburger icon button (`≡`) at the left
//!   edge of the title bar that unfolds a frosted-glass menu with cascading
//!   hover flyouts for top-level menus and nested submenus, plus direct
//!   quick-access actions (Command Palette, Settings, Exit).
//! - **Classic**: a dedicated slim horizontal menu bar directly underneath the
//!   title bar so the tab strip still keeps the full title-bar width.

use gpui::{
    Action, AnyElement, Context, InteractiveElement, IntoElement, OwnedMenu, OwnedMenuItem,
    ParentElement, SharedString, Styled, div, px,
};

use super::*;

/// Height of the optional classic horizontal menu bar strip rendered beneath
/// the title bar when `menu-bar-style` is set to `"classic"`.
pub(super) const CLASSIC_MENUBAR_HEIGHT: gpui::Pixels = px(28.);
/// Fixed height (px) of one clickable action or submenu row in an app menu.
const MENU_ROW_HEIGHT: f32 = 26.0;
/// Total vertical height (px) of one menu separator (`my(3px)` + `1px` rule).
const MENU_SEPARATOR_HEIGHT: f32 = 7.0;

/// Compute the vertical pixel offset of `target_idx` within a menu's items
/// list so a cascading flyout aligns cleanly with its parent row.
fn menu_item_y_offset(items: &[OwnedMenuItem], target_idx: usize) -> f32 {
    let mut y = 0.0f32;
    for item in items.iter().take(target_idx) {
        match item {
            OwnedMenuItem::Separator => y += MENU_SEPARATOR_HEIGHT,
            OwnedMenuItem::SystemMenu(_) => {}
            OwnedMenuItem::Action { .. } | OwnedMenuItem::Submenu(_) => y += MENU_ROW_HEIGHT,
        }
    }
    y
}

/// Compute the vertical pixel offset of enabled top-level menu `target_idx` in
/// the compact hamburger root menu.
fn compact_category_y_offset(menus: &[OwnedMenu], target_idx: usize) -> f32 {
    let visible_before = menus
        .iter()
        .take(target_idx)
        .filter(|m| !m.disabled)
        .count();
    visible_before as f32 * MENU_ROW_HEIGHT
}

impl Workspace {
    /// Whether the workspace renders an in-window menu bar (always on Windows
    /// and Linux; macOS uses the OS global menu bar).
    pub(super) fn shows_in_window_menubar() -> bool {
        !cfg!(target_os = "macos")
    }

    /// Whether any part of the in-window application menu is currently open.
    pub(super) fn has_open_app_menu(&self) -> bool {
        self.compact_menu_open || self.open_app_menu.is_some()
    }

    /// Clear open application menu state without scheduling an extra notify.
    pub(super) fn dismiss_app_menu(&mut self) {
        self.compact_menu_open = false;
        self.open_app_menu = None;
        self.open_app_submenu = None;
    }

    /// Close any open in-window app menu (compact or classic) and repaint.
    pub(super) fn close_app_menu(&mut self, cx: &mut Context<Self>) {
        if self.has_open_app_menu() || self.open_app_submenu.is_some() {
            self.dismiss_app_menu();
            cx.notify();
        }
    }

    /// Toggle the compact hamburger menu open/closed (closing any open
    /// title-bar dropdown or tab popover).
    pub(super) fn toggle_compact_menu(&mut self, cx: &mut Context<Self>) {
        if self.compact_menu_open {
            self.dismiss_app_menu();
        } else {
            self.compact_menu_open = true;
            self.open_app_menu = None;
            self.open_app_submenu = None;
            self.dismiss_tab_hover_popover();
            self.editor
                .update(cx, |editor, cx| editor.titlebar_dropdown_close(cx));
        }
        cx.notify();
    }

    /// Expand or collapse a top-level menu flyout inside the open compact menu.
    pub(super) fn hover_compact_category(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        if self.compact_menu_open && self.open_app_menu != index {
            self.open_app_menu = index;
            self.open_app_submenu = None;
            cx.notify();
        }
    }

    /// Toggle top-level menu `index` in classic menu-bar mode (closing any open
    /// title-bar dropdown).
    pub(super) fn toggle_app_menu(&mut self, index: usize, cx: &mut Context<Self>) {
        self.compact_menu_open = false;
        self.open_app_submenu = None;
        if self.open_app_menu == Some(index) {
            self.open_app_menu = None;
        } else {
            self.open_app_menu = Some(index);
            self.dismiss_tab_hover_popover();
            self.editor
                .update(cx, |editor, cx| editor.titlebar_dropdown_close(cx));
        }
        cx.notify();
    }

    /// Switch to top-level menu `index` on hover while a classic menu is open.
    pub(super) fn hover_app_menu(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.compact_menu_open
            && self.open_app_menu.is_some()
            && self.open_app_menu != Some(index)
        {
            self.open_app_menu = Some(index);
            self.open_app_submenu = None;
            cx.notify();
        }
    }

    /// Expand or collapse a nested `OwnedMenuItem::Submenu` flyout inside the
    /// currently open level-1 menu.
    pub(super) fn hover_app_submenu(&mut self, sub_idx: Option<usize>, cx: &mut Context<Self>) {
        if self.open_app_menu.is_some() && self.open_app_submenu != sub_idx {
            self.open_app_submenu = sub_idx;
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

    /// Render the compact hamburger (`≡`) menu trigger button in the title bar,
    /// styled to match the Liquid Glass workspace switcher and `+` controls.
    pub(super) fn render_compact_menu_trigger(
        &self,
        menus: &[OwnedMenu],
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.global::<Theme>();
        let glass = cx.global::<crate::settings::Settings>().liquid_glass();
        let foreground = theme.foreground();
        let pill_bg = theme.title_bar_pill_bg();
        let dark = pill_bg.lightness < 0.5;
        let (pill_fill, pill_border, shadows) = Self::titlebar_pill_style(theme);
        let icon_color = if self.compact_menu_open {
            foreground
        } else {
            foreground.opacity(0.78)
        };

        let trigger = if glass {
            let group_name: SharedString = "titlebar-compact-menu-group".into();
            let hover_rim =
                crate::glass::specular_rim_gradient(dark, crate::glass::RimIntensity::Hover);
            let active_rim =
                crate::glass::specular_rim_gradient(dark, crate::glass::RimIntensity::Active);
            let hover_fill =
                crate::glass::pill_fill(pill_bg, dark, crate::glass::RimIntensity::Hover);
            let hover_shadows = shadows.clone();

            let mut inner = div()
                .size_full()
                .rounded(px(7.))
                .rounded_smoothing_ios()
                .flex()
                .items_center()
                .justify_center()
                .group_hover(group_name.clone(), move |style| style.bg(hover_fill))
                .child(
                    gpui::svg()
                        .path("icons/menu.svg")
                        .size(px(15.))
                        .text_color(icon_color),
                );
            if self.compact_menu_open {
                inner = inner.bg(pill_fill);
            }
            let mut btn = div()
                .id("titlebar-compact-menu-trigger")
                .group(group_name)
                .flex_none()
                .size(px(32.))
                .p(px(1.))
                .rounded(px(8.))
                .rounded_smoothing_ios()
                .bg(gpui::transparent_black())
                .cursor(gpui::CursorStyle::PointingHand)
                .hover(move |style| style.bg(hover_rim).shadow(hover_shadows.clone()))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _ev, _window, cx| {
                        this.toggle_compact_menu(cx);
                        cx.stop_propagation();
                    }),
                )
                .child(inner);
            if self.compact_menu_open {
                btn = btn.bg(active_rim).shadow(shadows);
            }
            btn
        } else {
            let hover_shadows = shadows.clone();
            let mut btn = div()
                .id("titlebar-compact-menu-trigger")
                .flex_none()
                .size(px(32.))
                .rounded(px(8.))
                .rounded_smoothing_ios()
                .border_1()
                .border_color(gpui::transparent_black())
                .flex()
                .items_center()
                .justify_center()
                .cursor(gpui::CursorStyle::PointingHand)
                .hover(move |style| {
                    style
                        .bg(pill_fill)
                        .border_color(pill_border)
                        .shadow(hover_shadows.clone())
                })
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _ev, _window, cx| {
                        this.toggle_compact_menu(cx);
                        cx.stop_propagation();
                    }),
                )
                .child(
                    gpui::svg()
                        .path("icons/menu.svg")
                        .size(px(15.))
                        .text_color(icon_color),
                );
            if self.compact_menu_open {
                btn = btn.bg(pill_fill).border_color(pill_border).shadow(shadows);
            }
            btn
        };

        let mut slot = div()
            .occlude()
            .flex_none()
            .relative()
            .h_full()
            .flex()
            .items_center()
            .child(trigger);
        if self.compact_menu_open {
            slot = slot.child(self.render_compact_menu_popup(menus, colors, cx));
        }
        slot.into_any_element()
    }

    /// Render the slim classic horizontal menu bar (`File  Edit  View  Window  Help`)
    /// directly beneath the title bar when `menu-bar-style` is `"classic"`.
    pub(super) fn render_classic_menubar(
        &self,
        menus: &[OwnedMenu],
        colors: Colors,
        title_bar_bg: gpui::Hsla,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.global::<Theme>();
        let settings = cx.global::<crate::settings::Settings>();
        let uses_backdrop = crate::glass::uses_window_backdrop(
            settings.liquid_glass(),
            settings.title_bar_opacity(),
        );
        let fg = theme.foreground();
        let resting_fg = fg.opacity(0.82);
        let mut hover_bg = colors.dim;
        hover_bg.alpha = 0.16;
        let hairline = colors.dim.opacity(0.22);

        let mut row = div()
            .occlude()
            .w_full()
            .h(CLASSIC_MENUBAR_HEIGHT)
            .flex_none()
            .px(px(10.))
            .bg(if uses_backdrop {
                gpui::transparent_black()
            } else {
                title_bar_bg
            })
            .border_b_1()
            .border_color(hairline)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(2.));

        for (index, menu) in menus.iter().enumerate() {
            if menu.disabled {
                continue;
            }
            let is_open = !self.compact_menu_open && self.open_app_menu == Some(index);
            let mut trigger = div()
                .id(("app-menubar-item", index))
                .px(px(8.))
                .h(px(22.))
                .rounded(px(5.))
                .flex()
                .items_center()
                .text_size(px(12.))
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
                slot = slot.child(self.render_classic_menu_popup(menu, colors, cx));
            }
            row = row.child(slot);
        }

        row.into_any_element()
    }

    /// Wrap a vertical menu body in either a Liquid Glass floating panel or a
    /// standard bordered popup card.
    fn wrap_menu_shell(
        body: gpui::Div,
        colors: Colors,
        glass: bool,
        dark: bool,
        hairline: gpui::Hsla,
    ) -> gpui::Div {
        if glass {
            crate::glass::floating_glass_panel(body, colors.mode_line_bg, px(11.), dark)
        } else {
            body.bg(colors.mode_line_bg)
                .border_1()
                .border_color(hairline)
                .rounded_lg()
                .shadow_md()
        }
    }

    /// Build the floating compact hamburger root menu plus any active level-1
    /// and level-2 cascading flyouts side-by-side outside any `overflow_hidden`
    /// ancestor so submenus are never clipped.
    fn render_compact_menu_popup(
        &self,
        menus: &[OwnedMenu],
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
        let row_hover_bg: gpui::Background = if glass {
            crate::glass::interactive_row_hover_bg(colors.dim, dark)
        } else {
            hover_bg.into()
        };

        let mut root_panel = div()
            .flex()
            .flex_col()
            .py_1()
            .min_w(px(210.))
            .whitespace_nowrap()
            .text_size(px(12.))
            .text_color(fg)
            .on_scroll_wheel(|_ev, _window, cx| cx.stop_propagation());

        for (index, menu) in menus.iter().enumerate() {
            if menu.disabled {
                continue;
            }
            let is_active = self.open_app_menu == Some(index);
            let mut row = div()
                .id(("compact-menu-cat", index))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_4()
                .mx_1()
                .px(px(8.))
                .h(px(MENU_ROW_HEIGHT))
                .rounded_md()
                .text_color(fg)
                .cursor(gpui::CursorStyle::PointingHand)
                .hover(move |s| s.bg(row_hover_bg))
                .on_mouse_move(cx.listener(move |this, _ev, _window, cx| {
                    this.hover_compact_category(Some(index), cx);
                }))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _ev, _window, cx| {
                        this.hover_compact_category(Some(index), cx);
                        cx.stop_propagation();
                    }),
                )
                .child(menu.name.clone())
                .child(
                    gpui::svg()
                        .path("icons/chevron-right.svg")
                        .size(px(11.))
                        .flex_none()
                        .text_color(colors.dim),
                );
            if is_active {
                row = row.bg(row_hover_bg);
            }
            root_panel = root_panel.child(row);
        }

        // Direct quick-access items at the bottom of the compact menu so
        // Command Palette, Settings, and Exit are always one click away.
        let quick_row = |id: &'static str,
                         label: &'static str,
                         shortcut: Option<&'static str>,
                         action: Box<dyn Action>,
                         cx: &mut Context<Self>| {
            div()
                .id(id)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_4()
                .mx_1()
                .px(px(8.))
                .h(px(MENU_ROW_HEIGHT))
                .rounded_md()
                .text_color(fg)
                .cursor(gpui::CursorStyle::PointingHand)
                .hover(move |s| s.bg(row_hover_bg))
                .on_mouse_move(cx.listener(|this, _ev, _window, cx| {
                    this.hover_compact_category(None, cx);
                }))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _ev, window, cx| {
                        this.close_app_menu(cx);
                        let act = action.boxed_clone();
                        window.defer(cx, move |window, cx| {
                            window.dispatch_action(act, cx);
                        });
                        cx.stop_propagation();
                    }),
                )
                .child(SharedString::from(label))
                .when_some(shortcut, |d, sc| {
                    d.child(
                        div()
                            .text_size(px(11.))
                            .text_color(colors.dim)
                            .child(SharedString::from(sc)),
                    )
                })
        };

        root_panel = root_panel
            .child(div().my(px(3.)).mx(px(6.)).h(px(1.)).bg(hairline))
            .child(quick_row(
                "compact-quick-palette",
                "Command Palette",
                Some("M-x"),
                Box::new(crate::menus::OpenCommandPalette),
                cx,
            ))
            .child(quick_row(
                "compact-quick-settings",
                "Settings…",
                Some("Ctrl+,"),
                Box::new(crate::menus::OpenSettings),
                cx,
            ))
            .child(div().my(px(3.)).mx(px(6.)).h(px(1.)).bg(hairline))
            .child(quick_row(
                "compact-quick-exit",
                "Exit",
                None,
                Box::new(crate::menus::Quit),
                cx,
            ));

        let mut cascade = div()
            .flex()
            .flex_row()
            .items_start()
            .child(Self::wrap_menu_shell(
                root_panel, colors, glass, dark, hairline,
            ));

        if let Some(cat_idx) = self.open_app_menu
            && let Some(cat_menu) = menus.get(cat_idx)
            && !cat_menu.disabled
        {
            let cat_y = compact_category_y_offset(menus, cat_idx);
            cascade = cascade.child(
                div()
                    .pl(px(4.))
                    .pt(px(cat_y))
                    .child(self.render_menu_panel(cat_menu, 1, colors, cx)),
            );

            if let Some(sub_idx) = self.open_app_submenu
                && let Some(OwnedMenuItem::Submenu(sub)) = cat_menu.items.get(sub_idx)
            {
                let sub_y = cat_y + menu_item_y_offset(&cat_menu.items, sub_idx);
                cascade = cascade.child(
                    div()
                        .pl(px(4.))
                        .pt(px(sub_y))
                        .child(self.render_menu_panel(sub, 2, colors, cx)),
                );
            }
        }

        gpui::deferred(
            div()
                .occlude()
                .absolute()
                .top(TITLE_BAR_HEIGHT - px(2.))
                .left_0()
                .child(cascade),
        )
        .priority(2)
        .into_any_element()
    }

    /// Build a classic top-level dropdown menu plus any active nested submenu
    /// flyout alongside it.
    fn render_classic_menu_popup(
        &self,
        menu: &OwnedMenu,
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut cascade = div()
            .flex()
            .flex_row()
            .items_start()
            .child(self.render_menu_panel(menu, 1, colors, cx));

        if let Some(sub_idx) = self.open_app_submenu
            && let Some(OwnedMenuItem::Submenu(sub)) = menu.items.get(sub_idx)
        {
            let sub_y = menu_item_y_offset(&menu.items, sub_idx);
            cascade = cascade.child(
                div()
                    .pl(px(4.))
                    .pt(px(sub_y))
                    .child(self.render_menu_panel(sub, 2, colors, cx)),
            );
        }

        gpui::deferred(
            div()
                .occlude()
                .absolute()
                .top(CLASSIC_MENUBAR_HEIGHT - px(1.))
                .left_0()
                .child(cascade),
        )
        .priority(2)
        .into_any_element()
    }

    /// Render one floating menu panel for `menu` (`depth == 1` enables nested
    /// `Submenu` hover expansion; `depth == 2` renders leaf submenu items).
    fn render_menu_panel(
        &self,
        menu: &OwnedMenu,
        depth: usize,
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let theme = cx.global::<Theme>();
        let fg = theme.foreground();
        let mut hairline = colors.dim;
        hairline.alpha *= 0.4;
        let mut hover_bg = colors.dim;
        hover_bg.alpha = 0.16;

        let glass = cx.global::<crate::settings::Settings>().liquid_glass();
        let dark = crate::glass::is_dark(colors.mode_line_bg);
        let row_hover_bg: gpui::Background = if glass {
            crate::glass::interactive_row_hover_bg(colors.dim, dark)
        } else {
            hover_bg.into()
        };

        let mut panel = div()
            .flex()
            .flex_col()
            .py_1()
            .min_w(px(210.))
            .whitespace_nowrap()
            .text_size(px(12.))
            .text_color(fg)
            .on_scroll_wheel(|_ev, _window, cx| cx.stop_propagation());

        for (item_idx, item) in menu.items.iter().enumerate() {
            match item {
                OwnedMenuItem::Separator => {
                    panel = panel.child(div().my(px(3.)).mx(px(6.)).h(px(1.)).bg(hairline));
                }
                OwnedMenuItem::SystemMenu(_) => {}
                OwnedMenuItem::Submenu(sub) => {
                    let is_open = depth == 1 && self.open_app_submenu == Some(item_idx);
                    let id_key = depth * 1000 + item_idx;
                    let mut row = div()
                        .id(("app-menu-submenu", id_key))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_4()
                        .mx_1()
                        .px(px(8.))
                        .h(px(MENU_ROW_HEIGHT))
                        .rounded_md()
                        .text_color(if sub.disabled { colors.dim } else { fg })
                        .child(sub.name.clone())
                        .child(
                            gpui::svg()
                                .path("icons/chevron-right.svg")
                                .size(px(11.))
                                .flex_none()
                                .text_color(colors.dim),
                        );
                    if !sub.disabled {
                        row = row
                            .cursor(gpui::CursorStyle::PointingHand)
                            .hover(move |s| s.bg(row_hover_bg));
                        if depth == 1 {
                            row = row
                                .on_mouse_move(cx.listener(move |this, _ev, _window, cx| {
                                    this.hover_app_submenu(Some(item_idx), cx);
                                }))
                                .on_mouse_down(
                                    gpui::MouseButton::Left,
                                    cx.listener(move |this, _ev, _window, cx| {
                                        this.hover_app_submenu(Some(item_idx), cx);
                                        cx.stop_propagation();
                                    }),
                                );
                        }
                    }
                    if is_open {
                        row = row.bg(row_hover_bg);
                    }
                    panel = panel.child(row);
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
                    let shortcut = crate::menus::menu_action_shortcut(action.as_ref());
                    let is_disabled = *disabled;
                    let id_key = depth * 1000 + item_idx;

                    let mut trailing = div().flex().flex_row().items_center().gap(px(6.));
                    if let Some(sc) = shortcut {
                        trailing = trailing.child(
                            div()
                                .text_size(px(11.))
                                .text_color(colors.dim)
                                .child(SharedString::from(sc)),
                        );
                    }
                    if *checked {
                        trailing = trailing.child(
                            div()
                                .text_color(colors.prompt_color)
                                .text_size(px(11.))
                                .child(SharedString::from("✓")),
                        );
                    }

                    let mut row = div()
                        .id(("app-menu-action", id_key))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_4()
                        .mx_1()
                        .px(px(8.))
                        .h(px(MENU_ROW_HEIGHT))
                        .rounded_md()
                        .text_color(if is_disabled { colors.dim } else { fg })
                        .child(label)
                        .when(shortcut.is_some() || *checked, |d| d.child(trailing));
                    if depth == 1 {
                        row = row.on_mouse_move(cx.listener(|this, _ev, _window, cx| {
                            this.hover_app_submenu(None, cx);
                        }));
                    }
                    if !is_disabled {
                        row = row
                            .cursor(gpui::CursorStyle::PointingHand)
                            .hover(move |s| s.bg(row_hover_bg))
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

        Self::wrap_menu_shell(panel, colors, glass, dark, hairline)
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

            // Clicking opens menu 0; hovering switches to menu 2 and resets submenus.
            ws.toggle_app_menu(0, cx);
            assert_eq!(ws.open_app_menu, Some(0));
            ws.hover_app_submenu(Some(3), cx);
            assert_eq!(ws.open_app_submenu, Some(3));
            ws.hover_app_menu(2, cx);
            assert_eq!(ws.open_app_menu, Some(2));
            assert_eq!(ws.open_app_submenu, None);

            // Clicking the active menu toggles it closed.
            ws.toggle_app_menu(2, cx);
            assert_eq!(ws.open_app_menu, None);

            // Closing explicitly clears an open menu.
            ws.toggle_app_menu(1, cx);
            ws.close_app_menu(cx);
            assert_eq!(ws.open_app_menu, None);
        });
    }

    #[gpui::test]
    fn compact_menu_toggles_cascades_submenus_and_closes(cx: &mut gpui::TestAppContext) {
        crate::editor::test_context(cx);
        let editor = cx.new(Editor::new);
        let ws = cx.new(|cx| Workspace::new(editor, cx));

        ws.update(cx, |ws, cx| {
            assert!(!ws.has_open_app_menu());

            // Hovering a compact category while closed does nothing.
            ws.hover_compact_category(Some(0), cx);
            assert!(!ws.has_open_app_menu());

            // Clicking the hamburger opens the compact root menu without an active flyout.
            ws.toggle_compact_menu(cx);
            assert!(ws.compact_menu_open);
            assert!(ws.has_open_app_menu());
            assert_eq!(ws.open_app_menu, None);

            // Hovering category 0 expands level-1, then hovering a nested submenu expands level-2.
            ws.hover_compact_category(Some(0), cx);
            assert_eq!(ws.open_app_menu, Some(0));
            ws.hover_app_submenu(Some(10), cx);
            assert_eq!(ws.open_app_submenu, Some(10));

            // Switching to another category clears the level-2 submenu.
            ws.hover_compact_category(Some(1), cx);
            assert_eq!(ws.open_app_menu, Some(1));
            assert_eq!(ws.open_app_submenu, None);

            // Hovering a direct quick-access row folds the level-1 flyout while keeping root open.
            ws.hover_compact_category(None, cx);
            assert!(ws.compact_menu_open);
            assert_eq!(ws.open_app_menu, None);

            // Toggling the hamburger again closes everything.
            ws.toggle_compact_menu(cx);
            assert!(!ws.has_open_app_menu());
            assert_eq!(ws.open_app_menu, None);
            assert_eq!(ws.open_app_submenu, None);
        });
    }

    #[test]
    fn menu_item_y_offset_accounts_for_rows_and_separators() {
        let items = vec![
            OwnedMenuItem::Action {
                name: "New Window".into(),
                action: Box::new(crate::menus::NewWindow),
                os_action: None,
                checked: false,
                disabled: false,
            },
            OwnedMenuItem::Separator,
            OwnedMenuItem::Action {
                name: "Open…".into(),
                action: Box::new(crate::menus::OpenFileDialog),
                os_action: None,
                checked: false,
                disabled: false,
            },
        ];
        assert_eq!(menu_item_y_offset(&items, 0), 0.0);
        assert_eq!(menu_item_y_offset(&items, 1), MENU_ROW_HEIGHT);
        assert_eq!(
            menu_item_y_offset(&items, 2),
            MENU_ROW_HEIGHT + MENU_SEPARATOR_HEIGHT
        );
    }

    #[gpui::test]
    fn compact_and_classic_menus_render_with_nested_submenus(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        crate::editor::test_context(cx);
        cx.update(|cx| {
            cx.set_menus(crate::menus::app_menus());
        });
        let (ws, vcx) = cx.add_window_view(|_, cx| {
            let editor = cx.new(Editor::new);
            Workspace::new(editor, cx)
        });
        vcx.run_until_parked();

        // Open compact menu, cascade to File -> Preferences (or first submenu if present).
        ws.update(vcx, |ws, cx| {
            ws.toggle_compact_menu(cx);
            ws.hover_compact_category(Some(0), cx);
            ws.hover_app_submenu(Some(0), cx);
        });
        vcx.refresh().unwrap();

        // Switch to classic menu-bar-style and open a top-level menu.
        vcx.update(|_, cx| {
            cx.global_mut::<crate::settings::Settings>().set(
                "menu-bar-style".into(),
                crate::settings::OptionValue::Str("classic".into()),
            );
        });
        ws.update(vcx, |ws, cx| {
            ws.toggle_app_menu(0, cx);
        });
        vcx.refresh().unwrap();
        vcx.run_until_parked();
    }
}
