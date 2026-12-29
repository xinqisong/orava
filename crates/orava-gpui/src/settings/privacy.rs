//! 隐私与存储标签页（对齐 PrivacySettings.tsx + BackupSettings.tsx）。
use crate::{
    icons::{DELETE02, DOWNLOAD01, FOLDER_OPEN, UPLOAD01},
    settings::{
        ButtonVariant, col, detail_row, field_box, glass_button, glass_card, glass_icon_button,
        row, setting_row, tr,
    },
    settings_model::{format_bytes, resolve_recordings_dir},
    settings_window::SettingsWindow,
    theme::{BASE, CARD_RADIUS, CONTROL, Palette, SMALL, code_font, nested_corner_radius},
};
use gpui::{prelude::*, *};
use gpui_component::input::Input;

pub fn render(this: &mut SettingsWindow, p: Palette, cx: &mut Context<SettingsWindow>) -> Div {
    let en = this.settings.is_english();

    // 1. 隐私与捕获策略卡片
    let paused_row = setting_row(
        tr(en, "暂停记录剪贴板", "Pause recording"),
        Some(
            tr(
                en,
                "开启后新复制的内容不会入库，已有历史仍可正常浏览与粘贴。",
                "When enabled, new copies will not be saved.",
            )
            .into(),
        ),
        this.render_animated_switch("priv-paused", this.settings.paused, false, p, cx)
            .on_click(cx.listener(|this, _, w, cx| {
                let next = !this.settings.paused;
                this.update_settings(w, cx, |s| s.paused = next);
            })),
        true,
        p,
    );

    let sensitive_row = setting_row(
        tr(en, "显示敏感内容预览", "Show sensitive content"),
        Some(
            tr(
                en,
                "开启后，已标记敏感的条目会直接显示预览；关闭时需确认查看。仅影响本机显示。",
                "Show previews for marked clips on this device only.",
            )
            .into(),
        ),
        this.render_animated_switch(
            "priv-sensitive",
            this.settings.show_sensitive_previews,
            false,
            p,
            cx,
        )
        .on_click(cx.listener(|this, _, w, cx| {
            let next = !this.settings.show_sensitive_previews;
            this.update_settings(w, cx, |s| s.show_sensitive_previews = next);
        })),
        false,
        p,
    );

    let max_items_unlimited = this.settings.max_items == 0;
    let max_items_ctrl = row()
        .gap(px(8.))
        .child(
            field_box(p).w(px(96.)).child(
                div().flex_1().min_w_0().child(
                    Input::new(&this.max_items_input)
                        .appearance(false)
                        .bordered(false)
                        .text_size(px(12.)),
                ),
            ),
        )
        .child(
            glass_button(
                "priv-max-items-unlim",
                tr(en, "不限", "Unlimited"),
                if max_items_unlimited {
                    ButtonVariant::Primary
                } else {
                    ButtonVariant::Secondary
                },
                false,
                p,
            )
            .on_click(cx.listener(|this, _, w, cx| {
                this.max_items_input
                    .update(cx, |input, cx| input.set_value("0", w, cx));
                this.update_settings(w, cx, |s| s.max_items = 0);
            })),
        );

    let max_items_row = setting_row(
        tr(en, "最大保留条数", "Max items"),
        Some(
            tr(
                en,
                "超出上限时自动淘汰最旧的非置顶记录（0 表示不限）。",
                "Oldest unpinned items are evicted beyond this limit (0 = unlimited).",
            )
            .into(),
        ),
        max_items_ctrl,
        false,
        p,
    );

    let max_age_unlimited = this.settings.max_age_days == 0;
    let max_age_ctrl = row()
        .gap(px(8.))
        .child(
            field_box(p).w(px(96.)).child(
                div().flex_1().min_w_0().child(
                    Input::new(&this.max_age_input)
                        .appearance(false)
                        .bordered(false)
                        .text_size(px(12.)),
                ),
            ),
        )
        .child(
            glass_button(
                "priv-max-age-unlim",
                tr(en, "不限", "Unlimited"),
                if max_age_unlimited {
                    ButtonVariant::Primary
                } else {
                    ButtonVariant::Secondary
                },
                false,
                p,
            )
            .on_click(cx.listener(|this, _, w, cx| {
                this.max_age_input
                    .update(cx, |input, cx| input.set_value("0", w, cx));
                this.update_settings(w, cx, |s| s.max_age_days = 0);
            })),
        );

    let max_age_row = setting_row(
        tr(en, "最大保留天数", "Retention days"),
        Some(
            tr(
                en,
                "超过天数后自动清理非置顶记录（0 表示不限）。",
                "Unpinned items older than this are evicted (0 = unlimited).",
            )
            .into(),
        ),
        max_age_ctrl,
        false,
        p,
    );

    // 忽略应用列表（支持逐条增删并实时生效到剪贴板捕获策略）
    let ignored_chips = if this.settings.ignored_apps.is_empty() {
        div().text_size(px(12.)).text_color(p.muted).child(tr(
            en,
            "暂未配置忽略应用（例如 1Password、KeePassXC、Bitwarden）。",
            "No ignored applications yet (e.g. 1Password, KeePassXC).",
        ))
    } else {
        row().w_full().flex_wrap().gap(px(6.)).children(
            this.settings
                .ignored_apps
                .iter()
                .enumerate()
                .map(|(idx, app)| {
                    let name = app.clone();
                    row()
                        .px(px(10.))
                        .py(px(3.))
                        .gap(px(6.))
                        .rounded_full()
                        .bg(p.paper)
                        .border_1()
                        .border_color(p.line)
                        .child(
                            div()
                                .font(code_font())
                                .text_size(px(SMALL))
                                .text_color(p.ink)
                                .child(name.clone()),
                        )
                        .child(
                            div()
                                .id(("priv-rm-app", idx))
                                .px(px(2.))
                                .rounded_full()
                                .cursor_pointer()
                                .text_size(px(12.))
                                .text_color(p.muted)
                                .hover(move |s| s.text_color(p.danger))
                                .child("×")
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    let target = name.clone();
                                    this.update_settings(w, cx, |s| {
                                        s.ignored_apps.retain(|x| !x.eq_ignore_ascii_case(&target));
                                    });
                                })),
                        )
                }),
        )
    };

    let ignored_block = col()
        .w_full()
        .p(px(16.))
        .gap(px(10.))
        .border_t_1()
        .border_color(p.line)
        .child(
            col()
                .gap(px(3.))
                .child(
                    div()
                        .text_size(px(BASE))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.ink)
                        .child(tr(en, "忽略的应用", "Ignored applications")),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(16.))
                        .text_color(p.muted)
                        .child(tr(
                            en,
                            "填写进程名或应用名（不区分大小写），来自这些应用的复制将被自动跳过。",
                            "Process or app names (case-insensitive) skipped during clipboard capture.",
                        )),
                ),
        )
        .child(ignored_chips)
        .child(
            row()
                .w_full()
                .gap(px(8.))
                .child(
                    // §5.2.1：父卡片 R=14、s=1、p=16 => d=17，末行左下输入框匹配内角（7px）
                    field_box(p)
                        .rounded_bl(px(nested_corner_radius(CARD_RADIUS, CONTROL, 17.0, 32.0)))
                        .flex_1()
                        .min_w_0()
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&this.ignored_app_input)
                                    .appearance(false)
                                    .bordered(false)
                                    .text_size(px(12.)),
                            ),
                        ),
                )
                .child(
                    glass_button(
                        "priv-add-app",
                        tr(en, "添加应用", "Add app"),
                        ButtonVariant::Secondary,
                        false,
                        p,
                    )
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.add_ignored_app(w, cx);
                    })),
                )
                .child(
                    glass_button(
                        "priv-save-retention",
                        tr(en, "保存策略", "Save policy"),
                        ButtonVariant::Primary,
                        this.saving,
                        p,
                    )
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.save_retention_limits(w, cx);
                    })),
                ),
        );

    let policy_card = glass_card(p)
        .child(paused_row)
        .child(sensitive_row)
        .child(max_items_row)
        .child(max_age_row)
        .child(ignored_block);

    // 2. 本地存储统计卡片 + 清空全部历史（触发二次确认弹窗）
    let stats = &this.storage_stats;
    let storage_card = glass_card(p).child(
        col()
            .w_full()
            .p(px(16.))
            .gap(px(10.))
            .child(
                div()
                    .text_size(px(BASE))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.ink)
                    .child(if crate::is_dev_build() {
                        tr(en, "本地存储（开发隔离库）", "Local storage (dev isolated)")
                    } else {
                        tr(en, "本地存储", "Local storage")
                    }),
            )
            .child(detail_row(
                tr(en, "当前记录数", "Saved items"),
                format!("{} 条", stats.count),
                p,
            ))
            .child(detail_row(
                tr(en, "附件 Blob 数", "Blob objects"),
                format!("{} 个", stats.blob_count),
                p,
            ))
            .child(detail_row(
                tr(en, "占用空间", "Disk usage"),
                format_bytes(stats.total_bytes),
                p,
            ))
            .child(detail_row(
                tr(en, "数据目录", "Data directory"),
                if stats.data_dir.is_empty() {
                    tr(en, "正在读取…", "Loading…").to_owned()
                } else {
                    stats.data_dir.clone()
                },
                p,
            ))
            .child({
                let rec_dir = resolve_recordings_dir(this.settings.recordings_dir.as_deref());
                let is_default_rec = this.settings.recordings_dir.is_none();
                col()
                    .w_full()
                    .pt(px(8.))
                    .gap(px(8.))
                    .border_t_1()
                    .border_color(p.line)
                    .child(detail_row(
                        tr(en, "录屏保存目录", "Recordings folder"),
                        if is_default_rec {
                            format!("{} ({})", rec_dir.display(), tr(en, "默认", "Default"))
                        } else {
                            rec_dir.display().to_string()
                        },
                        p,
                    ))
                    .child(
                        row()
                            .w_full()
                            .justify_end()
                            .gap(px(8.))
                            .child(
                                glass_button(
                                    "priv-rec-dir-choose",
                                    tr(en, "选择目录", "Choose folder"),
                                    ButtonVariant::Secondary,
                                    false,
                                    p,
                                )
                                .on_click(cx.listener(
                                    |this, _, w, cx| {
                                        this.choose_recordings_dir(w, cx);
                                    },
                                )),
                            )
                            .child(
                                glass_icon_button(
                                    "priv-rec-dir-open",
                                    FOLDER_OPEN,
                                    tr(en, "打开目录", "Open folder"),
                                    ButtonVariant::Ghost,
                                    false,
                                    p,
                                )
                                .on_click(cx.listener(
                                    |this, _, w, cx| {
                                        this.open_recordings_dir(w, cx);
                                    },
                                )),
                            )
                            .child(
                                glass_button(
                                    "priv-rec-dir-reset",
                                    tr(en, "恢复默认", "Reset"),
                                    ButtonVariant::Ghost,
                                    is_default_rec,
                                    p,
                                )
                                .on_click(cx.listener(
                                    |this, _, w, cx| {
                                        this.reset_recordings_dir(w, cx);
                                    },
                                )),
                            ),
                    )
            })
            .child(
                row()
                    .w_full()
                    .justify_end()
                    .pt(px(4.))
                    .gap(px(8.))
                    .child(
                        glass_button(
                            "priv-refresh-stats",
                            tr(en, "刷新统计", "Refresh"),
                            ButtonVariant::Ghost,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, _| {
                            let _ = this.actions.send(crate::cards::Action::RefreshStorageStats);
                        })),
                    )
                    .child(
                        glass_icon_button(
                            "priv-clear-all",
                            DELETE02,
                            tr(en, "清空全部历史", "Clear all history"),
                            ButtonVariant::Destructive,
                            this.clearing_history,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.confirm_clear_modal = true;
                            cx.notify();
                        })),
                    ),
            ),
    );

    // 3. 加密备份导出 / 导入卡片（ORAVABAK v1 + 系统文件对话框）
    let backup_card = glass_card(p).child(
        col()
            .w_full()
            .p(px(16.))
            .gap(px(10.))
            .child(
                col()
                    .gap(px(3.))
                    .child(
                        div()
                            .text_size(px(BASE))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.ink)
                            .child(tr(en, "加密备份", "Encrypted backup")),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .line_height(px(16.))
                            .text_color(p.muted)
                            .child(tr(
                                en,
                                "使用 PBKDF2-HMAC-SHA256 + AES-256-GCM 手动导出 .oravabackup 加密文件，或从备份追加恢复。",
                                "Export or append-restore PBKDF2 + AES-256-GCM .oravabackup archives.",
                            )),
                    ),
            )
            .child(
                row()
                    .gap(px(8.))
                    .child(
                        glass_icon_button(
                            "priv-backup-export",
                            UPLOAD01,
                            tr(en, "导出加密备份", "Export backup"),
                            ButtonVariant::Secondary,
                            this.backup_busy,
                            p,
                        )
                        .on_click(cx.listener(|this, _, w, cx| {
                            this.open_backup_export(w, cx);
                        })),
                    )
                    .child(
                        glass_icon_button(
                            "priv-backup-restore",
                            DOWNLOAD01,
                            tr(en, "从备份恢复", "Restore from backup"),
                            ButtonVariant::Secondary,
                            this.backup_busy,
                            p,
                        )
                        .on_click(cx.listener(|this, _, w, cx| {
                            this.start_backup_restore_choose(w, cx);
                        })),
                    ),
            )
            .when_some(this.backup_notice.clone(), |v, msg| {
                v.child(
                    div()
                        .text_size(px(12.))
                        .text_color(if this.backup_notice_is_err {
                            p.danger
                        } else {
                            p.success
                        })
                        .child(msg),
                )
            }),
    );

    col()
        .w_full()
        .gap(px(12.))
        .child(policy_card)
        .child(storage_card)
        .child(backup_card)
}
