//! 关于标签页（对齐 AboutSettings.tsx + AboutUpdates.tsx）。
use crate::{
    icons::LINK_SQUARE02,
    native,
    settings::{
        BadgeTone, ButtonVariant, alert_banner, badge, col, detail_row, glass_button, glass_card,
        glass_icon_button, glass_switch, row, setting_row, tr,
    },
    settings_model::{APP_VERSION, ChecksumVerification, UpdateCheckState},
    settings_window::SettingsWindow,
    theme::{BASE, CONTROL, Palette, SMALL, code_font},
};
use gpui::{prelude::*, *};

fn checksum_badge(status: ChecksumVerification, en: bool, p: Palette) -> Div {
    match status {
        ChecksumVerification::Verified => badge(
            tr(
                en,
                "已找到安装包摘要（未验包）",
                "Checksum listed (file not verified)",
            ),
            BadgeTone::Success,
            p,
        ),
        ChecksumVerification::Missing => badge(
            tr(en, "缺少 SHA256SUMS.txt", "SHA256SUMS.txt missing"),
            BadgeTone::Warning,
            p,
        ),
        ChecksumVerification::Invalid => badge(
            tr(en, "SHA256SUMS.txt 校验无效", "SHA256SUMS.txt invalid"),
            BadgeTone::Danger,
            p,
        ),
        ChecksumVerification::SkippedUpToDate => {
            badge(tr(en, "校验就绪", "Checksum ready"), BadgeTone::Neutral, p)
        }
    }
}

pub fn render(this: &SettingsWindow, p: Palette, cx: &mut Context<SettingsWindow>) -> Div {
    let en = this.settings.is_english();
    let checking = matches!(this.update_state, UpdateCheckState::Checking);

    let status_subtitle: Option<SharedString> = match &this.update_state {
        UpdateCheckState::Idle => Some(
            tr(
                en,
                "点击右侧按钮连接 GitHub Releases (xinqisong/orava) 检查新版本与 SHA256SUMS.txt。",
                "Click Check for updates to query GitHub Releases (xinqisong/orava) & SHA256SUMS.txt.",
            )
            .into(),
        ),
        UpdateCheckState::Checking => Some(
            tr(en, "正在查询 GitHub Releases 与校验清单…", "Querying GitHub Releases & checksums…")
                .into(),
        ),
        UpdateCheckState::UpToDate { latest_version, .. } => Some(
            match latest_version {
                Some(v) if en=>format!("Up to date (latest release v{v})"),
                Some(v) => format!("已是最新版（GitHub 最新正式版 v{v}）"),
                None => tr(en, "已是最新版", "You're up to date").to_owned(),
            }
            .into(),
        ),
        UpdateCheckState::Available { latest_version, .. } => {
            Some(if en {format!("Version {latest_version} available. GPUI will not install it.")}else{format!("发现新版本 v{latest_version}（GPUI 实验版不覆盖安装正式版）")}.into())
        }
        UpdateCheckState::Error(_) => None,
    };

    let updates_card = glass_card(p)
        .child(
            row()
                .w_full()
                .p(px(16.))
                .gap(px(12.))
                .justify_between()
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(4.))
                        .child(
                            row()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .text_size(px(16.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.ink)
                                        .child(format!(
                                            "{} v{APP_VERSION}",
                                            tr(en, "版本", "Version")
                                        )),
                                )
                                .when_some(
                                    match &this.update_state {
                                        UpdateCheckState::UpToDate { checksum_status, .. }
                                        | UpdateCheckState::Available { checksum_status, .. } => {
                                            Some(*checksum_status)
                                        }
                                        _ => None,
                                    },
                                    |r, st| r.child(checksum_badge(st, en, p)),
                                ),
                        )
                        .when_some(status_subtitle, |v, text| {
                            v.child(
                                div()
                                    .text_size(px(12.))
                                    .line_height(px(16.))
                                    .text_color(p.muted)
                                    .child(text),
                            )
                        }),
                )
                .child(
                    glass_button(
                        "about-check-updates",
                        if checking {
                            tr(en, "正在检查…", "Checking…")
                        } else {
                            tr(en, "检查更新", "Check for updates")
                        },
                        ButtonVariant::Secondary,
                        checking,
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.update_state = UpdateCheckState::Checking;
                        let _ = this.actions.send(crate::cards::Action::CheckUpdates);
                        cx.notify();
                    })),
                ),
        )
        // 错误态
        .when_some(
            match &this.update_state {
                UpdateCheckState::Error(msg) => Some(msg.clone()),
                _ => None,
            },
            |v, msg| {
                v.child(
                    div()
                        .px(px(16.))
                        .pb(px(12.))
                        .child(alert_banner(None, msg.into(), true, p)),
                )
            },
        )
        // 发现新版本详情态（实验版只展示校验与浏览器链接，不覆盖安装正式版）
        .when_some(
            match &this.update_state {
                UpdateCheckState::Available {
                    release_url,
                    release_notes,
                    asset_name,
                    asset_size_bytes,
                    checksum_sha256_prefix,
                    ..
                } => Some((
                    release_url.clone(),
                    release_notes.clone(),
                    asset_name.clone(),
                    *asset_size_bytes,
                    checksum_sha256_prefix.clone(),
                )),
                _ => None,
            },
            |v, (url, notes, asset, size_bytes, sha_prefix)| {
                v.child(
                    col()
                        .w_full()
                        .px(px(16.))
                        .pb(px(14.))
                        .gap(px(8.))
                        .when_some(asset, |c, name| {
                            let size_str = size_bytes
                                .map(|b| format!(" · {:.1} MB", b as f64 / (1024.0 * 1024.0)))
                                .unwrap_or_default();
                            let sha_str = sha_prefix
                                .map(|h| format!(" · SHA-256 {h}…"))
                                .unwrap_or_default();
                            c.child(
                                div()
                                    .font(code_font())
                                    .text_size(px(SMALL))
                                    .text_color(p.muted)
                                    .child(format!("{name}{size_str}{sha_str}")),
                            )
                        })
                        .when_some(notes, |c, text| {
                            let trimmed: String = text.chars().take(420).collect();
                            c.child(
                                div()
                                    .w_full()
                                    .p(px(10.))
                                    .rounded(px(CONTROL))
                                    .bg(p.paper)
                                    .border_1()
                                    .border_color(p.line)
                                    .text_size(px(12.))
                                    .line_height(px(17.))
                                    .text_color(p.ink)
                                    .child(trimmed),
                            )
                        })
                        .child(
                            row().gap(px(8.)).child(
                                glass_icon_button(
                                    "about-open-release",
                                    LINK_SQUARE02,
                                    tr(en, "在浏览器中查看", "View in browser"),
                                    ButtonVariant::Secondary,
                                    false,
                                    p,
                                )
                                .on_click(move |_, _, _| {
                                    let _ = native::open_url(&url);
                                }),
                            ),
                        ),
                )
            },
        )
        // 启动时自动检查更新开关（默认关闭）
        .child(setting_row(
            tr(en, "启动时自动检查更新", "Check for updates at startup"),
            Some(
                tr(
                    en,
                    "默认关闭，不主动联网。开启后每次启动仅向 GitHub 查询一次版本，不会自动下载或覆盖正式版。",
                    "Off by default. Queries GitHub once at startup without auto-downloading.",
                )
                .into(),
            ),
            glass_switch("about-auto-update", this.settings.auto_check_updates, false, p)
                .on_click(cx.listener(|this, _, w, cx| {
                    let next = !this.settings.auto_check_updates;
                    this.update_settings(w, cx, |s| s.auto_check_updates = next);
                })),
            false,
            p,
        ));

    // 品牌页卡片（对齐 AboutSettings.tsx `.settings-about`）
    let brand_card = glass_card(p).child(
        col()
            .w_full()
            .p(px(24.))
            .items_center()
            .gap(px(12.))
            .child(img(this.brand_icon.clone()).size(px(64.)).rounded(px(14.)))
            .child(
                row()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(20.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.ink)
                            .child("Orava"),
                    )
                    .child(badge(
                        tr(en, "GPUI 实验版", "GPUI Exp"),
                        BadgeTone::Active,
                        p,
                    )),
            )
            .child(div().text_size(px(BASE)).text_color(p.muted).child(tr(
                en,
                "一款跨平台、低占用、高性能、高颜值的剪贴板管理器。",
                "A fast, beautiful, cross-device clipboard manager.",
            )))
            .child(
                col()
                    .w_full()
                    .pt(px(14.))
                    .mt(px(4.))
                    .gap(px(8.))
                    .border_t_1()
                    .border_color(p.line)
                    .child(detail_row(
                        tr(en, "当前版本", "Current version"),
                        format!("v{APP_VERSION}"),
                        p,
                    ))
                    .child(detail_row(
                        tr(en, "开源许可证", "License"),
                        "AGPL-3.0-only",
                        p,
                    ))
                    .child(
                        row()
                            .w_full()
                            .justify_between()
                            .gap(px(12.))
                            .child(div().text_size(px(12.)).text_color(p.muted).child(tr(
                                en,
                                "项目主页",
                                "Repository",
                            )))
                            .child(
                                row()
                                    .id("about-repo-link")
                                    .gap(px(4.))
                                    .cursor_pointer()
                                    .font(code_font())
                                    .text_size(px(12.))
                                    .text_color(p.brand)
                                    .hover(move |s| s.underline())
                                    .child("github.com/xinqisong/orava")
                                    .on_click(|_, _, _| {
                                        let _ =
                                            native::open_url("https://github.com/xinqisong/orava");
                                    }),
                            ),
                    ),
            ),
    );

    col()
        .w_full()
        .gap(px(12.))
        .child(updates_card)
        .child(brand_card)
}
