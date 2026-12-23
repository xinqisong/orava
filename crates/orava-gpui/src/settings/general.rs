//! 通用标签页（对齐 Settings.tsx general + PanelLayoutPicker + EdgeDockSettings）。
use crate::{
    icons::{LAYOUT_CARDS_PREVIEW, LAYOUT_LIST_PREVIEW},
    settings::{
        ButtonVariant, col, glass_button, glass_card, glass_switch, row, segmented_item,
        segmented_rail, setting_row, svg_icon, tr,
    },
    settings_model::{
        DOCK_SIZE_DEFAULT, DOCK_SIZE_MAX, DOCK_SIZE_MIN, DensityMode, EdgeDockEdge, EdgeDockStyle,
        PanelLayout, ThemeMode,
    },
    settings_window::SettingsWindow,
    theme::{BASE, Palette},
};
use gpui::{prelude::*, *};

pub fn render(this: &SettingsWindow, p: Palette, cx: &mut Context<SettingsWindow>) -> Div {
    let en = this.settings.is_english();

    // 1. 开机自动启动（正式构建开放真实读写 HKCU\...\Run\Orava；开发构建锁定只读保护，绝不写正式注册表）
    let is_dev = crate::is_dev_build();
    let autostart_checked = this.autostart.enabled && !this.autostart.blocked_by_system;
    let autostart_disabled =
        is_dev || !this.autostart.supported || this.autostart.read_error || this.autostart_busy;

    let autostart_desc = if is_dev {
        if this.autostart.read_error {
            tr(
                en,
                "无法读取当前系统自启状态。开发构建已锁定禁止写入正式版注册表。",
                "Could not read startup status. Dev build blocks official registry writes.",
            )
        } else if !this.autostart.supported {
            tr(
                en,
                "当前平台不支持开机自启。",
                "Automatic startup is unavailable on this platform.",
            )
        } else if this.autostart.enabled {
            tr(
                en,
                "已检测到正式版 Orava 处于开机自启状态；开发构建不改写正式版注册表。",
                "Official Orava autostart is enabled; dev build never modifies official startup registry.",
            )
        } else if this.autostart.blocked_by_system {
            tr(
                en,
                "正式版自启已在 Windows 任务管理器中被禁用；开发构建不改写正式版注册表。",
                "Official Orava autostart is disabled in Task Manager; dev build never modifies it.",
            )
        } else {
            tr(
                en,
                "开发构建不写入正式版开机自启注册表，避免干扰已安装的正式版。",
                "Dev build does not modify Windows startup registry to protect official Orava.",
            )
        }
    } else if this.autostart.read_error {
        tr(
            en,
            "无法读取当前系统开机自启状态，请检查当前用户注册表权限。",
            "Could not read Windows startup status. Check user registry permissions.",
        )
    } else if !this.autostart.supported {
        tr(
            en,
            "当前平台不支持开机自动启动。",
            "Automatic startup is unavailable on this platform.",
        )
    } else if this.autostart.blocked_by_system {
        tr(
            en,
            "已在 Windows 任务管理器的「启动应用」中被禁用；重新开启此开关将恢复登录自启。",
            "Disabled in Windows Task Manager Startup Apps; turning this switch on will re-enable it.",
        )
    } else {
        tr(
            en,
            "登录 Windows 时在后台静默启动 Orava 并驻留系统托盘，仅在本机生效。",
            "Launch Orava silently in the background when you sign in to Windows (this device only).",
        )
    };

    let autostart_switch = glass_switch("gen-autostart", autostart_checked, autostart_disabled, p)
        .when(!autostart_disabled, |sw| {
            sw.on_click(cx.listener(|this, _, _, cx| {
                this.toggle_autostart(cx);
            }))
        });

    let autostart_row = setting_row(
        tr(en, "登录时自动启动", "Start at sign-in"),
        Some(autostart_desc.into()),
        autostart_switch,
        true,
        p,
    );

    // 2. 外观主题
    let theme_ctrl = segmented_rail(p)
        .child(
            segmented_item(
                "gen-theme-system",
                tr(en, "跟随系统", "System"),
                this.settings.theme == ThemeMode::System,
                false,
                p,
            )
            .on_click(cx.listener(|this, _, w, cx| {
                this.update_settings(w, cx, |s| s.theme = ThemeMode::System);
            })),
        )
        .child(
            segmented_item(
                "gen-theme-light",
                tr(en, "浅色", "Light"),
                this.settings.theme == ThemeMode::Light,
                false,
                p,
            )
            .on_click(cx.listener(|this, _, w, cx| {
                this.update_settings(w, cx, |s| s.theme = ThemeMode::Light);
            })),
        )
        .child(
            segmented_item(
                "gen-theme-dark",
                tr(en, "深色", "Dark"),
                this.settings.theme == ThemeMode::Dark,
                false,
                p,
            )
            .on_click(cx.listener(|this, _, w, cx| {
                this.update_settings(w, cx, |s| s.theme = ThemeMode::Dark);
            })),
        );

    let theme_row = setting_row(
        tr(en, "外观主题", "Theme"),
        Some(
            tr(
                en,
                "可跟随系统或手动选择浅色 / 深色主题。",
                "Match your system or choose Light / Dark.",
            )
            .into(),
        ),
        theme_ctrl,
        false,
        p,
    );

    // 3. 面板布局（带 SVG 缩略示意）
    let is_list = this.settings.panel_layout == PanelLayout::CenteredList;
    let layout_ctrl = segmented_rail(p)
        .child(
            row()
                .id("gen-layout-cards")
                .h(px(36.))
                .px(px(12.))
                .gap(px(8.))
                .rounded_full()
                .cursor_pointer()
                .text_size(px(12.))
                .font_weight(if !is_list {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if !is_list { p.brand } else { p.muted })
                .when(!is_list, |v| v.bg(p.card).shadow(vec![p.shadow()]))
                .hover(move |s| s.text_color(p.brand))
                .child(
                    svg_icon(LAYOUT_CARDS_PREVIEW, 28.)
                        .w(px(32.))
                        .h(px(22.))
                        .text_color(if !is_list { p.brand } else { p.muted }),
                )
                .child(tr(en, "底部卡片", "Bottom cards"))
                .on_click(cx.listener(|this, _, w, cx| {
                    this.update_settings(w, cx, |s| s.panel_layout = PanelLayout::BottomCards);
                })),
        )
        .child(
            row()
                .id("gen-layout-list")
                .h(px(36.))
                .px(px(12.))
                .gap(px(8.))
                .rounded_full()
                .cursor_pointer()
                .text_size(px(12.))
                .font_weight(if is_list {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if is_list { p.brand } else { p.muted })
                .when(is_list, |v| v.bg(p.card).shadow(vec![p.shadow()]))
                .hover(move |s| s.text_color(p.brand))
                .child(
                    svg_icon(LAYOUT_LIST_PREVIEW, 28.)
                        .w(px(32.))
                        .h(px(22.))
                        .text_color(if is_list { p.brand } else { p.muted }),
                )
                .child(tr(en, "居中列表", "Centered list"))
                .on_click(cx.listener(|this, _, w, cx| {
                    this.update_settings(w, cx, |s| s.panel_layout = PanelLayout::CenteredList);
                })),
        );

    let layout_row = setting_row(
        tr(en, "面板布局", "Panel layout"),
        Some(
            if is_list {
                tr(
                    en,
                    "屏幕中央纵向排列，按 ↑ ↓ 选择。",
                    "Browse a centered list with ↑ and ↓.",
                )
            } else {
                tr(
                    en,
                    "屏幕底部横向排列，按 ← → 选择。",
                    "Browse cards at the bottom with ← and →.",
                )
            }
            .into(),
        ),
        layout_ctrl,
        false,
        p,
    );

    // 4. 界面密度（紧凑 / 默认 / 宽松）
    let density_ctrl = segmented_rail(p)
        .child(
            segmented_item(
                "gen-density-compact",
                tr(en, "紧凑", "Compact"),
                this.settings.density == DensityMode::Compact,
                false,
                p,
            )
            .on_click(cx.listener(|this, _, w, cx| {
                this.update_settings(w, cx, |s| s.density = DensityMode::Compact);
            })),
        )
        .child(
            segmented_item(
                "gen-density-default",
                tr(en, "默认", "Default"),
                this.settings.density == DensityMode::Default,
                false,
                p,
            )
            .on_click(cx.listener(|this, _, w, cx| {
                this.update_settings(w, cx, |s| s.density = DensityMode::Default);
            })),
        )
        .child(
            segmented_item(
                "gen-density-comfortable",
                tr(en, "宽松", "Comfortable"),
                this.settings.density == DensityMode::Comfortable,
                false,
                p,
            )
            .on_click(cx.listener(|this, _, w, cx| {
                this.update_settings(w, cx, |s| s.density = DensityMode::Comfortable);
            })),
        );

    let density_row = setting_row(
        tr(en, "界面密度", "Interface density"),
        Some(
            tr(
                en,
                "调整剪贴卡片与面板控件的紧凑程度。",
                "Adjust card and control spacing.",
            )
            .into(),
        ),
        density_ctrl,
        false,
        p,
    );

    // 5. 界面语言（跟随系统 / 简体中文 / English）
    let lang_ctrl = segmented_rail(p)
        .child(
            segmented_item(
                "gen-lang-system",
                tr(en, "跟随系统", "System"),
                this.settings.language == "system",
                false,
                p,
            )
            .on_click(cx.listener(|this, _, w, cx| {
                this.update_settings(w, cx, |s| s.language = "system".to_owned());
            })),
        )
        .child(
            segmented_item(
                "gen-lang-zh",
                "简体中文",
                this.settings.language == "zh-CN",
                false,
                p,
            )
            .on_click(cx.listener(|this, _, w, cx| {
                this.update_settings(w, cx, |s| s.language = "zh-CN".to_owned());
            })),
        )
        .child(
            segmented_item(
                "gen-lang-en",
                "English",
                this.settings.language == "en",
                false,
                p,
            )
            .on_click(cx.listener(|this, _, w, cx| {
                this.update_settings(w, cx, |s| s.language = "en".to_owned());
            })),
        );

    let lang_row = setting_row(
        tr(en, "界面语言", "Language"),
        Some(
            tr(
                en,
                "切换应用界面显示语言。",
                "Choose the interface language.",
            )
            .into(),
        ),
        lang_ctrl,
        false,
        p,
    );

    // 6. 桌面悬浮红松鼠分组卡片（EdgeDockSettings）
    let dock_size = this
        .settings
        .edge_dock_size
        .clamp(DOCK_SIZE_MIN, DOCK_SIZE_MAX);
    let ratio = f32::from(dock_size - DOCK_SIZE_MIN) / f32::from(DOCK_SIZE_MAX - DOCK_SIZE_MIN);
    let track_w: f32 = 164.;
    let fill_w = track_w * ratio;

    let dock_enabled_row = row()
        .w_full()
        .p(px(16.))
        .gap(px(12.))
        .justify_between()
        .child(
            col()
                .flex_1()
                .min_w_0()
                .gap(px(3.))
                .child(
                    div()
                        .text_size(px(BASE))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.ink)
                        .child(tr(en, "桌面悬浮红松鼠", "Desktop Edge Dock")),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(16.))
                        .text_color(p.muted)
                        .child(tr(
                            en,
                            "单击展开抽屉，拖动可自由悬浮或贴边磁吸，右键查看更多操作。",
                            "Click to open drawer, drag to float or snap to screen edge.",
                        )),
                ),
        )
        .child(
            glass_switch(
                "gen-dock-enabled",
                this.settings.edge_dock_enabled,
                false,
                p,
            )
            .on_click(cx.listener(|this, _, w, cx| {
                let next = !this.settings.edge_dock_enabled;
                this.update_settings(w, cx, |s| s.edge_dock_enabled = next);
            })),
        );

    let dock_style_ctrl = segmented_rail(p)
        .child(
            segmented_item(
                "gen-dock-squirrel",
                tr(en, "红松鼠", "Squirrel"),
                this.settings.edge_dock_style == EdgeDockStyle::Squirrel,
                false,
                p,
            )
            .on_click(cx.listener(|this, _, w, cx| {
                this.update_settings(w, cx, |s| s.edge_dock_style = EdgeDockStyle::Squirrel);
            })),
        )
        .child(
            segmented_item(
                "gen-dock-minimal",
                tr(en, "极简", "Minimal"),
                this.settings.edge_dock_style == EdgeDockStyle::Minimal,
                false,
                p,
            )
            .on_click(cx.listener(|this, _, w, cx| {
                this.update_settings(w, cx, |s| s.edge_dock_style = EdgeDockStyle::Minimal);
            })),
        );

    let dock_style_row = setting_row(
        tr(en, "外观样式", "Appearance"),
        None,
        dock_style_ctrl,
        false,
        p,
    );

    let size_slider = row()
        .gap(px(10.))
        .child(
            div()
                .id("gen-dock-slider-dec")
                .size(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(p.track)
                .text_size(px(13.))
                .text_color(p.ink)
                .cursor_pointer()
                .hover(move |s| s.bg(p.hover))
                .child("−")
                .on_click(cx.listener(|this, _, w, cx| {
                    let next = this
                        .settings
                        .edge_dock_size
                        .saturating_sub(2)
                        .max(DOCK_SIZE_MIN);
                    this.update_settings(w, cx, |s| s.edge_dock_size = next);
                })),
        )
        .child(
            div()
                .id("gen-dock-size-track")
                .relative()
                .w(px(track_w))
                .h(px(22.))
                .flex()
                .items_center()
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, e: &MouseDownEvent, w, cx| {
                        this.slider_dragging = true;
                        this.apply_dock_slider_x(e.position.x, w, cx);
                    }),
                )
                .child(
                    canvas(
                        {
                            let slot = this.dock_slider_bounds.clone();
                            move |bounds, _, _| {
                                slot.set(Some(bounds));
                            }
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(5.))
                        .rounded_full()
                        .bg(p.track)
                        .border_1()
                        .border_color(p.line)
                        .child(div().h_full().w(px(fill_w)).rounded_full().bg(p.brand)),
                )
                .child(
                    div()
                        .absolute()
                        .left(px((fill_w - 7.).clamp(0., track_w - 14.)))
                        .size(px(14.))
                        .rounded_full()
                        .bg(p.card)
                        .border_2()
                        .border_color(p.brand)
                        .shadow(vec![p.shadow()]),
                ),
        )
        .child(
            div()
                .id("gen-dock-slider-inc")
                .size(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(p.track)
                .text_size(px(13.))
                .text_color(p.ink)
                .cursor_pointer()
                .hover(move |s| s.bg(p.hover))
                .child("+")
                .on_click(cx.listener(|this, _, w, cx| {
                    let next = (this.settings.edge_dock_size + 2).min(DOCK_SIZE_MAX);
                    this.update_settings(w, cx, |s| s.edge_dock_size = next);
                })),
        )
        .child(
            div()
                .w(px(44.))
                .text_right()
                .font(crate::theme::code_font())
                .text_size(px(12.))
                .text_color(p.ink)
                .child(format!("{dock_size} px")),
        )
        .child(
            glass_button(
                "gen-dock-size-reset",
                tr(en, "恢复默认", "Restore default"),
                ButtonVariant::Secondary,
                dock_size == DOCK_SIZE_DEFAULT,
                p,
            )
            .on_click(cx.listener(|this, _, w, cx| {
                this.update_settings(w, cx, |s| s.edge_dock_size = DOCK_SIZE_DEFAULT);
            })),
        );

    let dock_size_row = setting_row(
        tr(en, "图标大小", "Icon size"),
        Some(
            tr(
                en,
                "范围 40–96 px（步进 2 px），拖动或微调实时缩放桌面红松鼠。",
                "40–96 px (step 2 px), scales live.",
            )
            .into(),
        ),
        size_slider,
        false,
        p,
    );

    let dock_edge_ctrl = segmented_rail(p)
        .child(
            segmented_item(
                "gen-dock-left",
                tr(en, "左侧", "Left"),
                this.settings.edge_dock_edge == EdgeDockEdge::Left,
                false,
                p,
            )
            .on_click(cx.listener(|this, _, w, cx| {
                this.update_settings(w, cx, |s| s.edge_dock_edge = EdgeDockEdge::Left);
            })),
        )
        .child(
            segmented_item(
                "gen-dock-right",
                tr(en, "右侧", "Right"),
                this.settings.edge_dock_edge == EdgeDockEdge::Right,
                false,
                p,
            )
            .on_click(cx.listener(|this, _, w, cx| {
                this.update_settings(w, cx, |s| s.edge_dock_edge = EdgeDockEdge::Right);
            })),
        );

    let dock_edge_row = setting_row(
        tr(en, "停靠边缘", "Dock edge"),
        Some(
            tr(
                en,
                "点击左侧 / 右侧一键贴回对应屏幕边缘。",
                "Snap floating dock to left or right edge.",
            )
            .into(),
        ),
        dock_edge_ctrl,
        false,
        p,
    );

    let dock_fullscreen_row = setting_row(
        tr(en, "全屏时自动隐藏", "Hide in full screen"),
        Some(
            tr(
                en,
                "播放全屏视频或游戏时自动隐藏桌面悬浮入口。",
                "Auto-hide when foreground app is fullscreen.",
            )
            .into(),
        ),
        glass_switch(
            "gen-dock-fullscreen",
            this.settings.edge_dock_hide_fullscreen,
            false,
            p,
        )
        .on_click(cx.listener(|this, _, w, cx| {
            let next = !this.settings.edge_dock_hide_fullscreen;
            this.update_settings(w, cx, |s| s.edge_dock_hide_fullscreen = next);
        })),
        false,
        p,
    );

    col()
        .w_full()
        .gap(px(14.))
        .child(
            glass_card(p)
                .child(autostart_row)
                .child(theme_row)
                .child(layout_row)
                .child(density_row)
                .child(lang_row),
        )
        .child(
            glass_card(p)
                .child(dock_enabled_row)
                .child(dock_style_row)
                .child(dock_size_row)
                .child(dock_edge_row)
                .child(dock_fullscreen_row),
        )
}
