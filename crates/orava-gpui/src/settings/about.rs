//! 关于与一键更新标签页。
use crate::{
    icons::{DOWNLOAD01, LINK_SQUARE02},
    native,
    settings::{
        BadgeTone, ButtonVariant, alert_banner, badge, col, detail_row, glass_button, glass_card,
        glass_icon_button, row, setting_row, tr,
    },
    settings_model::{
        APP_VERSION, ChecksumVerification, UpdateCheckState, UpdateInstallPhase, format_bytes,
    },
    settings_window::SettingsWindow,
    theme::{BASE, CONTROL, Palette, SMALL, code_font},
};
use gpui::{prelude::*, *};

fn checksum_badge(status: ChecksumVerification, en: bool, p: Palette) -> Div {
    match status {
        ChecksumVerification::Verified => badge(
            tr(en, "SHA-256 摘要就绪", "SHA-256 ready"),
            BadgeTone::Success,
            p,
        ),
        ChecksumVerification::Missing => badge(
            tr(en, "缺少 SHA256SUMS.txt", "SHA256SUMS.txt missing"),
            BadgeTone::Warning,
            p,
        ),
        ChecksumVerification::Invalid => badge(
            tr(en, "SHA256SUMS.txt 无效", "SHA256SUMS.txt invalid"),
            BadgeTone::Danger,
            p,
        ),
        ChecksumVerification::SkippedUpToDate => {
            badge(tr(en, "校验就绪", "Checksum ready"), BadgeTone::Neutral, p)
        }
    }
}

pub fn render(this: &mut SettingsWindow, p: Palette, cx: &mut Context<SettingsWindow>) -> Div {
    let en = this.settings.is_english();
    let is_dev = crate::is_dev_build();
    let busy = matches!(
        this.update_state,
        UpdateCheckState::Checking | UpdateCheckState::Installing { .. }
    );

    let status_subtitle: Option<SharedString> = match &this.update_state {
        UpdateCheckState::Idle => Some(
            tr(
                en,
                "点击右侧按钮连接 GitHub Releases 检查新版本与 SHA256SUMS.txt 校验清单。",
                "Click Check for updates to query GitHub Releases and SHA256SUMS.txt.",
            )
            .into(),
        ),
        UpdateCheckState::Checking => Some(
            tr(
                en,
                "正在查询 GitHub Releases 与校验清单…",
                "Querying GitHub Releases & checksums…",
            )
            .into(),
        ),
        UpdateCheckState::UpToDate { latest_version, .. } => Some(
            match latest_version {
                Some(v) if en => format!("Up to date (latest release v{v})"),
                Some(v) => format!("已是最新版（当前最新正式版 v{v}）"),
                None => tr(en, "已是最新版", "You're up to date").to_owned(),
            }
            .into(),
        ),
        UpdateCheckState::Available {
            latest_version,
            can_auto_install,
            ..
        } => Some(
            if *can_auto_install {
                if en {
                    format!("Version v{latest_version} is available. Click Download and install to upgrade silently.")
                } else {
                    format!("发现新版本 v{latest_version}，可点击「下载并安装」校验后静默升级并自动重启。")
                }
            } else if is_dev {
                if en {
                    format!("Version v{latest_version} is available (dev build does not auto-install over official Orava).")
                } else {
                    format!("发现新版本 v{latest_version}（开发构建不支持自动覆盖正式版，可前往发布页查看）。")
                }
            } else if en {
                format!("Version v{latest_version} is available. Open the release page to download.")
            } else {
                format!("发现新版本 v{latest_version}，请前往发布页下载更新。")
            }
            .into(),
        ),
        UpdateCheckState::Installing {
            latest_version,
            phase,
            downloaded_bytes,
            total_bytes,
        } => Some(
            match phase {
                UpdateInstallPhase::Downloading => match *total_bytes {
                    Some(total) if total > 0 => {
                        let pct = ((*downloaded_bytes as f64 / total as f64) * 100.0)
                            .clamp(0.0, 100.0)
                            .round() as u32;
                        if en {
                            format!(
                                "Downloading v{latest_version}… {} / {} ({pct}%)",
                                format_bytes(*downloaded_bytes),
                                format_bytes(total)
                            )
                        } else {
                            format!(
                                "正在下载 v{latest_version}… {} / {} ({pct}%)",
                                format_bytes(*downloaded_bytes),
                                format_bytes(total)
                            )
                        }
                    }
                    _ => {
                        if en {
                            format!(
                                "Downloading v{latest_version}… {}",
                                format_bytes(*downloaded_bytes)
                            )
                        } else {
                            format!(
                                "正在下载 v{latest_version}… {}",
                                format_bytes(*downloaded_bytes)
                            )
                        }
                    }
                },
                UpdateInstallPhase::Verifying => {
                    if en {
                        format!("Verifying SHA-256 checksum for v{latest_version}…")
                    } else {
                        format!("正在复核 v{latest_version} 安装包 SHA-256 摘要…")
                    }
                }
                UpdateInstallPhase::Installing => {
                    if en {
                        format!("Launching silent installer for v{latest_version} and restarting…")
                    } else {
                        format!("校验通过，正在启动 v{latest_version} 静默升级并重启…")
                    }
                }
            }
            .into(),
        ),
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
                                        UpdateCheckState::UpToDate {
                                            checksum_status, ..
                                        }
                                        | UpdateCheckState::Available {
                                            checksum_status, ..
                                        } => Some(*checksum_status),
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
                        match &this.update_state {
                            UpdateCheckState::Checking => tr(en, "正在检查…", "Checking…"),
                            UpdateCheckState::Installing { .. } => {
                                tr(en, "正在更新…", "Updating…")
                            }
                            _ => tr(en, "检查更新", "Check for updates"),
                        },
                        ButtonVariant::Secondary,
                        busy,
                        p,
                    )
                    .when(!busy, |btn| {
                        btn.on_click(cx.listener(|this, _, _, cx| {
                            if matches!(
                                this.update_state,
                                UpdateCheckState::Checking | UpdateCheckState::Installing { .. }
                            ) {
                                return;
                            }
                            this.update_state = UpdateCheckState::Checking;
                            let _ = this.actions.send(crate::cards::Action::CheckUpdates);
                            cx.notify();
                        }))
                    }),
                ),
        )
        // 检查错误态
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
        // 发现新版本详情态（正式构建支持一键校验下载安装；开发构建仅展示前往发布页）
        .when_some(
            match &this.update_state {
                UpdateCheckState::Available {
                    latest_version,
                    release_url,
                    release_notes,
                    asset_name,
                    asset_size_bytes,
                    checksum_status,
                    checksum_sha256,
                    can_auto_install,
                    install_error,
                    ..
                } => Some((
                    latest_version.clone(),
                    release_url.clone(),
                    release_notes.clone(),
                    asset_name.clone(),
                    *asset_size_bytes,
                    *checksum_status,
                    checksum_sha256.clone(),
                    *can_auto_install,
                    install_error.clone(),
                )),
                _ => None,
            },
            |v,
             (
                version,
                url,
                notes,
                asset,
                size_bytes,
                checksum_status,
                sha_full,
                can_auto_install,
                install_err,
            )| {
                let allow_install = can_auto_install
                    && !is_dev
                    && checksum_status == ChecksumVerification::Verified;
                let has_err = install_err.is_some();
                v.child(
                    col()
                        .w_full()
                        .px(px(16.))
                        .pb(px(14.))
                        .gap(px(8.))
                        .when_some(install_err, |c, err| {
                            c.child(alert_banner(None, err.into(), true, p))
                        })
                        .when_some(asset, |c, name| {
                            let size_str = size_bytes
                                .map(|b| format!(" · {:.1} MB", b as f64 / (1024.0 * 1024.0)))
                                .unwrap_or_default();
                            let sha_str = sha_full
                                .as_deref()
                                .map(|h| {
                                    let prefix: String = h.chars().take(16).collect();
                                    format!(" · SHA-256 {prefix}…")
                                })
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
                            row()
                                .gap(px(8.))
                                .when(allow_install, |r| {
                                    let expected_version = version.clone();
                                    r.child(
                                        glass_icon_button(
                                            "about-install-update",
                                            DOWNLOAD01,
                                            if has_err {
                                                tr(en, "重试下载并安装", "Retry download & install")
                                            } else {
                                                tr(en, "下载并安装", "Download and install")
                                            },
                                            ButtonVariant::Primary,
                                            false,
                                            p,
                                        )
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let _ = this.actions.send(
                                                crate::cards::Action::InstallUpdate {
                                                    expected_version: expected_version.clone(),
                                                },
                                            );
                                            cx.notify();
                                        })),
                                    )
                                })
                                .child(
                                    glass_icon_button(
                                        "about-open-release",
                                        LINK_SQUARE02,
                                        tr(en, "前往发布页", "View release page"),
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
                    "默认关闭，不主动联网。开启后每次启动仅向 GitHub 查询一次版本，不会自动下载安装。",
                    "Off by default. Queries GitHub once at startup without auto-downloading.",
                )
                .into(),
            ),
            this.render_animated_switch(
                "about-auto-update",
                this.settings.auto_check_updates,
                false,
                p,
                cx,
            )
            .on_click(cx.listener(|this, _, w, cx| {
                let next = !this.settings.auto_check_updates;
                this.update_settings(w, cx, |s| s.auto_check_updates = next);
            })),
            false,
            p,
        ));

    // 品牌页卡片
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
                    .when(is_dev, |r| r.child(badge("Dev", BadgeTone::Active, p))),
            )
            .child(div().text_size(px(BASE)).text_color(p.muted).child(tr(
                en,
                "一款跨平台、低占用、高性能、高颜值的剪贴板管理器。",
                "A fast, lightweight, cross-device clipboard manager.",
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
